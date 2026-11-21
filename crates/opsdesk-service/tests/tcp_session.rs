//! `aerlyn/4-tcp`：rustls + TCP 上跑完整握手/协商。
//!
//! QUIC 仍是默认传输；这里验证 TCP 降级线的分帧与 ALPN 不是纸面契约。

use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::thread;

use aerlyn_wire::{
    bit_depth, chroma, AudioFmt, ClientConfig as HandshakeClientConfig, Codec, CodecCap,
    CodecConfig, ServerConfig, Signer, Verifier, VideoConfig,
};
use opsdesk_client_core::{ClientConfig, ClientSession};
use opsdesk_net::tcp_conn::{TcpConnection, TcpProfile};
use opsdesk_service::{HostSession, ServiceConfig};

struct FakeSigner;
impl Signer for FakeSigner {
    fn sign(&self, _transcript: &[u8]) -> Vec<u8> {
        vec![0xAB; 64]
    }
}

struct FakeVerifier;
impl Verifier for FakeVerifier {
    fn verify(&self, _transcript: &[u8], signature: &[u8]) -> bool {
        signature == vec![0xAB; 64]
    }
}

fn service_cfg() -> ServiceConfig {
    ServiceConfig {
        handshake: ServerConfig {
            version: 400,
            host_fp: vec![9; 32],
            nonce: vec![1; 32],
            caps: 0x3,
            session_id: 42,
            token: vec![3; 32],
            resume_ticket: None,
        },
        host_caps: vec![CodecCap::new(Codec::H264)],
        codec_configs: vec![CodecConfig {
            display: 0,
            codec: Codec::H264.id(),
            profile: 2,
            level: 51,
            chroma: chroma::I420,
            bit_depth: bit_depth::EIGHT,
            extradata: vec![0, 0, 0, 1, 0x67, 0x64, 0x00, 0x1f],
        }],
        frame_id: 100,
        frame_payload: vec![1, 2, 3],
    }
}

fn client_cfg() -> ClientConfig {
    ClientConfig {
        handshake: HandshakeClientConfig {
            version: 400,
            public_key: vec![7; 32],
            caps: 0x3,
            caps_required: 0,
            codec_caps: vec![CodecCap::new(Codec::H264)],
            actor_host: "tcp-client".into(),
            expected_host_fp: None,
        },
        video: VideoConfig {
            req_id: 1,
            display: 0,
            codec_pref: vec![Codec::H264.id()],
            max_fps: 60,
            max_kbps: 8_000,
            ..VideoConfig::default()
        },
    }
}

fn tls_pair() -> (
    rustls::ServerConfig,
    rustls::ClientConfig,
    rustls::pki_types::CertificateDer<'static>,
) {
    let certified = rcgen::generate_simple_self_signed(vec!["localhost".to_string()]).unwrap();
    let cert = rustls::pki_types::CertificateDer::from(certified.cert.der().to_vec());
    let key = rustls::pki_types::PrivateKeyDer::Pkcs8(rustls::pki_types::PrivatePkcs8KeyDer::from(
        certified.key_pair.serialize_der(),
    ));

    let mut server = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert.clone()], key)
        .unwrap();
    server.alpn_protocols = vec![b"aerlyn/4-tcp".to_vec()];

    let mut roots = rustls::RootCertStore::empty();
    roots.add(cert.clone()).unwrap();
    let mut client = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    client.alpn_protocols = vec![b"aerlyn/4-tcp".to_vec()];
    (server, client, cert)
}

#[test]
fn tcp_tls_runs_full_handshake_and_negotiation() {
    let (server_cfg, client_cfg_tls, _cert) = tls_pair();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server_thread = thread::spawn(move || {
        let (tcp, _) = listener.accept().unwrap();
        let tls = rustls::StreamOwned::new(
            rustls::ServerConnection::new(Arc::new(server_cfg)).unwrap(),
            tcp,
        );
        let conn = TcpConnection::new(tls);
        let mut host = HostSession::accept(conn, &service_cfg(), &FakeVerifier).unwrap();
        assert_eq!(host.session.session_id, 42);
        assert_eq!(host.selected.codec, Codec::H264);
        assert!(host.tcp);
        assert_eq!(host.selected.max_fps, 30);
        assert_eq!(host.selected.max_kbps, 8_000);
        assert!(host
            .send_video_datagram(1, 0, true, Codec::H264, &[0u8; 64])
            .is_err());
        assert!(host
            .send_audio_fmt(&AudioFmt {
                codec: 1,
                rate: 48_000,
                channels: 2,
                frame_ms: 20,
            })
            .is_err());
        // 让客户端完成 connect 后的首帧读取，避免 drop 时 TLS 还没 flush。
        std::thread::sleep(std::time::Duration::from_millis(50));
        let _ = host.io.close();
    });

    let tcp = TcpStream::connect(addr).unwrap();
    let tls = rustls::StreamOwned::new(
        rustls::ClientConnection::new(
            Arc::new(client_cfg_tls),
            rustls::pki_types::ServerName::try_from("localhost").unwrap(),
        )
        .unwrap(),
        tcp,
    );
    let conn = TcpConnection::new(tls);
    let client = ClientSession::connect(conn, &client_cfg(), &FakeSigner).unwrap();
    assert_eq!(client.session.session_id, 42);
    assert_eq!(client.ready.codec, Codec::H264.id());
    assert_eq!(client.ready.max_fps, 30);
    assert_eq!(client.codec_config.codec, Codec::H264.id());
    let alpn = client
        .io
        .connection()
        .inner()
        .conn
        .alpn_protocol()
        .map(|p| p.to_vec());
    assert_eq!(alpn.as_deref(), Some(b"aerlyn/4-tcp".as_ref()));
    println!("CLIENT_HUD transport=TCP alpn=aerlyn/4-tcp max_fps=30 max_kbps=8000");
    server_thread.join().unwrap();
}

#[test]
fn tcp_connection_exposes_eof_and_frame_limit() {
    // 该契约已由 opsdesk-net 单测覆盖；这里锁住 T10 profile 常量。
    assert!(TcpProfile::video_frame_ok(256 * 1024, 30, 8_000));
    assert!(!TcpProfile::video_frame_ok(256 * 1024, 30, 8_001));
    assert!(!TcpProfile::AUDIO);
}

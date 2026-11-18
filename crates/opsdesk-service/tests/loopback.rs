//! 端到端回环：opsdesk-service + opsdesk-client-core 都只依赖 opsdesk_proto。
//! 不用 QUIC、不用编码器，只验证协议地基足够让两端实现握手与视频协商。

use std::thread;

use opsdesk_client_core::{connect, ClientConfig};
use opsdesk_proto::{
    bit_depth, chroma, pair, ClientConfig as HandshakeClientConfig, Codec, CodecCap, CodecConfig,
    ServerConfig, Signer, Verifier, VideoConfig,
};
use opsdesk_service::{serve, ServiceConfig};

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

fn h264_extradata() -> Vec<u8> {
    vec![
        0, 0, 0, 1, 0x67, 0x64, 0x00, 0x1f, 0, 0, 0, 1, 0x68, 0xee, 0x3c,
    ]
}

#[test]
fn service_and_client_share_odp4_handshake_and_video_flow() {
    let (client_conn, server_conn) = pair();

    let server_cfg = ServerConfig {
        version_min: 400,
        version_max: 400,
        host_fp: vec![9; 32],
        nonce: vec![1; 32],
        caps: 0x3,
        session_id: 42,
        token: vec![3; 32],
        resume_ticket: None,
    };
    let service_cfg = ServiceConfig {
        handshake: server_cfg,
        host_caps: vec![CodecCap::new(Codec::H264)],
        codec_configs: vec![CodecConfig {
            display: 0,
            codec: Codec::H264.id(),
            profile: 2,
            level: 51,
            chroma: chroma::I420,
            bit_depth: bit_depth::EIGHT,
            extradata: h264_extradata(),
        }],
        frame_id: 100,
        frame_payload: vec![1, 2, 3],
    };

    let client_cfg = ClientConfig {
        handshake: HandshakeClientConfig {
            version_min: 400,
            version_max: 400,
            public_key: vec![7; 32],
            caps: 0x3,
            caps_required: 0,
            codec_caps: vec![CodecCap::new(Codec::H264)],
            actor_host: "client".into(),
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
    };

    let verifier = FakeVerifier;
    let server = thread::spawn(move || serve(server_conn, &service_cfg, &verifier));

    let out = connect(client_conn, &client_cfg, &FakeSigner).unwrap();
    let served = server.join().unwrap().unwrap();

    assert_eq!(out.session.version, 400);
    assert_eq!(out.session.session_id, 42);
    assert_eq!(out.session.public_key, vec![7; 32]);
    assert_eq!(out.ready.codec, Codec::H264.id());
    assert_eq!(out.codec_config.codec, Codec::H264.id());
    assert_eq!(out.frame.frame_id, 100);
    assert!(out.frame.key());
    assert_eq!(out.ack.ack_frame_id, 100);

    assert_eq!(served.session.session_id, 42);
    assert_eq!(served.selected.codec, Codec::H264);
    assert_eq!(served.ack.ack_frame_id, 100);
}

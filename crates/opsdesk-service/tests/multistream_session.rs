use aerlyn_wire::{
    bit_depth, chroma, ClientConfig as HandshakeClientConfig, Codec, CodecCap, CodecConfig,
    ServerConfig, Signer, Verifier, VideoConfig,
};
use opsdesk_client_core::{connect, ClientConfig};
use opsdesk_net::{client_endpoint, server_endpoint, TestVerifier};
use opsdesk_net::plane_conn::PlaneConnection;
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

fn configs() -> (ServiceConfig, ClientConfig) {
    let service = ServiceConfig {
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
    };
    let client = ClientConfig {
        handshake: HandshakeClientConfig {
            version: 400,
            public_key: vec![7; 32],
            caps: 0x3,
            caps_required: 0,
            codec_caps: vec![CodecCap::new(Codec::H264)],
            actor_host: "quic-client".into(),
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
    (service, client)
}

#[test]
fn multistream_entrypoints_negotiate_over_eight_planes() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let server = server_endpoint().unwrap();
        let addr = server.local_addr().unwrap();
        let client = client_endpoint(TestVerifier::new(true)).unwrap();

        let server_task = tokio::spawn(async move {
            let incoming = server.accept().await.unwrap();
            incoming.await.unwrap()
        });
        let client_conn = client.connect(addr, "localhost").unwrap().await.unwrap();
        let server_conn = server_task.await.unwrap();
        let (service_cfg, client_cfg) = configs();

        let server_handle = tokio::runtime::Handle::current();
        let server_thread = tokio::task::spawn_blocking(move || {
            let plane = PlaneConnection::accept(server_conn, server_handle)?;
            serve(plane, &service_cfg, &FakeVerifier)
        });
        let client_handle = tokio::runtime::Handle::current();
        let client_thread = tokio::task::spawn_blocking(move || {
            let plane = PlaneConnection::open(client_conn, client_handle)?;
            connect(plane, &client_cfg, &FakeSigner)
        });

        let host_result = server_thread.await.unwrap();
        let client_result = client_thread.await.unwrap();
        if let Err(err) = &client_result {
            panic!(
                "client multistream failed: {err:?}; server: {:?}",
                host_result.as_ref().err()
            );
        }
        if let Err(err) = &host_result {
            panic!(
                "host multistream failed: {err:?}; client: {:?}",
                client_result.as_ref().err()
            );
        }
        let host = host_result.unwrap();
        let client = client_result.unwrap();
        assert_eq!(host.session.session_id, 42);
        assert_eq!(client.ready.codec, Codec::H264.id());
    });
}

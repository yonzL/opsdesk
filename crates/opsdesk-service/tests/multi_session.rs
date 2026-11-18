//! T9: four independent QUIC sessions sharing one aggregate video budget.

use std::sync::{Arc, Barrier};
use std::thread;
use std::time::{Duration, Instant};

use opsdesk_client_core::{ClientConfig, ClientSession};
use opsdesk_net::sync_conn::QuicConnection;
use opsdesk_net::{client_endpoint, server_endpoint, TestVerifier};
use opsdesk_proto::{
    bit_depth, chroma, ClientConfig as HandshakeClientConfig, Codec, CodecCap, CodecConfig,
    MediaHeader, PlaneEvent, ServerConfig, Signer, Verifier, VideoConfig,
};
use opsdesk_service::{BandwidthBudget, HostSession, ServiceConfig};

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

fn service_config() -> ServiceConfig {
    ServiceConfig {
        handshake: ServerConfig {
            version_min: 400,
            version_max: 400,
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

fn client_config() -> ClientConfig {
    ClientConfig {
        handshake: HandshakeClientConfig {
            version_min: 400,
            version_max: 400,
            public_key: vec![7; 32],
            caps: 0x3,
            caps_required: 0,
            codec_caps: vec![CodecCap::new(Codec::H264)],
            actor_host: "multi-client".into(),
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn four_concurrent_quic_sessions_share_aggregate_bandwidth() {
    let server = server_endpoint().unwrap();
    let addr = server.local_addr().unwrap();
    let client_endpoint = client_endpoint(TestVerifier::new(true)).unwrap();

    let mut connects = Vec::new();
    for _ in 0..4 {
        let ep = client_endpoint.clone();
        connects.push(tokio::spawn(async move {
            ep.connect(addr, "localhost").unwrap().await.unwrap()
        }));
    }

    let mut server_conns = Vec::new();
    for _ in 0..4 {
        let incoming = server.accept().await.unwrap();
        server_conns.push(incoming.await.unwrap());
    }

    let mut client_conns = Vec::new();
    for task in connects {
        client_conns.push(task.await.unwrap());
    }

    let mut client_quics = Vec::new();
    for conn in client_conns {
        client_quics.push(QuicConnection::open_async(conn).await.unwrap());
    }

    let handle = tokio::runtime::Handle::current();
    let budget = Arc::new(BandwidthBudget::new(8_000, 64 * 1024));
    let all_connected = Arc::new(Barrier::new(4));
    let cfg = service_config();

    let mut hosts = Vec::new();
    for conn in server_conns {
        let cfg = cfg.clone();
        let handle = handle.clone();
        let budget = budget.clone();
        let all_connected = all_connected.clone();
        hosts.push(thread::spawn(move || {
            let quic = QuicConnection::accept(conn, handle).unwrap();
            let mut host = HostSession::accept(quic, &cfg, &FakeVerifier).unwrap();
            host.set_bandwidth_budget(Some(budget));
            host.send_video(1, 0, true, &[0u8; 4096]).unwrap();
            // Make sure every session gets its first frame before the burst is hammered.
            all_connected.wait();
            for i in 0..100u32 {
                if host
                    .send_video(2 + i, u64::from(i) * 10_000, true, &[0u8; 4096])
                    .is_err()
                {
                    break;
                }
            }
            // Keep the session alive until the client has read the first frame.
            thread::sleep(Duration::from_millis(150));
        }));
    }

    let mut clients = Vec::new();
    for quic in client_quics {
        clients.push(thread::spawn(move || {
            let cfg = client_config();
            let mut session = ClientSession::connect(quic, &cfg, &FakeSigner).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut frames = 0usize;
            while Instant::now() < deadline {
                match session.recv() {
                    Ok(PlaneEvent::Frame(frame)) if frame.channel == opsdesk_proto::CH_VIDEO => {
                        let header = MediaHeader::decode(&frame.payload).unwrap();
                        assert_eq!(header.codec_id, Codec::H264.id());
                        assert!(header.key());
                        frames += 1;
                    }
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
            frames
        }));
    }

    for host in hosts {
        host.join().unwrap();
    }
    let mut frame_counts = Vec::new();
    for client in clients {
        frame_counts.push(client.join().unwrap());
    }
    assert!(
        frame_counts.iter().all(|&count| count >= 1),
        "every viewer must get at least one frame: {frame_counts:?}"
    );

    // Every session got its first frame, and the aggregate budget rejected a
    // meaningful share of the 4 × 101 attempted frames.
    let attempted = 4 * 101 * (36 + 4096);
    assert!(budget.taken_bytes() >= 4 * (36 + 4096));
    assert!(
        budget.taken_bytes() < attempted,
        "budget did not reject anything: {} >= {attempted}",
        budget.taken_bytes()
    );
}

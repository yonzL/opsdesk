//! A-3 的真传输版：`HostRuntime` 跑在真 QUIC 的八条平面流上。
//!
//! 与 `full_plane_with_fake.rs` 的区别只在传输层：那边是 `MemoryConnection`
//! （一次 send 等于一次 recv，测不出分帧），这边是 quinn 双向流 + 每流 4 字节
//! 外层长度前缀。它要证明的是 `serve_session` 这条接缝能用：
//! 握手 → 建运行时 → 推显示器列表 → 常驻分派 → 处理 FileList → 对端离开后正常退出。
//!
//! 客户端不用 `opsdesk-client-core::ClientSession::connect`：那条路径要等
//! `VideoReady`/`CodecConfig`（属于 `HostSession` 的视频协商），而 `serve_session`
//! 不管视频。这里只做握手 + 控制面，正是 M1 想要的边界。

use aerlyn_wire::session::Role;
use aerlyn_wire::{
    client_handshake, ClientConfig as HandshakeClientConfig, Codec, CodecCap, ControlMessage,
    FileList, Ping, ServerConfig, Side, Signer, Verifier, VideoConfig,
};
use opsdesk_host::FakeHost;
use opsdesk_net::plane_conn::PlaneConnection;
use opsdesk_net::{client_endpoint, server_endpoint, DecodedPlaneEvent, PlaneIo, TestVerifier};
use opsdesk_service::runtime::serve_session;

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

fn server_config() -> ServerConfig {
    ServerConfig {
        version: 400,
        host_fp: vec![9; 32],
        nonce: vec![1; 32],
        caps: 0x3,
        session_id: 4242,
        token: vec![3; 32],
        resume_ticket: None,
    }
}

fn client_config() -> HandshakeClientConfig {
    HandshakeClientConfig {
        version: 400,
        public_key: vec![7; 32],
        caps: 0x3,
        caps_required: 0,
        codec_caps: vec![CodecCap::new(Codec::H264)],
        actor_host: "quic-client".into(),
        expected_host_fp: None,
    }
}

fn video_config() -> VideoConfig {
    VideoConfig {
        req_id: 1,
        display: 1,
        codec_pref: vec![Codec::H264.id()],
        max_fps: 60,
        max_kbps: 8_000,
        ..VideoConfig::default()
    }
}

fn recv_control(io: &mut PlaneIo<PlaneConnection>) -> Result<ControlMessage, String> {
    loop {
        match io.recv_decoded().map_err(|e| e.to_string())? {
            DecodedPlaneEvent::Control(m) => return Ok(m),
            DecodedPlaneEvent::Plane(_) => continue,
        }
    }
}

#[test]
fn quic_plane_serves_control_through_host_runtime() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();

    rt.block_on(async {
        let server = server_endpoint().unwrap();
        let addr = server.local_addr().unwrap();
        let client_ep = client_endpoint(TestVerifier::new(true)).unwrap();

        let accept = tokio::spawn(async move { server.accept().await.unwrap().await.unwrap() });
        let client_conn = client_ep.connect(addr, "localhost").unwrap().await.unwrap();
        let server_conn = accept.await.unwrap();

        let handle = tokio::runtime::Handle::current();
        let host = tokio::task::spawn_blocking(move || {
            let plane = PlaneConnection::accept(server_conn, handle)?;
            let backend = FakeHost::new();
            let root = backend.root().to_path_buf();
            serve_session(plane, &server_config(), &FakeVerifier, backend, root)
        });

        let ch = tokio::runtime::Handle::current();
        let client = tokio::task::spawn_blocking(move || -> Result<(u32, u32, String), String> {
            let mut plane = PlaneConnection::open(client_conn, ch).map_err(|e| e.to_string())?;
            let session =
                client_handshake(&mut plane, &client_config(), &FakeSigner).map_err(|e| {
                    format!("{e:?}")
                })?;
            let mut io = PlaneIo::new(plane, Side::Client, Role::Control);
            // 客户端进 Streaming 的唯一入口；与 host 侧收到 VideoConfig 时对称。
            io.machine_mut().begin_local_video(&video_config());

            // 1) 会话建立后 host 主动推显示器列表。
            let first = recv_control(&mut io)?;
            assert!(
                matches!(first, ControlMessage::DisplayList(_)),
                "expected DisplayList first, got {first:?}"
            );

            // 2) 请求目录列表。
            io.send_control(&ControlMessage::FileList(FileList {
                task_id: 11,
                dir: String::new(),
                offset: 0,
                limit: 50,
                show_hidden: false,
            }))
            .map_err(|e| e.to_string())?;
            let listing = recv_control(&mut io)?;
            let total = match listing {
                ControlMessage::FileListing(l) => {
                    assert_eq!(l.task_id, 11);
                    assert!(l.entries.iter().any(|e| e.name == "a.txt"));
                    l.total
                }
                other => return Err(format!("expected FileListing, got {other:?}")),
            };

            // 3) 心跳往返。
            io.send_control(&ControlMessage::Ping(Ping {
                seq: 7,
                ts_ms: 1,
            }))
            .map_err(|e| e.to_string())?;
            let pong = recv_control(&mut io)?;
            let seq = match pong {
                ControlMessage::Pong(p) => p.seq,
                other => return Err(format!("expected Pong, got {other:?}")),
            };

            let tolerated = io.tolerated_outbound_tasks();
            assert_eq!(tolerated, 1, "FileListing 回包被补记吸收一次");
            Ok((total, seq, session.token.iter().map(|b| *b as u32).sum::<u32>().to_string()))
        });

        let client_result = client.await.unwrap();
        let host_result = host.await.unwrap();

        let (total, pong_seq, token_digest) = match client_result {
            Ok(v) => v,
            Err(err) => panic!("client failed: {err}; host: {host_result:?}"),
        };
        assert_eq!(total, 3, "根目录 3 项（sub/a.txt/b.bin）");
        assert_eq!(pong_seq, 7);
        assert_eq!(token_digest, "96", "token 是 32 字节 × 3");
        assert!(host_result.is_ok(), "host side: {:?}", host_result.err());
    });
}

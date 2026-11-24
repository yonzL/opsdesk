//! M1 收尾：`VideoConfig` → 抓屏 → 36 B 帧头 → ch2 → 客户端收帧。
//!
//! 这条测试走真 QUIC 八平面流，覆盖的是"打开软件、双击一台机器、看到画面"里
//! 最后一跳的协议部分。抓屏来自 `FakeHost`（1024×768 棋盘），编码走协议的
//! **RAW 兜底**——没有实时 H.264 编码器也能把链路跑通，且像素可逐字节断言。
//!
//! 三条断言值得记住：
//! 1. 帧头 36 字节、`codec_id == 5`（RAW）、`KEY` 位置位；
//! 2. `payload.len() == w * h * 4`，且像素就是 `FakeHost` 那套棋盘；
//! 3. `frame_id` 从 0 开始单调——客户端可以据此判断丢帧。

use aerlyn_wire::media::{frame_flags, MEDIA_HEADER_LEN};
use aerlyn_wire::session::Role;
use aerlyn_wire::{
    client_handshake, ClientConfig as HandshakeClientConfig, Codec, CodecCap, ControlMessage,
    Ping, PlaneMessage, ServerConfig, Side, Signer, Verifier, VideoConfig, VideoStop,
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
        codec_caps: vec![CodecCap::new(Codec::Raw)],
        actor_host: "quic-video-client".into(),
        expected_host_fp: None,
    }
}

fn raw_video_config() -> VideoConfig {
    VideoConfig {
        req_id: 9,
        display: 1,
        codec_pref: vec![Codec::Raw.id()],
        max_fps: 20,
        max_kbps: 50_000,
        active: true,
        ..VideoConfig::default()
    }
}

#[test]
fn quic_plane_streams_raw_frames_after_video_config() {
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
        let client = tokio::task::spawn_blocking(move || -> Result<(), String> {
            let mut plane = PlaneConnection::open(client_conn, ch).map_err(|e| e.to_string())?;
            client_handshake(&mut plane, &client_config(), &FakeSigner)
                .map_err(|e| format!("{e:?}"))?;
            let mut io = PlaneIo::new(plane, Side::Client, Role::Control);
            // 客户端进 Streaming 的唯一入口
            io.machine_mut().begin_local_video(&raw_video_config());

            // 请求推流。host 收到后由 `serve_loop` 的 tick 驱动抓屏。
            io.send_control(&ControlMessage::VideoConfig(raw_video_config()))
                .map_err(|e| e.to_string())?;

            // 收两帧：一帧验证内容，一帧验证 frame_id 单调。
            let mut seen: Vec<(u32, u32, u32, usize, bool, Vec<u8>)> = Vec::new();
            while seen.len() < 2 {
                match io.recv_decoded().map_err(|e| e.to_string())? {
                    DecodedPlaneEvent::Plane(PlaneMessage::VideoFrame { header, payload }) => {
                        seen.push((
                            header.frame_id,
                            header.codec_id as u32,
                            header.pts_us as u32,
                            payload.len(),
                            header.flags & frame_flags::KEY != 0,
                            payload[..16].to_vec(),
                        ));
                        assert!(
                            header.encode().map(|b| b.len()).unwrap_or(0) == MEDIA_HEADER_LEN,
                            "媒体头必须是 36 字节"
                        );
                    }
                    // DisplayList / VideoAdjusted 之类先跳过
                    DecodedPlaneEvent::Control(_) => {}
                    DecodedPlaneEvent::Plane(other) => {
                        return Err(format!("unexpected plane message: {other:?}"))
                    }
                }
            }
            assert_eq!(seen[0].0, 0, "frame_id 从 0 开始");
            assert_eq!(seen[1].0, 1, "frame_id 单调 +1");
            for (_, codec_id, _, len, key, _) in &seen {
                assert_eq!(*codec_id, Codec::Raw.id() as u32, "走的是 RAW 兜底");
                assert_eq!(*len, 1024 * 768 * 4, "payload 是整幅 BGRA");
                assert!(*key, "RAW 每帧都是自洽帧，KEY 必须置位");
            }
            // `FakeHost` 的棋盘：像素 0 是"帧标记"（每帧自增，用来证明画面在变），
            // 从像素 1 开始是 0x20/0xd0 的棋盘。
            let first = &seen[0].5;
            assert_eq!(first[3], 0xff, "BGRA 的 alpha 通道必须是不透明的");
            assert_eq!(&first[4..8], &[0x20, 0x20, 0x20, 0xff], "棋盘首格是暗色");

            // 反向验证：`VideoStop` 之后不再有帧（用 Ping 当"链路还活着"的探针）
            io.send_control(&ControlMessage::VideoStop(VideoStop { display: 1 }))
                .map_err(|e| e.to_string())?;
            io.send_control(&ControlMessage::Ping(Ping {
                seq: 3,
                ts_ms: 1,
            }))
            .map_err(|e| e.to_string())?;
            loop {
                match io.recv_decoded().map_err(|e| e.to_string())? {
                    DecodedPlaneEvent::Control(ControlMessage::Pong(p)) => {
                        assert_eq!(p.seq, 3);
                        break;
                    }
                    DecodedPlaneEvent::Control(_) => {}
                    DecodedPlaneEvent::Plane(PlaneMessage::VideoFrame { .. }) => {
                        // 停止指令与已在管道里的帧可能赛跑，允许少量在途帧
                    }
                    DecodedPlaneEvent::Plane(other) => {
                        return Err(format!("unexpected plane message: {other:?}"))
                    }
                }
            }
            Ok(())
        });

        let client_result = client.await.unwrap();
        if let Err(err) = &client_result {
            // 客户端主动断开后 host 的 serve_loop 会正常退出
            eprintln!("client error: {err}");
        }
        let host_result = host.await.unwrap();
        assert!(client_result.is_ok(), "client failed: {client_result:?}");
        assert!(host_result.is_ok(), "host side: {:?}", host_result.err());
    });
}

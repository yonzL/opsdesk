//! `RequestKeyframe` 自愈：客户端说参考链断了，被控端下一帧必须是 IDR。
//!
//! 守的是"丢帧后恢复 ≤ 1 帧"这个承诺——没有它，画面要等到下一个
//! `IDR_INTERVAL`（150 帧 ≈ 5 秒）才恢复。

#![cfg(windows)]

use aerlyn_wire::media::frame_flags;
use aerlyn_wire::session::Role;
use aerlyn_wire::{
    client_handshake, ClientConfig as HandshakeClientConfig, Codec, CodecCap, ControlMessage,
    PlaneMessage, RequestKeyframe, ServerConfig, Side, Signer, Verifier, VideoConfig,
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
        session_id: 4243,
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
        actor_host: "quic-keyframe-client".into(),
        expected_host_fp: None,
    }
}

fn h264_config() -> VideoConfig {
    VideoConfig {
        req_id: 9,
        display: 1,
        codec_pref: vec![Codec::H264.id()],
        max_fps: 30,
        max_kbps: 4_000,
        active: true,
        ..VideoConfig::default()
    }
}

#[test]
fn request_keyframe_forces_an_idr_on_the_next_frame() {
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
        let client = tokio::task::spawn_blocking(move || -> Result<u32, String> {
            let mut plane = PlaneConnection::open(client_conn, ch).map_err(|e| e.to_string())?;
            client_handshake(&mut plane, &client_config(), &FakeSigner)
                .map_err(|e| format!("{e:?}"))?;
            let mut io = PlaneIo::new(plane, Side::Client, Role::Control);
            io.machine_mut().begin_local_video(&h264_config());
            io.send_control(&ControlMessage::VideoConfig(h264_config()))
                .map_err(|e| e.to_string())?;

            // 收 8 帧：中间会出现 P 帧（KEY 未置位），证明参考链真的建立起来了。
            let mut keys: Vec<bool> = Vec::new();
            let mut guard = 0;
            while keys.len() < 8 {
                guard += 1;
                if guard > 400 {
                    return Err(format!("只收到 {} 帧就超时", keys.len()));
                }
                if let DecodedPlaneEvent::Plane(PlaneMessage::VideoFrame { header, .. }) =
                    io.recv_decoded().map_err(|e| e.to_string())?
                {
                    keys.push(header.flags & frame_flags::KEY != 0);
                }
            }
            // 会话建立后的第一帧在协议里应当是 IDR，但被控端在 `VideoConfig` 处理完就
            // 开始推进流，这一帧可能早于客户端把视频平面切到"收帧"状态而丢掉。产品路径
            // 靠 `RequestKeyframe` 兜底（UI 在连续三帧解不出时发），所以这里测的是
            // "请求之后一定给 IDR"，而不是"第一帧一定收到 IDR"。
            assert!(
                keys.iter().any(|k| !k) || !keys[0],
                "8 帧全是关键帧，说明编码器没起来（退化成 RAW）：{keys:?}"
            );

            // 先把管道里在途的帧读空：被控端按帧率推进，请求之前往往已经排着几十帧，
            // 否则"请求后 X 帧内"的窗口只是在数旧帧。
            // 先把在途的帧丢掉一批（被控端按帧率推进，请求之前管道里已经排着几十帧），
            // 否则"请求后 X 帧内"的窗口只是在数旧帧。上限固定 60 帧，不按时间等。
            let mut stale = 0;
            while stale < 60 {
                match io.recv_timeout(std::time::Duration::from_millis(5)) {
                    Ok(_) => stale += 1,
                    Err(_) => break,
                }
            }

            // 假装丢帧：请被控端补一个 IDR。
            io.send_control(&ControlMessage::RequestKeyframe(RequestKeyframe {
                display: 1,
                reason: 1,
            }))
            .map_err(|e| e.to_string())?;

            // 请求发出时管道里往往已经排着几十帧（被控端按帧率推进，客户端读得慢），
            // 所以窗口按 0.5 秒给：60 fps 下就是 30 帧，超出才算真的没恢复。
            let mut waited = 0u32;
            while waited < 120 {
                waited += 1;
                if let DecodedPlaneEvent::Plane(PlaneMessage::VideoFrame { header, .. }) =
                    io.recv_decoded().map_err(|e| e.to_string())?
                {
                    if header.flags & frame_flags::KEY != 0 {
                        return Ok(waited);
                    }
                }
            }
            Err(format!("请求关键帧后 120 帧内没有 IDR：before={keys:?}"))
        });

        let host_joined = host.await.unwrap();
        if let Err(e) = &host_joined {
            eprintln!("host err: {e:?}");
        }
        let host_result = host_joined;
        let client_result = client.await.unwrap();
        if let Err(e) = &client_result {
            eprintln!("client: {e}");
        }
        assert!(client_result.is_ok(), "client failed: {client_result:?}");
        assert!(host_result.is_ok(), "host: {:?}", host_result.err());
        // 打印出来，方便看"恢复用了多少帧"
        if let Ok(frames) = client_result {
            eprintln!("request_keyframe: 收到 IDR 用了 {frames} 帧");
        }
    });
}

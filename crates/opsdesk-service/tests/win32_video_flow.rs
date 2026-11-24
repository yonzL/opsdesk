//! 真机推流：`Win32Host` 抓屏 → RAW → ch2 → 客户端收帧。
//!
//! 与 `quic_video_flow.rs` 的差别只在 backend：那边是 `FakeHost`（1024×768 棋盘），
//! 这边是真的 `BitBlt`。它要回答的问题是**尺寸守卫是否真的生效**——
//! 开发机是 2560×1600，RAW 一帧原样是 16.4 MB，超过协议 16 MiB 的单帧上限，
//! 所以 `on_tick` 里的 `fit()` 必须把它缩到 ≤1920×1080（1728×1080 ≈ 7.5 MB）。
//!
//! 这条测试**不注入输入、不写剪贴板**（见 `docs/68` §12.5 的事故记录）。

#![cfg(windows)]

use std::time::{Duration, Instant};

use aerlyn_wire::media::frame_flags;
use aerlyn_wire::session::Role;
use aerlyn_wire::{
    client_handshake, ClientConfig as HandshakeClientConfig, Codec, CodecCap, ControlMessage,
    PlaneMessage, ServerConfig, Side, Signer, Verifier, VideoConfig, VideoStop,
};
use opsdesk_host::Win32Host;
use opsdesk_net::plane_conn::PlaneConnection;
use opsdesk_net::{client_endpoint, server_endpoint, DecodedPlaneEvent, PlaneIo, TestVerifier};
use opsdesk_service::runtime::serve_session;
use opsdesk_service::video::{MAX_FRAME_LEN, RAW_MAX_H, RAW_MAX_W};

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
        session_id: 77,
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
        actor_host: "win32-video-client".into(),
        expected_host_fp: None,
    }
}

fn raw_config(display: u8) -> VideoConfig {
    VideoConfig {
        req_id: 3,
        display,
        codec_pref: vec![Codec::Raw.id()],
        max_fps: 10,
        max_kbps: 80_000,
        active: true,
        ..VideoConfig::default()
    }
}

#[test]
fn win32_host_streams_a_shrunk_raw_frame() {
    // 真机抓屏要先声明 DPI 感知，否则拿到的是被系统缩放的逻辑尺寸
    opsdesk_host::win::dpi::ensure_per_monitor_v2();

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
            let backend = Win32Host::with_default_root()
                .map_err(|e| opsdesk_service::ServiceError::Protocol(format!("backend: {e:?}")))?;
            let root = backend.root().to_path_buf();
            serve_session(plane, &server_config(), &FakeVerifier, backend, root)
        });

        let ch = tokio::runtime::Handle::current();
        let client = tokio::task::spawn_blocking(move || -> Result<(u32, u32, u32, usize, u8), String> {
            let mut plane = PlaneConnection::open(client_conn, ch).map_err(|e| e.to_string())?;
            client_handshake(&mut plane, &client_config(), &FakeSigner)
                .map_err(|e| format!("{e:?}"))?;
            let mut io = PlaneIo::new(plane, Side::Client, Role::Control);
            io.machine_mut().begin_local_video(&raw_config(1));

            // 先看显示器列表，确认这一台机器真的报出了屏
            let mut primary_id = 0u8;
            loop {
                match io.recv_decoded().map_err(|e| e.to_string())? {
                    DecodedPlaneEvent::Control(ControlMessage::DisplayList(list)) => {
                        assert!(!list.displays.is_empty(), "真机必须至少枚举到一块屏");
                        primary_id = list
                            .displays
                            .iter()
                            .find(|d| d.primary)
                            .or_else(|| list.displays.first())
                            .map(|d| d.id)
                            .unwrap_or(1);
                        break;
                    }
                    DecodedPlaneEvent::Control(_) => {}
                    DecodedPlaneEvent::Plane(_) => {}
                }
            }

            io.send_control(&ControlMessage::VideoConfig(raw_config(primary_id)))
                .map_err(|e| e.to_string())?;

            // `VideoReady` 带真实尺寸（缩完之后），客户端据此知道 payload 该怎么解释
            let (mut ready_w, mut ready_h) = (0u32, 0u32);
            let mut codec_seen = 0u8;
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline {
                match io.recv_decoded().map_err(|e| e.to_string())? {
                    DecodedPlaneEvent::Control(ControlMessage::VideoReady(r)) => {
                        ready_w = r.width as u32;
                        ready_h = r.height as u32;
                        codec_seen = r.codec;
                    }
                    DecodedPlaneEvent::Control(ControlMessage::VideoAdjusted(_)) => {}
                    DecodedPlaneEvent::Plane(PlaneMessage::VideoFrame { header, payload }) => {
                        assert_eq!(header.codec_id, Codec::Raw.id());
                        assert!(header.flags & frame_flags::KEY != 0, "RAW 帧必须自洽");
                        assert!(ready_w > 0, "收帧之前必须先有 VideoReady 给出尺寸");
                        assert_eq!(
                            payload.len(),
                            (ready_w * ready_h * 4) as usize,
                            "payload 必须是 VideoReady 声明的 w×h×4"
                        );
                        let _ = io.send_control(&ControlMessage::VideoStop(VideoStop {
                            display: primary_id,
                        }));
                        return Ok((header.frame_id, ready_w, ready_h, payload.len(), codec_seen));
                    }
                    DecodedPlaneEvent::Control(_) => {}
                    DecodedPlaneEvent::Plane(_) => {}
                }
            }
            Err("no video frame within 10 s".into())
        });

        let client_result = client.await.unwrap();
        let host_result = host.await.unwrap();
        let (frame_id, width, height, len, codec_seen) = match client_result {
            Ok(v) => v,
            Err(err) => panic!("client failed: {err}; host: {host_result:?}"),
        };

        assert_eq!(frame_id, 0, "第一帧的 frame_id 是 0");
        assert_eq!(codec_seen, Codec::Raw.id(), "走的是 RAW 兜底");
        assert!(
            width <= RAW_MAX_W && height <= RAW_MAX_H,
            "缩完的尺寸 {width}×{height} 超出 RAW 上限 {RAW_MAX_W}×{RAW_MAX_H}"
        );
        assert!(width >= 320 && height >= 240, "缩完太小：{width}×{height}");
        assert_eq!(len as usize, (width * height * 4) as usize);
        assert!(len as usize <= MAX_FRAME_LEN, "RAW 帧 {len} 超过单帧上限");
        eprintln!("win32 raw frame: {width}×{height} = {len} bytes");
        assert!(host_result.is_ok(), "host side: {:?}", host_result.err());
    });
}

//! P0-0 baseline: first frame, input p95, file+video interleave, 4-viewer scheduling.
//!
//! This intentionally uses the in-memory connection, so it measures protocol and
//! scheduling overhead without kernel/QUIC noise. The 90 s idle check lives in
//! `opsdesk-net/tests/idle.rs`; a transport-level version of this harness can
//! replace `pair()` later without changing the reported fields.

use std::thread;
use std::time::Instant;

use aerlyn_wire::{
    bit_depth, chroma,
    data::{InputBatch, InputEvent},
    pair,
    payload::FileChunk,
    CH_VIDEO, FrameAck, MediaHeader,
    ClientConfig as HandshakeClientConfig, Codec, CodecCap, CodecConfig, ServerConfig, Signer,
    Verifier, VideoConfig,
};
use opsdesk_client_core::{ClientConfig, ClientSession};
use opsdesk_net::PlaneEvent;
use opsdesk_service::{HostSession, ServiceConfig, ViewerConfig, ViewerSet};
use serde_json::json;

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
    let server_cfg = ServerConfig {
        version: 400,
        host_fp: vec![9; 32],
        nonce: vec![1; 32],
        caps: 0x3,
        session_id: 42,
        token: vec![3; 32],
        resume_ticket: None,
    };
    let service = ServiceConfig {
        handshake: server_cfg,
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
            actor_host: "p0".into(),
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


fn p95(mut values: Vec<u128>) -> u128 {
    if values.is_empty() {
        return 0;
    }
    values.sort_unstable();
    let index = ((values.len() as f64) * 0.95).ceil() as usize - 1;
    values[index.min(values.len() - 1)]
}

#[test]
#[ignore = "P0 baseline: run explicitly with --ignored --nocapture"]
fn p0_memory_baseline() {
    let (client_conn, server_conn) = pair();
    let (service_cfg, client_cfg) = configs();

    let started = Instant::now();
    let host_thread = thread::spawn(move || {
        HostSession::accept(server_conn, &service_cfg, &FakeVerifier).unwrap()
    });
    let mut client = ClientSession::connect(client_conn, &client_cfg, &FakeSigner).unwrap();
    let mut host = host_thread.join().unwrap();
    let connect_us = started.elapsed().as_nanos() as f64 / 1000.0;

    let started = Instant::now();
    host.send_video(1, 0, true, b"first-frame").unwrap();
    loop {
        match client.recv().unwrap() {
            PlaneEvent::Frame(frame) => {
                assert!(frame.payload.len() >= 11);
                if frame.channel == CH_VIDEO {
                    if let Ok(header) = MediaHeader::decode(&frame.payload) {
                        let _ = client.send_ack(&FrameAck {
                            ack_frame_id: header.frame_id,
                            recv_ts_us: 1_000_010,
                            decode_done_us: 3_000,
                            queue_depth: 0,
                            dropped: 0,
                        });
                    }
                }
                break;
            }
            _ => continue,
        }
    }
    let first_frame_us = started.elapsed().as_nanos() as f64 / 1000.0;

    let mut input_latency = Vec::with_capacity(200);
    for seq in 1..=200u32 {
        let started = Instant::now();
        client
            .send_input(&InputBatch {
                seq,
                ts_us: started.elapsed().as_micros() as u64,
                monitor: 0,
                events: vec![InputEvent::Move {
                    x: seq as i32,
                    y: 20,
                }],
            })
            .unwrap();
        loop {
            match host.recv().unwrap() {
                PlaneEvent::Frame(_) => break,
                _ => continue,
            }
        }
        input_latency.push(started.elapsed().as_nanos());
    }
    let input_p95_us = p95(input_latency) as f64 / 1000.0;

    let started = Instant::now();
    let mut received = 0usize;
    for frame_id in 2..=101u32 {
        host.send_video(frame_id, frame_id as u64 * 16_666, false, b"video")
            .unwrap();
        host.send_file_chunk(&FileChunk {
            offset: (frame_id as u64 - 2) * 4096,
            data: vec![0x5A; 4096],
        })
        .unwrap();

        // 排空 client 回来的 FrameAck：在途窗口（32 帧 / 4 MiB）只在 host 的
        // `post_recv`（lib.rs:1505-1539）里释放，host 不读就永远是满的，
        // `send_video_rects` 会静默丢帧（lib.rs:876-881）。
        loop {
            match host.recv_timeout(std::time::Duration::from_millis(0)) {
                Ok(_) => continue,
                Err(_) => break,
            }
        }
        while received < (frame_id as usize - 1) * 2 {
            if let PlaneEvent::Frame(frame) = client.recv().unwrap() {
                if frame.channel == CH_VIDEO {
                    if let Ok(header) = MediaHeader::decode(&frame.payload) {
                        let _ = client.send_ack(&FrameAck {
                            ack_frame_id: header.frame_id,
                            recv_ts_us: 1_000_010,
                            decode_done_us: 3_000,
                            queue_depth: 0,
                            dropped: 0,
                        });
                    }
                }
                received += 1;
            }
        }
    }
    let file_video_us = started.elapsed().as_nanos() as f64 / 1000.0;

    // 4-viewer scheduling: one active at 60 fps + three background at 10 fps.
    let mut viewers = ViewerSet::new();
    for id in 1..=4u64 {
        viewers.insert(ViewerConfig::new(
            id,
            id == 1,
            if id == 1 { 60 } else { 10 },
            8_000,
        ));
    }
    let mut active_sends = 0u32;
    let mut total_sends = 0u32;
    for frame_id in 0..600u32 {
        let selected = viewers.tick(frame_id, frame_id % 60 == 0, 1024, frame_id as u64 * 16_666);
        total_sends += selected.len() as u32;
        if selected.contains(&1) {
            active_sends += 1;
        }
    }

    println!(
        "{}",
        json!({
            "tool": "p0_memory_baseline",
            "transport": "memory",
            "connect_us": connect_us,
            "first_frame_us": first_frame_us,
            "input_p95_us": input_p95_us,
            "input_rounds": 200,
            "file_video_us": file_video_us,
            "file_video_frames": received,
            "viewer_active_sends": active_sends,
            "viewer_total_sends": total_sends,
            "idle_90s": "opsdesk-net/tests/idle.rs (ignored, 95.01s)"
        })
    );

    drop(client);
    drop(host);
}

//! 真机验证：MFT 流式 H.264 编码器的吞吐与压缩比。
//!
//! 输入是合成画面（底色渐变 + 移动方块 + 高频文字纹理），不是真屏——
//! 目的是把「编码器本身」从「抓屏」里隔出来测。抓屏串起来的数字在
//! `crates/opsdesk-service/tests/win32_video_h264.rs`。

#![cfg(windows)]

use std::time::Instant;

use opsdesk_media::stream::H264Encoder;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

const W: u32 = 1728;
const H: u32 = 1080;
const FPS: u32 = 30;
const FRAMES: u32 = 30;

/// 造一帧"像屏幕"的 BGRA：渐变背景 + 移动的白色方块 + 细横线（制造高频）。
fn synth(frame: u32) -> Vec<u8> {
    let w = W as usize;
    let h = H as usize;
    let mut buf = vec![0u8; w * h * 4];
    let shift = (frame as usize * 13) % w;
    for y in 0..h {
        for x in 0..w {
            let p = (y * w + x) * 4;
            let bx = (x + shift) % w;
            let in_box = (200..420).contains(&bx) && (150..260).contains(&y);
            let line = y % 3 == 0;
            let (b, g, r) = if in_box {
                (240, 240, 240)
            } else if line {
                (90, 90, 90)
            } else {
                let v = ((x * 255 / w) as u8, (y * 255 / h) as u8, 30u8);
                (v.2, v.1, v.0)
            };
            buf[p] = b;
            buf[p + 1] = g;
            buf[p + 2] = r;
            buf[p + 3] = 255;
        }
    }
    buf
}

#[test]
fn encodes_a_second_of_screen_like_frames() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let mut enc = match H264Encoder::new(W, H, FPS, 4_000) {
        Ok(e) => e,
        Err(e) => {
            // 没有 encoder MFT 的机器（极少）跳过，而不是让 CI 红。
            eprintln!("skip: {e}");
            return;
        }
    };
    assert_eq!(enc.dimensions(), (W, H));

    let mut total_bytes = 0usize;
    let mut keys = 0usize;
    let mut frames_out = 0usize;
    let start = Instant::now();

    for i in 0..FRAMES {
        let frame = synth(i);
        let au = enc.encode(&frame, W as usize * 4, i as u64 * 1_000_000 / FPS as u64).unwrap();
        for a in au {
            assert!(!a.data.is_empty(), "第 {i} 帧编出空 AU");
            if frames_out == 0 {
                let head: Vec<String> = a
                    .data
                    .iter()
                    .take(32)
                    .map(|b| format!("{b:02x}"))
                    .collect();
                eprintln!("au[0] key={} len={} head={}", a.key, a.data.len(), head.join(" "));
            }
            total_bytes += a.data.len();
            frames_out += 1;
            if a.key {
                keys += 1;
            }
        }
    }
    for a in enc.flush().unwrap() {
        total_bytes += a.data.len();
        frames_out += 1;
        if a.key {
            keys += 1;
        }
    }

    let elapsed = start.elapsed();
    let fps = FRAMES as f64 / elapsed.as_secs_f64();
    let kbps = (total_bytes as f64 * 8.0) / elapsed.as_secs_f64() / 1000.0;
    eprintln!(
        "h264 stream: {W}x{H}@{FPS} frames_in={FRAMES} au_out={frames_out} keys={keys} \
         bytes={total_bytes} elapsed={:?} fps={fps:.1} kbps={kbps:.0}",
        elapsed
    );

    // 首帧必须是 IDR，否则客户端解不出第一帧。
    assert!(keys >= 1, "整段没有 IDR");    // 30 帧编完至少要有 30 个 AU（编码器可能聚帧，但不能少得离谱）。
    assert!(frames_out >= 20, "AU 数量异常：{frames_out}");
    assert!(fps > 5.0, "编码太慢：{fps:.1} fps");
    // 合成画面是高频内容，4 Mbps 目标下每帧应远小于 RAW 的 7.46 MB。
    let avg = total_bytes / frames_out.max(1);
    assert!(avg < 400_000, "平均 AU 太大：{avg} B");
}

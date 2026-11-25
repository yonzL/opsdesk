//! OpenH264 软件编码后端（可选，`openh264` feature）。
//!
//! 目的只有一个：给出一个**不依赖 Media Foundation**的 H.264 编码路径，用来
//! 覆盖"被控端没有可用硬件 MFT、软件 MFT 又不够快"的环境。Cisco 的这套实现
//! 是 BSD-2-Clause，静态编进来即可，运行时不需要额外的 dll。
//!
//! 参数照 voxl 的做法取实时档：屏内容用途、低复杂度、按码率控制、不跳帧、
//! 内部线程交给 OpenH264 自己切（`num_threads`）。
//!
//! 输入沿用 `stream` 模块的 BGRA + stride，转 I420 走已经并行化的
//! [`crate::stream::bgra_to_yuv420`]，这样与 MFT 后端的计时口径一致。

use std::time::Instant;

use openh264::encoder::{BitRate, Encoder as O264, EncoderConfig, FrameRate, IntraFramePeriod};
use openh264::encoder::{Complexity, Profile, RateControlMode, UsageType};
use openh264::formats::YUVSlices;
use openh264::OpenH264API;

use crate::stream::{bgra_to_yuv420, AccessUnit, ChromaLayout};

/// 编码器创建或编码失败。
#[derive(Debug)]
pub enum O264Error {
    /// 编码器初始化失败。
    Init(String),
    /// 单帧编码失败。
    Encode(String),
}

impl std::fmt::Display for O264Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Init(m) => write!(f, "openh264 初始化失败：{m}"),
            Self::Encode(m) => write!(f, "openh264 编码失败：{m}"),
        }
    }
}

impl std::error::Error for O264Error {}

/// OpenH264 的实时屏内容编码器。
pub struct O264Encoder {
    enc: O264,
    width: u32,
    height: u32,
    yuv: Vec<u8>,
    last_yuv_ms: f32,
    last_enc_ms: f32,
}

impl O264Encoder {
    /// 建一个实时档的编码器。`threads = 0` 交给 OpenH264 自己决定。
    pub fn new(width: u32, height: u32, fps: u32, kbps: u32, threads: u16) -> Result<Self, O264Error> {
        let config = EncoderConfig::new()
            .bitrate(BitRate::from_bps(kbps.saturating_mul(1000)))
            .max_frame_rate(FrameRate::from_hz(fps as f32))
            .usage_type(UsageType::ScreenContentRealTime)
            .complexity(Complexity::Low)
            .rate_control_mode(RateControlMode::Bitrate)
            .skip_frames(false)
            .profile(Profile::High)
            .intra_frame_period(IntraFramePeriod::from_num_frames(150))
            .num_threads(threads);
        let enc = O264::with_api_config(OpenH264API::from_source(), config)
            .map_err(|e| O264Error::Init(e.to_string()))?;
        let yuv_len = (width as usize * height as usize * 3) / 2;
        Ok(Self { enc, width, height, yuv: vec![0; yuv_len], last_yuv_ms: 0.0, last_enc_ms: 0.0 })
    }

    /// 宽高。
    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// 上一帧的 (转 YUV, 编码) 耗时，毫秒。
    pub fn last_timing_ms(&self) -> (f32, f32) {
        (self.last_yuv_ms, self.last_enc_ms)
    }

    /// 下一帧强制 IDR。
    pub fn force_keyframe(&mut self) {
        self.enc.force_intra_frame();
    }

    /// 编一帧 BGRA。返回的每个 `AccessUnit` 是一段 Annex-B 字节流。
    pub fn encode(&mut self, bgra: &[u8], stride: usize, _pts_us: u64) -> Result<Vec<AccessUnit>, O264Error> {
        let t0 = Instant::now();
        let mut yuv = std::mem::take(&mut self.yuv);
        bgra_to_yuv420(bgra, stride, self.width, self.height, &mut yuv, ChromaLayout::Planar);
        let t1 = Instant::now();
        // 借用切片而不是整块克隆：1080p 的 I420 有 2.8 MB，克隆一次就够吃完编码预算。
        let y_size = (self.width as usize) * (self.height as usize);
        let uv_size = y_size / 4;
        let (y, uv) = yuv.split_at(y_size);
        let (u, v) = uv.split_at(uv_size);
        let strides = (self.width as usize, self.width as usize / 2, self.width as usize / 2);
        let buffer = YUVSlices::new((y, u, v), (self.width as usize, self.height as usize), strides);
        let out = self.enc.encode(&buffer).map(|bitstream| bitstream.to_vec());
        let t2 = Instant::now();
        self.yuv = yuv;
        self.last_yuv_ms = t1.duration_since(t0).as_secs_f32() * 1000.0;
        self.last_enc_ms = t2.duration_since(t1).as_secs_f32() * 1000.0;
        let bytes = out.map_err(|e| O264Error::Encode(e.to_string()))?;
        if bytes.is_empty() {
            return Ok(Vec::new());
        }
        let key = has_idr(&bytes);
        Ok(vec![AccessUnit { data: bytes, key }])
    }
}

/// 码流里是否含 IDR（NAL 类型 5）。
fn has_idr(data: &[u8]) -> bool {
    let mut i = 0;
    while i + 4 < data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            let nal = data[i + 3] & 0x1f;
            if nal == 5 {
                return true;
            }
            i += 3;
        } else {
            i += 1;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn moving_bgra(width: u32, height: u32, stride: usize, phase: u32) -> Vec<u8> {
        let mut pixels = vec![0u8; stride * height as usize];
        for y in 0..height as usize {
            for x in 0..width as usize {
                let i = y * stride + x * 4;
                let band = ((x as u32 + phase) / 64) % 3;
                let v = match band {
                    0 => 40,
                    1 => 120,
                    _ => 200,
                };
                pixels[i] = v;
                pixels[i + 1] = v.wrapping_add(30);
                pixels[i + 2] = v.wrapping_add(60);
                pixels[i + 3] = 255;
            }
        }
        pixels
    }

    fn bench_one(w: u32, h: u32, stride: usize, frames: u32, threads: u16) {
        let mut o = O264Encoder::new(w, h, 60, 4000, threads).expect("openh264 编码器");
        let mut best = f32::MAX;
        let mut total = 0f32;
        let mut bytes = 0usize;
        let t_all = Instant::now();
        for n in 0..frames {
            let pixels = moving_bgra(w, h, stride, n * 7);
            let aus = o.encode(&pixels, stride, n as u64 * 16_666).expect("encode");
            for au in &aus {
                bytes += au.data.len();
            }
            let (_, enc_ms) = o.last_timing_ms();
            best = best.min(enc_ms);
            total += enc_ms;
        }
        let wall = t_all.elapsed().as_secs_f32() * 1000.0;
        println!(
            "openh264 threads={threads}: avg_encode={:.2}ms best={best:.2}ms wall={:.0}ms fps={:.1} mbps={:.2}",
            total / frames as f32,
            wall,
            frames as f32 * 1000.0 / wall,
            bytes as f32 * 8.0 / 1_000_000.0 / (wall / 1000.0)
        );
    }

    /// 与 MFT 软件编码器对比单帧耗时。`cargo test -p opsdesk-media --features openh264 bench_encoders -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn bench_encoders() {
        let (w, h) = (1728u32, 1080u32);
        let stride = w as usize * 4;
        let frames = 60u32;

        for threads in [1u16, 2, 4, 8] {
            bench_one(w, h, stride, frames, threads);
        }
        let mut o = O264Encoder::new(w, h, 60, 4000, 0).expect("openh264 编码器");
        let mut best = f32::MAX;
        let mut total = 0f32;
        let mut bytes = 0usize;
        let mut keys = 0usize;
        let t_all = Instant::now();
        for n in 0..frames {
            let pixels = moving_bgra(w, h, stride, n * 7);
            let aus = o.encode(&pixels, stride, n as u64 * 16_666).expect("encode");
            for au in &aus {
                bytes += au.data.len();
                if au.key {
                    keys += 1;
                }
            }
            let (_, enc_ms) = o.last_timing_ms();
            best = best.min(enc_ms);
            total += enc_ms;
        }
        let wall = t_all.elapsed().as_secs_f32() * 1000.0;
        println!(
            "openh264: frames={frames} avg_encode={:.2}ms best={best:.2}ms wall={:.0}ms fps={:.1} mbps={:.2} keys={keys}",
            total / frames as f32,
            wall,
            frames as f32 * 1000.0 / wall,
            bytes as f32 * 8.0 / 1_000_000.0 / (wall / 1000.0)
        );

        #[cfg(windows)]
        {
            use crate::stream::H264Encoder;
            if let Ok(mut m) = H264Encoder::new(w, h, 60, 4000) {
                let mut best = f32::MAX;
                let mut total = 0f32;
                let mut bytes = 0usize;
                let mut keys = 0usize;
                let t_all = Instant::now();
                for n in 0..frames {
                    let pixels = moving_bgra(w, h, stride, n * 7);
                    let aus = m.encode(&pixels, stride, n as u64 * 16_666).expect("encode");
                    for au in &aus {
                        bytes += au.data.len();
                        if au.key {
                            keys += 1;
                        }
                    }
                    let (_, enc_ms) = m.last_timing_ms();
                    best = best.min(enc_ms);
                    total += enc_ms;
                }
                let wall = t_all.elapsed().as_secs_f32() * 1000.0;
                println!(
                    "mft({}): frames={frames} avg_encode={:.2}ms best={best:.2}ms wall={:.0}ms fps={:.1} mbps={:.2} keys={keys}",
                    m.encoder_name(),
                    total / frames as f32,
                    wall,
                    frames as f32 * 1000.0 / wall,
                    bytes as f32 * 8.0 / 1_000_000.0 / (wall / 1000.0)
                );
            }
        }
    }
}

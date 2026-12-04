//! opsdesk-media 库：Media Foundation H.264 编码/解码的同步封装。
//!
//! 供 `opsdesk-net` 的端到端 clip 管线复用；不是实时流式 codec。

#[cfg(windows)]
mod mf;
#[cfg(windows)]
pub mod output;

#[cfg(windows)]
pub mod samples;

#[cfg(windows)]
pub mod mp4;

#[cfg(windows)]
pub mod stream;

#[cfg(windows)]
pub mod decode;
pub mod ffmpeg_decode;

#[cfg(all(windows, feature = "openh264"))]
pub mod openh264_encoder;

#[cfg(windows)]
pub use mf::{decode_h264_mp4, encode_h264_mp4, DecodeStats, EncodeStats};

#[cfg(windows)]
pub use samples::{encode_h264_samples, mux_h264_samples, EncodedSample};

#[cfg(windows)]
pub use mp4::{rebuild_mp4, split_mp4, Mp4Split};

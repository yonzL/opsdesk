//! V4 编解码适配层。
//!
//! 这一层只定义 codec 输入/输出形状，不绑定传输与会话。当前先提供
//! `ffmpeg` 进程后端作为五编码基线；MF/硬件后端按同一 trait 接入。
//!
//! 输入统一为 BGRA8。编码器内部可转 I420；真实抓屏路径未来可以直接
//! 把 GPU/NV12 帧交给硬件后端，不必经过这里的 CPU 转换。

pub mod cpu;
pub mod error;
pub mod ffmpeg;
pub mod frame;
pub mod synthetic;

pub use error::CodecError;
pub use ffmpeg::{
    parse_benchmark, Benchmark, CodecCommand, DecodeReport, EncodeReport, FfmpegDecoder,
    FfmpegEncoder, FfmpegProbe,
};
pub use frame::Frame;
pub use synthetic::synthetic_frames;

use opsdesk_proto::Codec;
use serde::{Deserialize, Serialize};

/// 编码器/解码器配置。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EncoderConfig {
    pub codec: Codec,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    /// 后端私有 preset；ffmpeg 后端映射到 libx264/libx265 的 preset。
    pub preset: String,
}

impl EncoderConfig {
    pub fn new(codec: Codec, width: u32, height: u32, fps: u32, bitrate_kbps: u32) -> Self {
        Self {
            codec,
            width,
            height,
            fps,
            bitrate_kbps,
            preset: "ultrafast".to_string(),
        }
    }

    pub fn validate(&self) -> Result<(), CodecError> {
        if self.width == 0 || self.height == 0 || self.width % 2 != 0 || self.height % 2 != 0 {
            return Err(CodecError::Unsupported(format!(
                "frame must be non-zero and even: {}x{}",
                self.width, self.height
            )));
        }
        if self.fps == 0 || self.bitrate_kbps == 0 {
            return Err(CodecError::Unsupported(
                "fps and bitrate must be non-zero".to_string(),
            ));
        }
        Ok(())
    }
}

/// 编码器统一接口。`finish` 会关闭输入并等待后端收尾。
pub trait VideoEncoder {
    fn encode(&mut self, frame: &Frame) -> Result<(), CodecError>;
    fn finish(&mut self) -> Result<EncodeReport, CodecError>;
}

/// 解码器统一接口。基线后端按文件解码；后续流式后端再扩展。
pub trait VideoDecoder {
    fn decode_file(&mut self, path: &std::path::Path) -> Result<DecodeReport, CodecError>;
}

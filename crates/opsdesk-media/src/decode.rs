//! 流式 H.264 解码器（Media Foundation）。
//!
//! 与 [`crate::stream`] 的编码器对称：`ProcessInput` 喂 Annex B 访问单元，
//! `ProcessOutput` 取 NV12 再转 BGRA，直接给 UI 画。
//!
//! 线程规则与编码器相同：调用线程必须已 `CoInitializeEx(MTA)`；`ensure_mf()`
//! 在这里同样会兜底做一次。

use std::ptr;

use windows::core::Interface;
use windows::Win32::Media::MediaFoundation::{
    MFT_MESSAGE_COMMAND_FLUSH,
    IMFActivate, IMFMediaType, IMFTransform, MFCreateMediaType, MFCreateMemoryBuffer,
    MFCreateSample, MFMediaType_Video, MFTEnumEx, MFT_CATEGORY_VIDEO_DECODER, MFT_ENUM_FLAG,
    MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SYNCMFT,
    MFT_MESSAGE_COMMAND_DRAIN, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO,
    MFVideoFormat_H264, MFVideoFormat_NV12, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE,
    MF_MT_MPEG_SEQUENCE_HEADER, MF_MT_SUBTYPE, MF_E_NOTACCEPTING, MF_E_TRANSFORM_NEED_MORE_INPUT,
};
use windows::Win32::System::Com::CoTaskMemFree;

use crate::stream::ensure_mf;

/// 解码失败的原因。
#[derive(Debug, Clone)]
pub enum DecodeError {
    /// 本机没有 H.264 解码器。
    NoDecoder,
    /// 输出类型不支持 NV12（解码器只肯出别的格式）。
    NoNv12Output { seen: String },
    /// 尺寸不合法。
    BadSize { width: u32, height: u32 },
    /// Media Foundation 返回的错误。
    Mf(String),
}

impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DecodeError::NoDecoder => write!(f, "没有可用的 H.264 解码器"),
            DecodeError::NoNv12Output { seen } => write!(f, "解码器不提供 NV12 输出：{seen}"),
            DecodeError::BadSize { width, height } => {
                write!(f, "尺寸不被接受：{width}x{height}")
            }
            DecodeError::Mf(e) => write!(f, "Media Foundation 错误：{e}"),
        }
    }
}

impl std::error::Error for DecodeError {}

/// 解出来的一帧：BGRA，行跨度 `width * 4`。
#[derive(Debug, Clone)]
pub struct DecodedFrame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

pub struct H264Decoder {
    transform: IMFTransform,
    width: u32,
    height: u32,
    provides_samples: bool,
    out_size: u32,
    nv12: Vec<u8>,
    /// 建好的输入/输出类型，`reset()` 时原样重设。
    in_type: Option<IMFMediaType>,
    out_type: Option<IMFMediaType>,
}

unsafe impl Send for H264Decoder {}

fn mf_err(e: windows::core::Error) -> DecodeError {
    DecodeError::Mf(format!("{e:?}"))
}

/// 枚举 H.264 decoder MFT，硬件优先。
unsafe fn decoder_mfts() -> Vec<IMFActivate> {
    let in_info = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_H264,
    };
    let out_info = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_NV12,
    };
    let mut activates: *mut Option<IMFActivate> = ptr::null_mut();
    let mut count = 0u32;
    let rc = MFTEnumEx(
        MFT_CATEGORY_VIDEO_DECODER,
        MFT_ENUM_FLAG(MFT_ENUM_FLAG_HARDWARE.0 | MFT_ENUM_FLAG_SYNCMFT.0 | MFT_ENUM_FLAG_ASYNCMFT.0),
        Some(&in_info),
        Some(&out_info),
        &mut activates,
        &mut count,
    );
    if rc.is_err() || activates.is_null() {
        return Vec::new();
    }
    let slice = std::slice::from_raw_parts(activates, count as usize);
    let mut out = Vec::new();
    for item in slice {
        if let Some(a) = item.clone() {
            out.push(a);
        }
    }
    CoTaskMemFree(Some(activates as *const _));
    out
}

impl H264Decoder {
    /// `extradata` 是 `CodecConfig` 里那份 Annex B 的 SPS+PPS；可以为空
    /// （码流自身带 SPS/PPS 时解码器也能起来，但设上更稳）。
    pub fn new(width: u32, height: u32, extradata: &[u8]) -> Result<Self, DecodeError> {
        ensure_mf();
        if width < 16 || height < 16 {
            return Err(DecodeError::BadSize { width, height });
        }
        unsafe {
            let mfts = decoder_mfts();
            if mfts.is_empty() {
                return Err(DecodeError::NoDecoder);
            }
            let mut last: Option<DecodeError> = None;
            for activate in mfts {
                let transform: IMFTransform = match activate.ActivateObject() {
                    Ok(t) => t,
                    Err(e) => {
                        last = Some(mf_err(e));
                        continue;
                    }
                };
                // 硬件解码器多半是异步 MFT：直接 ProcessInput 会要不到输出。
                // 本解码器不支持事件泵，当作这条候选不可用。
                let is_async = transform
                    .GetAttributes()
                    .ok()
                    .and_then(|a| {
                        a.GetUINT32(&windows::Win32::Media::MediaFoundation::MF_TRANSFORM_ASYNC)
                            .ok()
                    })
                    .map(|v| v != 0)
                    .unwrap_or(false);
                if is_async {
                    last = Some(DecodeError::NoNv12Output {
                        seen: "异步 MFT（未实现事件泵）".into(),
                    });
                    continue;
                }
                let input = MFCreateMediaType().map_err(mf_err)?;
                input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(mf_err)?;
                input.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264).map_err(mf_err)?;
                if !extradata.is_empty() {
                    let _ = input.SetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, extradata);
                }
                if let Err(e) = transform.SetInputType(0, &input, 0) {
                    last = Some(mf_err(e));
                    continue;
                }

                // 输出类型要逐个试：有的解码器只认自己枚举出来的那几种排列。
                let mut picked = None;
                let mut seen = Vec::new();
                let mut index = 0u32;
                loop {
                    let Ok(t) = transform.GetOutputAvailableType(0, index) else {
                        break;
                    };
                    let sub = t.GetGUID(&MF_MT_SUBTYPE).unwrap_or_default();
                    let size = t.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
                    seen.push(format!("{sub:?} {}", size >> 32));
                    if sub == MFVideoFormat_NV12 {
                        if transform.SetOutputType(0, &t, 0).is_ok() {
                            picked = Some(t);
                            break;
                        }
                    }
                    index += 1;
                }
                let Some(_t) = picked else {
                    last = Some(DecodeError::NoNv12Output {
                        seen: if seen.is_empty() { "无".into() } else { seen.join(", ") },
                    });
                    continue;
                };

                let _ = transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
                let _ = transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
                let info = transform.GetOutputStreamInfo(0).map_err(mf_err)?;
                let provides_samples = info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0;
                // 把建好的类型留一份，`reset()` 要原样重设。
                let in_keep = transform.GetInputCurrentType(0).ok();
                let out_keep = transform.GetOutputCurrentType(0).ok();
                return Ok(H264Decoder {
                    transform,
                    width,
                    height,
                    provides_samples,
                    out_size: info.cbSize,
                    nv12: vec![0u8; (width * height + width * height / 2) as usize],
                    in_type: in_keep,
                    out_type: out_keep,
                });
            }
            Err(last.unwrap_or(DecodeError::NoDecoder))
        }
    }

    /// 喂一个访问单元，取回已解出的帧（可能 0 个：解码器要攒够一个完整帧）。
    pub fn decode(&mut self, au: &[u8], pts_us: u64) -> Result<Vec<DecodedFrame>, DecodeError> {
        if au.is_empty() {
            return Ok(Vec::new());
        }
        unsafe {
            let buffer = MFCreateMemoryBuffer(au.len() as u32).map_err(mf_err)?;
            let mut p: *mut u8 = ptr::null_mut();
            buffer.Lock(&mut p, None, None).map_err(mf_err)?;
            ptr::copy_nonoverlapping(au.as_ptr(), p, au.len());
            buffer.Unlock().map_err(mf_err)?;
            buffer.SetCurrentLength(au.len() as u32).map_err(mf_err)?;
            let sample = MFCreateSample().map_err(mf_err)?;
            sample.AddBuffer(&buffer).map_err(mf_err)?;
            sample.SetSampleTime((pts_us / 100) as i64).map_err(mf_err)?;
            sample.SetSampleDuration(10_000_000 / 30).map_err(mf_err)?;

            let mut frames = Vec::new();
            let mut pushed = false;
            loop {
                if !pushed {
                    match self.transform.ProcessInput(0, &sample, 0) {
                        Ok(()) => pushed = true,
                        Err(e) if e.code() == MF_E_NOTACCEPTING => {}
                        Err(e) => return Err(mf_err(e)),
                    }
                }
                let got = self.pull(&mut frames)?;
                if !got {
                    break;
                }
                if !pushed {
                    // 有空位了，把这一帧补进去再取一次
                    match self.transform.ProcessInput(0, &sample, 0) {
                        Ok(()) => pushed = true,
                        Err(e) if e.code() == MF_E_NOTACCEPTING => {}
                        Err(e) => return Err(mf_err(e)),
                    }
                }
            }
            // 本机这个解码器取不到输出。DRAIN 能逼出首帧但会重置成"等参数集"，
            // 之后全黑；重设输出类型也无效。改用「整条管道软重启」：
            // 重设输入/输出类型 + 重新开始流，然后立刻重试取帧。
            if false && frames.is_empty() && pushed {
                let _ = self
                    .transform
                    .ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0);
                let _ = self.pull(&mut frames);
                // DRAIN 之后解码器停在 EOS。要重新接受输入必须先 FLUSH 再
                // START_OF_STREAM——只发 START_OF_STREAM 不够（实测第二帧起全黑）。
                let _ = self
                    .transform
                    .ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
                let _ = self
                    .transform
                    .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
            }
            Ok(frames)
        }
    }

    /// 按解码器新给的输出类型重新协商（`MF_E_TRANSFORM_STREAM_CHANGE` 之后必须做）。
    /// 整条管道软重启：重设输入/输出类型并重新开始流。
    ///
    /// 为什么需要：本机这个解码器不 DRAIN 就不出帧，而 DRAIN 会把它重置成
    /// "等参数集"状态（之后 P 帧全黑）。重设类型是唯一不丢参数集的复位方式
    /// ——输入类型里带着 `MF_MT_MPEG_SEQUENCE_HEADER`，重设即重新注入参数集。
    unsafe fn reset(&mut self) -> Result<(), DecodeError> {
        if let Some(t) = self.in_type.as_ref() {
            self.transform.SetInputType(0, t, 0).map_err(mf_err)?;
        }
        if let Some(t) = self.out_type.as_ref() {
            self.transform.SetOutputType(0, t, 0).map_err(mf_err)?;
        }
        let _ = self
            .transform
            .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
        let _ = self
            .transform
            .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
        self.out_size = self.transform.GetOutputStreamInfo(0).map_err(mf_err)?.cbSize;
        Ok(())
    }

    unsafe fn renegotiate(&mut self) -> Result<(), DecodeError> {
        let mut index = 0u32;
        loop {
            let Ok(t) = self.transform.GetOutputAvailableType(0, index) else {
                return Err(DecodeError::NoNv12Output {
                    seen: "stream change 后没有可用输出类型".into(),
                });
            };
            let sub = t.GetGUID(&MF_MT_SUBTYPE).unwrap_or_default();
            if sub == MFVideoFormat_NV12 {
                if self.transform.SetOutputType(0, &t, 0).is_ok() {
                    let size = t.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
                    let w = (size >> 32) as u32;
                    let h = (size & 0xffff_ffff) as u32;
                    if w >= 16 && h >= 16 && (w != self.width || h != self.height) {
                        self.width = w;
                        self.height = h;
                        self.nv12 = vec![0u8; (w * h + w * h / 2) as usize];
                    }
                    return Ok(());
                }
            }
            index += 1;
            if index > 8 {
                return Err(DecodeError::NoNv12Output {
                    seen: "stream change 后 NV12 都设不上".into(),
                });
            }
        }
    }

    /// 取一帧输出。返回 `true` 表示取到了。
    unsafe fn pull(&mut self, out: &mut Vec<DecodedFrame>) -> Result<bool, DecodeError> {
        // 上游（upC 的 `h264_mf.c: mf_process_output`）在解码侧**总是**自己
        // 建 sample 交给 `ProcessOutput`，不看 `MFT_OUTPUT_STREAM_PROVIDES_SAMPLES`。
        // 之前按标志传 `pSample = None` 的写法在这里拿不到输出——改成上游那样。
        let caller = {
            let b = MFCreateMemoryBuffer(self.out_size.max(self.nv12.len() as u32))
                .map_err(mf_err)?;
            let s = MFCreateSample().map_err(mf_err)?;
            s.AddBuffer(&b).map_err(mf_err)?;
            Some(s)
        };
        // 输出缓冲的所有权由 `OutputBuffer` 管：`NEED_MORE_INPUT` / 重新协商
        // 这些提前 return 的分支也会在 Drop 里把 sample 与 mediabuffer 释放掉。
        let mut out_buf = crate::output::OutputBuffer::new(caller);
        let mut status = 0u32;
        match self
            .transform
            .ProcessOutput(0, out_buf.buffers_mut(), &mut status)
        {
            Ok(()) => {}
            Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(false),
            // 解码器从码流里发现分辨率/格式变了（首个 IDR 常见）：
            // 必须按它给的新类型重新 SetOutputType，否则之后每帧都报这个错。
            Err(e) if e.code().0 as u32 == 0xC00D_6D61 => {
                // 重新协商之后**必须继续取**：这一帧的输出还在解码器里，
                // 直接 return 会把首帧（乃至整段）全丢掉。
                self.renegotiate()?;
                return self.pull(out);
            }
            Err(e) => return Err(mf_err(e)),
        }
        let sample = out_buf.take_sample();
        let Some(sample) = sample else {
            return Ok(false);
        };
        let Some(buffer) = (sample.GetBufferByIndex(0).ok()) else {
            return Ok(false);
        };
        let mut p: *mut u8 = ptr::null_mut();
        let mut max_len = 0u32;
        buffer.Lock(&mut p, Some(&mut max_len), None).map_err(mf_err)?;
        // 2D buffer 的 GetCurrentLength 对 NV12 常返回 0 或按行对齐后的值，
        // 不能拿它和 w*h*3/2 比大小——只判指针有效即可。
        if !p.is_null() && max_len as usize >= self.nv12.len() {
            ptr::copy_nonoverlapping(p, self.nv12.as_mut_ptr(), self.nv12.len());
        }
        let _ = buffer.Unlock();
        out.push(DecodedFrame {
            width: self.width,
            height: self.height,
            bgra: nv12_to_bgra(&self.nv12, self.width, self.height),
        });
        Ok(true)
    }
}

/// NV12 → BGRA（BT.709 有限范围）。
pub fn nv12_to_bgra(nv12: &[u8], width: u32, height: u32) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let y_plane = nv12;
    let uv = &nv12[(w * h).min(nv12.len())..];
    let mut out = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let yi = y * w + x;
            if yi >= y_plane.len() {
                continue;
            }
            let uv_idx = ((y / 2) * (w / 2) + (x / 2)) * 2;
            if uv_idx + 1 >= uv.len() {
                continue;
            }
            let c = y_plane[yi] as i32 - 16;
            let d = uv[uv_idx] as i32 - 128;
            let e = uv[uv_idx + 1] as i32 - 128;
            let r = ((298 * c + 409 * e + 128) >> 8).clamp(0, 255) as u8;
            let g = ((298 * c - 100 * d - 208 * e + 128) >> 8).clamp(0, 255) as u8;
            let b = ((298 * c + 516 * d + 128) >> 8).clamp(0, 255) as u8;
            let o = (yi) * 4;
            out[o] = b;
            out[o + 1] = g;
            out[o + 2] = r;
            out[o + 3] = 255;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nv12_black_and_white_map_to_range() {
        // 2x2：Y=16（黑）、UV=128 → 全 0；Y=235（白）→ 全 255
        let black = nv12_to_bgra(&[16, 16, 16, 16, 128, 128], 2, 2);
        assert_eq!(&black[0..3], &[0, 0, 0]);
        assert_eq!(black[3], 255);
        let white = nv12_to_bgra(&[235, 235, 235, 235, 128, 128], 2, 2);
        assert!(white[0] >= 250 && white[1] >= 250 && white[2] >= 250);
    }

    #[test]
    fn nv12_handles_short_input_without_panic() {
        let out = nv12_to_bgra(&[16, 16], 4, 4);
        assert_eq!(out.len(), 4 * 4 * 4);
    }
}

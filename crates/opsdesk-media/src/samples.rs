//! 逐帧 H.264：直连 encoder MFT 产出 access unit；客户端 mux 成 MP4 后再解码。
//!
//! 这是 clip-level 到 per-frame 的过渡：传输层可以给每个 sample 打 36B 头。

use std::mem::ManuallyDrop;
use std::ptr;
use std::time::Instant;

use windows::core::{Interface, PCWSTR, PWSTR, HSTRING};
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFAttributes, IMFMediaType, IMFTransform, MFCreateAttributes,
    MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFCreateSinkWriterFromURL,
    MFMediaType_Video, MFStartup, MFShutdown, MFTEnumEx, MFT_CATEGORY_VIDEO_ENCODER,
    MFT_ENUM_FLAG, MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SYNCMFT, MFT_FRIENDLY_NAME_Attribute, MFT_MESSAGE_COMMAND_DRAIN,
    MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_INFO,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO, MFVideoFormat_H264,
    MFVideoFormat_NV12, MFVideoFormat_YV12, MFVideoInterlace_Progressive, MF_MT_AVG_BITRATE,
    MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
    MF_MT_MPEG2_LEVEL, MF_MT_MPEG2_PROFILE, MF_MT_MPEG_SEQUENCE_HEADER,
    MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS,
    MFSTARTUP_FULL, MF_VERSION, MF_E_NOTACCEPTING, MF_E_TRANSFORM_NEED_MORE_INPUT,
    eAVEncH264VLevel4_2, eAVEncH264VProfile_High,
};
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED};

use crate::EncodeStats;

const W: u32 = 1920;
const H: u32 = 1080;
const FPS: u32 = 60;

#[derive(Debug, Clone)]
pub struct EncodedSample {
    pub data: Vec<u8>,
    pub pts_us: u64,
    pub key: bool,
}

fn pack(w: u32, h: u32) -> u64 {
    ((w as u64) << 32) | h as u64
}

unsafe fn h264_type() -> windows::core::Result<IMFMediaType> {
    let t = MFCreateMediaType()?;
    t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
    t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
    t.SetUINT32(&MF_MT_AVG_BITRATE, 8_000_000)?;
    t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
    t.SetUINT64(&MF_MT_FRAME_SIZE, pack(W, H))?;
    t.SetUINT64(&MF_MT_FRAME_RATE, pack(FPS, 1))?;
    t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
    t.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
    t.SetUINT32(&MF_MT_MPEG2_LEVEL, eAVEncH264VLevel4_2.0 as u32)?;
    Ok(t)
}

fn yv12(frame: u32) -> Vec<u8> {
    let y = (W * H) as usize;
    let mut data = vec![0u8; y + y / 2];
    for r in 0..H as usize {
        for c in 0..W as usize {
            data[r * W as usize + c] = ((c + r + frame as usize * 3) & 0xFF) as u8;
        }
    }
    for b in &mut data[y..] {
        *b = 0x80;
    }
    data
}

unsafe fn encoder_mfts() -> Vec<IMFActivate> {
    let info = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_H264,
    };
    let mut activates: *mut Option<IMFActivate> = ptr::null_mut();
    let mut count = 0u32;
    if MFTEnumEx(
        MFT_CATEGORY_VIDEO_ENCODER,
        MFT_ENUM_FLAG(MFT_ENUM_FLAG_HARDWARE.0 | MFT_ENUM_FLAG_SYNCMFT.0 | MFT_ENUM_FLAG_ASYNCMFT.0),
        None,
        Some(&info),
        &mut activates,
        &mut count,
    )
    .is_err()
    {
        return Vec::new();
    }
    let mut out = Vec::new();
    for i in 0..count as usize {
        if let Some(a) = (*activates.add(i)).as_ref() {
            let mut p = PWSTR::null();
            let mut len = 0u32;
            let name = if a
                .GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut p, &mut len)
                .is_ok()
            {
                let s = p.to_string().unwrap_or_default();
                CoTaskMemFree(Some(p.as_ptr() as _));
                s
            } else {
                String::new()
            };
            if name.contains("H264 Encoder MFT") || out.is_empty() {
                out.push(a.clone());
            }
        }
    }
    CoTaskMemFree(Some(activates as _));
    out
}

pub fn encode_h264_samples(
    frames: u32,
) -> Result<Vec<EncodedSample>, Box<dyn std::error::Error + Send + Sync>> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
        let mfts = encoder_mfts();
        eprintln!("samples: mfts={}", mfts.len());
        let mut transform: Option<IMFTransform> = None;
        for activate in &mfts {
            match activate.ActivateObject::<IMFTransform>() {
                Ok(t) => {
                    transform = Some(t);
                    break;
                }
                Err(e) => eprintln!("activate failed: {e}"),
            }
        }
        let Some(transform) = transform else {
            return Err("no activatable H264 encoder MFT".into());
        };
        eprintln!("samples: activated");

        let out_type = h264_type()?;
        transform.SetOutputType(0, &out_type, 0)?;
        let mut input_type = None;
        for i in 0..32 {
            let t = match transform.GetInputAvailableType(0, i) {
                Ok(t) => t,
                Err(_) => break,
            };
            let sub = t.GetGUID(&MF_MT_SUBTYPE).unwrap_or_default();
            if sub == MFVideoFormat_YV12 || sub == MFVideoFormat_NV12 {
                let _ = t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32);
                let _ = t.SetUINT64(&MF_MT_FRAME_SIZE, pack(W, H));
                let _ = t.SetUINT64(&MF_MT_FRAME_RATE, pack(FPS, 1));
                if transform.SetInputType(0, &t, 0).is_ok() {
                    input_type = Some(sub);
                    break;
                }
            }
        }
        let Some(_in_sub) = input_type else {
            return Err("no YV12/NV12 encoder input".into());
        };
        transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        let info: MFT_OUTPUT_STREAM_INFO = transform.GetOutputStreamInfo(0)?;
        let provides = info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0;

        let mut samples = Vec::new();
        let start = Instant::now();
        for i in 0..frames {
            let data = yv12(i);
            let buffer = MFCreateMemoryBuffer(data.len() as u32)?;
            let mut p: *mut u8 = ptr::null_mut();
            buffer.Lock(&mut p, None, None)?;
            ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(data.len() as u32)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(i as i64 * 10_000_000 / FPS as i64)?;
            sample.SetSampleDuration(10_000_000 / FPS as i64)?;
            if let Err(e) = transform.ProcessInput(0, &sample, 0) {
                if e.code() != MF_E_NOTACCEPTING {
                    return Err(e.into());
                }
            }
            loop {
                let mut outs = [MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: ManuallyDrop::new(None),
                    dwStatus: 0,
                    pEvents: ManuallyDrop::new(None),
                }];
                if !provides {
                    let b = MFCreateMemoryBuffer(info.cbSize.max(1))?;
                    let s = MFCreateSample()?;
                    s.AddBuffer(&b)?;
                    outs[0].pSample = ManuallyDrop::new(Some(s));
                }
                let mut status = 0u32;
                match transform.ProcessOutput(0, &mut outs, &mut status) {
                    Ok(()) => {
                        let sample = ManuallyDrop::take(&mut outs[0].pSample);
                        if let Some(sample) = sample {
                            let buf = sample.ConvertToContiguousBuffer()?;
                            let len = buf.GetCurrentLength()? as usize;
                            let mut p: *mut u8 = ptr::null_mut();
                            buf.Lock(&mut p, None, None)?;
                            let data = std::slice::from_raw_parts(p, len).to_vec();
                            let _ = buf.Unlock();
                            let key = data.windows(5).any(|w| {
                                w[0] == 0 && w[1] == 0 && w[2] == 0 && w[3] == 1 && w[4] & 0x1f == 5
                            });
                            samples.push(EncodedSample {
                                data,
                                pts_us: samples.len() as u64 * 1_000_000 / FPS as u64,
                                key,
                            });
                        }
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                    Err(e) => return Err(e.into()),
                }
            }
        }
        let _ = transform.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0);
        let _ = start;
        let _ = MFShutdown();
        Ok(samples)
    }
}

fn split_nals(data: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 3 < data.len() {
        let start = if data[i..].starts_with(&[0, 0, 1]) {
            Some(i + 3)
        } else if i + 4 < data.len() && data[i..].starts_with(&[0, 0, 0, 1]) {
            Some(i + 4)
        } else {
            None
        };
        if let Some(s) = start {
            let mut e = s;
            while e + 3 < data.len() {
                if data[e..].starts_with(&[0, 0, 1]) || data[e..].starts_with(&[0, 0, 0, 1]) {
                    break;
                }
                e += 1;
            }
            out.push(&data[s..e]);
            i = e;
        } else {
            i += 1;
        }
    }
    out
}

fn annexb_to_avcc(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    for n in split_nals(data) {
        out.extend_from_slice(&(n.len() as u32).to_be_bytes());
        out.extend_from_slice(n);
    }
    out
}

fn avcc_header(sample: &[u8]) -> Option<Vec<u8>> {
    let nals = split_nals(sample);
    let sps = nals.iter().find(|n| n.first().map(|b| b & 0x1f) == Some(7))?;
    let pps = nals.iter().find(|n| n.first().map(|b| b & 0x1f) == Some(8))?;
    if sps.len() < 4 {
        return None;
    }
    let mut out = vec![1u8, sps[1], sps[2], sps[3], 0xff, 0xe1];
    out.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    out.extend_from_slice(sps);
    out.push(1);
    out.extend_from_slice(&(pps.len() as u16).to_be_bytes());
    out.extend_from_slice(pps);
    Some(out)
}

pub fn mux_h264_samples(
    samples: &[EncodedSample],
    path: &str,
) -> Result<EncodeStats, Box<dyn std::error::Error + Send + Sync>> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
        let out = h264_type()?;
        let wide = HSTRING::from(path);
        let mut attrs: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut attrs, 1)?;
        if let Some(a) = &attrs {
            let _ = a.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1);
        }
        let writer = MFCreateSinkWriterFromURL(PCWSTR(wide.as_ptr()), None, attrs.as_ref())?;
        let stream = writer.AddStream(&out)?;
        let mut input = h264_type()?;
        if let Some(h) = samples.first().and_then(|s| avcc_header(&s.data)) {
            let _ = input.SetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &h);
        }
        eprintln!("mux: set input");
        writer.SetInputMediaType(stream, &input, None::<&IMFAttributes>)?;
        eprintln!("mux: input set");
        writer.BeginWriting()?;

        let start = Instant::now();
        for (i, s) in samples.iter().enumerate() {
            let data = s.data.clone();
            let buffer = MFCreateMemoryBuffer(data.len() as u32)?;
            let mut p: *mut u8 = ptr::null_mut();
            buffer.Lock(&mut p, None, None)?;
            ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(data.len() as u32)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(i as i64 * 10_000_000 / FPS as i64)?;
            sample.SetSampleDuration(10_000_000 / FPS as i64)?;
            writer.WriteSample(stream, &sample)?;
        }
        writer.Finalize()?;
        let ms = start.elapsed().as_millis();
        let bytes = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        let _ = MFShutdown();
        Ok(EncodeStats {
            frames: samples.len() as u32,
            ms,
            bytes,
            fps: samples.len() as f64 * 1000.0 / ms.max(1) as f64,
        })
    }
}

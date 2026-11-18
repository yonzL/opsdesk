//! 直连 H.264 encoder MFT：内存 NV12 → H.264 码流，供端到端管线使用。
//!
//! 这是端到端管线的第一段：不写 MP4，直接拿 encoded samples。

use std::mem::ManuallyDrop;
use std::ptr;
use std::time::Instant;

use windows::core::{Interface, PWSTR};
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFMediaType, IMFTransform, MFCreateMemoryBuffer, MFCreateSample,
    MFMediaType_Video, MFStartup, MFShutdown, MFTEnumEx, MFT_CATEGORY_VIDEO_ENCODER,
    MFT_ENUM_FLAG, MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SYNCMFT,
    MFT_FRIENDLY_NAME_Attribute, MFT_MESSAGE_COMMAND_DRAIN, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_INFO, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
    MFT_REGISTER_TYPE_INFO, MFVideoFormat_H264, MFVideoFormat_I420, MFVideoFormat_NV12,
    MFVideoFormat_YV12, MFVideoInterlace_Progressive, MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE,
    MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MPEG2_LEVEL, MF_MT_MPEG2_PROFILE,
    MF_MT_SUBTYPE, MFSTARTUP_FULL, MF_VERSION, MF_E_TRANSFORM_NEED_MORE_INPUT,
    eAVEncH264VLevel4_2, eAVEncH264VProfile_High,
};
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED};

const W: u32 = 1920;
const H: u32 = 1080;
const FPS: u64 = 60;
const FRAMES: u32 = 120;

fn pack(w: u32, h: u32) -> u64 {
    ((w as u64) << 32) | h as u64
}

fn name(g: &windows::core::GUID) -> String {
    if *g == MFVideoFormat_NV12 {
        "NV12".into()
    } else if *g == MFVideoFormat_I420 {
        "I420".into()
    } else if *g == MFVideoFormat_H264 {
        "H264".into()
    } else if *g == MFVideoFormat_YV12 {
        "YV12".into()
    } else {
        format!("{g:?}")
    }
}

unsafe fn enum_mfts() -> Vec<(String, IMFActivate)> {
    let info = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_H264,
    };
    let flags = MFT_ENUM_FLAG(
        MFT_ENUM_FLAG_HARDWARE.0 | MFT_ENUM_FLAG_SYNCMFT.0 | MFT_ENUM_FLAG_ASYNCMFT.0,
    );
    let mut activates: *mut Option<IMFActivate> = ptr::null_mut();
    let mut count = 0u32;
    if MFTEnumEx(
        MFT_CATEGORY_VIDEO_ENCODER,
        flags,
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
            let label = if a
                .GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut p, &mut len)
                .is_ok()
            {
                let s = p.to_string().unwrap_or_default();
                CoTaskMemFree(Some(p.as_ptr() as _));
                s
            } else {
                format!("MFT#{i}")
            };
            out.push((label, a.clone()));
        }
    }
    CoTaskMemFree(Some(activates as _));
    out
}

unsafe fn set_size_fps(t: &IMFMediaType) {
    let _ = t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32);
    let _ = t.SetUINT64(&MF_MT_FRAME_SIZE, pack(W, H));
    let _ = t.SetUINT64(&MF_MT_FRAME_RATE, pack(FPS as u32, 1));
}

fn nv12(frame: u32) -> Vec<u8> {
    let y = (W * H) as usize;
    let mut data = vec![0u8; y + y / 2];
    for row in 0..H as usize {
        for col in 0..W as usize {
            data[row * W as usize + col] = ((col + row + frame as usize * 3) & 0xFF) as u8;
        }
    }
    for b in &mut data[y..] {
        *b = 0x80;
    }
    data
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
    }
    let mfts = unsafe { enum_mfts() };
    println!("H264 MFTs: {}", mfts.len());
    for (n, _) in &mfts {
        println!("  {n}");
    }
    let Some((label, activate)) = mfts
        .iter()
        .find(|(n, _)| n.contains("H264 Encoder") || n.contains("Microsoft"))
        .or_else(|| mfts.first())
    else {
        println!("no H264 encoder");
        return Ok(());
    };
    println!("trying {label}");
    let transform: IMFTransform = unsafe { activate.ActivateObject()? };

    // output type
    let mut out_type = None;
    for i in 0..32 {
        let t = match unsafe { transform.GetOutputAvailableType(0, i) } {
            Ok(t) => t,
            Err(_) => break,
        };
        let sub = unsafe { t.GetGUID(&MF_MT_SUBTYPE) }.unwrap_or_default();
        println!("  out[{i}] {}", name(&sub));
        if sub == MFVideoFormat_H264 && out_type.is_none() {
            unsafe {
                set_size_fps(&t);
                let _ = t.SetUINT32(&MF_MT_AVG_BITRATE, 8_000_000);
                let _ = t.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32);
                let _ = t.SetUINT32(&MF_MT_MPEG2_LEVEL, eAVEncH264VLevel4_2.0 as u32);
            }
            out_type = Some(t);
        }
    }
    let Some(out_type) = out_type else {
        println!("no H264 output type");
        return Ok(());
    };
    unsafe { transform.SetOutputType(0, &out_type, 0)? };
    println!("output set");

    // input type
    let mut selected = None;
    for i in 0..32 {
        let t = match unsafe { transform.GetInputAvailableType(0, i) } {
            Ok(t) => t,
            Err(_) => break,
        };
        let sub = unsafe { t.GetGUID(&MF_MT_SUBTYPE) }.unwrap_or_default();
        println!("  in[{i}] {}", name(&sub));
        if selected.is_none()
            && (sub == MFVideoFormat_NV12 || sub == MFVideoFormat_I420 || sub == MFVideoFormat_YV12)
        {
            unsafe { set_size_fps(&t) };
            match unsafe { transform.SetInputType(0, &t, 0) } {
                Ok(()) => {
                    selected = Some(sub);
                    break;
                }
                Err(e) => println!("  set {} failed: {e}", name(&sub)),
            }
        }
    }
    let Some(in_sub) = selected else {
        println!("no usable input type");
        return Ok(());
    };
    println!("input set: {}", name(&in_sub));

    let info: MFT_OUTPUT_STREAM_INFO = unsafe { transform.GetOutputStreamInfo(0)? };
    println!("out flags=0x{:x} cbSize={}", info.dwFlags, info.cbSize);
    unsafe { transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)? };
    let provides = info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0;

    let start = Instant::now();
    let mut out_bytes = 0usize;
    let mut out_samples = 0usize;
    let mut first = Vec::new();
    for i in 0..FRAMES {
        let data = nv12(i);
        unsafe {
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
            // Retry once if the encoder wants output drained first.
            if let Err(e) = transform.ProcessInput(0, &sample, 0) {
                println!("ProcessInput {i}: {e}");
                break;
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
                unsafe {
                    let b = MFCreateMemoryBuffer(info.cbSize.max(1))?;
                    let s = MFCreateSample()?;
                    s.AddBuffer(&b)?;
                    outs[0].pSample = ManuallyDrop::new(Some(s));
                }
            }
            let mut status = 0u32;
            match unsafe { transform.ProcessOutput(0, &mut outs, &mut status) } {
                Ok(()) => {
                    let sample = unsafe { ManuallyDrop::take(&mut outs[0].pSample) };
                    if let Some(sample) = sample {
                        unsafe {
                            let buf = sample.ConvertToContiguousBuffer()?;
                            let len = buf.GetCurrentLength()? as usize;
                            out_bytes += len;
                            if first.len() < 64 {
                                let mut p: *mut u8 = ptr::null_mut();
                                buf.Lock(&mut p, None, None)?;
                                let n = len.min(64);
                                first.extend_from_slice(std::slice::from_raw_parts(p, n));
                                let _ = buf.Unlock();
                            }
                        }
                        out_samples += 1;
                    }
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                Err(e) => {
                    println!("ProcessOutput: {e}");
                    break;
                }
            }
        }
    }
    unsafe {
        let _ = transform.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0);
    }
    let ms = start.elapsed().as_millis().max(1);
    println!(
        "H264 direct: fps={:.1} ms={} samples={} bytes={} first={:02x?}",
        FRAMES as f64 * 1000.0 / ms as f64,
        ms,
        out_samples,
        out_bytes,
        first
    );
    unsafe {
        let _ = MFShutdown();
    }
    Ok(())
}

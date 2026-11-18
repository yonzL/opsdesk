//! 直连 AV1 MFT 的 1080p60 编码探针。
//!
//! 不经过 SinkWriter：自己枚举 AV1 encoder MFT、协商 NV12 输入、喂 120 帧、
//! 收集输出。失败时打印具体 HRESULT/类型协商结果，作为 M3 证据。

use std::mem::ManuallyDrop;
use std::ptr;
use std::time::Instant;

use windows::core::PWSTR;
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFMediaType, IMFTransform, MFCreateMemoryBuffer, MFCreateSample,
    MFMediaType_Video, MFStartup, MFShutdown, MFTEnumEx, MFT_CATEGORY_VIDEO_ENCODER,
    MFT_ENUM_FLAG, MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SYNCMFT,
    MFT_FRIENDLY_NAME_Attribute, MFT_MESSAGE_COMMAND_DRAIN, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_INFO, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
    MFT_REGISTER_TYPE_INFO, MFVideoFormat_AV1, MFVideoFormat_I420, MFVideoFormat_NV12,
    MFVideoFormat_YV12, MFVideoInterlace_Progressive, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE,
    MF_MT_INTERLACE_MODE, MF_MT_SUBTYPE, MFSTARTUP_FULL, MF_VERSION,
    MF_E_TRANSFORM_NEED_MORE_INPUT,
};
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED};

const W: u32 = 1920;
const H: u32 = 1080;
const FPS: u64 = 60;
const FRAMES: u32 = 120;

fn pack(w: u32, h: u32) -> u64 {
    ((w as u64) << 32) | h as u64
}

fn subtype_name(g: &windows::core::GUID) -> String {
    if *g == MFVideoFormat_NV12 {
        "NV12".into()
    } else if *g == MFVideoFormat_I420 {
        "I420".into()
    } else if *g == MFVideoFormat_YV12 {
        "YV12".into()
    } else if *g == MFVideoFormat_AV1 {
        "AV1".into()
    } else {
        format!("{g:?}")
    }
}

unsafe fn enum_mfts() -> Vec<(String, IMFActivate)> {
    let info = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_AV1,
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
            let mut name = PWSTR::null();
            let mut len = 0u32;
            let label = if a
                .GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut name, &mut len)
                .is_ok()
            {
                let s = name.to_string().unwrap_or_default();
                CoTaskMemFree(Some(name.as_ptr() as _));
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

unsafe fn set_size_fps(t: &IMFMediaType) -> windows::core::Result<()> {
    t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
    t.SetUINT64(&MF_MT_FRAME_SIZE, pack(W, H))?;
    t.SetUINT64(&MF_MT_FRAME_RATE, pack(FPS as u32, 1))?;
    Ok(())
}

fn nv12(frame: u32) -> Vec<u8> {
    let y_len = (W * H) as usize;
    let mut data = vec![0u8; y_len + y_len / 2];
    for y in 0..H as usize {
        for x in 0..W as usize {
            data[y * W as usize + x] = ((x + y + frame as usize * 3) & 0xFF) as u8;
        }
    }
    for b in &mut data[y_len..] {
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
    println!("AV1 MFTs: {}", mfts.len());
    for (name, _) in &mfts {
        println!("  {name}");
    }
    let Some((name, activate)) = mfts
        .iter()
        .find(|(n, _)| n.contains("NVIDIA"))
        .or_else(|| mfts.first())
    else {
        println!("AV1: no MFT");
        return Ok(());
    };
    println!("trying {name}");
    let transform: IMFTransform = unsafe { activate.ActivateObject()? };

    // output type
    let mut out_type = None;
    for i in 0..32 {
        let t = match unsafe { transform.GetOutputAvailableType(0, i) } {
            Ok(t) => t,
            Err(_) => break,
        };
        let sub = unsafe { t.GetGUID(&MF_MT_SUBTYPE) }.unwrap_or_default();
        println!("  out[{i}] {}", subtype_name(&sub));
        if sub == MFVideoFormat_AV1 && out_type.is_none() {
            unsafe {
                let _ = set_size_fps(&t);
            }
            out_type = Some(t);
        }
    }
    let Some(out_type) = out_type else {
        println!("AV1: no AV1 output type");
        return Ok(());
    };
    unsafe { transform.SetOutputType(0, &out_type, 0)? };
    println!("output type set");

    // input type: try NV12/I420/YV12
    let mut selected = None;
    for i in 0..32 {
        let t = match unsafe { transform.GetInputAvailableType(0, i) } {
            Ok(t) => t,
            Err(_) => break,
        };
        let sub = unsafe { t.GetGUID(&MF_MT_SUBTYPE) }.unwrap_or_default();
        println!("  in[{i}] {}", subtype_name(&sub));
        if selected.is_none()
            && (sub == MFVideoFormat_NV12 || sub == MFVideoFormat_I420 || sub == MFVideoFormat_YV12)
        {
            unsafe {
                let _ = set_size_fps(&t);
            }
            match unsafe { transform.SetInputType(0, &t, 0) } {
                Ok(()) => {
                    selected = Some((sub, t));
                    break;
                }
                Err(e) => println!("  set input {} failed: {e}", subtype_name(&sub)),
            }
        }
    }
    let Some((in_sub, _in_type)) = selected else {
        println!("AV1: no usable input type");
        return Ok(());
    };
    println!("input type set: {}", subtype_name(&in_sub));

    let out_info: MFT_OUTPUT_STREAM_INFO = unsafe { transform.GetOutputStreamInfo(0)? };
    println!(
        "output info flags=0x{:x} cbSize={}",
        out_info.dwFlags, out_info.cbSize
    );
    unsafe {
        transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
    }

    let provides = out_info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0;
    let start = Instant::now();
    let mut output_bytes = 0usize;
    let mut output_samples = 0usize;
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
            transform.ProcessInput(0, &sample, 0)?;
        }
        loop {
            let mut outputs = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: ManuallyDrop::new(None),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            }];
            if !provides {
                unsafe {
                    let buffer = MFCreateMemoryBuffer(out_info.cbSize.max(1))?;
                    let sample = MFCreateSample()?;
                    sample.AddBuffer(&buffer)?;
                    outputs[0].pSample = ManuallyDrop::new(Some(sample));
                }
            }
            let mut status = 0u32;
            match unsafe { transform.ProcessOutput(0, &mut outputs, &mut status) } {
                Ok(()) => {
                    let sample = unsafe { ManuallyDrop::take(&mut outputs[0].pSample) };
                    if let Some(sample) = sample {
                        unsafe {
                            let buf = sample.ConvertToContiguousBuffer()?;
                            output_bytes += buf.GetCurrentLength()? as usize;
                        }
                        output_samples += 1;
                    }
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                Err(e) => {
                    println!("ProcessOutput failed: {e}");
                    break;
                }
            }
        }
    }
    unsafe {
        let _ = transform.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0);
    }
    let ms = start.elapsed().as_millis();
    let fps = FRAMES as f64 * 1000.0 / ms.max(1) as f64;
    println!(
        "AV1 direct: fps={fps:.1} elapsed_ms={ms} output_samples={output_samples} bytes={output_bytes}"
    );
    unsafe {
        let _ = MFShutdown();
    }
    Ok(())
}

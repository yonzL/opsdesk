//! 直连 H.264 encoder MFT：内存 NV12 → H.264 码流，供端到端管线使用。
//!
//! 这是端到端管线的第一段：不写 MP4，直接拿 encoded samples。

use std::mem::ManuallyDrop;
use std::ptr;
use std::time::Instant;

use windows::core::{Interface, PWSTR};
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFMediaType, IMFTransform, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample,
    MFMediaType_Video, MFStartup, MFShutdown, MFTEnumEx, MFT_CATEGORY_VIDEO_ENCODER,
    MFT_ENUM_FLAG, MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SYNCMFT, MFT_CATEGORY_VIDEO_DECODER,
    MFT_FRIENDLY_NAME_Attribute, MFT_MESSAGE_COMMAND_DRAIN, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
    MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_INFO, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
    MFT_REGISTER_TYPE_INFO, MFVideoFormat_H264, MFVideoFormat_H264_ES, MFVideoFormat_I420, MFVideoFormat_NV12,
    MFVideoFormat_YV12, MFVideoInterlace_Progressive, MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE,
    MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MPEG2_LEVEL, MF_MT_MPEG2_PROFILE,
    MF_MT_MPEG_SEQUENCE_HEADER, MF_MT_SUBTYPE, MFSTARTUP_FULL, MF_VERSION, MF_E_NOTACCEPTING, MF_E_TRANSFORM_NEED_MORE_INPUT,
    MF_E_TRANSFORM_STREAM_CHANGE,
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

unsafe fn enum_decoders() -> Vec<(String, IMFActivate)> {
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
        MFT_CATEGORY_VIDEO_DECODER,
        flags,
        Some(&info),
        None,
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
                format!("DEC#{i}")
            };
            out.push((label, a.clone()));
        }
    }
    CoTaskMemFree(Some(activates as _));
    out
}

unsafe fn set_nv12_output(transform: &IMFTransform) -> Result<(), Box<dyn std::error::Error>> {
    for i in 0..32 {
        let t = match transform.GetOutputAvailableType(0, i) {
            Ok(t) => t,
            Err(_) => break,
        };
        let sub = t.GetGUID(&MF_MT_SUBTYPE).unwrap_or_default();
        if sub == MFVideoFormat_NV12 {
            set_size_fps(&t);
            transform.SetOutputType(0, &t, 0)?;
            return Ok(());
        }
    }
    Err("no NV12 output type after stream change".into())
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

fn vcl_annexb(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for n in split_nals(data) {
        let t = n.first().map(|b| b & 0x1f).unwrap_or(0);
        if t == 1 || t == 5 {
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(n);
        }
    }
    out
}
fn annexb_vcl_to_avcc(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    for n in split_nals(data) {
        let t = n.first().map(|b| b & 0x1f).unwrap_or(0);
        if t == 1 || t == 5 {
            out.extend_from_slice(&(n.len() as u32).to_be_bytes());
            out.extend_from_slice(n);
        }
    }
    out
}
fn annexb_to_avcc(data: &[u8]) -> Vec<u8> {
    let nals = split_nals(data);
    let mut out = Vec::with_capacity(data.len());
    for n in nals {
        out.extend_from_slice(&(n.len() as u32).to_be_bytes());
        out.extend_from_slice(n);
    }
    out
}
fn avcc_sequence_header(sample: &[u8]) -> Option<Vec<u8>> {
    fn nals(data: &[u8]) -> Vec<&[u8]> {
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
    let nals = nals(sample);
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
unsafe fn set_any_output(transform: &IMFTransform) -> Result<(), Box<dyn std::error::Error>> {
    for i in 0..32 {
        let t = match transform.GetOutputAvailableType(0, i) {
            Ok(t) => t,
            Err(_) => break,
        };
        set_size_fps(&t);
        transform.SetOutputType(0, &t, 0)?;
        println!("  decoder renegotiated output[{i}]");
        return Ok(());
    }
    Err("no output type after stream change".into())
}
fn decode_samples(samples: &[Vec<u8>]) -> Result<(usize, u128), Box<dyn std::error::Error>> {
    unsafe {
        let decs = enum_decoders();
        println!("H264 decoders: {}", decs.len());
        for (n, _) in &decs {
            println!("  {n}");
        }
        let Some((label, activate)) = decs.first() else {
            return Err("no H264 decoder".into());
        };
        println!("trying decoder {label}");
        let transform: IMFTransform = activate.ActivateObject()?;

        let input = MFCreateMediaType()?;
        input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        input.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264_ES)?;
        let _ = input.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32);
        let _ = input.SetUINT64(&MF_MT_FRAME_SIZE, pack(W, H));
        let _ = input.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32);
        let _ = input.SetUINT32(&MF_MT_MPEG2_LEVEL, eAVEncH264VLevel4_2.0 as u32);
        if let Some(h) = samples.first().and_then(|s| avcc_sequence_header(s)) {
            input.SetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &h)?;
        }
        transform.SetInputType(0, &input, 0)?;
        println!("decoder input set");

        for i in 0..32 {
            let t = match transform.GetOutputAvailableType(0, i) {
                Ok(t) => t,
                Err(_) => break,
            };
            println!("  dec out[{i}] {}", name(&t.GetGUID(&MF_MT_SUBTYPE).unwrap_or_default()));
        }
        set_nv12_output(&transform)?;
        println!("decoder initial output set");
        let info: MFT_OUTPUT_STREAM_INFO = transform.GetOutputStreamInfo(0)?;
        transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        let provides = info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0;

        let start = Instant::now();
        let mut frames = 0usize;
        for (i, data) in samples.iter().enumerate() {
            if i == 0 {
                println!("decoder first sample len={}", data.len());
            }
            let avcc = vcl_annexb(data);
            if avcc.is_empty() { continue; }
            let buffer = MFCreateMemoryBuffer(avcc.len() as u32)?;
            let mut p: *mut u8 = ptr::null_mut();
            buffer.Lock(&mut p, None, None)?;
            ptr::copy_nonoverlapping(avcc.as_ptr(), p, avcc.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(avcc.len() as u32)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(i as i64 * 10_000_000 / FPS as i64)?;
            sample.SetSampleDuration(10_000_000 / FPS as i64)?;
            if let Err(e) = transform.ProcessInput(0, &sample, 0) {
                println!("ProcessInput[{i}] error: {e}");
                if e.code() == MF_E_NOTACCEPTING {
                    // Drain and retry once.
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
                                if ManuallyDrop::take(&mut outs[0].pSample).is_some() {
                                    frames += 1;
                                }
                            }
                            Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                            Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                                set_nv12_output(&transform)?;
                                continue;
                            }
                            Err(e) => { println!("ProcessOutput err: {e}"); return Err(e.into()) }
                        }
                    }
                    transform.ProcessInput(0, &sample, 0)?;
                } else {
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
                        if ManuallyDrop::take(&mut outs[0].pSample).is_some() {
                            frames += 1;
                        }
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                    Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                        set_nv12_output(&transform)?;
                        continue;
                    }
                    Err(e) => { println!("ProcessOutput err2: {e}"); return Err(e.into()) }
                }
            }
        }
        let _ = transform.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0);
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
                    if ManuallyDrop::take(&mut outs[0].pSample).is_some() {
                        frames += 1;
                    }
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    set_any_output(&transform)?;
                    continue;
                }
                Err(e) => {
                    println!("drain ProcessOutput: {e}");
                    break;
                }
            }
        }
        let ms = start.elapsed().as_millis().max(1);
        Ok((frames, ms))
    }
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
    let mut encoded: Vec<Vec<u8>> = Vec::new();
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
                println!("ProcessInput[{i}] error: {e}");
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
                            if first.len() < 64 || !encoded.is_empty() {
                                let mut p: *mut u8 = ptr::null_mut();
                                buf.Lock(&mut p, None, None)?;
                                let data = std::slice::from_raw_parts(p, len);
                                if first.len() < 64 {
                                    first.extend_from_slice(&data[..len.min(64)]);
                                }
                                encoded.push(data.to_vec());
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
    match decode_samples(&encoded) {
        Ok((frames, ms)) => {
            let fps = frames as f64 * 1000.0 / ms as f64;
            println!(
                "H264 roundtrip: decoded={frames} decode_ms={ms} decode_fps={fps:.1} encoded_samples={}",
                encoded.len()
            );
        }
        Err(e) => println!("H264 decode failed: {e}"),
    }
    unsafe {
        let _ = MFShutdown();
    }
    Ok(())
}

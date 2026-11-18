//! M3 真实 1080p60 编码基线：用 Media Foundation SinkWriter 写 MP4。
//!
//! 输入 NV12 1920×1080@60，120 帧；H.264 必跑，AV1 尝试。
//! 输出到 `target/m3_h264.mp4` / `target/m3_av1.mp4`。

use std::ptr;
use std::time::Instant;

use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Media::MediaFoundation::{
    IMFAttributes, IMFMediaType, MFCreateAttributes, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample,
    MFCreateSinkWriterFromURL, MFMediaType_Video, MFStartup, MFShutdown, MFVideoFormat_AV1,
    MFVideoFormat_H264, MFVideoFormat_NV12, MFVideoInterlace_Progressive, MF_MT_AVG_BITRATE,
    MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE,
    MF_MT_MAJOR_TYPE, MF_MT_MPEG2_LEVEL, MF_MT_MPEG2_PROFILE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE,
    MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS,
    MFSTARTUP_FULL, MF_VERSION, eAVEncH264VLevel4_2, eAVEncH264VProfile_High,
};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

const W: u32 = 1920;
const H: u32 = 1080;
const FPS: u64 = 60;
const FRAMES: u32 = 120;

fn pack(w: u32, h: u32) -> u64 {
    ((w as u64) << 32) | h as u64
}

fn media_type(
    major: &windows::core::GUID,
    subtype: &windows::core::GUID,
    bitrate: u32,
) -> windows::core::Result<IMFMediaType> {
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, major)?;
        t.SetGUID(&MF_MT_SUBTYPE, subtype)?;
        t.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, pack(W, H))?;
        t.SetUINT64(&MF_MT_FRAME_RATE, pack(FPS as u32, 1))?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
        if *subtype == MFVideoFormat_H264 {
            t.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
            t.SetUINT32(&MF_MT_MPEG2_LEVEL, eAVEncH264VLevel4_2.0 as u32)?;
        }
        Ok(t)
    }
}

fn nv12_frame(frame: u32) -> windows::core::Result<Vec<u8>> {
    let y_len = (W * H) as usize;
    let uv_len = y_len / 2;
    let mut data = vec![0u8; y_len + uv_len];
    // Moving gradient, so encoders cannot trivially collapse it.
    for y in 0..H as usize {
        for x in 0..W as usize {
            data[y * W as usize + x] = ((x + y + frame as usize * 3) & 0xFF) as u8;
        }
    }
    for i in 0..uv_len {
        data[y_len + i] = 0x80;
    }
    Ok(data)
}

fn encode(
    label: &str,
    subtype: windows::core::GUID,
    path: &str,
) -> Result<Option<(f64, u128, u64)>, Box<dyn std::error::Error>> {
    unsafe {
        let out_type = media_type(&MFMediaType_Video, &subtype, 8_000_000)?;
        let out_path = path.to_owned();
        let path = HSTRING::from(path);
        println!("{label}: creating writer");
        let mut attrs: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut attrs, 2)?;
        if let Some(a) = &attrs {
            let _ = a.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1);
        }
        let writer = MFCreateSinkWriterFromURL(
            PCWSTR(path.as_ptr()),
            None,
            attrs.as_ref(),
        )?;
        println!("{label}: adding stream");
        let stream = match writer.AddStream(&out_type) {
            Ok(s) => s,
            Err(e) => {
                println!("{label}: AddStream failed: {e}");
                return Ok(None);
            }
        };
        let input_type = media_type(&MFMediaType_Video, &MFVideoFormat_NV12, 8_000_000)?;
        input_type.SetUINT32(&MF_MT_DEFAULT_STRIDE, W)?;
        println!("{label}: setting input type");
        writer.SetInputMediaType(stream, &input_type, None::<&IMFAttributes>)?;
        writer.BeginWriting()?;

        let start = Instant::now();
        for i in 0..FRAMES {
            let data = nv12_frame(i)?;
            let buffer = MFCreateMemoryBuffer(data.len() as u32)?;
            let mut ptr: *mut u8 = ptr::null_mut();
            buffer.Lock(&mut ptr, None, None)?;
            std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len());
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
        let fps = FRAMES as f64 * 1000.0 / ms.max(1) as f64;
        let bytes = std::fs::metadata(&out_path)
            .map(|m| m.len())
            .unwrap_or(0);
        Ok(Some((fps, ms, bytes)))
    }
}

fn mp4_duration_s(path: &str) -> Option<f64> {
    let data = std::fs::read(path).ok()?;
    let pos = data.windows(4).position(|w| w == b"mvhd")?;
    let p = pos + 4;
    let version = *data.get(p)?;
    if version == 0 {
        let timescale = u32::from_be_bytes(data.get(p + 12..p + 16)?.try_into().ok()?);
        let duration = u32::from_be_bytes(data.get(p + 16..p + 20)?.try_into().ok()?);
        (timescale != 0).then_some(duration as f64 / timescale as f64)
    } else {
        let timescale = u32::from_be_bytes(data.get(p + 20..p + 24)?.try_into().ok()?);
        let duration = u64::from_be_bytes(data.get(p + 24..p + 32)?.try_into().ok()?);
        (timescale != 0).then_some(duration as f64 / timescale as f64)
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
    }
    let _ = std::fs::create_dir_all("target");

    let h264 = encode("H264", MFVideoFormat_H264, "target/m3_h264.mp4")?;
    let av1 = match encode("AV1", MFVideoFormat_AV1, "target/m3_av1.mp4") {
        Ok(v) => v,
        Err(e) => {
            println!("AV1: failed: {e}");
            None
        }
    };

    unsafe {
        let _ = MFShutdown();
    }

    if let Some((fps, ms, bytes)) = h264 {
        let duration = mp4_duration_s("target/m3_h264.mp4").unwrap_or(0.0);
        println!(
            "H264 1080p60: fps={fps:.1} elapsed_ms={ms} bytes={bytes} duration_s={duration:.2} path=target/m3_h264.mp4"
        );
    }
    if let Some((fps, ms, bytes)) = av1 {
        let duration = mp4_duration_s("target/m3_av1.mp4").unwrap_or(0.0);
        println!(
            "AV1 1080p60: fps={fps:.1} elapsed_ms={ms} bytes={bytes} duration_s={duration:.2} path=target/m3_av1.mp4"
        );
    }
    Ok(())
}

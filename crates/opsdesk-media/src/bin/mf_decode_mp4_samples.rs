//! 用 MP4 的 sample（AVCC）直接喂 Microsoft H264 decoder MFT。
//!
//! 对比：`mf_h264_roundtrip` 喂的是直连 encoder 的 Annex B 转换 sample，0 帧。

use std::mem::ManuallyDrop;
use std::ptr;
use std::time::Instant;

use windows::core::PWSTR;
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFTransform, MFCreateMediaType, MFCreateMemoryBuffer,
    MFCreateSample, MFMediaType_Video, MFStartup, MFShutdown, MFTEnumEx,
    MFT_CATEGORY_VIDEO_DECODER, MFT_FRIENDLY_NAME_Attribute, MFT_MESSAGE_COMMAND_DRAIN,
    MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_INFO,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO, MFVideoFormat_H264,
    MFVideoFormat_NV12, MFVideoInterlace_Progressive, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE,
    MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MPEG2_LEVEL, MF_MT_MPEG2_PROFILE,
    MF_MT_MPEG_SEQUENCE_HEADER, MF_MT_SUBTYPE, MFSTARTUP_FULL, MF_VERSION,
    MF_E_TRANSFORM_NEED_MORE_INPUT, eAVEncH264VLevel4_2, eAVEncH264VProfile_High,
};
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED};

const W: u32 = 1920;
const H: u32 = 1080;
const FPS: u32 = 60;

fn pack(w: u32, h: u32) -> u64 {
    ((w as u64) << 32) | h as u64
}

unsafe fn decoder() -> windows::core::Result<IMFTransform> {
    let info = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_H264,
    };
    let mut activates: *mut Option<IMFActivate> = ptr::null_mut();
    let mut count = 0u32;
    MFTEnumEx(
        MFT_CATEGORY_VIDEO_DECODER,
        windows::Win32::Media::MediaFoundation::MFT_ENUM_FLAG(0x3F),
        Some(&info),
        None,
        &mut activates,
        &mut count,
    )?;
    for i in 0..count as usize {
        if let Some(a) = (*activates.add(i)).as_ref() {
            if let Ok(t) = a.ActivateObject::<IMFTransform>() {
                let mut name = PWSTR::null();
                let mut len = 0u32;
                if a.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut name, &mut len)
                    .is_ok()
                {
                    println!("decoder: {}", name.to_string().unwrap_or_default());
                    CoTaskMemFree(Some(name.as_ptr() as _));
                }
                CoTaskMemFree(Some(activates as _));
                return Ok(t);
            }
        }
    }
    CoTaskMemFree(Some(activates as _));
    Err(windows::core::Error::empty())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let split = opsdesk_media::split_mp4("target/e2e_samples_source.mp4")?;
    // avcC payload
    let pos = split
        .moov
        .windows(4)
        .position(|w| w == b"avcC")
        .ok_or("no avcC")?;
    let size = u32::from_be_bytes(split.moov[pos - 4..pos].try_into()?) as usize;
    let avcc = split.moov[pos + 4..pos - 4 + size].to_vec();
    println!("samples={} avcC={} bytes", split.samples.len(), avcc.len());

    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
        let transform = decoder()?;

        let input = MFCreateMediaType()?;
        input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        input.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
        input.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        input.SetUINT64(&MF_MT_FRAME_SIZE, pack(W, H))?;
        input.SetUINT64(&MF_MT_FRAME_RATE, pack(FPS, 1))?;
        input.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
        input.SetUINT32(&MF_MT_MPEG2_LEVEL, eAVEncH264VLevel4_2.0 as u32)?;
        input.SetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &avcc)?;
        transform.SetInputType(0, &input, 0)?;
        println!("input set");

        let mut out_type = None;
        for i in 0..32 {
            let t = match transform.GetOutputAvailableType(0, i) {
                Ok(t) => t,
                Err(_) => break,
            };
            let sub = t.GetGUID(&MF_MT_SUBTYPE).unwrap_or_default();
            println!("out[{i}] {sub:?}");
            if sub == MFVideoFormat_NV12 {
                let _ = t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32);
                let _ = t.SetUINT64(&MF_MT_FRAME_SIZE, pack(W, H));
                let _ = t.SetUINT64(&MF_MT_FRAME_RATE, pack(FPS, 1));
                out_type = Some(t);
                break;
            }
        }
        let out_type = out_type.ok_or("no NV12")?;
        transform.SetOutputType(0, &out_type, 0)?;
        println!("output set");
        let info: MFT_OUTPUT_STREAM_INFO = transform.GetOutputStreamInfo(0)?;
        transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        let provides = info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0;

        let start = Instant::now();
        let mut frames = 0usize;
        for (i, data) in split.samples.iter().enumerate() {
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
                println!("input[{i}] err: {e}");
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
                    Err(e) if e.code()
                        == windows::Win32::Media::MediaFoundation::MF_E_TRANSFORM_STREAM_CHANGE =>
                    {
                        println!("stream change at {i}");
                        break;
                    }
                    Err(e) => {
                        println!("output[{i}] err: {e}");
                        break;
                    }
                }
            }
        }
        let _ = transform.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0);
        let ms = start.elapsed().as_millis();
        println!(
            "MP4 samples decode: frames={frames} samples={} ms={ms} fps={:.1}",
            split.samples.len(),
            frames as f64 * 1000.0 / ms.max(1) as f64
        );
        let _ = MFShutdown();
    }
    Ok(())
}

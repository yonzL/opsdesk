//! 用 Media Foundation SourceReader 解码 m3_*.mp4，验证 H.264/AV1 解码腿。

use std::ptr;
use std::time::Instant;

use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Media::MediaFoundation::{
    IMFAttributes, IMFMediaType, IMFSample, MFCreateMediaType, MFCreateSourceReaderFromURL,
    MFMediaType_Video, MFStartup, MFShutdown, MFVideoFormat_NV12, MF_MT_MAJOR_TYPE,
    MF_MT_SUBTYPE, MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READER_ALL_STREAMS,
    MF_SOURCE_READER_FIRST_VIDEO_STREAM, MFSTARTUP_FULL, MF_VERSION,
};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

fn decode(path: &str) -> Result<(usize, u128), Box<dyn std::error::Error>> {
    unsafe {
        let h = HSTRING::from(path);
        let reader = MFCreateSourceReaderFromURL(PCWSTR(h.as_ptr()), None::<&IMFAttributes>)?;
        reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
        reader.SetStreamSelection(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, true)?;
        let out = MFCreateMediaType()?;
        out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        out.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        reader.SetCurrentMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, None, &out)?;

        let start = Instant::now();
        let mut frames = 0usize;
        let mut bytes = 0usize;
        loop {
            let mut flags = 0u32;
            let mut ts = 0i64;
            let mut sample: Option<IMFSample> = None;
            reader.ReadSample(
                MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32,
                0,
                None,
                Some(&mut flags),
                Some(&mut ts),
                Some(&mut sample),
            )?;
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                break;
            }
            if let Some(sample) = sample {
                let buf = sample.ConvertToContiguousBuffer()?;
                bytes += buf.GetCurrentLength()? as usize;
                frames += 1;
            }
        }
        Ok((frames, start.elapsed().as_millis()))
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
    }
    let _ = ptr::null::<u8>();
    for (label, path) in [
        ("H264", "target/m3_h264.mp4"),
        ("AV1", "target/m3_av1.mp4"),
    ] {
        match decode(path) {
            Ok((frames, ms)) => {
                let fps = frames as f64 * 1000.0 / ms.max(1) as f64;
                println!("{label} decode: frames={frames} ms={ms} fps={fps:.1} path={path}");
            }
            Err(e) => println!("{label} decode failed: {e}"),
        }
    }
    unsafe {
        let _ = MFShutdown();
    }
    Ok(())
}

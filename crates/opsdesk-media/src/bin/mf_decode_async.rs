//! 按 Airhand 的 async MFT 模式解 H.264：
//! `MF_TRANSFORM_ASYNC_UNLOCK` + `IMFMediaEventGenerator` 事件泵 + NeedInput/HaveOutput 门控。

use std::mem::ManuallyDrop;
use std::ptr;
use std::time::{Duration, Instant};

use windows::core::{Interface, PWSTR};
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFMediaEventGenerator, IMFSample, IMFTransform,
    MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video, MFStartup,
    MFShutdown, MFTEnumEx, MFT_CATEGORY_VIDEO_DECODER, MFT_FRIENDLY_NAME_Attribute,
    MFT_MESSAGE_COMMAND_DRAIN, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
    MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_INFO, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
    MFT_REGISTER_TYPE_INFO, MFVideoFormat_H264, MFVideoFormat_NV12, MFVideoInterlace_Progressive,
    MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
    MF_MT_MPEG2_LEVEL, MF_MT_MPEG2_PROFILE, MF_MT_MPEG_SEQUENCE_HEADER, MF_MT_SUBTYPE,
    MFSTARTUP_FULL, MF_VERSION, MF_EVENT_FLAG_NO_WAIT, MF_E_NO_EVENTS_AVAILABLE, MF_E_TRANSFORM_NEED_MORE_INPUT,
    MF_E_TRANSFORM_STREAM_CHANGE, MF_LOW_LATENCY, MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK,
    METransformHaveOutput, METransformNeedInput, eAVEncH264VLevel4_2, eAVEncH264VProfile_High,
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

struct AsyncDecoder {
    transform: IMFTransform,
    events: Option<IMFMediaEventGenerator>,
    need_input: u32,
    have_output: u32,
    provides: bool,
    out_size: u32,
}

impl AsyncDecoder {
    fn pump(&mut self, deadline: Instant) -> windows::core::Result<()> {
        let ev = self.events.as_ref().expect("async");
        unsafe {
            match ev.GetEvent(MF_EVENT_FLAG_NO_WAIT) {
                Ok(e) => {
                    let t = e.GetType()? as i32;
                    if t == METransformNeedInput.0 {
                        self.need_input += 1;
                    } else if t == METransformHaveOutput.0 {
                        self.have_output += 1;
                    } else {
                        if let Ok(status) = e.GetStatus() {
                            if status.is_err() {
                                return Err(windows::core::Error::new(
                                    windows::Win32::Foundation::E_FAIL,
                                    format!("MFT error {status:?}"),
                                ));
                            }
                        }
                    }
                    Ok(())
                }
                Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => {
                    if Instant::now() > deadline {
                        return Err(windows::core::Error::new(
                            windows::Win32::Foundation::E_FAIL,
                            "MFT did not respond in time",
                        ));
                    }
                    std::thread::sleep(Duration::from_micros(250));
                    Ok(())
                }
                Err(e) => Err(e),
            }
        }
    }

    fn pull(&mut self) -> windows::core::Result<Option<IMFSample>> {
        for _ in 0..3 {
            let sample = if self.provides {
                None
            } else {
                unsafe {
                    let s = MFCreateSample()?;
                    s.AddBuffer(&MFCreateMemoryBuffer(self.out_size)?)?;
                    Some(s)
                }
            };
            let mut outs = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: ManuallyDrop::new(sample),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            }];
            let mut status = 0u32;
            let r = unsafe { self.transform.ProcessOutput(0, &mut outs, &mut status) };
            let sample = unsafe { ManuallyDrop::take(&mut outs[0].pSample) };
            drop(unsafe { ManuallyDrop::take(&mut outs[0].pEvents) });
            match r {
                Ok(()) => return Ok(sample),
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    unsafe {
                        let ty = self.transform.GetOutputAvailableType(0, 0)?;
                        self.transform.SetOutputType(0, &ty, 0)?;
                    }
                    if self.events.is_some() {
                        return Ok(None);
                    }
                }
                Err(e) => return Err(e),
            }
        }
        Ok(None)
    }

    fn submit(&mut self, sample: &IMFSample) -> windows::core::Result<Option<IMFSample>> {
        if self.events.is_none() {
            unsafe { self.transform.ProcessInput(0, sample, 0)? };
            return self.pull();
        }
        let deadline = Instant::now() + Duration::from_millis(1500);
        while self.need_input == 0 {
            self.pump(deadline)?;
        }
        unsafe { self.transform.ProcessInput(0, sample, 0)? };
        self.need_input -= 1;
        loop {
            while self.have_output == 0 {
                self.pump(deadline)?;
            }
            self.have_output -= 1;
            if let Some(s) = self.pull()? {
                return Ok(Some(s));
            }
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let split = opsdesk_media::split_mp4("target/e2e_samples_source.mp4")?;
    let pos = split
        .moov
        .windows(4)
        .position(|w| w == b"avcC")
        .ok_or("no avcC")?;
    let size = u32::from_be_bytes(split.moov[pos - 4..pos].try_into()?) as usize;
    let avcc = split.moov[pos + 4..pos - 4 + size].to_vec();
    println!("samples={} avcC={}", split.samples.len(), avcc.len());

    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
        let transform = decoder()?;
        let attrs = transform.GetAttributes()?;
        let is_async = attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0;
        println!("async={is_async}");
        if is_async {
            attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
        }
        let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);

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

        let out_type = {
            let mut found = None;
            for i in 0..32 {
                let t = match transform.GetOutputAvailableType(0, i) {
                    Ok(t) => t,
                    Err(_) => break,
                };
                if t.GetGUID(&MF_MT_SUBTYPE).unwrap_or_default() == MFVideoFormat_NV12 {
                    let _ = t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32);
                    let _ = t.SetUINT64(&MF_MT_FRAME_SIZE, pack(W, H));
                    let _ = t.SetUINT64(&MF_MT_FRAME_RATE, pack(FPS, 1));
                    found = Some(t);
                    break;
                }
            }
            found.ok_or("no NV12 output")?
        };
        transform.SetOutputType(0, &out_type, 0)?;
        let info: MFT_OUTPUT_STREAM_INFO = transform.GetOutputStreamInfo(0)?;
        transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        let events = if is_async {
            Some(transform.cast::<IMFMediaEventGenerator>()?)
        } else {
            None
        };
        let mut dec = AsyncDecoder {
            transform,
            events,
            need_input: 0,
            have_output: 0,
            provides: info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0,
            out_size: info.cbSize.max(W * H * 3 / 2),
        };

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
            match dec.submit(&sample) {
                Ok(Some(_)) => frames += 1,
                Ok(None) => println!("sample {i}: no output"),
                Err(e) => {
                    println!("sample {i} err: {e}");
                    break;
                }
            }
        }
        let _ = dec.transform.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0);
        let ms = start.elapsed().as_millis();
        println!(
            "ASYNC decode: frames={frames} samples={} ms={ms} fps={:.1}",
            split.samples.len(),
            frames as f64 * 1000.0 / ms.max(1) as f64
        );
        let _ = MFShutdown();
    }
    Ok(())
}

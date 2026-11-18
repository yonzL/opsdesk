//! DXGI 抓屏 → 1920×1080 NV12 → MF H.264 MP4。
//!
//! 第一版用 CPU 缩放/颜色转换，验证“抓屏进编码器”这条链路；GPU 零拷贝后续再做。

use std::ptr;
use std::time::Instant;

use windows::core::{Interface, PCWSTR, HSTRING};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1,
    D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE,
    D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput1, IDXGIResource,
    DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
};
use windows::Win32::Media::MediaFoundation::{
    IMFAttributes, IMFMediaType, MFCreateAttributes, MFCreateMediaType, MFCreateMemoryBuffer,
    MFCreateSample, MFCreateSinkWriterFromURL, MFMediaType_Video, MFStartup, MFShutdown,
    MFVideoFormat_H264, MFVideoFormat_NV12, MFVideoInterlace_Progressive, MF_MT_AVG_BITRATE,
    MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE,
    MF_MT_MAJOR_TYPE, MF_MT_MPEG2_LEVEL, MF_MT_MPEG2_PROFILE, MF_MT_PIXEL_ASPECT_RATIO,
    MF_MT_SUBTYPE, MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, MFSTARTUP_FULL, MF_VERSION,
    eAVEncH264VLevel4_2, eAVEncH264VProfile_High,
};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

const DW: u32 = 1920;
const DH: u32 = 1080;
const FPS: u32 = 60;
const DEFAULT_FRAMES: usize = 120;

fn pack(w: u32, h: u32) -> u64 {
    ((w as u64) << 32) | h as u64
}

fn bgra_to_nv12(src: &[u8], sw: u32, sh: u32, pitch: u32) -> Vec<u8> {
    let y_len = (DW * DH) as usize;
    let mut out = vec![0u8; y_len + y_len / 2];
    for y in 0..DH as usize {
        let sy = (y * sh as usize / DH as usize).min(sh as usize - 1);
        for x in 0..DW as usize {
            let sx = (x * sw as usize / DW as usize).min(sw as usize - 1);
            let p = sy * pitch as usize + sx * 4;
            let b = src[p] as i32;
            let g = src[p + 1] as i32;
            let r = src[p + 2] as i32;
            let yy = ((66 * r + 129 * g + 25 * b + 128) >> 8) + 16;
            out[y * DW as usize + x] = yy.clamp(0, 255) as u8;
        }
    }
    let uv = &mut out[y_len..];
    for y in 0..DH as usize / 2 {
        let sy = (y * 2 * sh as usize / DH as usize).min(sh as usize - 1);
        for x in 0..DW as usize / 2 {
            let sx = (x * 2 * sw as usize / DW as usize).min(sw as usize - 1);
            let p = sy * pitch as usize + sx * 4;
            let b = src[p] as i32;
            let g = src[p + 1] as i32;
            let r = src[p + 2] as i32;
            let u = ((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128;
            let v = ((112 * r - 94 * g - 18 * b + 128) >> 8) + 128;
            let o = (y * DW as usize / 2 + x) * 2;
            uv[o] = u.clamp(0, 255) as u8;
            uv[o + 1] = v.clamp(0, 255) as u8;
        }
    }
    out
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let target_frames = std::env::args()
        .position(|a| a == "--frames")
        .and_then(|i| std::env::args().nth(i + 1))
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(DEFAULT_FRAMES);
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_FULL)?;

        let out_type = MFCreateMediaType()?;
        out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        out_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
        out_type.SetUINT32(&MF_MT_AVG_BITRATE, 8_000_000)?;
        out_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        out_type.SetUINT64(&MF_MT_FRAME_SIZE, pack(DW, DH))?;
        out_type.SetUINT64(&MF_MT_FRAME_RATE, pack(FPS, 1))?;
        out_type.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
        out_type.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
        out_type.SetUINT32(&MF_MT_MPEG2_LEVEL, eAVEncH264VLevel4_2.0 as u32)?;

        let path = HSTRING::from("target/capture_encode.mp4");
        let mut attrs: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut attrs, 1)?;
        if let Some(a) = &attrs {
            let _ = a.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1);
        }
        let writer = MFCreateSinkWriterFromURL(PCWSTR(path.as_ptr()), None, attrs.as_ref())?;
        let stream = writer.AddStream(&out_type)?;
        let input = MFCreateMediaType()?;
        input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        input.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        input.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        input.SetUINT64(&MF_MT_FRAME_SIZE, pack(DW, DH))?;
        input.SetUINT64(&MF_MT_FRAME_RATE, pack(FPS, 1))?;
        input.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
        input.SetUINT32(&MF_MT_DEFAULT_STRIDE, DW)?;
        writer.SetInputMediaType(stream, &input, None::<&IMFAttributes>)?;
        writer.BeginWriting()?;

        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        let (adapter, output) = find_output(&factory)?;
        let levels = [
            D3D_FEATURE_LEVEL_11_1,
            D3D_FEATURE_LEVEL_11_0,
            D3D_FEATURE_LEVEL_10_1,
            D3D_FEATURE_LEVEL_10_0,
        ];
        let mut device: Option<ID3D11Device> = None;
        let mut ctx: Option<ID3D11DeviceContext> = None;
        D3D11CreateDevice(
            &adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&levels),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut ctx),
        )?;
        let device = device.ok_or("no device")?;
        let ctx = ctx.ok_or("no ctx")?;
        let dup = output.DuplicateOutput(&device)?;

        let mut staging: Option<ID3D11Texture2D> = None;
        let start = Instant::now();
        let mut frames = 0usize;
        let mut timeouts = 0usize;
        while frames < target_frames {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut res: Option<IDXGIResource> = None;
            match dup.AcquireNextFrame(1000, &mut info, &mut res) {
                Ok(()) => {}
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                    timeouts += 1;
                    continue;
                }
                Err(e) => return Err(format!("AcquireNextFrame: {e}").into()),
            }
            let res = res.ok_or("no resource")?;
            let tex: ID3D11Texture2D = res.cast()?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            tex.GetDesc(&mut desc);
            let st = match &staging {
                Some(t) => t.clone(),
                None => {
                    let sdesc = D3D11_TEXTURE2D_DESC {
                        Width: desc.Width,
                        Height: desc.Height,
                        MipLevels: 1,
                        ArraySize: 1,
                        Format: desc.Format,
                        SampleDesc: desc.SampleDesc,
                        Usage: D3D11_USAGE_STAGING,
                        BindFlags: 0,
                        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                        MiscFlags: 0,
                    };
                    let mut t: Option<ID3D11Texture2D> = None;
                    device.CreateTexture2D(&sdesc, None, Some(&mut t))?;
                    let t = t.ok_or("no staging")?;
                    staging = Some(t.clone());
                    t
                }
            };
            ctx.CopyResource(&st, &tex);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            ctx.Map(&st, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let bgra = std::slice::from_raw_parts(
                mapped.pData as *const u8,
                (mapped.RowPitch as usize) * desc.Height as usize,
            );
            let nv12 = bgra_to_nv12(bgra, desc.Width, desc.Height, mapped.RowPitch);
            ctx.Unmap(&st, 0);
            let _ = dup.ReleaseFrame();

            let buffer = MFCreateMemoryBuffer(nv12.len() as u32)?;
            let mut p: *mut u8 = ptr::null_mut();
            buffer.Lock(&mut p, None, None)?;
            ptr::copy_nonoverlapping(nv12.as_ptr(), p, nv12.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(nv12.len() as u32)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(frames as i64 * 10_000_000 / FPS as i64)?;
            sample.SetSampleDuration(10_000_000 / FPS as i64)?;
            writer.WriteSample(stream, &sample)?;
            frames += 1;
        }
        writer.Finalize()?;
        let ms = start.elapsed().as_millis().max(1);
        let bytes = std::fs::metadata("target/capture_encode.mp4")
            .map(|m| m.len())
            .unwrap_or(0);
        println!(
            "CAPTURE_ENCODE {{\"frames\":{frames},\"target\":{target_frames},\"timeouts\":{timeouts},\"ms\":{ms},\"fps\":{:.1},\"bytes\":{bytes}}}",
            frames as f64 * 1000.0 / ms as f64
        );
        let _ = MFShutdown();
    }
    Ok(())
}

unsafe fn find_output(
    factory: &IDXGIFactory1,
) -> Result<(IDXGIAdapter1, IDXGIOutput1), Box<dyn std::error::Error>> {
    let mut ai = 0;
    while let Ok(adapter) = factory.EnumAdapters1(ai) {
        ai += 1;
        let mut oi = 0;
        while let Ok(output) = adapter.EnumOutputs(oi) {
            oi += 1;
            let Ok(out1) = output.cast::<IDXGIOutput1>() else {
                continue;
            };
            if let Ok(desc) = out1.GetDesc() {
                if desc.AttachedToDesktop.as_bool() {
                    return Ok((adapter, out1));
                }
            }
        }
    }
    Err("no attached DXGI output".into())
}

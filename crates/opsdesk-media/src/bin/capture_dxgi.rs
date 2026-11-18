//! 最小 DXGI Desktop Duplication 探针：抓 120 帧，输出尺寸/帧率/首帧 BGRA。
//!
//! 参考 Airhand `capture/dxgi.rs`：D3D11 device + IDXGIOutput1::DuplicateOutput，
//! 第一版走 staging 读回，不做 GPU 零拷贝。

use std::ptr;
use std::time::{Duration, Instant};

use windows::core::Interface;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1,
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
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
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
        let output: IDXGIOutput1 = output.cast()?;
        let dup = output.DuplicateOutput(&device)?;

        let mut staging: Option<ID3D11Texture2D> = None;
        let mut first: Option<(u32, u32, Vec<u8>)> = None;
        let start = Instant::now();
        let mut frames = 0usize;
        let mut timeouts = 0usize;
        let mut last_size = (0u32, 0u32);
        while frames < 120 {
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
            last_size = (desc.Width, desc.Height);
            let st = match &staging {
                Some(t) if {
                    let mut sd = D3D11_TEXTURE2D_DESC::default();
                    t.GetDesc(&mut sd);
                    sd.Width == desc.Width && sd.Height == desc.Height
                } => {
                    t.clone()
                }
                _ => {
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
            if first.is_none() {
                let row = desc.Width as usize * 4;
                let mut bytes = Vec::with_capacity(row * desc.Height as usize);
                for y in 0..desc.Height as usize {
                    let src = (mapped.pData as *const u8).add(y * mapped.RowPitch as usize);
                    bytes.extend_from_slice(std::slice::from_raw_parts(src, row));
                }
                first = Some((desc.Width, desc.Height, bytes));
            }
            ctx.Unmap(&st, 0);
            let _ = dup.ReleaseFrame();
            frames += 1;
        }
        let ms = start.elapsed().as_millis().max(1);
        println!(
            "DXGI: frames={frames} timeouts={timeouts} size={}x{} ms={ms} fps={:.1}",
            last_size.0,
            last_size.1,
            frames as f64 * 1000.0 / ms as f64
        );
        if let Some((w, h, b)) = first {
            std::fs::write("target/dxgi_first.bgra", &b)?;
            println!("DXGI first frame BGRA w={w} h={h} bytes={}", b.len());
        }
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

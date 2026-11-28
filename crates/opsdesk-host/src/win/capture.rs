//! 抓屏（GDI `BitBlt` + `GetDIBits`）。
//!
//! 这条路与 `crates/opsdesk-ui/src/infra/screen.rs` 同源，但**产品路径只有这一份**：
//! `opsdesk-ui` 的那份是 M0 之前的 v1 链路，M3 接线时删掉，避免两套抓屏各修各的。
//!
//! `CAPTUREBLT` 不能省：不加的话 DWM 合成出来的分层窗口抓成黑块。

use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits,
    SelectObject, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CAPTUREBLT, DIB_RGB_COLORS, SRCCOPY,
};

use crate::types::{Frame, PixelFormat};
use crate::HostError;

/// 抓一个矩形（`left`/`top` 可为负——副屏在主屏左侧时就是这样）。
pub fn capture_region(left: i32, top: i32, width: i32, height: i32, display_id: u8) -> Result<Frame, HostError> {
    if super::desktop::needs_switch() {
        return match super::desktop::on_input_desktop(move || {
            capture_region_inner(left, top, width, height, display_id)
        }) {
            Some(r) => r,
            None => Err(HostError::NoDesktop),
        };
    }
    capture_region_inner(left, top, width, height, display_id)
}

fn capture_region_inner(left: i32, top: i32, width: i32, height: i32, display_id: u8) -> Result<Frame, HostError> {
    if width <= 0 || height <= 0 {
        return Err(HostError::NoDesktop);
    }
    let started = std::time::Instant::now();
    unsafe {
        let screen = GetDC(None);
        if screen.is_invalid() {
            return Err(HostError::NoDesktop);
        }
        let mem = CreateCompatibleDC(Some(screen));
        if mem.is_invalid() {
            let _ = windows::Win32::Graphics::Gdi::ReleaseDC(None, screen);
            return Err(HostError::Io("CreateCompatibleDC failed".into()));
        }
        let bmp = CreateCompatibleBitmap(screen, width, height);
        if bmp.is_invalid() {
            let _ = DeleteDC(mem);
            let _ = windows::Win32::Graphics::Gdi::ReleaseDC(None, screen);
            return Err(HostError::Io("CreateCompatibleBitmap failed".into()));
        }
        let old = SelectObject(mem, bmp.into());

        let blt = BitBlt(mem, 0, 0, width, height, Some(screen), left, top, SRCCOPY | CAPTUREBLT);
        if blt.is_err() {
            let _ = SelectObject(mem, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(mem);
            let _ = windows::Win32::Graphics::Gdi::ReleaseDC(None, screen);
            return Err(HostError::NoDesktop);
        }

        let mut info: BITMAPINFO = std::mem::zeroed();
        info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = width;
        // 负高度 = 自上而下，省一次翻转
        info.bmiHeader.biHeight = -height;
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        info.bmiHeader.biCompression = BI_RGB.0;

        let stride = (width as usize) * 4;
        let mut pixels = vec![0u8; stride * (height as usize)];
        let lines = GetDIBits(
            mem,
            bmp,
            0,
            height as u32,
            Some(pixels.as_mut_ptr() as *mut _),
            &mut info,
            DIB_RGB_COLORS,
        );

        let _ = SelectObject(mem, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        let _ = windows::Win32::Graphics::Gdi::ReleaseDC(None, screen);

        if lines == 0 {
            return Err(HostError::Io("GetDIBits failed".into()));
        }
        Ok(Frame {
            w: width as u32,
            h: height as u32,
            stride: stride as u32,
            format: PixelFormat::Bgra8,
            pixels,
            capture_ms: started.elapsed().as_millis() as u32,
            display_id,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_empty_region() {
        assert!(matches!(
            capture_region(0, 0, 0, 10, 1),
            Err(HostError::NoDesktop)
        ));
    }
}

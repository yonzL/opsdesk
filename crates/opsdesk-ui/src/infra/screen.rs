//! 抓屏（Windows GDI）+ 极简 BMP 写出。
//!
//! 为什么第一版用 GDI + 原始 BGRA：
//! - 不引额外依赖，代码量小、行为可预测；
//! - 先验证"抓屏 → 协议 → 客户端显示"整条链路，压缩/差分/帧率后面再加。
//!
//! 已知限制：只抓主屏（`GetDC(NULL)`），
//! 多屏拼接留给 S4 的「所有屏」实现。

/// 一帧画面：BGRA 连续像素，行序自上而下。
#[derive(Clone)]
pub struct Capture {
    pub width: u32,
    pub height: u32,
    /// 长度 = width * height * 4
    pub bgra: Vec<u8>,
}

#[cfg(windows)]
mod imp {
    use super::Capture;

    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleBitmap,
        CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits,
        ReleaseDC, SelectObject, SRCCOPY,
    };

    /// 抓主屏。
    pub fn capture_main_screen() -> Result<Capture, String> {
        unsafe {
            let screen = GetDC(None);
            if screen.is_invalid() {
                return Err("取屏幕 DC 失败".into());
            }
            let width = windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics(
                windows::Win32::UI::WindowsAndMessaging::SM_CXSCREEN,
            );
            let height = windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics(
                windows::Win32::UI::WindowsAndMessaging::SM_CYSCREEN,
            );
            if width <= 0 || height <= 0 {
                ReleaseDC(None, screen);
                return Err("屏幕尺寸非法".into());
            }

            let mem_dc = CreateCompatibleDC(Some(screen));
            if mem_dc.is_invalid() {
                ReleaseDC(None, screen);
                return Err("建内存 DC 失败".into());
            }
            let bmp = CreateCompatibleBitmap(screen, width, height);
            if bmp.is_invalid() {
                let _ = DeleteDC(mem_dc);
                ReleaseDC(None, screen);
                return Err("建位图失败".into());
            }
            let old = SelectObject(mem_dc, bmp.into());

            // CAPTUREBLT：把分层窗口（含 DWM 合成结果）也抓进来
            let ok = BitBlt(mem_dc, 0, 0, width, height, Some(screen), 0, 0, SRCCOPY | CAPTUREBLT);
            if ok.is_err() {
                let _ = SelectObject(mem_dc, old);
                let _ = DeleteObject(bmp.into());
                let _ = DeleteDC(mem_dc);
                ReleaseDC(None, screen);
                return Err("BitBlt 失败".into());
            }

            let mut info: BITMAPINFO = std::mem::zeroed();
            info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            info.bmiHeader.biWidth = width;
            // 负高度 = 自上而下，省掉一次翻转
            info.bmiHeader.biHeight = -height;
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            info.bmiHeader.biCompression = BI_RGB.0;

            let mut buf = vec![0u8; (width as usize) * (height as usize) * 4];
            let lines = GetDIBits(
                mem_dc,
                bmp,
                0,
                height as u32,
                Some(buf.as_mut_ptr() as *mut _),
                &mut info,
                DIB_RGB_COLORS,
            );

            let _ = SelectObject(mem_dc, old);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(mem_dc);
            ReleaseDC(None, screen);

            if lines == 0 {
                return Err("GetDIBits 失败".into());
            }
            Ok(Capture {
                width: width as u32,
                height: height as u32,
                bgra: buf,
            })
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::Capture;
    pub fn capture_main_screen() -> Result<Capture, String> {
        Err("抓屏只在 Windows 上实现".into())
    }
}

pub use imp::capture_main_screen;

/// 写 32 位 BMP（自上而下，行不填充——32 位本身 4 字节对齐）。
///
/// 为什么用 BMP：无需编码库，`img()` 能直接读，先跑通链路。
pub fn write_bmp(path: &std::path::Path, frame: &Capture) -> std::io::Result<()> {
    let w = frame.width;
    let h = frame.height;
    let pixels = (w as usize) * (h as usize) * 4;
    let file_size = 14 + 40 + pixels;

    let mut out = Vec::with_capacity(file_size);
    // BITMAPFILEHEADER
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(file_size as u32).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // reserved1
    out.extend_from_slice(&0u16.to_le_bytes()); // reserved2
    out.extend_from_slice(&54u32.to_le_bytes()); // 数据偏移

    // BITMAPINFOHEADER
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(w as i32).to_le_bytes());
    out.extend_from_slice(&(-(h as i32)).to_le_bytes()); // 负高度 = 自上而下
    out.extend_from_slice(&1u16.to_le_bytes()); // planes
    out.extend_from_slice(&32u16.to_le_bytes()); // bpp
    out.extend_from_slice(&0u32.to_le_bytes()); // 无压缩 (BI_RGB)
    out.extend_from_slice(&(pixels as u32).to_le_bytes());
    out.extend_from_slice(&2835i32.to_le_bytes()); // 72 DPI
    out.extend_from_slice(&2835i32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());

    out.extend_from_slice(&frame.bgra);

    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    std::fs::write(path, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake(w: u32, h: u32) -> Capture {
        let mut bgra = Vec::with_capacity((w * h * 4) as usize);
        for i in 0..(w * h) {
            bgra.push((i % 251) as u8); // B
            bgra.push(((i * 3) % 251) as u8); // G
            bgra.push(((i * 7) % 251) as u8); // R
            bgra.push(255); // A
        }
        Capture {
            width: w,
            height: h,
            bgra,
        }
    }

    #[test]
    fn bmp_header_and_size_are_correct() {
        let dir = std::env::temp_dir().join(format!("opsdesk-bmp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("frame.bmp");
        let cap = fake(4, 3);
        write_bmp(&path, &cap).expect("写 BMP");

        let bytes = std::fs::read(&path).expect("读回");
        assert_eq!(&bytes[0..2], b"BM");
        let declared = u32::from_le_bytes(bytes[2..6].try_into().unwrap()) as usize;
        assert_eq!(declared, bytes.len(), "文件头里的长度要与实际一致");
        // 宽高在 BITMAPINFOHEADER 里
        let w = i32::from_le_bytes(bytes[18..22].try_into().unwrap());
        let h = i32::from_le_bytes(bytes[22..26].try_into().unwrap());
        assert_eq!(w, 4);
        assert_eq!(h, -3, "负高度表示自上而下");
        assert_eq!(bytes.len(), 54 + 4 * 3 * 4);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn capture_returns_screen_sized_frame_on_windows() {
        match capture_main_screen() {
            Ok(c) => {
                assert!(c.width > 0 && c.height > 0);
                assert_eq!(c.bgra.len(), (c.width * c.height * 4) as usize);
            }
            Err(e) => {
                // 无桌面会话（例如服务上下文）时允许失败，但不能 panic
                assert!(!e.is_empty());
            }
        }
    }
}

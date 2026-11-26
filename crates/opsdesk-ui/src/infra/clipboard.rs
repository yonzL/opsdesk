//! 剪贴板读写（Windows）。
//!
//! S4 的「文本剪贴板」用它：控制角色可以写/读被控端剪贴板，
//! 监视角色只能读（写操作在被控端入口就被拒，见 `agent.rs`）。
//!
//! 只处理 **CF_UNICODETEXT**（纯文本），这也符合"文本剪贴板"的定位。

#[cfg(windows)]
mod imp {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
    };
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    use windows::Win32::System::Ole::CF_UNICODETEXT;

    /// 读剪贴板文本；空剪贴板返回空串。
    pub fn get_text() -> Result<String, String> {
        unsafe {
            if OpenClipboard(None).is_err() {
                return Err("打不开剪贴板（可能被其它程序占用）".into());
            }
            let result = (|| {
                let handle = GetClipboardData(CF_UNICODETEXT.0 as u32);
                let Ok(handle) = handle else {
                    return Ok(String::new()); // 没有文本内容
                };
                let h: windows::Win32::Foundation::HANDLE = handle;
                let ptr = GlobalLock(hg(h)) as *const u16;
                if ptr.is_null() {
                    return Ok(String::new());
                }
                let mut len = 0usize;
                while *ptr.add(len) != 0 && len < 1_000_000 {
                    len += 1;
                }
                let slice = std::slice::from_raw_parts(ptr, len);
                let text = String::from_utf16_lossy(slice);
                let _ = GlobalUnlock(hg(h));
                Ok(text)
            })();
            let _ = CloseClipboard();
            result
        }
    }

    /// 写剪贴板文本。
    pub fn set_text(text: &str) -> Result<(), String> {
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let bytes = wide.len() * 2;
        unsafe {
            if OpenClipboard(None).is_err() {
                return Err("打不开剪贴板（可能被其它程序占用）".into());
            }
            let result = (|| {
                EmptyClipboard().map_err(|e| format!("清空剪贴板失败: {e}"))?;
                let mem = GlobalAlloc(GMEM_MOVEABLE, bytes).map_err(|e| format!("分配失败: {e}"))?;
                let ptr = GlobalLock(mem) as *mut u16;
                if ptr.is_null() {
                    return Err("锁定内存失败".into());
                }
                std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
                let _ = GlobalUnlock(mem);
                // SetClipboardData 成功后所有权归系统，不能再释放
                SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(mem.0)) as Option<HANDLE>)
                    .map_err(|e| format!("设置剪贴板失败: {e}"))?;
                Ok(())
            })();
            let _ = CloseClipboard();
            result
        }
    }

    fn hg(h: windows::Win32::Foundation::HANDLE) -> windows::Win32::Foundation::HGLOBAL {
        windows::Win32::Foundation::HGLOBAL(h.0)
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn get_text() -> Result<String, String> {
        Err("剪贴板只在 Windows 上实现".into())
    }
    pub fn set_text(_text: &str) -> Result<(), String> {
        Err("剪贴板只在 Windows 上实现".into())
    }
}

pub use imp::{get_text, set_text};

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// 剪贴板是**全局唯一的系统资源**，两个测试并行会互相覆盖/清空。
    /// 用一把锁串起来，否则 write_then_read_roundtrip 会偶发失败（实测出现过一次）。
    static CLIP_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn write_then_read_roundtrip() {
        let _guard = CLIP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // 无桌面会话（服务上下文）时可能打不开剪贴板：允许失败，但不能 panic
        let probe = "aerlyn-clipboard-probe";
        match set_text(probe) {
            Ok(()) => {
                let got = get_text().unwrap_or_default();
                assert!(got.contains(probe), "读回的文本应包含写入内容，实际 {got:?}");
            }
            Err(e) => assert!(!e.is_empty()),
        }
    }

    #[test]
    fn empty_write_is_allowed() {
        let _guard = CLIP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        match set_text("") {
            Ok(()) => {
                let _ = get_text();
            }
            Err(e) => assert!(!e.is_empty()),
        }
    }
}

/// 剪贴板变化监听（Windows）。与会话级的按钮无关：上游都不让用户按按钮，
/// 系统在内容变化时发 `WM_CLIPBOARDUPDATE`，收到就同步一次。
#[cfg(windows)]
pub use watch::Watcher;

#[cfg(windows)]
mod watch {
    use std::sync::mpsc::{channel, Receiver, Sender};
    use std::sync::{Mutex, OnceLock};

    use windows::core::w;
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::DataExchange::AddClipboardFormatListener;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, RegisterClassW,
        TranslateMessage, HWND_MESSAGE, MSG, WINDOW_EX_STYLE, WM_CLIPBOARDUPDATE, WNDCLASSW,
        WS_OVERLAPPED,
    };

    static SINK: OnceLock<Mutex<Option<Sender<()>>>> = OnceLock::new();

    fn sink() -> &'static Mutex<Option<Sender<()>>> {
        SINK.get_or_init(|| Mutex::new(None))
    }

    /// 合并多次通知，调用方每次取一次布尔量即可。
    pub struct Watcher {
        rx: Receiver<()>,
    }

    impl Watcher {
        pub fn start() -> Option<Self> {
            let (tx, rx) = channel();
            *sink().lock().ok()? = Some(tx);
            std::thread::Builder::new()
                .name("ui-clip-watch".into())
                .spawn(run)
                .ok()?;
            Some(Self { rx })
        }

        pub fn changed(&self) -> bool {
            let mut any = false;
            while self.rx.try_recv().is_ok() {
                any = true;
            }
            any
        }
    }

    fn run() {
        unsafe {
            let class = w!("opsdesk-ui-clip-watch");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                lpszClassName: class,
                ..Default::default()
            };
            if RegisterClassW(&wc) == 0 {
                return;
            }
            let Ok(hwnd) = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                w!("opsdesk-ui-clip-watch"),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            ) else {
                return;
            };
            if AddClipboardFormatListener(hwnd).is_err() {
                return;
            }
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        if msg == WM_CLIPBOARDUPDATE {
            if let Ok(mut guard) = sink().lock() {
                if let Some(tx) = guard.as_ref() {
                    let _ = tx.send(());
                }
            }
        }
        unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
    }
}

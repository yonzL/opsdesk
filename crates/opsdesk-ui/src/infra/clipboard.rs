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

    /// 系统剪贴板的修改计数。写一次加一；别的程序写也会加一。
    #[cfg(windows)]
    fn clipboard_sequence() -> u32 {
        unsafe { windows::Win32::System::DataExchange::GetClipboardSequenceNumber() }
    }

    #[cfg(not(windows))]
    fn clipboard_sequence() -> u32 {
        0
    }

    /// 写进去再读回来。
    ///
    /// 剪贴板是进程外的共享资源：本机开着剪贴板管理器、IDE 的“复制即格式化”、
    /// 别的测试进程都可能在我们写完之后再改一次。所以内容对不上时看序列号——
    /// 序列号被别的进程推动过就是环境竞争，不是读写坏了；没人动还读不回来才算失败。
    #[test]
    fn write_then_read_roundtrip() {
        let _guard = CLIP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // 无桌面会话（服务上下文）时可能打不开剪贴板：允许失败，但不能 panic
        let probe = format!("aerlyn-clipboard-probe-{}", std::process::id());
        match set_text(&probe) {
            Ok(()) => {
                let after_write = clipboard_sequence();
                let mut could_not_open = 0;
                for _ in 0..20 {
                    match get_text() {
                        Ok(got) if got.contains(&probe) => return,
                        Ok(_) => {}
                        Err(_) => could_not_open += 1,
                    }
                    std::thread::sleep(std::time::Duration::from_millis(25));
                }
                // 读的时候剪贴板一直被别的程序占着，同样是环境问题。
                assert!(
                    could_not_open < 20,
                    "剪贴板 500 ms 内一次都没打开过"
                );
                assert_ne!(
                    clipboard_sequence(),
                    after_write,
                    "写入成功但 500 ms 内读不回自己的内容，且剪贴板序列号没变——这是真失败"
                );
                eprintln!("跳过断言：写入后剪贴板被其它进程改写（序列号已前进）");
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
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::mpsc::{channel, Receiver, Sender};
    use std::sync::{Arc, Mutex, OnceLock};

    use windows::core::w;
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::DataExchange::AddClipboardFormatListener;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, RegisterClassW,
        TranslateMessage, HWND_MESSAGE, MSG, WINDOW_EX_STYLE, WM_CLIPBOARDUPDATE, WNDCLASSW,
        WS_OVERLAPPED,
    };

    /// 所有会话的 watcher：`(id, tx, active)`。只有 active 的那一路收到通知。
    static REGISTRY: OnceLock<Mutex<Vec<(u64, Sender<()>, Arc<AtomicBool>)>>> = OnceLock::new();
    fn registry() -> &'static Mutex<Vec<(u64, Sender<()>, Arc<AtomicBool>)>> {
        REGISTRY.get_or_init(|| Mutex::new(Vec::new()))
    }
    static NEXT_ID: AtomicU64 = AtomicU64::new(1);
    /// 监听线程只能起一次：`RegisterClassW` 是进程级，第二次必然失败。
    static STARTED: OnceLock<()> = OnceLock::new();

    /// 合并多次通知，调用方每次取一次布尔量即可。
    pub struct Watcher {
        id: u64,
        rx: Receiver<()>,
        /// 这个会话窗当前是不是前台：失焦后不再收通知。
        active: Arc<AtomicBool>,
    }

    impl Watcher {
        pub fn start() -> Option<Self> {
            let (tx, rx) = channel();
            let active = Arc::new(AtomicBool::new(false));
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            registry().lock().ok()?.push((id, tx, active.clone()));
            STARTED.get_or_init(|| {
                let _ = std::thread::Builder::new()
                    .name("ui-clip-watch".into())
                    .spawn(run);
            });
            Some(Self { id, rx, active })
        }

        /// 会话窗获得/失去前台时调用；失焦就不再同步剪贴板。
        pub fn set_active(&self, on: bool) {
            self.active.store(on, Ordering::Relaxed);
        }

        pub fn changed(&self) -> bool {
            let mut any = false;
            while self.rx.try_recv().is_ok() {
                any = true;
            }
            any
        }
    }

    impl Drop for Watcher {
        fn drop(&mut self) {
            if let Ok(mut reg) = registry().lock() {
                reg.retain(|(id, _, _)| *id != self.id);
            }
        }
    }

    /// 把通知送给当前激活的 watcher。
    ///
    /// 纯函数：只看传入表，不碰全局，方便单测。锁在 watcher 线程里拿，
    /// 临界区只有几次 clone/send。
    fn notify_active(entries: &[(u64, Sender<()>, Arc<AtomicBool>)]) {
        for (_, tx, active) in entries {
            if active.load(Ordering::Relaxed) {
                let _ = tx.send(());
            }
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
            if let Ok(reg) = registry().lock() {
                notify_active(&reg);
            }
        }
        unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
    }

    #[cfg(test)]
    mod tests {
        use super::notify_active;
        use std::sync::atomic::AtomicBool;
        use std::sync::Arc;

        #[test]
        fn only_the_active_watcher_is_notified() {
            let (a_tx, a_rx) = std::sync::mpsc::channel();
            let (b_tx, b_rx) = std::sync::mpsc::channel();
            let entries = vec![
                (1, a_tx, Arc::new(AtomicBool::new(false))),
                (2, b_tx, Arc::new(AtomicBool::new(true))),
            ];
            notify_active(&entries);
            assert!(b_rx.try_recv().is_ok(), "前台会话应当收到通知");
            assert!(a_rx.try_recv().is_err(), "失焦的会话不该收到剪贴板通知");
        }
    }
}

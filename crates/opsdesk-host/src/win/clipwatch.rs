//! 剪贴板变化通知：`AddClipboardFormatListener` + 一个消息专用窗口。
//!
//! 上游（RustDesk 的 `hbb_common`、FreeRDP 的 cliprdr）都不靠用户按按钮：
//! 系统在剪贴板内容变化时发 `WM_CLIPBOARDUPDATE`，收到就同步一次。这里只负责
//! 把那条通知变成一个"变了"的布尔量，读内容与去重由调用方决定。
//!
//! 线程模型：监听窗口跑在独立线程的消息循环里，通知通过 `std::sync::mpsc`
//! 交给调用方。窗口是 `HWND_MESSAGE`（没有可见界面、不进任务栏），所以服务
//! 在 Session 1 里跑也能收到——剪贴板是每会话的资源，监听者必须在该会话里。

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

/// 监听窗口的线程把通知发到这里。窗口过程是自由函数，拿不到闭包捕获，
/// 所以用进程级的一格槽位——每个进程只有一个监听线程。
static SINK: OnceLock<Mutex<Option<Sender<()>>>> = OnceLock::new();

fn sink() -> &'static Mutex<Option<Sender<()>>> {
    SINK.get_or_init(|| Mutex::new(None))
}

/// 剪贴板监听。`changed()` 会合并多次通知，调用方取一次就够。
pub struct Watcher {
    rx: Receiver<()>,
}

impl Watcher {
    /// 起一个监听线程。窗口建不出来时返回 `None`（调用方退化成轮询或不同步）。
    pub fn start() -> Option<Self> {
        let (tx, rx) = channel();
        *sink().lock().ok()? = Some(tx);
        std::thread::Builder::new()
            .name("clip-watch".into())
            .spawn(run)
            .ok()?;
        Some(Self { rx })
    }

    /// 自上次调用以来有没有变化。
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
        let class = w!("opsdesk-clip-watch");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            lpszClassName: class,
            ..Default::default()
        };
        // 同一个类名重复注册会失败，但那说明已经有监听了，继续建窗口也没意义。
        if RegisterClassW(&wc) == 0 {
            return;
        }
        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            w!("opsdesk-clip-watch"),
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

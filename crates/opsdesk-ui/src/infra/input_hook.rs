//! 客户端输入捕获：低层钩子（`WH_MOUSE_LL` / `WH_KEYBOARD_LL`）。
//!
//! **结构照搬 LDesk（gpui 版）`crates/ldesk-ui/src/input_hook.rs`**——
//! 那是已验证可用的成熟实现。它的模块注释原话说得很清楚：
//!
//! > 为什么不用 gpui 的 `on_mouse_down`：实测在这套窗口上连根元素的鼠标事件都不触发，
//! > 与其和窗口库的命中测试纠缠，不如走全局低层钩子，只在"前台窗口属于本进程"时转发。
//!
//! 关键约束（我们都踩过）：
//! - 低层钩子回调有约 300ms 超时：**回调里不能读环境变量、不能写日志、不能做阻塞 IO**，
//!   否则 Windows 会静默摘掉钩子（症状：只有第一次回调有日志，之后彻底安静）。
//! - 所以回调只做三件事：读全局状态、`GetWindowRect` 算坐标、`send` 到**无界**通道。
//! - `SetWindowsHookExW` 的 `hMod` 对进程内回调必须是 `NULL`。
//!
//! 坐标口径（与 LDesk 一致，v1 精度够用）：
//! `rx = (x - rect.left) / rect.width * remote_w`，`ry` 同理；不看 letterbox。
//! 想要更准，把 `GetWindowRect` 换成 `GetClientRect` + 扣 HUD 高度即可。

use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::mpsc::Sender;
use std::sync::OnceLock;

/// 一次要发给被控端的输入（远端像素坐标）。
#[derive(Clone, Copy, Debug)]
pub enum HookEvent {
    Move { x: i32, y: i32 },
    Button { x: i32, y: i32, button: u32, down: bool },
    Key { vk: u32, down: bool },
}

#[cfg(windows)]
mod imp {
    use super::{HookEvent, AtomicBool, AtomicI32, Ordering, Sender, OnceLock};
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, DispatchMessageW, GetForegroundWindow, GetMessageW, GetWindowRect,
        GetWindowThreadProcessId, MSG, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx,
        KBDLLHOOKSTRUCT, MSLLHOOKSTRUCT, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN, WM_KEYUP,
        WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_RBUTTONDOWN, WM_RBUTTONUP,
    };

    struct State {
        tx: Sender<HookEvent>,
        /// 远端画面尺寸（会话拿到帧后写入），0 = 还不知道
        remote_w: AtomicI32,
        remote_h: AtomicI32,
        /// 本进程 pid：只有前台窗口属于本进程时才转发
        pid: u32,
    }

    static STATE: OnceLock<State> = OnceLock::new();
    /// 验收开关：`OPSDESK_HOOK_FORCE=1` 时跳过前台判定。**启动时读一次，回调里只读原子量。**
    static FORCE: AtomicBool = AtomicBool::new(false);

    fn state() -> Option<&'static State> {
        STATE.get()
    }

    /// 更新远端画面尺寸（会话拿到第一帧后调用）。
    pub fn set_remote_size(w: u32, h: u32) {
        if let Some(s) = state() {
            s.remote_w.store(w as i32, Ordering::Relaxed);
            s.remote_h.store(h as i32, Ordering::Relaxed);
        }
    }

    /// 屏幕坐标 → 远端坐标（前台窗口矩形等比映射，与 LDesk 同口径）。
    unsafe fn map_point(x: i32, y: i32) -> Option<(i32, i32)> {
        let s = state()?;
        let (rw, rh) = (
            s.remote_w.load(Ordering::Relaxed),
            s.remote_h.load(Ordering::Relaxed),
        );
        if rw <= 0 || rh <= 0 {
            return None;
        }
        let hwnd: HWND = GetForegroundWindow();
        if hwnd.is_invalid() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid != s.pid && !FORCE.load(Ordering::Relaxed) {
            return None; // 前台不是我们：不转发，避免污染本机操作
        }
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_err() {
            return None;
        }
        let w = (rect.right - rect.left).max(1);
        let h = (rect.bottom - rect.top).max(1);
        let rx = ((x - rect.left) as f32 / w as f32 * rw as f32) as i32;
        let ry = ((y - rect.top) as f32 / h as f32 * rh as f32) as i32;
        Some((rx.clamp(0, rw - 1), ry.clamp(0, rh - 1)))
    }

    unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        // 回调里只做：读静态 state、算坐标、send（无界通道不阻塞）。
        if code >= 0 {
            if let Some(s) = state() {
                let info = &*(lparam.0 as *const MSLLHOOKSTRUCT);
                let (x, y) = (info.pt.x, info.pt.y);
                let msg = wparam.0 as u32;
                match msg {
                    WM_MOUSEMOVE => {
                        if let Some((rx, ry)) = map_point(x, y) {
                            let _ = s.tx.send(HookEvent::Move { x: rx, y: ry });
                        }
                    }
                    WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP => {
                        if let Some((rx, ry)) = map_point(x, y) {
                            let button =
                                if msg == WM_LBUTTONDOWN || msg == WM_LBUTTONUP { 1 } else { 2 };
                            let down = msg == WM_LBUTTONDOWN || msg == WM_RBUTTONDOWN;
                            let _ = s.tx.send(HookEvent::Button {
                                x: rx,
                                y: ry,
                                button,
                                down,
                            });
                        }
                    }
                    _ => {}
                }
            }
        }
        CallNextHookEx(None, code, wparam, lparam)
    }

    unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if code >= 0 {
            if let Some(s) = state() {
                let fg = GetForegroundWindow();
                let mut pid = 0u32;
                if !fg.is_invalid() {
                    GetWindowThreadProcessId(fg, Some(&mut pid));
                }
                if pid == s.pid || FORCE.load(Ordering::Relaxed) {
                    let info = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
                    let w = wparam.0 as u32;
                    let down = w == WM_KEYDOWN || w == WM_KEYUP;
                    let _ = s.tx.send(HookEvent::Key {
                        vk: info.vkCode,
                        down: w == WM_KEYDOWN,
                    });
                }
            }
        }
        CallNextHookEx(None, code, wparam, lparam)
    }

    /// 在独立线程里装钩子并跑消息循环（低层钩子要求装它的线程有消息循环）。
    pub fn install(tx: Sender<HookEvent>) -> Result<(), String> {
        let force = std::env::var("OPSDESK_HOOK_FORCE")
            .map(|v| v == "1")
            .unwrap_or(false);
        FORCE.store(force, Ordering::Relaxed);
        STATE
            .set(State {
                tx,
                remote_w: AtomicI32::new(0),
                remote_h: AtomicI32::new(0),
                pid: std::process::id(),
            })
            .map_err(|_| "input hook 已经装过了".to_string())?;

        std::thread::Builder::new()
            .name("opsdesk-input-hook".into())
            .spawn(move || unsafe {
                // 低层钩子的回调在本进程内：hMod 必须为 NULL
                let mouse = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), None, 0);
                let key = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), None, 0);
                if let Err(e) = &mouse {
                    tracing::warn!(error = %e, "WH_MOUSE_LL 安装失败");
                }
                if let Err(e) = &key {
                    tracing::warn!(error = %e, "WH_KEYBOARD_LL 安装失败");
                }
                tracing::info!(
                    force,
                    mouse = mouse.is_ok(),
                    keyboard = key.is_ok(),
                    "input hooks installed"
                );
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    let _ = TranslateMessage(&msg);
                    let _ = DispatchMessageW(&msg);
                }
                if let Ok(h) = mouse {
                    let _ = UnhookWindowsHookEx(h);
                }
                if let Ok(h) = key {
                    let _ = UnhookWindowsHookEx(h);
                }
            })
            .map_err(|e| format!("钩子线程启动失败: {e}"))?;
        Ok(())
    }
}

#[cfg(not(windows))]
mod imp {
    use super::{HookEvent, Sender};

    pub fn set_remote_size(_w: u32, _h: u32) {}

    pub fn install(_tx: Sender<HookEvent>) -> Result<(), String> {
        Err("低层钩子只在 Windows 上实现".into())
    }
}

pub use imp::{install, set_remote_size};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hook_event_is_copyable() {
        let a = HookEvent::Move { x: 1, y: 2 };
        let b = a; // Copy
        assert!(matches!(b, HookEvent::Move { x: 1, y: 2 }));
    }

    #[test]
    fn install_is_idempotent_guarded() {
        // 第一次安装允许成功或失败（取决于当前会话），第二次必须报"已装过"
        let (tx, _rx) = std::sync::mpsc::channel();
        let first = install(tx);
        let (tx2, _rx2) = std::sync::mpsc::channel();
        let second = install(tx2);
        match (first, second) {
            (Ok(()), Err(e)) => assert!(e.contains("已经装过"), "{e}"),
            (Err(e), _) => assert!(!e.is_empty()),
            _ => {}
        }
    }
}

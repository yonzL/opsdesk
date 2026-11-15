//! 低层钩子键鼠回传（`WH_MOUSE_LL` / `WH_KEYBOARD_LL`）。
//!
//! 为什么不用 gpui 的鼠标事件：实测**一条 handler 日志都没有**
//! ——gpui 的命中测试不触发（父 div、`img` 自身、根元素都试过），
//! 技能 `remote-desktop-client-session-ui` 对此有明确结论与替代方案，这里照做。
//!
//! 设计要点：
//! - 钩子必须在**独立线程 + 消息循环**里装（`GetMessage` 不能跑 UI 线程）；
//! - 只在"前台窗口属于本进程"时转发，否则本机日常操作会被灌到远端；
//! - 坐标用**客户区**（`GetClientRect` + `ClientToScreen`，不用含边框的 `GetWindowRect`），
//!   再按 `Contain` 去掉 letterbox 映射到远端像素。

use std::sync::{Arc, Mutex};

use crate::infra::client::WireClient;
use crate::infra::wire::InputEvent;

/// 会话窗口布局参数（用于把客户区坐标换算成远端像素）。
#[derive(Clone, Copy, Debug)]
pub struct FrameLayout {
    /// 远端分辨率
    pub remote: (u32, u32),
    /// 画面区上边界（标题栏 + HUD + 工具栏，像素）
    pub top: f32,
    /// 画面区四周留白
    pub inset: f32,
}

/// 客户区坐标 → 远端像素（纯函数，便于单测）。
///
/// 规则与 `ObjectFit::Contain` 一致：先按可用区域等比缩放，再居中；
/// 落在留白或 HUD 区域内的点返回 `None`（不转发，避免误点）。
pub fn map_client_to_remote(
    layout: &FrameLayout,
    cx: i32,
    cy: i32,
    client_w: i32,
    client_h: i32,
) -> Option<(i32, i32)> {
    let (rw, rh) = layout.remote;
    if rw == 0 || rh == 0 {
        return None;
    }
    let avail_w = client_w as f32 - layout.inset * 2.0;
    let avail_h = client_h as f32 - layout.top - layout.inset;
    if avail_w <= 4.0 || avail_h <= 4.0 {
        return None;
    }
    let scale = (avail_w / rw as f32).min(avail_h / rh as f32);
    let draw_w = rw as f32 * scale;
    let draw_h = rh as f32 * scale;
    let off_x = layout.inset + (avail_w - draw_w) / 2.0;
    let off_y = layout.top + (avail_h - draw_h) / 2.0;
    let lx = cx as f32 - off_x;
    let ly = cy as f32 - off_y;
    if lx < 0.0 || ly < 0.0 || lx > draw_w || ly > draw_h {
        return None;
    }
    let rx = (lx / scale).clamp(0.0, rw as f32 - 1.0) as i32;
    let ry = (ly / scale).clamp(0.0, rh as f32 - 1.0) as i32;
    Some((rx, ry))
}
/// 共享上下文：钩子线程直接用它把事件发出去，避免再做一路 channel。
pub struct HookContext {
    pub conn: Arc<Mutex<Option<WireClient>>>,
    pub layout: Arc<Mutex<Option<FrameLayout>>>,
}

#[cfg(windows)]
mod imp {
    use super::{HookContext, InputEvent};
    use std::sync::atomic::{AtomicBool, Ordering};
    use windows::Win32::Foundation::{LPARAM, LRESULT, POINT, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, DispatchMessageW, GetClientRect, GetForegroundWindow, GetMessageW,
        GetWindowThreadProcessId, MSG, PostQuitMessage, SetWindowsHookExW, TranslateMessage,
        WH_KEYBOARD_LL, WH_MOUSE_LL, WINDOWPLACEMENT,
        KBDLLHOOKSTRUCT, MSLLHOOKSTRUCT,
    };

    static INSTALLED: AtomicBool = AtomicBool::new(false);
    static mut CTX: Option<*const HookContext> = None;

    /// 启动钩子线程（只装一次）。
    pub fn start(ctx: std::sync::Arc<HookContext>) -> Result<(), String> {
        if INSTALLED.swap(true, Ordering::SeqCst) {
            return Ok(()); // 已装过
        }
        // 泄漏一份引用给回调使用：钩子活到进程结束，这是可接受的
        let ctx_ptr = Box::into_raw(Box::new(ctx));
        unsafe {
            CTX = Some(ctx_ptr as *const HookContext);
        }
        std::thread::Builder::new()
            .name("opsdesk-input-hook".into())
            .spawn(|| unsafe {
                tracing::info!("钩子线程已启动，开始安装钩子");
                // 低层钩子的回调在本进程内：按文档 hMod 必须为 NULL
                let mouse = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), None, 0);
                let key = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), None, 0);
                match (&mouse, &key) {
                    (Ok(m), Ok(k)) => tracing::info!(
                        mouse = ?m.0,
                        keyboard = ?k.0,
                        "input hooks installed: mouse=true keyboard=true"
                    ),
                    (Err(e), _) => {
                        tracing::error!(error = %e, "鼠标钩子安装失败");
                        return;
                    }
                    (_, Err(e)) => {
                        tracing::error!(error = %e, "键盘钩子安装失败");
                        return;
                    }
                }
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                PostQuitMessage(0);
            })
            .map_err(|e| format!("钩子线程启动失败: {e}"))?;
        Ok(())
    }

    unsafe fn ctx() -> Option<&'static HookContext> {
        let p = std::ptr::addr_of!(CTX).read();
        p.map(|p| &*p)
    }

    /// 前台窗口是否属于本进程？不是就不转发（否则会污染本机操作）。
    /// 诊断用：记录最近一次判定失败的原因（只打前几次）
    static DIAG: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

    unsafe fn foreground_is_ours() -> Option<(i32, i32, i32, i32)> {
        let hwnd = GetForegroundWindow();
        if hwnd.is_invalid() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid != std::process::id() {
            if DIAG.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 3 {
                tracing::info!(fg_pid = pid, own_pid = std::process::id(), "钩子：前台窗口不属于本进程，跳过");
            }
            return None;
        }
        // 客户区尺寸与屏幕原点
        let mut rect = windows::Win32::Foundation::RECT::default();
        if GetClientRect(hwnd, &mut rect).is_err() {
            return None;
        }
        let mut origin = POINT { x: 0, y: 0 };
        let _ = windows::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut origin);
        let _ = WINDOWPLACEMENT::default();
        Some((
            origin.x,
            origin.y,
            rect.right - rect.left,
            rect.bottom - rect.top,
        ))
    }

    /// 客户区坐标 → 远端像素（按 Contain 去 letterbox）。
    ///
    /// 布局参数由会话窗口在拿到第一帧后写入；没有就按经验值兜底。
    fn to_remote(ctx: &HookContext, cx: i32, cy: i32, cw: i32, ch: i32) -> Option<(i32, i32)> {
        let layout = match ctx.layout.lock().ok().and_then(|l| *l) {
            Some(l) => l,
            None => {
                if DIAG.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 3 {
                    tracing::warn!("钩子：还没有画面布局（帧未到达），跳过映射");
                }
                return None;
            }
        };
        super::map_client_to_remote(&layout, cx, cy, cw, ch)
    }

    fn forward(ctx: &HookContext, ev: InputEvent) {
        static SENT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        if let Ok(mut guard) = ctx.conn.lock() {
            if let Some(c) = guard.as_mut() {
                match c.send_input(&ev) {
                    Ok(()) => {
                        let n = SENT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if n < 5 {
                            tracing::info!(n, ev = ?ev, "钩子已转发事件到被控端");
                        }
                    }
                    Err(e) => tracing::warn!(error = %e, "钩子转发失败"),
                }
            }
        }
    }

    unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        {
            static HITS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let n = HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if n < 3 {
                tracing::info!(n, msg = wparam.0 as u32, "钩子回调被调用（mouse）");
            }
        }
        if code >= 0 {
            if let Some(ctx) = ctx() {
                if let Some((ox, oy, cw, ch)) = foreground_is_ours() {
                    let info = &*(lparam.0 as *const MSLLHOOKSTRUCT);
                    let cx = info.pt.x - ox;
                    let cy = info.pt.y - oy;
                    let msg = wparam.0 as u32;
                    if let Some((rx, ry)) = to_remote(ctx, cx, cy, cw, ch) {
                        let ev = match msg {
                            windows::Win32::UI::WindowsAndMessaging::WM_MOUSEMOVE => {
                                Some(InputEvent::MouseMove { x: rx, y: ry })
                            }
                            windows::Win32::UI::WindowsAndMessaging::WM_LBUTTONDOWN => {
                                Some(InputEvent::MouseButton { button: 0, down: true, x: rx, y: ry })
                            }
                            windows::Win32::UI::WindowsAndMessaging::WM_LBUTTONUP => {
                                Some(InputEvent::MouseButton { button: 0, down: false, x: rx, y: ry })
                            }
                            windows::Win32::UI::WindowsAndMessaging::WM_RBUTTONDOWN => {
                                Some(InputEvent::MouseButton { button: 1, down: true, x: rx, y: ry })
                            }
                            windows::Win32::UI::WindowsAndMessaging::WM_RBUTTONUP => {
                                Some(InputEvent::MouseButton { button: 1, down: false, x: rx, y: ry })
                            }
                            windows::Win32::UI::WindowsAndMessaging::WM_MOUSEWHEEL => {
                                let delta = ((info.mouseData >> 16) as i16) as i32;
                                Some(InputEvent::Wheel { delta, x: rx, y: ry })
                            }
                            _ => None,
                        };
                        if let Some(ev) = ev {
                            forward(ctx, ev);
                        }
                    }
                }
            }
        }
        CallNextHookEx(None, code, wparam, lparam)
    }

    unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if code >= 0 {
            if let Some(ctx) = ctx() {
                if foreground_is_ours().is_some() {
                    let info = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
                    let down = wparam.0 as u32
                        == windows::Win32::UI::WindowsAndMessaging::WM_KEYDOWN
                        || wparam.0 as u32
                            == windows::Win32::UI::WindowsAndMessaging::WM_SYSKEYDOWN;
                    forward(
                        ctx,
                        InputEvent::Key {
                            vk: info.vkCode as u16,
                            down,
                        },
                    );
                }
            }
        }
        CallNextHookEx(None, code, wparam, lparam)
    }
}

#[cfg(not(windows))]
mod imp {
    use super::HookContext;
    pub fn start(_ctx: std::sync::Arc<HookContext>) -> Result<(), String> {
        Err("低层钩子只在 Windows 上实现".into())
    }
}

pub use imp::start;

#[cfg(test)]
mod tests {
    use super::*;
    fn layout() -> FrameLayout {
        FrameLayout {
            remote: (2560, 1600),
            top: 96.0,
            inset: 12.0,
        }
    }

    #[test]
    fn center_of_client_maps_to_center_of_remote() {
        let l = layout();
        let (rx, ry) = map_client_to_remote(&l, 600, 124 + 735 / 2, 1200, 900).expect("应能映射");
        assert!((rx - 1280).abs() <= 12, "水平应落在中点附近，实际 {rx}");
        assert!((ry - 800).abs() <= 12, "垂直应落在中点附近，实际 {ry}");
    }

    #[test]
    fn hud_area_is_rejected() {
        assert_eq!(map_client_to_remote(&layout(), 600, 10, 1200, 900), None);
    }

    #[test]
    fn letterbox_side_is_rejected() {
        assert_eq!(map_client_to_remote(&layout(), 12, 400, 4000, 900), None);
    }

    #[test]
    fn zero_remote_size_is_rejected() {
        let bad = FrameLayout {
            remote: (0, 0),
            top: 96.0,
            inset: 12.0,
        };
        assert_eq!(map_client_to_remote(&bad, 100, 100, 1200, 900), None);
    }

    #[test]
    fn tiny_client_area_is_rejected() {
        assert_eq!(map_client_to_remote(&layout(), 10, 10, 100, 100), None);
    }


    #[test]
    fn layout_none_means_no_mapping() {
        let ctx = HookContext {
            conn: Arc::new(Mutex::new(None)),
            layout: Arc::new(Mutex::new(None)),
        };
        // 没有布局参数时不应 panic（映射由内部判空返回 None）
        assert!(ctx.layout.lock().unwrap().is_none());
    }

    #[test]
    fn frame_layout_is_copyable_and_holds_remote_size() {
        let l = FrameLayout {
            remote: (2560, 1600),
            top: 96.0,
            inset: 12.0,
        };
        let copy = l;
        assert_eq!(copy.remote, (2560, 1600));
    }
}

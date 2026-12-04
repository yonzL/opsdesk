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
        /// **自己会话窗口里"画面区"的屏幕矩形**（x, y, w, h）。
        ///
        /// 为什么不用 `GetForegroundWindow`：自动化/切窗口时前台不是我们的窗口，
        /// 那样算出来的坐标毫无意义（我们曾在第 51 轮因此得到假绿的"精度已通"）。
        /// 基准永远是自己的画面区，`w == 0` 表示还没测到。
        frame_x: AtomicI32,
        frame_y: AtomicI32,
        frame_w: AtomicI32,
        frame_h: AtomicI32,
        /// 本进程 pid：控制模式/前台判定用
        pid: u32,
        /// 最近一次成功映射的输入/中间量（回调里只写原子量，session 定期读出打印）
        last_pt_x: AtomicI32,
        last_pt_y: AtomicI32,
        last_frame_x: AtomicI32,
        last_frame_w: AtomicI32,
        last_rx: AtomicI32,
        last_ry: AtomicI32,
    }

    static STATE: OnceLock<State> = OnceLock::new();

    /// 当前“活动会话”：键盘只转给它。UI 线程在窗口激活状态变化时登记/注销，
    /// 回调本身只往无界通道里塞，不碰这把锁。
    static ACTIVE: std::sync::Mutex<Option<(u64, Sender<HookEvent>)>> = std::sync::Mutex::new(None);

    /// map_point 的分类计数：回调里只自增，session 侧定期读取打印。
    /// 这样既能定位"为什么不转发"，又不会在回调里写日志（会摘钩子）。
    pub struct HookStats {
        pub calls: u32,
        pub no_state: u32,
        pub no_remote: u32,
        pub no_frame: u32,
        pub fg_rejected: u32,
        pub geom_rejected: u32,
        pub sent: u32,
        /// 最近一次映射：输入 (pt_x, pt_y) 与基准 (frame_x, frame_w) 与输出 (rx, ry)
        pub last_pt_x: i32,
        pub last_pt_y: i32,
        pub last_frame_x: i32,
        pub last_frame_w: i32,
        pub last_rx: i32,
        pub last_ry: i32,
    }

    static C_CALLS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    static C_NO_REMOTE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    static C_NO_FRAME: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    static C_FG: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    static C_GEOM: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    static C_SENT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

    /// 读取并清零计数（session 定期调用）。
    pub fn take_stats() -> HookStats {
        let f = |a: &std::sync::atomic::AtomicU32| a.swap(0, Ordering::Relaxed);
        HookStats {
            calls: f(&C_CALLS),
            no_state: 0,
            no_remote: f(&C_NO_REMOTE),
            no_frame: f(&C_NO_FRAME),
            fg_rejected: f(&C_FG),
            geom_rejected: f(&C_GEOM),
            sent: f(&C_SENT),
            last_pt_x: STATE.get().map(|s| s.last_pt_x.load(Ordering::Relaxed)).unwrap_or(i32::MIN),
            last_pt_y: STATE.get().map(|s| s.last_pt_y.load(Ordering::Relaxed)).unwrap_or(i32::MIN),
            last_frame_x: STATE.get().map(|s| s.last_frame_x.load(Ordering::Relaxed)).unwrap_or(i32::MIN),
            last_frame_w: STATE.get().map(|s| s.last_frame_w.load(Ordering::Relaxed)).unwrap_or(i32::MIN),
            last_rx: STATE.get().map(|s| s.last_rx.load(Ordering::Relaxed)).unwrap_or(i32::MIN),
            last_ry: STATE.get().map(|s| s.last_ry.load(Ordering::Relaxed)).unwrap_or(i32::MIN),
        }
    }
    /// 验收开关：`AERLYN_HOOK_FORCE=1` 时跳过前台判定。**启动时读一次，回调里只读原子量。**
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

    /// 鼠标转发开关：装上钩子后立刻关掉，鼠标改由 gpui 事件转发。
    static MOUSE_OFF: AtomicBool = AtomicBool::new(false);

    /// 关掉钩子的鼠标转发（键盘仍然走钩子）。
    pub fn disable_mouse() {
        MOUSE_OFF.store(true, Ordering::Relaxed);
    }

    /// 更新"自己会话窗口的画面区屏幕矩形"（窗口移动/缩放后要再调）。
    pub fn set_frame_rect(x: i32, y: i32, w: i32, h: i32) {
        // 打前 3 次：确认"画面区屏幕矩形"真的喂进来了（不做这个检查，
        // 坐标恒被 map_point 拒绝时看起来像"钩子没工作"）
        static LOGGED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        if LOGGED.fetch_add(1, Ordering::Relaxed) < 3 {
            tracing::info!(x, y, w, h, "钩子：画面区屏幕矩形已更新");
        }
        if let Some(s) = state() {
            s.frame_x.store(x, Ordering::Relaxed);
            s.frame_y.store(y, Ordering::Relaxed);
            s.frame_w.store(w, Ordering::Relaxed);
            s.frame_h.store(h, Ordering::Relaxed);
        }
    }

    /// 屏幕坐标 → 远端坐标（前台窗口矩形等比映射，与 LDesk 同口径）。
    unsafe fn map_point(x: i32, y: i32) -> Option<(i32, i32)> {
        C_CALLS.fetch_add(1, Ordering::Relaxed);
        let s = state()?;
        let (rw, rh) = (
            s.remote_w.load(Ordering::Relaxed),
            s.remote_h.load(Ordering::Relaxed),
        );
        if rw <= 0 || rh <= 0 {
            C_NO_REMOTE.fetch_add(1, Ordering::Relaxed);
            return None;
        }
        // 基准：**自己的画面区矩形**（会话窗口每帧更新）
        let (fx, fy, fw, fh) = (
            s.frame_x.load(Ordering::Relaxed),
            s.frame_y.load(Ordering::Relaxed),
            s.frame_w.load(Ordering::Relaxed),
            s.frame_h.load(Ordering::Relaxed),
        );
        // 鼠标改由 gpui 事件转发：钩子拿的是屏幕坐标，要靠"窗口在屏幕上的原点 +
        // 画面矩形"二级换算，一旦原点测量滞后（窗口刚移动/DPI 变化）就会整体偏移，
        // 表现为"点了完全没反应"。gpui 给的是窗口内坐标，换算只有一层。
        if MOUSE_OFF.load(Ordering::Relaxed) {
            return None;
        }
        if fw <= 0 || fh <= 0 {
            C_NO_FRAME.fetch_add(1, Ordering::Relaxed);
            return None; // 还没测到画面区
        }
        // 前台判定：不在本进程窗口上时不转发（避免把本机操作灌到远端）；
        // AERLYN_HOOK_FORCE=1 只跳过这条判定，**不改变基准**。
        if !FORCE.load(Ordering::Relaxed) {
            let hwnd: HWND = GetForegroundWindow();
            if hwnd.is_invalid() {
                return None;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid != s.pid {
                C_FG.fetch_add(1, Ordering::Relaxed);
                return None;
            }
        }
        // 屏幕坐标 → 画面区内坐标 → 与 gpui 事件共用同一套换算
        let mapped = super::super::geom::map_frame_point(
            (x - fx) as f32,
            (y - fy) as f32,
            fw as f32,
            fh as f32,
            (rw as u32, rh as u32),
        );
        match mapped {
            None => {
                C_GEOM.fetch_add(1, Ordering::Relaxed);
            }
            Some((rx, ry)) => {
                C_SENT.fetch_add(1, Ordering::Relaxed);
                // 记录这次映射的全套数字，session 侧打印出来核对（回调里不能写日志）
                s.last_pt_x.store(x, Ordering::Relaxed);
                s.last_pt_y.store(y, Ordering::Relaxed);
                s.last_frame_x.store(fx, Ordering::Relaxed);
                s.last_frame_w.store(fw, Ordering::Relaxed);
                s.last_rx.store(rx, Ordering::Relaxed);
                s.last_ry.store(ry, Ordering::Relaxed);
            }
        }
        mapped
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

    /// 会话窗变成前台时调用：之后的键盘事件转给这个会话。
    ///
    /// 同一时刻只有一个活动会话（窗口是互斥的前台）；后登记的覆盖前者。
    pub fn set_active(id: u64, tx: Sender<HookEvent>) {
        if let Ok(mut active) = ACTIVE.lock() {
            if active.as_ref().map(|(cur, _)| *cur) != Some(id) {
                *active = Some((id, tx));
            }
        }
    }

    /// 会话窗失去前台 / 关闭时调用；只有自己当前是活动者才清。
    pub fn clear_active(id: u64) {
        if let Ok(mut active) = ACTIVE.lock() {
            if active.as_ref().map(|(cur, _)| *cur) == Some(id) {
                *active = None;
            }
        }
    }

    /// 当前活动会话 id（调试/测试用）。
    pub fn active_id() -> Option<u64> {
        ACTIVE
            .lock()
            .ok()
            .and_then(|active| active.as_ref().map(|(id, _)| *id))
    }

    /// 内部路由：钩子事件先到这里，再转给当前活动会话。
    ///
    /// 放在单独线程是因为回调里不能拿锁（低层钩子 300 ms 超时会被摘）；
    /// 活动会话的登记发生在 UI 线程，频率低、临界区短。
    pub(super) fn spawn_router(rx: std::sync::mpsc::Receiver<HookEvent>) {
        let _ = std::thread::Builder::new()
            .name("aerlyn-input-router".into())
            .spawn(move || {
                while let Ok(ev) = rx.recv() {
                    let sink = ACTIVE
                        .lock()
                        .ok()
                        .and_then(|active| active.as_ref().map(|(_, tx)| tx.clone()));
                    if let Some(tx) = sink {
                        let _ = tx.send(ev);
                    }
                }
            });
    }

    /// 在独立线程里装钩子并跑消息循环（低层钩子要求装它的线程有消息循环）。
    ///
    /// 进程内只装一次：重复调用直接返回 `Ok`（会话数量不限，靠活动会话路由）。
    pub fn install() -> Result<(), String> {
        if STATE.get().is_some() {
            return Ok(());
        }
        let force = std::env::var("AERLYN_HOOK_FORCE")
            .map(|v| v == "1")
            .unwrap_or(false);
        FORCE.store(force, Ordering::Relaxed);
        let (tx, rx) = std::sync::mpsc::channel();
        STATE
            .set(State {
                tx,
                remote_w: AtomicI32::new(0),
                remote_h: AtomicI32::new(0),
                frame_x: AtomicI32::new(0),
                frame_y: AtomicI32::new(0),
                frame_w: AtomicI32::new(0),
                frame_h: AtomicI32::new(0),
                pid: std::process::id(),
                last_pt_x: AtomicI32::new(i32::MIN),
                last_pt_y: AtomicI32::new(i32::MIN),
                last_frame_x: AtomicI32::new(i32::MIN),
                last_frame_w: AtomicI32::new(i32::MIN),
                last_rx: AtomicI32::new(i32::MIN),
                last_ry: AtomicI32::new(i32::MIN),
            })
            .map_err(|_| "input hook 已经装过了".to_string())?;
        spawn_router(rx);

        std::thread::Builder::new()
            .name("aerlyn-input-hook".into())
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
    pub fn set_frame_rect(_x: i32, _y: i32, _w: i32, _h: i32) {}
    pub fn disable_mouse() {}
    pub fn set_active(_id: u64, _tx: Sender<HookEvent>) {}
    pub fn clear_active(_id: u64) {}
    pub fn active_id() -> Option<u64> {
        None
    }

    pub fn install() -> Result<(), String> {
        Err("低层钩子只在 Windows 上实现".into())
    }
}

pub use imp::{active_id, clear_active, disable_mouse, install, set_active, set_frame_rect, set_remote_size};
#[cfg(windows)]
pub use imp::{take_stats, HookStats};

#[cfg(test)]
mod tests {
    use super::*;

    /// `ACTIVE` 是进程级状态；两个用例都改它，必须串行。
    static ACTIVE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn hook_event_is_copyable() {
        let a = HookEvent::Move { x: 1, y: 2 };
        let b = a; // Copy
        assert!(matches!(b, HookEvent::Move { x: 1, y: 2 }));
    }

    /// 活动会话的登记/注销语义：后来者替换，别的会话不能清掉当前活动者。
    #[cfg(windows)]
    #[test]
    fn active_session_switches_and_clears_only_itself() {
        let _guard = ACTIVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (tx1, _r1) = std::sync::mpsc::channel();
        let (tx2, _r2) = std::sync::mpsc::channel();
        set_active(101, tx1);
        assert_eq!(active_id(), Some(101));
        set_active(102, tx2);
        assert_eq!(active_id(), Some(102));
        clear_active(101);
        assert_eq!(active_id(), Some(102), "别的会话不能清掉当前活动者");
        clear_active(102);
        assert_eq!(active_id(), None);
    }

    /// 路由：事件只送到活动会话的通道。
    #[cfg(windows)]
    #[test]
    fn router_forwards_only_to_the_active_session() {
        let _guard = ACTIVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (a_tx, a_rx) = std::sync::mpsc::channel();
        let (b_tx, b_rx) = std::sync::mpsc::channel();
        let (evt_tx, evt_rx) = std::sync::mpsc::channel();
        super::imp::spawn_router(evt_rx);
        set_active(201, a_tx);
        evt_tx.send(HookEvent::Key { vk: 65, down: true }).ok();
        assert!(a_rx.recv_timeout(std::time::Duration::from_millis(500)).is_ok());
        set_active(202, b_tx);
        evt_tx.send(HookEvent::Key { vk: 66, down: false }).ok();
        assert!(b_rx.recv_timeout(std::time::Duration::from_millis(500)).is_ok());
        assert!(a_rx.try_recv().is_err(), "切走后不能再收到");
        clear_active(202);
    }
}

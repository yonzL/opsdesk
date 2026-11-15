//! 键鼠注入（Windows `SendInput`）。
//!
//! 只在**控制角色**的会话里被调用；监视角色在被控端入口就被拒（见 `agent.rs`），
//! 这一层不做权限判断——权限判断集中在 `agent`，避免"两处都判、两处不一致"。

use crate::infra::wire::InputEvent;

#[cfg(windows)]
mod imp {
    use super::InputEvent;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYBD_EVENT_FLAGS,
        KEYEVENTF_KEYUP, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
        MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
        MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT,
        MOUSE_EVENT_FLAGS, SendInput,
        VIRTUAL_KEY,
    };

    /// **虚拟屏**的矩形（多显示器时是所有屏的包围盒，原点可能为负）。
    ///
    /// 用 `SM_CXSCREEN/CYSCREEN` 只能拿到主屏，多屏下注入口径必然偏——
    /// 必须配 `MOUSEEVENTF_VIRTUALDESK` 用虚拟屏坐标。
    fn virtual_screen() -> (i32, i32, i32, i32) {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
            SM_YVIRTUALSCREEN,
        };
        unsafe {
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN),
                GetSystemMetrics(SM_CYVIRTUALSCREEN),
            )
        }
    }

    /// 绝对坐标 → 0..=65535 归一化（按虚拟屏）。抽成纯函数以便单测。
    pub fn norm_virtual(
        x: i32,
        y: i32,
        vx: i32,
        vy: i32,
        vw: i32,
        vh: i32,
    ) -> (i32, i32) {
        let vw = vw.max(1);
        let vh = vh.max(1);
        let lx = (x - vx).clamp(0, vw - 1);
        let ly = (y - vy).clamp(0, vh - 1);
        let nx = ((lx as i64 * 65535) / (vw as i64 - 1).max(1)) as i32;
        let ny = ((ly as i64 * 65535) / (vh as i64 - 1).max(1)) as i32;
        (nx.clamp(0, 65535) as i32, ny.clamp(0, 65535) as i32)
    }

    fn abs_xy(x: i32, y: i32) -> (i32, i32) {
        let (vx, vy, vw, vh) = virtual_screen();
        norm_virtual(x, y, vx, vy, vw, vh)
    }

    fn mouse(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32, data: u32) -> INPUT {
        INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx,
                    dy,
                    mouseData: data,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    fn key(vk: u16, down: bool) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(vk),
                    wScan: 0,
                    dwFlags: if down {
                        KEYBD_EVENT_FLAGS(0)
                    } else {
                        KEYEVENTF_KEYUP
                    },
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    pub fn inject(ev: &InputEvent) -> Result<(), String> {
        let input = match ev {
            InputEvent::MouseMove { x, y } => {
                let (nx, ny) = abs_xy(*x, *y);
                mouse(
                    MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                    nx,
                    ny,
                    0,
                )
            }
            InputEvent::MouseButton { button, down, x, y } => {
                let (nx, ny) = abs_xy(*x, *y);
                let flag = match (button, down) {
                    (0, true) => MOUSEEVENTF_LEFTDOWN,
                    (0, false) => MOUSEEVENTF_LEFTUP,
                    (1, true) => MOUSEEVENTF_RIGHTDOWN,
                    (1, false) => MOUSEEVENTF_RIGHTUP,
                    (2, true) => MOUSEEVENTF_MIDDLEDOWN,
                    _ => MOUSEEVENTF_MIDDLEUP,
                };
                mouse(
                    flag | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_MOVE | MOUSEEVENTF_VIRTUALDESK,
                    nx,
                    ny,
                    0,
                )
            }
            InputEvent::Wheel { delta, x, y } => {
                let (nx, ny) = abs_xy(*x, *y);
                mouse(
                    MOUSEEVENTF_WHEEL
                        | MOUSEEVENTF_ABSOLUTE
                        | MOUSEEVENTF_MOVE
                        | MOUSEEVENTF_VIRTUALDESK,
                    nx,
                    ny,
                    *delta as u32,
                )
            }
            InputEvent::Key { vk, down } => key(*vk, *down),
        };
        let sent = unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) };
        if sent == 0 {
            return Err("SendInput 返回 0（桌面会话不可用？）".into());
        }
        Ok(())
    }
}

#[cfg(not(windows))]
mod imp {
    use super::InputEvent;
    pub fn inject(_ev: &InputEvent) -> Result<(), String> {
        Err("键鼠注入只在 Windows 上实现".into())
    }
}

/// 发送 Ctrl+Alt+Del。
///
/// 注意：普通桌面进程无法直接注入 SAS（Windows 安全序列），
/// 真实实现要借助 `SendSAS`（需要服务在 winsta0\Winlogon 桌面上下文，
/// 由被控端服务以 LocalSystem 身份调用）。这里先用 SendInput 近似，
/// 在交互式桌面下多数场景可用；真机联调时再切到 SendSAS。
#[cfg(windows)]
pub fn send_cad() -> Result<(), String> {
    use crate::infra::wire::InputEvent;
    // Ctrl(0x11) + Alt(0x12) + Delete(0x2E)
    for vk in [0x11u16, 0x12, 0x2E] {
        inject(&InputEvent::Key { vk, down: true })?;
    }
    for vk in [0x2Eu16, 0x12, 0x11] {
        inject(&InputEvent::Key { vk, down: false })?;
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn send_cad() -> Result<(), String> {
    Err("Ctrl+Alt+Del 只在 Windows 上实现".into())
}
pub use imp::inject;
#[cfg(windows)]
pub use imp::norm_virtual;

/// 干跑开关：只记录、不真正注入。
///
/// 用途：本机回环验证精度时，注入会移动本机光标 → 钩子又把新位置捕获再注入（反馈环），
/// 光标会自己漂走，根本量不出误差。打开干跑就没有反馈，日志里的坐标就是换算结果。
/// 生产与被测端正常运行时**不要**开。
static DRY_RUN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 设置干跑模式（启动时调一次）。
pub fn set_dry_run(on: bool) {
    DRY_RUN.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// 当前是否干跑。
pub fn dry_run() -> bool {
    DRY_RUN.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn virtual_screen_normalization_covers_multi_monitor() {
        use super::norm_virtual;
        // 虚拟屏 3200x1080，原点 (-1280, 0)：副屏在主屏左侧
        // 左边界 → 0；右边界 → 65535；主屏原点 x=0 → 约 1280/3199*65535
        assert_eq!(norm_virtual(-1280, 0, -1280, 0, 3200, 1080).0, 0);
        assert_eq!(norm_virtual(1919, 0, -1280, 0, 3200, 1080).0, 65535);
        let mid = norm_virtual(0, 0, -1280, 0, 3200, 1080).0;
        assert!(
            (mid as f64 - 1280.0 / 3200.0 * 65535.0).abs() < 64.0,
            "主屏原点应落在约 40% 处，实际 {mid}"
        );
        // 越界钳制：不 panic、不超范围
        let (a, b) = norm_virtual(-99999, 99999, -1280, 0, 3200, 1080);
        assert_eq!((a, b), (0, 65535));
    }

    #[test]
    fn injection_does_not_panic_for_any_event() {
        // 无桌面会话时 SendInput 返回 0 → 我们返回 Err；关键是不能 panic
        for ev in [
            InputEvent::MouseMove { x: 10, y: 10 },
            InputEvent::MouseButton {
                button: 0,
                down: true,
                x: 5,
                y: 5,
            },
            InputEvent::Wheel {
                delta: 120,
                x: 1,
                y: 1,
            },
            InputEvent::Key { vk: 0x41, down: true },
        ] {
            let _ = inject(&ev);
        }
    }

    #[test]
    fn negative_coordinates_are_clamped_not_panicking() {
        let _ = inject(&InputEvent::MouseMove { x: -500, y: -500 });
        let _ = inject(&InputEvent::MouseMove {
            x: i32::MAX,
            y: i32::MAX,
        });
    }
}

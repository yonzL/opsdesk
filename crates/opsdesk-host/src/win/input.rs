//! 键鼠注入（`SendInput`）。
//!
//! 坐标口径：`InputEvent::Move` / `Button` / `Wheel` 里的 `x, y` 是**虚拟桌面绝对
//! 坐标**（不是单屏内坐标）。换算成屏内坐标是协议层的事——`HostRuntime` 知道
//! `InputBatch.monitor`，`opsdesk-host` 不知道，这条分界让本层不必认识协议。
//!
//! `SendInput` 返回 0 说明当前进程不在可注入的桌面会话里（Typical: Session 0 服务
//! 没拉会话内代理），这时报 [`HostError::NoDesktop`]，交给上层显示"取不到桌面"。

use windows::Win32::UI::Input::KeyboardAndMouse::{
    MapVirtualKeyW,
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC, MOUSEINPUT, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_LEFTDOWN,
    MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE,
    MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL,
    MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSE_EVENT_FLAGS, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

use crate::types::{Button, InputEvent, TouchPhase};

/// 虚拟屏矩形：(left, top, width, height)。
fn virtual_screen() -> (i32, i32, i32, i32) {
    unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    }
}

/// 绝对坐标 → `0..=65535` 归一化（纯函数，便于单测）。
pub fn normalize(x: i32, y: i32, vx: i32, vy: i32, vw: i32, vh: i32) -> (i32, i32) {
    let vw = vw.max(1);
    let vh = vh.max(1);
    let lx = (x - vx).clamp(0, vw - 1);
    let ly = (y - vy).clamp(0, vh - 1);
    let nx = (lx as i64 * 65535) / (vw as i64 - 1).max(1);
    let ny = (ly as i64 * 65535) / (vh as i64 - 1).max(1);
    (nx.clamp(0, 65535) as i32, ny.clamp(0, 65535) as i32)
}

fn absolute(x: i32, y: i32) -> (i32, i32) {
    let (vx, vy, vw, vh) = virtual_screen();
    normalize(x, y, vx, vy, vw, vh)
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
                // 安全桌面（LogonUI）会把纯 VK 的合成键盘事件丢掉；带上扫描码之后
                // 它才认作真实按键。`MapVirtualKey` 拿不到就退回纯 VK 路径。
                wVk: VIRTUAL_KEY(vk),
                wScan: unsafe {
                    MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC) as u16
                },
                dwFlags: {
                    let base = if unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC) } == 0 {
                        KEYBD_EVENT_FLAGS(0)
                    } else {
                        KEYEVENTF_SCANCODE
                    };
                    if down { base } else { base | KEYEVENTF_KEYUP }
                },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn unicode_char(unit: u16, down: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0),
                wScan: unit,
                dwFlags: if down {
                    KEYEVENTF_UNICODE
                } else {
                    KEYEVENTF_UNICODE | KEYEVENTF_KEYUP
                },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn button_flags(button: Button, down: bool) -> (MOUSE_EVENT_FLAGS, u32) {
    match (button, down) {
        (Button::Left, true) => (MOUSEEVENTF_LEFTDOWN, 0),
        (Button::Left, false) => (MOUSEEVENTF_LEFTUP, 0),
        (Button::Right, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
        (Button::Right, false) => (MOUSEEVENTF_RIGHTUP, 0),
        (Button::Middle, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
        (Button::Middle, false) => (MOUSEEVENTF_MIDDLEUP, 0),
        // XBUTTON1/2 走 mouseData 的 1/2
        (Button::X1, true) => (MOUSEEVENTF_XDOWN, 1),
        (Button::X1, false) => (MOUSEEVENTF_XUP, 1),
        (Button::X2, true) => (MOUSEEVENTF_XDOWN, 2),
        (Button::X2, false) => (MOUSEEVENTF_XUP, 2),
    }
}

/// 单条事件转成 `INPUT` 序列（触摸没有对应注入，返回 `None`）。
pub fn to_inputs(ev: &InputEvent) -> Option<Vec<INPUT>> {
    Some(match ev {
        InputEvent::Move { x, y } => {
            let (nx, ny) = absolute(*x, *y);
            vec![mouse(
                MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                nx,
                ny,
                0,
            )]
        }
        InputEvent::MoveRel { dx, dy } => vec![mouse(MOUSEEVENTF_MOVE, *dx, *dy, 0)],
        InputEvent::Button {
            button,
            down,
            x,
            y,
        } => {
            let (nx, ny) = absolute(*x, *y);
            let (flag, data) = button_flags(*button, *down);
            vec![mouse(
                flag | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_MOVE | MOUSEEVENTF_VIRTUALDESK,
                nx,
                ny,
                data,
            )]
        }
        InputEvent::Wheel { delta, x, y } => {
            let (nx, ny) = absolute(*x, *y);
            vec![mouse(
                MOUSEEVENTF_WHEEL | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_MOVE | MOUSEEVENTF_VIRTUALDESK,
                nx,
                ny,
                *delta as u32,
            )]
        }
        InputEvent::Key { vk, down } => vec![key(*vk, *down)],
        InputEvent::Text { utf16 } => {
            let mut v = Vec::with_capacity(utf16.len() * 2);
            // 先放全部按下、再放全部抬起：Windows 的 UNICODE 注入要求成对
            for unit in utf16 {
                v.push(unicode_char(*unit, true));
            }
            for unit in utf16 {
                v.push(unicode_char(*unit, false));
            }
            v
        }
        InputEvent::Touch { phase, .. } => match phase {
            // 触摸注入要用 `InitializeTouchInjection`，本版没做
            TouchPhase::Down | TouchPhase::Move | TouchPhase::Up | TouchPhase::Cancel => {
                return None
            }
        },
    })
}


/// 注入入口：在安全桌面上必须换到一个无窗口线程里先切桌面再发。
pub fn inject(events: &[InputEvent]) -> (u32, u32) {
    let switch = crate::win::desktop::needs_switch();
    let r = if switch {
        let owned: Vec<InputEvent> = events.to_vec();
        match crate::win::desktop::on_input_desktop(move || inject_inner(&owned)) {
            Some(r) => r,
            None => (0, events.len() as u32),
        }
    } else {
        inject_inner(events)
    };
    // 安全桌面上没有日志可看（代理不写文件），把关键三件事落到 exe 同级。
    // 毫秒时间戳放在行首：同机回环时两边时钟一致，客户端记下发出时刻就能相减，
    // 不必去比对画面像素（试过"点击后首个帧"，量到的是队列里的旧帧）。
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let line = format!(
        "ts_ms={stamp} needs_switch={switch} desktop={} applied={} failed={} err={}\n",
        crate::win::desktop::current_name(),
        r.0,
        r.1,
        unsafe { windows::Win32::Foundation::GetLastError().0 }
    );
    let mut p = crate::paths::exe_dir();
    p.push("inject.step");
    use std::io::Write as _;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&p) {
        let _ = f.write_all(line.as_bytes());
    }
    r
}

/// 注入一批事件，返回成功条数与失败条数。
fn inject_inner(events: &[InputEvent]) -> (u32, u32) {
    // 登录界面/锁屏时输入桌而是 `Winlogon`：不挂上去，`SendInput` 一个事件都送不进去。
    let _ = crate::win::desktop::attach();
    let mut applied = 0u32;
    let mut failed = 0u32;
    for ev in events {
        let Some(inputs) = to_inputs(ev) else {
            failed += 1;
            continue;
        };
        if inputs.is_empty() {
            failed += 1;
            continue;
        }
        let sent = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
        if sent as usize == inputs.len() {
            applied += 1;
        } else {
            // ASCII 标记：日志里中文在 GBK/UTF-8 之间会被撕碎，只有 ASCII 能搜。
            let err = unsafe { windows::Win32::Foundation::GetLastError() };
            log::warn!(
                "inject-failed ev={:?} sent={} want={} err={}",
                std::mem::discriminant(ev),
                sent,
                inputs.len(),
                err.0
            );
            failed += 1;
        }
    }
    (applied, failed)
}

/// 桌面会话是否可注入：`SendInput` 发一条零位移事件试探。
pub fn desktop_reachable() -> bool {
    let probe = [mouse(MOUSEEVENTF_MOVE, 0, 0, 0)];
    unsafe { SendInput(&probe, std::mem::size_of::<INPUT>() as i32) == 1 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalization_is_clamped() {
        // 虚拟屏 (-1920,0)-(3840,1080)，点在副屏最左
        assert_eq!(normalize(-1920, 0, -1920, 0, 3840, 1080), (0, 0));
        assert_eq!(normalize(1919, 1079, -1920, 0, 3840, 1080), (65535, 65535));
        // 越界不 panic，钳到边界
        assert_eq!(normalize(-99999, 99999, -1920, 0, 3840, 1080), (0, 65535));
    }

    #[test]
    fn touch_is_reported_as_unsupported() {
        let ev = InputEvent::Touch {
            id: 1,
            phase: TouchPhase::Down,
            x: 10,
            y: 10,
        };
        assert!(to_inputs(&ev).is_none());
    }

    #[test]
    fn text_expands_to_down_up_pairs() {
        let ev = InputEvent::Text {
            utf16: vec![b'A' as u16, b'B' as u16],
        };
        let inputs = to_inputs(&ev).unwrap();
        assert_eq!(inputs.len(), 4, "两个字符 = 两次按下 + 两次抬起");
    }

    #[test]
    fn hostile_events_do_not_panic() {
        for ev in [
            InputEvent::Move { x: i32::MIN, y: i32::MAX },
            InputEvent::MoveRel { dx: i32::MIN, dy: i32::MAX },
            InputEvent::Wheel { delta: i32::MIN, x: -1, y: -1 },
            InputEvent::Key { vk: 0, down: true },
        ] {
            let _ = to_inputs(&ev);
        }
    }
}

//! 把当前线程挂到**输入桌面**上。
//!
//! 服务以 `LocalSystem` 跑在 Session 0，代理进程被投递到 Session 1；即便停在登录
//! 界面、机器锁屏，Session 1 里也存在桌面，只是当前输入桌面从 `Default` 换成了
//! `Winlogon`。抓屏与注入都必须在**当前输入桌面**上做：
//!
//! * `BitBlt`/`GetDC` 拿的是调用线程所在桌面的屏幕 DC；
//! * `SendInput` 只把事件送进调用线程所在的桌面；
//! * `IDXGIOutputDuplication` 在 `Winlogon`（安全桌面）上拿不到帧。
//!
//! 所以每次抓屏/注入之前都问一次"现在的输入桌面叫什么"，变了就重新挂上去。
//! 上游 RustDesk、TightVNC、UltraVNC 的服务模式都是这个做法。

use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, GetThreadDesktop, GetUserObjectInformationW, OpenInputDesktop, SetThreadDesktop,
    DESKTOP_ACCESS_FLAGS, DESKTOP_CONTROL_FLAGS, HDESK, UOI_NAME,
};
use windows::Win32::System::Threading::GetCurrentThreadId;

/// 读桌面对象的名字（`Default` / `Winlogon` / `Screen-saver` 等）。
fn desktop_name(desk: HDESK) -> String {
    let mut buf = [0u16; 64];
    let mut needed = 0u32;
    let ok = unsafe {
        GetUserObjectInformationW(
            HANDLE(desk.0),
            UOI_NAME,
            Some(buf.as_mut_ptr() as *mut core::ffi::c_void),
            (buf.len() * 2) as u32,
            Some(&mut needed),
        )
    };
    if ok.is_err() {
        return String::new();
    }
    let len = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

/// 当前线程挂着的桌面名（拿不到就返回空串）。
fn current_desktop_name() -> String {
    unsafe {
        match GetThreadDesktop(GetCurrentThreadId()) {
            Ok(desk) => desktop_name(desk),
            Err(_) => String::new(),
        }
    }
}

/// 保证当前线程挂在输入桌面上，返回该桌面的名字。
///
/// 名字是 `Default` 时可用 DXGI；`Winlogon`（登录界面、锁屏、UAC 安全桌面）只能走
/// GDI。挂不上（没权限、或者桌面刚切走）就返回原来那个名字，调用方按 `Default`
/// 处理、让抓屏自己失败——比误判成安全桌面安全。
pub fn attach() -> String {
    let current = current_desktop_name();
    unsafe {
        // GENERIC_ALL 会同时要 DESKTOP_SWITCHDESKTOP / READOBJECTS / WRITEOBJECTS。
        // 代理刚起来时第一次调用可能打不开输入桌面（桌面正在切换/权限还没生效），
        // 那一次会把 `Default` 当成答案，于是会话按 `All` 的包围盒建几何、
        // 之后抓到的却是主屏，控制端的解码器就永远对不上号。重试几次再放弃。
        // 访问掩码照上游（RustDesk `inputDesktopSelected()`、TightVNC
        // `DesktopSelector::getInputDesktop()`）给的那组具体权限，而不是
        // `GENERIC_ALL`：对 `Winlogon` 桌面请求 GENERIC_ALL 会被拒，失败后我们
        // 退化成"当前线程桌面 = Default"，于是安全桌面被误判成普通桌面——几何
        // 按 All 报、帧却是主屏，控制端解不出画面。
        let mut input = OpenInputDesktop(
            DESKTOP_CONTROL_FLAGS(0),
            false,
            DESKTOP_ACCESS_FLAGS(0x0001 | 0x0004 | 0x0008 | 0x0010 | 0x0040 | 0x0080 | 0x0100),
        );
        for attempt in 0..4 {
            input = OpenInputDesktop(
                DESKTOP_CONTROL_FLAGS(0),
                false,
                DESKTOP_ACCESS_FLAGS(0x0001 | 0x0004 | 0x0008 | 0x0010 | 0x0040 | 0x0080 | 0x0100),
            );
            if input.is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(40 * (attempt + 1)));
        }
        let input = match input {
            Ok(h) => h,
            Err(e) => {
                log::warn!("OpenInputDesktop 重试 5 次仍失败（当前桌面 {current}）：{e}");
                return current;
            }
        };
        let name = desktop_name(input);
        // 已经挂在这个桌面上就别再 Set 一次：同一个桌面重复设置会失败，日志会刷满。
        if !name.is_empty() && name != current {
            if let Err(e) = SetThreadDesktop(input) {
                log::warn!("SetThreadDesktop({name}) 失败：{e}");
            } else {
                log::info!("输入桌面切到 {name}");
            }
        }
        let _ = CloseDesktop(input);
        name
    }
}

/// 当前输入桌面是不是安全桌面（登录界面 / 锁屏 / UAC）。
pub fn is_secure(name: &str) -> bool {
    name.eq_ignore_ascii_case("Winlogon") || name.eq_ignore_ascii_case("Screen-saver")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secure_desktop_names_are_recognised() {
        assert!(is_secure("Winlogon"));
        assert!(is_secure("winlogon"));
        assert!(is_secure("Screen-saver"));
        assert!(!is_secure("Default"));
        assert!(!is_secure(""));
    }
}

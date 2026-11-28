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
    CloseDesktop, GetProcessWindowStation, GetThreadDesktop, GetUserObjectInformationW,
    OpenInputDesktop, OpenWindowStationW, SetProcessWindowStation, SetThreadDesktop,
    DESKTOP_ACCESS_FLAGS, DESKTOP_CONTROL_FLAGS, HDESK, HWINSTA, UOI_NAME,
};
use windows::Win32::System::Threading::GetCurrentThreadId;

/// 读桌面对象的名字（`Default` / `Winlogon` / `Screen-saver` 等）。
/// 进程所在窗口站的名字。`WinSta0` 才是能看见屏幕的那个；服务窗口站
/// （`Service-0x0-3$`）里也有一个叫 `Default` 的桌面，名字与桌面名撞在一起，
/// 光看桌面名分不出来——所以要单独把窗口站名打出来。
fn station_name(sta: HWINSTA) -> String {
    let mut buf = [0u16; 64];
    let mut needed = 0u32;
    let ok = unsafe {
        GetUserObjectInformationW(
            HANDLE(sta.0),
            UOI_NAME,
            Some(buf.as_mut_ptr() as *mut core::ffi::c_void),
            (buf.len() * 2) as u32,
            Some(&mut needed),
        )
    };
    if ok.is_err() {
        return String::from("?");
    }
    let n = ((needed as usize) / 2).min(buf.len());
    String::from_utf16_lossy(&buf[..n.saturating_sub(1).max(0)])
}

/// 最近一次 `console_locked()` 读到的 `SessionFlags`，给收件目录 marker 用。
pub static LOCKED_LAST: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0xFFFF_FFFF);

/// 控制台会话是不是锁着。
///
/// `OpenInputDesktop` 在本机会话里即使锁屏也可能给出 `Default`（实测：
/// `sta=WinSta0 open=ok name=Default current=Default`，而屏幕上是锁屏画面），
/// 所以"是否安全桌面"不能只看桌面名。这里直接问会话状态：
/// `WTSSessionInfoEx` 的 `SessionFlags & WTS_SESSIONSTATE_LOCK`。
/// 上游 TigerVNC / UltraVNC 的服务模式同样以会话锁状态作为切换依据。
pub fn console_locked() -> bool {
    use windows::Win32::System::RemoteDesktop::{
        WTSQuerySessionInformationW, WTS_CURRENT_SESSION, WTS_INFO_CLASS, WTSINFOEXW,
    };
    use windows::core::PWSTR;
    unsafe {
        let mut buf = PWSTR::null();
        let mut bytes = 0u32;
        let ok = WTSQuerySessionInformationW(
            None,
            WTS_CURRENT_SESSION,
            WTS_INFO_CLASS(25), // WTSSessionInfoEx
            &mut buf,
            &mut bytes,
        );
        if ok.is_err() || buf.is_null() {
            let e = windows::Win32::Foundation::GetLastError().0;
            LOCKED_LAST.store(0x8000_0000 | (e & 0x7FFF_FFFF), core::sync::atomic::Ordering::Relaxed);
            log::warn!("WTSQuerySessionInformation(WTSSessionInfoEx) 失败：{e}");
            return false;
        }
        let info = &*(buf.0 as *const WTSINFOEXW);
        let flags = unsafe { info.Data.WTSInfoExLevel1.SessionFlags } as u32;
        LOCKED_LAST.store(flags, core::sync::atomic::Ordering::Relaxed);
        let locked = (flags & 0x0000_0001) == 1; // WTS_SESSIONSTATE_LOCK
        log::debug!("会话锁状态：flags={flags:#x} locked={locked}");
        locked
    }
}

pub fn window_station() -> String {
    unsafe {
        match GetProcessWindowStation() {
            Ok(sta) => station_name(sta),
            Err(_) => String::from("?"),
        }
    }
}

/// 把本进程的窗口站切到 `WinSta0`。`OpenInputDesktop` 打开的是**本进程窗口站**的
/// 输入桌面；进程若还在服务窗口站里，锁屏时它照样返回 `Default`，于是
/// `is_secure()` 永远为 false。上游的会话进程由 `CreateProcessAsUser` 直接落到
/// `winsta0\default`，我们同样传了 `lpDesktop`，但这里再兜一次底。
pub fn ensure_winsta0() {
    let name = window_station();
    if name.eq_ignore_ascii_case("WinSta0") {
        return;
    }
    unsafe {
        let w: Vec<u16> = "WinSta0\0".encode_utf16().collect();
        match OpenWindowStationW(windows::core::PCWSTR(w.as_ptr()), false, 0x000F_037F) {
            Ok(sta) => {
                if SetProcessWindowStation(sta).is_ok() {
                    log::info!("窗口站从 {name} 切到 WinSta0");
                } else {
                    log::warn!("SetProcessWindowStation(WinSta0) 失败，仍在 {name}");
                }
            }
            Err(e) => log::warn!("OpenWindowStationW(WinSta0) 失败（当前 {name}）：{e}"),
        }
    }
}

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
/// 现场排查用：把"能不能打开输入桌面、打开的是哪一块、当前线程在哪一块"
/// 一次说清。代理日志在服务模式下不可靠（known-issues 第 7 条），所以这条
/// 结果要走收件目录的 marker 落盘。
pub fn describe() -> String {
    let station = window_station();
    let current = current_desktop_name();
    unsafe {
        match OpenInputDesktop(
            DESKTOP_CONTROL_FLAGS(0),
            false,
            DESKTOP_ACCESS_FLAGS(0x0001 | 0x0002 | 0x0004 | 0x0008 | 0x0080 | 0x0100 | 0x4000_0000),
        ) {
            Ok(h) => {
                let name = desktop_name(h);
                let _ = CloseDesktop(h);
                format!("sta={station} open=ok name={name} current={current}")
            }
            Err(e) => format!("sta={station} open=err {e:?} current={current}"),
        }
    }
}

pub fn attach() -> String {
    ensure_winsta0();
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
            DESKTOP_ACCESS_FLAGS(0x0001 | 0x0002 | 0x0004 | 0x0008 | 0x0080 | 0x0100 | 0x4000_0000),
        );
        for attempt in 0..4 {
            input = OpenInputDesktop(
                DESKTOP_CONTROL_FLAGS(0),
                false,
                DESKTOP_ACCESS_FLAGS(0x0001 | 0x0002 | 0x0004 | 0x0008 | 0x0080 | 0x0100 | 0x4000_0000),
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


/// 控制台会话里有没有登录着的用户。登录界面（无人登录）时为 false。
///
/// 这是"锁屏"与"登录界面"的分水岭：`WTS_SESSIONSTATE_LOCK` 只覆盖
/// "有用户且已锁"，登录界面根本没有用户，flags 一直是 0——实测 10:36 的
/// 画面明明是登录界面，`SessionFlags=0`。
fn session_user() -> Option<String> {
    use windows::Win32::System::RemoteDesktop::{
        WTSQuerySessionInformationW, WTS_CURRENT_SESSION, WTS_INFO_CLASS,
    };
    use windows::core::PWSTR;
    unsafe {
        let mut buf = PWSTR::null();
        let mut bytes = 0u32;
        if WTSQuerySessionInformationW(
            None,
            WTS_CURRENT_SESSION,
            WTS_INFO_CLASS(5), // WTSUserName
            &mut buf,
            &mut bytes,
        )
        .is_err()
            || buf.is_null()
        {
            return None;
        }
        let n = (bytes as usize / 2).saturating_sub(1);
        let name = String::from_utf16_lossy(core::slice::from_raw_parts(buf.0, n));
        if name.is_empty() { None } else { Some(name) }
    }
}

/// 登录界面（无人登录）也算安全桌面。
pub fn at_logon_screen() -> bool {
    session_user().is_none()
}

/// **只问不切**：输入桌面现在叫什么。
///
/// 不能用 `attach()` 的结果来判断"是否安全桌面"——`attach()` 要先
/// `SetThreadDesktop` 才能读到名字，而会话进程为剪贴板监听在 `Default` 上
/// 建过窗口，那次切换必然失败，于是它退回"当前桌面 = Default"，
/// 安全桌面就被误判成普通桌面：几何按 `All` 报 1920×480、抓到的却是主屏
/// 1024×768，控制端一帧都解不出来。上游 `rustdesk/src/platform/windows.cc:313`
/// 的 `inputDesktopSelected()` 也只做"打开输入桌面、读名字、比名字"，不依赖切换。
pub fn input_desktop_name() -> Option<String> {
    unsafe {
        match OpenInputDesktop(
            DESKTOP_CONTROL_FLAGS(0),
            false,
            DESKTOP_ACCESS_FLAGS(0x0001 | 0x0002 | 0x0004 | 0x0008 | 0x0080 | 0x0100 | 0x4000_0000),
        ) {
            Ok(h) => {
                let name = desktop_name(h);
                let _ = CloseDesktop(h);
                Some(name)
            }
            Err(_) => None,
        }
    }
}

/// 当前是否处在需要"单屏 + GDI"的安全桌面状态下。
///
/// 判据按**输入桌面的名字**来（问不到才退回线程桌面名），再加上"控制台已锁"
/// 与"没人登录"两条会话状态。名字这条路不依赖任何线程切换是否成功。
pub fn secure_now() -> bool {
    let name = input_desktop_name().unwrap_or_else(current_desktop_name);
    is_secure(&name) || console_locked() || at_logon_screen()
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

/// 当前线程桌面与输入桌面不是同一个（说明现在在安全桌面上，而本线程进不去）。
pub fn needs_switch() -> bool {
    let current = current_desktop_name();
    unsafe {
        match OpenInputDesktop(
            DESKTOP_CONTROL_FLAGS(0),
            false,
            DESKTOP_ACCESS_FLAGS(0x0001 | 0x0002 | 0x0004 | 0x0008 | 0x0080 | 0x0100 | 0x4000_0000),
        ) {
            Ok(h) => {
                let name = desktop_name(h);
                let _ = CloseDesktop(h);
                !name.eq_ignore_ascii_case(&current)
            }
            Err(_) => false,
        }
    }
}

/// 在一个**没有窗口**的新线程上切到输入桌面并执行闭包。
///
/// 为什么必须换线程：`SetThreadDesktop` 在"该线程已经创建过窗口"之后必然失败。
/// 我们的会话进程为了剪贴板监听在 `Default` 上建过消息窗口
/// （`win/clipwatch.rs`），所以它自己永远切不到 `Winlogon`；抓屏与注入必须在
/// 一个干净线程里先切桌面再做。上游（RustDesk / TigerVNC）同理：截屏与输入都
/// 跑在专为某个桌面起的线程里。
pub fn on_input_desktop<R: Send + 'static>(f: impl FnOnce() -> R + Send + 'static) -> Option<R> {
    std::thread::spawn(move || {
        let name = attach();
        log::debug!("安全桌面工作线程已切到 {name}");
        f()
    })
    .join()
    .ok()
}

/// 当前线程所在桌面的名字（给 marker 用）。
pub fn current_name() -> String {
    current_desktop_name()
}

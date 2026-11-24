//! 桌面会话信息（WTS）。
//!
//! 服务以 LocalSystem 跑在 Session 0，而抓屏/注入必须落在用户的**活动控制台会话**
//! （通常是 Session 1）。这里给出的 `session_id` 就是"注入该打到哪"的答案：
//! [`info`] 报的是**当前进程所在会话**，[`active_console_session`] 报的是用户正在
//! 用的那个——两者不同就说明还没做 `CreateProcessAsUser` 投递。

use windows::core::PWSTR;
use windows::Win32::System::RemoteDesktop::{
    ProcessIdToSessionId, WTSEnumerateSessionsW, WTSFreeMemory, WTSGetActiveConsoleSessionId,
    WTSQuerySessionInformationW, WTSUserName, WTS_CURRENT_SERVER_HANDLE,
};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, OpenInputDesktop, DESKTOP_ACCESS_FLAGS, DESKTOP_CONTROL_FLAGS,
};
use windows::Win32::System::Threading::GetCurrentProcessId;

use crate::types::{DesktopState, SessionInfo};
use crate::HostError;

/// 当前进程所在会话 id。
pub fn current_session_id() -> u32 {
    let mut id = 0u32;
    unsafe {
        let _ = ProcessIdToSessionId(GetCurrentProcessId(), &mut id);
    }
    id
}

/// 用户当前所在的控制台会话 id（无登录用户时为 `0xFFFF_FFFF`）。
pub fn active_console_session() -> u32 {
    unsafe { WTSGetActiveConsoleSessionId() }
}

/// 会话表里是否存在该会话（用来区分"会话不存在"与"会话在但没人登录"）。
pub fn session_exists(session: u32) -> bool {
    unsafe {
        let mut p = std::ptr::null_mut();
        let mut count = 0u32;
        if WTSEnumerateSessionsW(Some(WTS_CURRENT_SERVER_HANDLE), 0, 1, &mut p, &mut count).is_err() {
            return false;
        }
        let found = if p.is_null() {
            false
        } else {
            let slice = std::slice::from_raw_parts(p, count as usize);
            slice.iter().any(|s| s.SessionId == session)
        };
        if !p.is_null() {
            WTSFreeMemory(p as *mut _);
        }
        found
    }
}

/// 指定会话的登录用户名；取不到返回空串。
pub fn user_name(session: u32) -> String {
    unsafe {
        let mut buf = PWSTR::null();
        let mut len = 0u32;
        if WTSQuerySessionInformationW(
            Some(WTS_CURRENT_SERVER_HANDLE),
            session,
            WTSUserName,
            &mut buf,
            &mut len,
        )
        .is_err()
            || buf.is_null()
        {
            return String::new();
        }
        // len 是字节数（含结尾 NUL）
        let count = (len as usize / 2).saturating_sub(1);
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(buf.0, count));
        WTSFreeMemory(buf.0 as *mut _);
        s
    }
}

/// 桌面是否可交互。
///
/// 判据只看一件事：能不能打开输入桌面。打不开通常是锁屏、UAC 安全桌面，
/// 或者进程在 Session 0 而用户会话在别处。
pub fn desktop_state(session: u32) -> DesktopState {
    if session != current_session_id() {
        return DesktopState::NoUser;
    }
    match unsafe {
        // 只请求 DESKTOP_READOBJECTS：目的就是"能不能打开"，不需要读写权限
        OpenInputDesktop(
            DESKTOP_CONTROL_FLAGS(0),
            false,
            DESKTOP_ACCESS_FLAGS(0x0001),
        )
    } {
        Ok(h) => {
            let _ = unsafe { CloseDesktop(h) };
            DesktopState::Active
        }
        // 打不开：锁屏与安全桌面都会走到这里，再细分代价高，统一报 Locked
        Err(_) => DesktopState::Locked,
    }
}

/// 汇总成协议要的 `SessionInfo`。
pub fn info(session: Option<u32>) -> Result<SessionInfo, HostError> {
    let target = session.unwrap_or_else(current_session_id);
    let user = user_name(target);
    let desktop = if user.is_empty() {
        DesktopState::NoUser
    } else {
        desktop_state(target)
    };
    Ok(SessionInfo {
        session_id: target,
        user,
        desktop,
    })
}

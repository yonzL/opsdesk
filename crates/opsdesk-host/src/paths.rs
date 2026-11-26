//! 便携式路径：所有可变文件都落在 exe 同目录。
//!
//! 设计口径（用户 2026-11-25）：**配置相关文件固定与 exe 同目录**。
//! 不写 `%ProgramData%`、不写 `%APPDATA%`、不读注册表——把整个目录拷到
//! 另一台机器上就能跑，卸载就是删目录。运维现场的工控机是**静态 IP、无账号体系**，
//! "文件在哪"必须一眼能看见。
//!
//! 由此带来一个必须知道的事实：**exe 所在目录必须对运行身份可写**。
//! 被控端服务以 LocalSystem 跑，`C:\Program Files\opsDesk\` 默认继承给
//! SYSTEM/AccessPackages 的权限就够；如果现场把目录 ACL 收紧到只给某个用户，
//! 服务会启动失败并把原因写进 `<exe>/logs/opsdesk-host.YYYY-MM-DD.log`。

use std::path::PathBuf;

/// exe 所在目录。取不到时退回当前工作目录（比临时目录更能让人找到）。
pub fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// 被控端身份与证书目录：`<exe>/state`。
pub fn default_state_dir() -> PathBuf {
    exe_dir().join("state")
}

/// 被控端收件箱：`<exe>/inbox`。
pub fn default_inbox_dir() -> PathBuf {
    exe_dir().join("inbox")
}

/// 日志目录：`<exe>/logs`。
pub fn default_log_dir() -> PathBuf {
    exe_dir().join("logs")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_roots_hang_off_the_same_directory() {
        let base = exe_dir();
        assert_eq!(default_state_dir(), base.join("state"));
        assert_eq!(default_inbox_dir(), base.join("inbox"));
        assert_eq!(default_log_dir(), base.join("logs"));
    }

    #[test]
    fn no_system_wide_directory_leaks_in() {
        for p in [
            default_state_dir(),
            default_inbox_dir(),
            default_log_dir(),
        ] {
            let s = p.to_string_lossy().to_ascii_lowercase();
            assert!(!s.contains("programdata"), "不该用 ProgramData：{s}");
            assert!(!s.contains("appdata"), "不该用 AppData：{s}");
        }
    }
}

/// 本地时间 `YYYY-MM-DDTHH:MM:SS`。
///
/// 审计与日志都要"这台机器的钟",而 `SystemTime` 给的是 UTC。跨时区时 UTC 会把
/// "今天"写错，运维对时间也会费劲，所以这里走 `GetLocalTime`。
pub fn local_stamp() -> String {
    let (y, m, d, hh, mm, ss) = now_parts();
    format!("{y:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}")
}

/// 本地日期 `YYYY-MM-DD`（日志按天切文件用）。
pub fn local_day() -> String {
    let (y, m, d, _, _, _) = now_parts();
    format!("{y:04}-{m:02}-{d:02}")
}

#[cfg(windows)]
fn now_parts() -> (u16, u16, u16, u16, u16, u16) {
    use windows::Win32::Foundation::SYSTEMTIME;
    use windows::Win32::System::SystemInformation::GetLocalTime;
    let st: SYSTEMTIME = unsafe { GetLocalTime() };
    (
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond,
    )
}

#[cfg(not(windows))]
fn now_parts() -> (u16, u16, u16, u16, u16, u16) {
    // 非 Windows 只用来跑单元测试，UTC 秒级精度够用。
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + if m <= 2 { 1 } else { 0 };
    (
        y as u16,
        m as u16,
        d as u16,
        (rem / 3600) as u16,
        ((rem % 3600) / 60) as u16,
        (rem % 60) as u16,
    )
}

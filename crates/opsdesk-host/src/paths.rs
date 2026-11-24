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

//! 分发前预检：**纯决策函数**，不碰真实文件系统。
//!
//! 三条硬要求（`docs/25-decisions.md` §6）：
//! - D11 目标磁盘空间不足 → **不开始传**，直接判失败；
//! - D12 目标同名文件被占用 → 判失败并提示「文件被占用」；
//! - D7 分发路径要**回显被控端解析后的真实路径**，并且无交互用户时兜底 `C:\LDesk\inbox`。
//!
//! 这些判断全部以"输入事实 → 输结论"的形式实现，调用方负责去问被控端要事实
//! （磁盘剩余、文件是否被占用、`%USERPROFILE%` 解析结果），因此可以在没有网络的情况下单测。

use std::path::PathBuf;

/// 目标端的事实（由被控端上报）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TargetFacts {
    /// 解析后的落盘目录（被控端把 `%USERPROFILE%` 展开后的真实路径）
    pub resolved_dir: PathBuf,
    /// 该目录所在卷剩余字节
    pub free_bytes: u64,
    /// 目标文件是否已存在
    pub exists: bool,
    /// 已存在且被其它进程占用（Windows 下无法覆盖）
    pub locked: bool,
}

/// 预检结论。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Preflight {
    /// 可以开始传
    Ok {
        /// 回显给用户看的真实落盘路径
        dest: PathBuf,
    },
    /// 不能传，带用户可读的原因
    Reject(String),
}

/// 分发路径的两种来源（决策 D7）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DestSpec {
    /// 默认：被控端当前交互用户主目录（`%USERPROFILE%`）
    UserProfile,
    /// 用户手输的绝对路径
    Manual(PathBuf),
}

/// 目标文件名（`setup.exe` 这种，不带目录）。
pub fn dest_path(facts_dir: &std::path::Path, file_name: &str) -> PathBuf {
    facts_dir.join(file_name)
}

/// 预检：给定事实与所需字节，判断能否开始。
///
/// 顺序有意为之：**先看空间、再看占用**——空间不够时连"被占用"都不用提示，
/// 少给用户一条干扰信息。
pub fn preflight(facts: &TargetFacts, file_name: &str, needed_bytes: u64) -> Preflight {
    let dest = dest_path(&facts.resolved_dir, file_name);

    if facts.free_bytes < needed_bytes {
        return Preflight::Reject(format!(
            "磁盘空间不足：需要 {} MB，剩余 {} MB",
            needed_bytes / (1024 * 1024),
            facts.free_bytes / (1024 * 1024)
        ));
    }
    if facts.exists && facts.locked {
        return Preflight::Reject("文件被占用".to_string());
    }
    Preflight::Ok { dest }
}

/// 解析默认落盘目录：有交互用户 → 用户主目录；没有 → 兜底目录。
///
/// 被控端是半无人值守（夜里没人登录），`%USERPROFILE%` 在服务上下文里会指向
/// 服务账号甚至为空，所以必须有兜底，并且把**实际用的路径**回显给用户。
pub fn default_dir(interactive_user_home: Option<PathBuf>, fallback: PathBuf) -> PathBuf {
    match interactive_user_home {
        Some(home) if !home.as_os_str().is_empty() => home,
        _ => fallback,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(free_mb: u64, exists: bool, locked: bool) -> TargetFacts {
        TargetFacts {
            resolved_dir: PathBuf::from(r"C:\Users\op\Desktop"),
            free_bytes: free_mb * 1024 * 1024,
            exists,
            locked,
        }
    }

    #[test]
    fn enough_space_and_no_conflict_passes_with_echoed_path() {
        match preflight(&facts(2048, false, false), "setup.exe", 500 * 1024 * 1024) {
            Preflight::Ok { dest } => {
                assert_eq!(dest, PathBuf::from(r"C:\Users\op\Desktop\setup.exe"))
            }
            other => panic!("应当放行，实际 {other:?}"),
        }
    }

    #[test]
    fn low_disk_is_rejected_before_transfer_starts() {
        let p = preflight(&facts(100, false, false), "setup.exe", 500 * 1024 * 1024);
        match p {
            Preflight::Reject(msg) => assert!(msg.contains("磁盘空间不足"), "{msg}"),
            other => panic!("应当拒绝，实际 {other:?}"),
        }
    }

    #[test]
    fn locked_file_is_rejected_with_clear_reason() {
        match preflight(&facts(4096, true, true), "setup.exe", 1024) {
            Preflight::Reject(msg) => assert_eq!(msg, "文件被占用"),
            other => panic!("应当拒绝，实际 {other:?}"),
        }
    }

    #[test]
    fn existing_but_unlocked_file_is_allowed() {
        // 同名但没被占用：交给冲突策略（覆盖/跳过/改名）处理，预检放行
        assert!(matches!(
            preflight(&facts(4096, true, false), "setup.exe", 1024),
            Preflight::Ok { .. }
        ));
    }

    #[test]
    fn exactly_enough_space_passes() {
        let need = 500 * 1024 * 1024;
        assert!(matches!(
            preflight(&facts(500, false, false), "setup.exe", need),
            Preflight::Ok { .. }
        ));
    }

    #[test]
    fn default_dir_prefers_interactive_user_home() {
        let home = Some(PathBuf::from(r"C:\Users\worker"));
        let fallback = PathBuf::from(r"C:\LDesk\inbox");
        assert_eq!(default_dir(home, fallback.clone()), PathBuf::from(r"C:\Users\worker"));
    }

    #[test]
    fn default_dir_falls_back_when_no_interactive_user() {
        let fallback = PathBuf::from(r"C:\LDesk\inbox");
        assert_eq!(default_dir(None, fallback.clone()), fallback);
        // 空路径也算"没有用户"
        assert_eq!(
            default_dir(Some(PathBuf::new()), fallback.clone()),
            fallback
        );
    }
}

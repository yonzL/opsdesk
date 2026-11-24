//! `opsdesk-host` 的错误类型。
//!
//! 这里**不依赖协议库**：变体是本层自有的，`code()` 把变体映射成协议里的错误码数值。
//! 数值与 Aerlyn Wire 1.1.0 的 `ErrorCode` 对齐（见协议库 `src/error.rs`），
//! 但本 crate 不引用它——换协议版本时只改 `opsdesk-service` 的适配层。

use std::fmt;

/// 后端方法失败的原因。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostError {
    /// 没有可用桌面（无活动会话、Session 0、锁屏且不允许）
    NoDesktop,
    /// 画面链路停滞（抓屏连续失败或超时）
    VideoStalled,
    /// 注入被系统拒绝；字符串是最后一次 `SendInput` 的说明
    InjectFailed(String),
    /// UIPI 阻止：目标窗口完整性级别高于本进程
    UipiBlocked,
    /// 单条剪贴板内容超过协议上限
    ClipboardTooLarge,
    /// 剪贴板被其它进程占用
    ClipboardBusy,
    /// 路径不合法或越出 `root`
    PathInvalid(String),
    /// 文件被占用 / 被锁定
    FileLocked(String),
    /// 磁盘空间不足
    DiskFull,
    /// 整体校验失败；两个十六进制串便于日志定位
    ShaMismatch { expected: String, actual: String },
    /// 其它 IO 错误
    Io(String),
}

impl HostError {
    /// 映射到协议错误码数值。数值来源见协议库 `src/error.rs`。
    pub fn code(&self) -> u16 {
        match self {
            Self::Io(_) => 0,
            Self::PathInvalid(_) => 33,
            Self::FileLocked(_) => 32,
            Self::DiskFull => 31,
            Self::ShaMismatch { .. } => 34,
            Self::VideoStalled => 51,
            Self::InjectFailed(_) => 60,
            Self::NoDesktop => 61,
            Self::UipiBlocked => 62,
            Self::ClipboardTooLarge => 70,
            Self::ClipboardBusy => 71,
        }
    }

    /// 给用户看的一句话，永远不含内部路径细节之外的东西。
    pub fn hint(&self) -> &'static str {
        match self {
            Self::NoDesktop => "被控端没有可用桌面",
            Self::VideoStalled => "画面链路停滞",
            Self::InjectFailed(_) => "键鼠注入被系统拒绝",
            Self::UipiBlocked => "目标窗口权限高于本进程",
            Self::ClipboardTooLarge => "剪贴板内容超过上限",
            Self::ClipboardBusy => "剪贴板被占用",
            Self::PathInvalid(_) => "路径不合法",
            Self::FileLocked(_) => "文件被占用",
            Self::DiskFull => "磁盘空间不足",
            Self::ShaMismatch { .. } => "文件校验失败",
            Self::Io(_) => "IO 错误",
        }
    }
}

impl fmt::Display for HostError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InjectFailed(s) => write!(f, "{}: {s}", self.hint()),
            Self::PathInvalid(s) => write!(f, "{}: {s}", self.hint()),
            Self::FileLocked(s) => write!(f, "{}: {s}", self.hint()),
            Self::ShaMismatch { expected, actual } => {
                write!(f, "{}: 期望 {expected} 实得 {actual}", self.hint())
            }
            Self::Io(s) => write!(f, "{}: {s}", self.hint()),
            other => f.write_str(other.hint()),
        }
    }
}

impl std::error::Error for HostError {}

impl From<std::io::Error> for HostError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_match_protocol_numbers() {
        assert_eq!(HostError::PathInvalid(String::new()).code(), 33);
        assert_eq!(HostError::FileLocked(String::new()).code(), 32);
        assert_eq!(HostError::DiskFull.code(), 31);
        assert_eq!(
            HostError::ShaMismatch {
                expected: String::new(),
                actual: String::new()
            }
            .code(),
            34
        );
        assert_eq!(HostError::VideoStalled.code(), 51);
        assert_eq!(HostError::InjectFailed(String::new()).code(), 60);
        assert_eq!(HostError::NoDesktop.code(), 61);
        assert_eq!(HostError::UipiBlocked.code(), 62);
        assert_eq!(HostError::ClipboardTooLarge.code(), 70);
        assert_eq!(HostError::ClipboardBusy.code(), 71);
        assert_eq!(HostError::Io(String::new()).code(), 0);
    }

    #[test]
    fn display_and_hint_are_non_empty_for_every_variant() {
        let all = [
            HostError::NoDesktop,
            HostError::VideoStalled,
            HostError::InjectFailed("x".into()),
            HostError::UipiBlocked,
            HostError::ClipboardTooLarge,
            HostError::ClipboardBusy,
            HostError::PathInvalid("x".into()),
            HostError::FileLocked("x".into()),
            HostError::DiskFull,
            HostError::ShaMismatch {
                expected: "aa".into(),
                actual: "bb".into(),
            },
            HostError::Io("x".into()),
        ];
        for e in all {
            assert!(!e.to_string().is_empty());
            assert!(!e.hint().is_empty());
        }
    }
}

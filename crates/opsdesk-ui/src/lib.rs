//! aerlyn 控制台界面层。
//!
//! 分层铁律（见 `docs/27-refactor-execution.md` §4）：
//! - `state/*` 不依赖 `Window`，纯状态、可单测；
//! - `window/*` 只渲染与绑定事件，不碰 `std::fs`；
//! - `infra/*` 才是 I/O。
//!
//! 目前只有 S0 骨架：能开窗口、能落日志、能切主题。

pub mod infra;
pub mod state;

#[cfg(feature = "ui")]
pub mod app;

#[cfg(feature = "ui")]
pub mod window;

/// 供 `main` 打印的版本信息（不依赖 ui feature）。
///
/// 打印的是产品名 opsDesk；Aerlyn 是协议基座，不是这个程序的名字。
pub fn version_line() -> String {
    format!("opsDesk {} ({})", env!("CARGO_PKG_VERSION"), std::env::consts::OS)
}

#[cfg(test)]
mod tests {
    #[test]
    fn version_line_contains_name_and_version() {
        let line = super::version_line();
        assert!(line.starts_with("opsDesk "), "应以产品名开头: {line}");
        assert!(
            line.contains(env!("CARGO_PKG_VERSION")),
            "应包含版本号: {line}"
        );
    }
}

//! 状态层：纯数据 + 纯逻辑，**不依赖 `Window`**，可直接单测。
//!
//! 规则（`docs/27-refactor-execution.md` §4）：这里不做 I/O、不碰 gpui 类型。

pub mod book;
pub mod perm;
// prefs 是 gpui 的 `Global`（设置窗直接读写它，`SettingField` 的闭包只能碰 App
// 级状态），所以它是这个“不碰 gpui 类型”的模块里唯一的例外，只在 `ui` 特性下编译。
#[cfg(feature = "ui")]
pub mod prefs;
pub mod push;
pub mod transfer;
pub mod push_run;

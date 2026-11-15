//! 状态层：纯数据 + 纯逻辑，**不依赖 `Window`**，可直接单测。
//!
//! 规则（`docs/27-refactor-execution.md` §4）：这里不做 I/O、不碰 gpui 类型。

pub mod book;
pub mod perm;
pub mod prefs;
pub mod push;
pub mod transfer;
pub mod push_run;

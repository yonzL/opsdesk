//! # opsdesk-host — 被控端执行层
//!
//! 这一层只做一件事：把「数据」交给 Windows，或者从 Windows 取出来。
//! 它**不认识任何 wire 消息类型**——`Cargo.toml` 里没有协议依赖，这是硬边界
//! （`docs/68-host-backend-contract.md` §2，验收判据 A-1）。
//!
//! ```text
//!   opsdesk-service（协议执行层）        opsdesk-host（本 crate）
//!     53 条控制消息 match        ──►      HostBackend 17 个方法
//!     平面出口排队                       抓屏 / 注入 / 剪贴板 / 文件 / 桌面会话
//!     不认识任何 Win32 类型               不认识任何 wire 消息
//! ```
//!
//! M0 交付契约、路径安全与 [`FakeHost`]；M2 起 [`Win32Host`] 用同一份文件模拟层
//! （[`fs`]）与同一套契约测试，`FakeHost` 只保留"不需要真桌面"的测试用途。

pub mod paths;
pub mod backend;
pub mod error;
pub mod fake;
pub mod fs;
pub mod path;
pub mod png;
pub mod types;

/// 单条剪贴板内容上限，与协议 `MAX_CLIP_BYTES` 对齐（16 MiB）。
pub const MAX_CLIP_BYTES: usize = 16 << 20;

#[cfg(windows)]
pub mod win;

pub use backend::HostBackend;
pub use error::HostError;
pub use fake::FakeHost;
pub use types::{
    Button, ClipFormat, ClipPayload, DesktopState, Display, DisplaySelector, FileEntry, FileStat,
    Frame, Injected, InputEvent, PixelFormat, SessionInfo, ShotFormat, TouchPhase, WatchHandle,
};

#[cfg(windows)]
pub use win::Win32Host;

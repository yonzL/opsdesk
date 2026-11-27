//! Windows 真机能力。
//!
//! 每个子模块只做一类系统调用，互相之间不调用；[`host`] 把它们拼成
//! [`crate::HostBackend`]。这样单测可以只测纯函数（归一化、PNG 编码），
//! 而需要真桌面的部分留给 `tests/win32_smoke.rs`。

pub mod capture;
pub mod clipboard;
pub mod clipwatch;
pub mod desktop;
pub mod displays;
pub mod dpi;
pub mod dxgi;
pub mod host;
pub mod input;
pub mod session;

pub use host::Win32Host;

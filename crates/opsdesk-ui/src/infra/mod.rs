//! I/O 层：文件读写、路径解析。
//!
//! 这里才允许 `std::fs`；`window/*` 与 `state/*` 不直接碰文件系统。

pub mod agent;
pub mod audit_log;
pub mod book_io;
pub mod clipboard;
pub mod client;
pub mod config;
pub mod file_dialog;
pub mod hash;
pub mod geom;
pub mod input;
pub mod input_hook;
pub mod keys;
pub mod local_copy;
pub mod logfile;
pub mod screen;
pub mod theme;
pub mod wire;
pub mod net_transfer;
pub mod perm_io;
pub mod preflight;
pub mod push_log;
pub mod upgrade_ledger;

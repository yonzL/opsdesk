//! opsDesk 控制端链路层：UI 只依赖这一个 crate。
//!
//! 分工：
//!
//! * `known_hosts` —— TOFU 信任库（"是不是上次那台机器"）。
//! * `link` —— 一条活的会话：后台线程持有阻塞式的协议栈，前台拿到的是事件流与命令通道。
//!
//! 为什么要有这一层：`opsdesk-client-core` 是正确的**同步**协议实现，但 UI 不能在里面
//! 阻塞。`link` 把"阻塞到某件事做完"的形状（`recv()`、`recv_file_chunks()`）换成
//! "事件进来、命令出去"两条件变量，UI 线程只做 `try_recv()`。

pub mod known_hosts;
pub mod link;

pub use known_hosts::{HostRecord, KnownHosts, Trust};
pub use link::{ConnectError, DirectSession, Link, LinkCommand, LinkEvent, LinkOptions, Probe};

// 给 UI 用：输入事件与控制消息的类型来自协议库，UI 不直接依赖 aerlyn-wire。
pub use aerlyn_wire::{
    ClipPull,
    RequestKeyframe,
    ControlMessage, InputBatch, InputEvent, Ping, Pong, Screenshot, SendCad, VideoConfig,
};

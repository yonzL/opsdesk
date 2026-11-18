//! 传输抽象：service/client 只依赖这个 trait，真实 QUIC/TCP 在 `opsdesk-net` 实现。

use std::io;

/// 一条已建立的双向字节连接。一次 `send` 对应一次 `recv`（消息边界由调用方保证）。
pub trait Connection: Send {
    /// 返回 `Ok(None)` 表示对端关闭。
    fn recv(&mut self) -> io::Result<Option<Vec<u8>>>;
    fn send(&mut self, bytes: &[u8]) -> io::Result<()>;
    fn close(&mut self) -> io::Result<()>;
}

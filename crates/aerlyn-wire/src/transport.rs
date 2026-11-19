//! 传输抽象：service/client 只依赖这个 trait，真实 QUIC/TCP 在 `opsdesk-net` 实现。

use std::io;
use std::time::Duration;

/// Video frame-rate ceiling for the explicit TCP downgrade transport.
pub const TCP_MAX_VIDEO_FPS: u16 = 15;
/// Video bitrate ceiling for the explicit TCP downgrade transport.
pub const TCP_MAX_VIDEO_KBPS: u32 = 4_000;

/// 一条已建立的双向**消息**连接。
///
/// 硬契约（docs/45 §7.10.1）：`send` 一次只提交一条完整消息，`recv` 一次只返回
/// 一条完整消息；底层字节流的分帧/重组由实现负责，调用方不得二次分帧。
/// 半条消息返回 `UnexpectedEof`，不得静默截断。
pub trait Connection: Send {
    /// 返回 `Ok(None)` 表示对端关闭。
    fn recv(&mut self) -> io::Result<Option<Vec<u8>>>;

    /// 带超时的单消息读取；超时返回 `WouldBlock`，正常关闭返回 `Ok(None)`。
    ///
    /// 默认实现只报告不支持；有阻塞原语的传输应覆盖它。
    fn recv_timeout(&mut self, _timeout: Duration) -> io::Result<Option<Vec<u8>>> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "recv_timeout is not supported by this transport",
        ))
    }

    /// 最近一次 `recv`/`recv_channel`/`recv_timeout` 返回消息所属的 channel。
    fn last_channel(&self) -> Option<u8> {
        None
    }

    /// 读取指定平面的下一条消息；单流传输可退化为 [`Self::recv`]。
    fn recv_channel(&mut self, _channel: u8) -> io::Result<Option<Vec<u8>>> {
        self.recv()
    }
    fn send(&mut self, bytes: &[u8]) -> io::Result<()>;

    /// 等待此前提交的 `send`/`send_video_batch` 真正写出。
    ///
    /// 同步传输默认无需动作；异步发送泵必须覆盖它，否则调用方在返回后
    /// 立即 drop 连接时可能丢失最后一条消息（例如 FrameAck）。
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }

    /// 传输层是否提供有界的异步视频发送泵。
    ///
    /// 支持时，`send_video_batch` 只入队并立即返回；视频队列满时由传输层
    /// 丢弃最旧的**整帧**。默认同步传输返回 false。
    fn supports_async_video(&self) -> bool {
        false
    }

    /// 异步提交一整帧的多个 wire 消息；默认实现退化为逐条同步发送。
    ///
    /// 调用方保证 `frames` 属于 CH_VIDEO，并且一个元素是一条完整消息。
    fn send_video_batch(&mut self, frames: Vec<Vec<u8>>) -> io::Result<()> {
        for frame in frames {
            self.send(&frame)?;
        }
        Ok(())
    }

    fn close(&mut self) -> io::Result<()>;
    /// True for the explicit `aerlyn/4-tcp` downgrade transport.
    fn is_tcp(&self) -> bool {
        false
    }

    /// 应用跨端协商后的 8 平面发送优先级；默认传输不支持。
    fn set_stream_priorities(&mut self, _priorities: [i32; 8]) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "stream priorities are not supported by this transport",
        ))
    }

    /// 当前 8 平面发送优先级；默认传输不支持。
    fn stream_priorities(&self) -> Option<[i32; 8]> {
        None
    }

    /// 发送一条不可靠应用数据报；默认传输不支持。
    fn send_datagram(&mut self, _data: &[u8]) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "datagrams are not supported by this transport",
        ))
    }

    /// 接收一条不可靠应用数据报；默认传输不支持。
    fn recv_datagram(&mut self) -> io::Result<Option<Vec<u8>>> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "datagrams are not supported by this transport",
        ))
    }

    /// 本传输允许的单条数据报上限；0 表示不支持。
    fn max_datagram_size(&self) -> usize {
        0
    }
}

//! QUIC 传输参数基线（R1）。
//!
//! 这里的值只影响本端 QUIC 栈，不改线格式；因此属于 0.4.x 兼容补丁。
//! 目标：
//! - 空闲连接靠 keep-alive 保活，90 s 内不被 idle timeout 回收；
//! - 单流接收窗口 8 MiB，避免大帧/文件流被默认窗口卡住；
//! - 连接接收窗口/发送窗口留出多平面并发余量。

use std::sync::Arc;
use std::time::Duration;

use quinn::{TransportConfig, VarInt};

pub const DEFAULT_KEEP_ALIVE: Duration = Duration::from_secs(15);
pub const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(90);
pub const DEFAULT_STREAM_RECEIVE_WINDOW: u64 = 8 << 20;
pub const DEFAULT_RECEIVE_WINDOW: u64 = 32 << 20;
pub const DEFAULT_SEND_WINDOW: u64 = 16 << 20;
/// 规范 §4：控制/文件/额外流的双向并发上限。
pub const DEFAULT_MAX_BIDI_STREAMS: u32 = 16;
/// 规范 §4：视频/音频/文件单向流的并发上限。
pub const DEFAULT_MAX_UNI_STREAMS: u32 = 64;
/// 应用数据报（音频）单条上限；与 `docs/45` 的 1100 B 预算留余量。
pub const DEFAULT_MAX_DATAGRAM_SIZE: usize = 1200;
/// QUIC 数据报收发缓冲。
pub const DEFAULT_DATAGRAM_BUFFER: usize = 256 << 10;

/// 可选拥塞控制。默认 Cubic；通过 `AERLYN_CONGESTION=bbr` 可切换做对照。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Congestion {
    Cubic,
    Bbr,
}

impl Default for Congestion {
    fn default() -> Self {
        Self::Cubic
    }
}

/// 可复用的 QUIC 传输配置。
#[derive(Clone, Debug)]
pub struct TransportProfile {
    pub keep_alive: Option<Duration>,
    pub idle_timeout: Duration,
    pub stream_receive_window: u64,
    pub receive_window: u64,
    pub send_window: u64,
    pub max_bidi_streams: u32,
    pub max_uni_streams: u32,
    pub datagram_receive_buffer: Option<usize>,
    pub datagram_send_buffer: usize,
    pub congestion: Congestion,
}

impl Default for TransportProfile {
    fn default() -> Self {
        Self {
            keep_alive: Some(DEFAULT_KEEP_ALIVE),
            idle_timeout: DEFAULT_IDLE_TIMEOUT,
            stream_receive_window: DEFAULT_STREAM_RECEIVE_WINDOW,
            receive_window: DEFAULT_RECEIVE_WINDOW,
            send_window: DEFAULT_SEND_WINDOW,
            max_bidi_streams: DEFAULT_MAX_BIDI_STREAMS,
            max_uni_streams: DEFAULT_MAX_UNI_STREAMS,
            datagram_receive_buffer: Some(DEFAULT_DATAGRAM_BUFFER),
            datagram_send_buffer: DEFAULT_DATAGRAM_BUFFER,
            congestion: Congestion::default(),
        }
    }
}

impl TransportProfile {
    pub fn to_quinn(&self) -> TransportConfig {
        let mut transport = TransportConfig::default();
        transport.keep_alive_interval(self.keep_alive);
        transport.max_idle_timeout(Some(
            self.idle_timeout
                .try_into()
                .expect("idle timeout must fit QUIC varint"),
        ));
        transport.stream_receive_window(
            VarInt::from_u64(self.stream_receive_window)
                .expect("stream receive window must fit QUIC varint"),
        );
        transport.receive_window(
            VarInt::from_u64(self.receive_window).expect("receive window must fit QUIC varint"),
        );
        transport.send_window(self.send_window);
        transport.max_concurrent_bidi_streams(VarInt::from_u32(self.max_bidi_streams));
        transport.max_concurrent_uni_streams(VarInt::from_u32(self.max_uni_streams));
        transport.datagram_receive_buffer_size(self.datagram_receive_buffer);
        transport.datagram_send_buffer_size(self.datagram_send_buffer);
        match self.congestion {
            Congestion::Cubic => {}
            Congestion::Bbr => {
                let factory = Arc::new(quinn::congestion::BbrConfig::default());
                transport.congestion_controller_factory(factory);
            }
        }
        transport
    }
}

/// 默认基线配置。默认 Cubic；`AERLYN_CONGESTION=bbr` 仅用于 A/B，不作为默认。
pub fn optimized_transport() -> Arc<TransportConfig> {
    let congestion = match std::env::var("AERLYN_CONGESTION")
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "bbr" => Congestion::Bbr,
        _ => Congestion::Cubic,
    };
    Arc::new(
        TransportProfile {
            congestion,
            ..TransportProfile::default()
        }
        .to_quinn(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_sets_keepalive_and_windows() {
        let profile = TransportProfile::default();
        assert_eq!(profile.keep_alive, Some(DEFAULT_KEEP_ALIVE));
        assert_eq!(profile.idle_timeout, DEFAULT_IDLE_TIMEOUT);
        assert_eq!(profile.stream_receive_window, DEFAULT_STREAM_RECEIVE_WINDOW);
        assert_eq!(profile.receive_window, DEFAULT_RECEIVE_WINDOW);
        assert_eq!(profile.send_window, DEFAULT_SEND_WINDOW);
        assert_eq!(profile.max_bidi_streams, DEFAULT_MAX_BIDI_STREAMS);
        assert_eq!(profile.max_uni_streams, DEFAULT_MAX_UNI_STREAMS);
        assert_eq!(
            profile.datagram_receive_buffer,
            Some(DEFAULT_DATAGRAM_BUFFER)
        );
        assert_eq!(profile.datagram_send_buffer, DEFAULT_DATAGRAM_BUFFER);

        // quinn 0.11 的 TransportConfig 只有 setter，没有 getter；这里验证配置可构造。
        let _ = profile.to_quinn();
    }
}

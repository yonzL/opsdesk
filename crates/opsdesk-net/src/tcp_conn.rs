//! `aerlyn/4-tcp` 的同步帧连接。
//!
//! TLS 由调用方用 rustls 建立；本模块只负责 `[u32 len][payload]` 分帧。
//! TCP 降级契约集中在 [`TcpProfile`]，避免把“降级”写成一句空话。

use std::io::{self, Read, Write};

use aerlyn_wire::MessageIo;

/// TCP 降级线的视频帧率上限（传输策略，不属于 wire 线格式）。
pub const TCP_MAX_VIDEO_FPS: u16 = 30;
/// TCP 降级线的视频码率上限（传输策略，不属于 wire 线格式）。
pub const TCP_MAX_VIDEO_KBPS: u32 = 8_000;

/// TCP 降级 profile 的硬上限（V3 §4.2 / V4 T10）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TcpProfile;

impl TcpProfile {
    pub const MAX_VIDEO_FRAME: usize = 256 * 1024;
    pub const MAX_VIDEO_FPS: u16 = TCP_MAX_VIDEO_FPS;
    pub const MAX_VIDEO_KBPS: u32 = TCP_MAX_VIDEO_KBPS;
    pub const AUDIO: bool = false;
    pub const FILE_CREDIT: u16 = 4;
    pub const MAX_FRAME: usize = 64 << 20;

    pub fn video_frame_ok(len: usize, fps: u16, kbps: u32) -> bool {
        len <= Self::MAX_VIDEO_FRAME && fps <= Self::MAX_VIDEO_FPS && kbps <= Self::MAX_VIDEO_KBPS
    }
}

/// TCP 三档动态 QoS 的最小降档间隔。
pub const TCP_TIER_STEP_MS: u64 = 3_000;
/// TCP 三档恢复时的稳定窗口。
pub const TCP_TIER_UPGRADE_MS: u64 = 15_000;

/// TCP 降级的三档；上限不超过 [`TcpProfile`]。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TcpTier {
    Good,
    Fair,
    Poor,
}

impl TcpTier {
    /// `(fps, kbps, max_frame)`
    pub const fn limits(self) -> (u16, u32, usize) {
        match self {
            Self::Good => (TCP_MAX_VIDEO_FPS, TCP_MAX_VIDEO_KBPS, 256 * 1024),
            Self::Fair => (15, 4_000, 128 * 1024),
            Self::Poor => (8, 2_000, 64 * 1024),
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Good => "good",
            Self::Fair => "fair",
            Self::Poor => "poor",
        }
    }
}

/// 根据 RTT/丢包在 3 s 内降档、15 s 稳定后升档；不改变线格式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TcpQos {
    tier: TcpTier,
    changed_ms: u64,
}

impl TcpQos {
    pub fn new(now_ms: u64) -> Self {
        Self {
            tier: TcpTier::Good,
            changed_ms: now_ms,
        }
    }

    pub fn tier(&self) -> TcpTier {
        self.tier
    }

    pub fn limits(&self) -> (u16, u32, usize) {
        self.tier.limits()
    }

    pub fn clamp(&self, fps: u16, kbps: u32) -> (u16, u32) {
        let (max_fps, max_kbps, _) = self.tier.limits();
        (fps.min(max_fps), kbps.min(max_kbps))
    }

    /// 返回是否发生了档位切换。
    pub fn observe(&mut self, rtt_ms: u32, loss_per_mille: u32, now_ms: u64) -> bool {
        let target = if loss_per_mille >= 50 || rtt_ms >= 500 {
            TcpTier::Poor
        } else if loss_per_mille >= 20 || rtt_ms >= 300 {
            TcpTier::Fair
        } else {
            TcpTier::Good
        };
        if target == self.tier {
            return false;
        }
        let worse = (target as u8) > (self.tier as u8);
        let wait = if worse {
            TCP_TIER_STEP_MS
        } else {
            TCP_TIER_UPGRADE_MS
        };
        if now_ms.saturating_sub(self.changed_ms) < wait {
            return false;
        }
        self.tier = target;
        self.changed_ms = now_ms;
        true
    }
}

/// 一条已建立 TLS 的 TCP 连接；一次 `send` 对应一次 `recv`。
pub struct TcpConnection<S> {
    stream: S,
    max_frame: usize,
}

impl<S> TcpConnection<S> {
    pub fn new(stream: S) -> Self {
        Self {
            stream,
            max_frame: TcpProfile::MAX_FRAME,
        }
    }

    pub fn with_max_frame(stream: S, max_frame: usize) -> Self {
        Self {
            stream,
            max_frame: max_frame.max(1),
        }
    }

    pub fn into_inner(self) -> S {
        self.stream
    }

    pub fn inner(&self) -> &S {
        &self.stream
    }
}

impl<S: Read + Write + Send> MessageIo for TcpConnection<S> {
    fn recv(&mut self) -> io::Result<Option<Vec<u8>>> {
        let mut len_bytes = [0u8; 4];
        let mut got = 0usize;
        while got < len_bytes.len() {
            match self.stream.read(&mut len_bytes[got..]) {
                Ok(0) if got == 0 => return Ok(None),
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "tcp length prefix truncated",
                    ))
                }
                Ok(n) => got += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        let len = u32::from_be_bytes(len_bytes) as usize;
        if len > self.max_frame {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "tcp frame exceeds max_frame",
            ));
        }
        let mut body = vec![0u8; len];
        self.stream.read_exact(&mut body)?;
        Ok(Some(body))
    }

    fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        if bytes.len() > self.max_frame || bytes.len() > u32::MAX as usize {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "tcp frame exceeds max_frame",
            ));
        }
        self.stream.write_all(&(bytes.len() as u32).to_be_bytes())?;
        self.stream.write_all(bytes)?;
        self.stream.flush()
    }

    fn close(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

impl<S: Read + Write + Send> crate::Transport for TcpConnection<S> {
    fn is_tcp(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{TcpListener, TcpStream};
    use std::thread;

    #[test]
    fn length_framed_tcp_roundtrip() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut conn = TcpConnection::new(stream);
            assert_eq!(conn.recv().unwrap().unwrap(), b"hello");
            conn.send(b"world").unwrap();
            assert!(conn.recv().unwrap().is_none());
        });
        let stream = TcpStream::connect(addr).unwrap();
        let mut conn = TcpConnection::new(stream);
        conn.send(b"hello").unwrap();
        assert_eq!(conn.recv().unwrap().unwrap(), b"world");
        conn.close().unwrap();
        drop(conn);
        server.join().unwrap();
    }

    #[test]
    fn profile_caps_video() {
        assert!(TcpProfile::video_frame_ok(256 * 1024, 30, 8_000));
        assert!(!TcpProfile::video_frame_ok(256 * 1024 + 1, 30, 8_000));
        assert!(!TcpProfile::video_frame_ok(256 * 1024, 31, 8_000));
        assert!(!TcpProfile::video_frame_ok(256 * 1024, 30, 8_001));
        assert!(!TcpProfile::AUDIO);
    }

    #[test]
    fn qos_degrades_after_three_seconds_and_recovers_after_fifteen() {
        let mut qos = TcpQos::new(0);
        assert!(!qos.observe(320, 0, 1_000));
        assert_eq!(qos.tier(), TcpTier::Good);
        assert!(qos.observe(320, 0, 3_000));
        assert_eq!(qos.tier(), TcpTier::Fair);
        assert_eq!(qos.limits(), (15, 4_000, 128 * 1024));
        assert!(!qos.observe(50, 0, 12_000));
        assert_eq!(qos.tier(), TcpTier::Fair);
        assert!(qos.observe(50, 0, 18_000));
        assert_eq!(qos.tier(), TcpTier::Good);
    }

    #[test]
    fn qos_clamps_to_tier_limits() {
        let mut qos = TcpQos::new(0);
        assert!(qos.observe(600, 60, 3_000));
        assert_eq!(qos.tier(), TcpTier::Poor);
        assert_eq!(qos.clamp(60, 8_000), (8, 2_000));
    }
}

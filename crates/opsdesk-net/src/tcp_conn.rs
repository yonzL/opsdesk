//! `aerlyn/4-tcp` 的同步帧连接。
//!
//! TLS 由调用方用 rustls 建立；本模块只负责 `[u32 len][payload]` 分帧。
//! TCP 降级契约集中在 [`TcpProfile`]，避免把“降级”写成一句空话。

use std::io::{self, Read, Write};

use aerlyn_wire::Connection;
use aerlyn_wire::{TCP_MAX_VIDEO_FPS, TCP_MAX_VIDEO_KBPS};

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

impl<S: Read + Write + Send> Connection for TcpConnection<S> {
    fn is_tcp(&self) -> bool {
        true
    }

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
        assert!(TcpProfile::video_frame_ok(256 * 1024, 15, 4_000));
        assert!(!TcpProfile::video_frame_ok(256 * 1024 + 1, 15, 4_000));
        assert!(!TcpProfile::video_frame_ok(256 * 1024, 16, 4_000));
        assert!(!TcpProfile::video_frame_ok(256 * 1024, 15, 4_001));
        assert!(!TcpProfile::AUDIO);
    }
}

//! `aerlyn_wire::Connection` 的 QUIC 同步适配层。
//!
//! `aerlyn_wire` 的会话状态机是同步的，而 quinn 是异步的。本模块把一条 QUIC
//! 双向流包装成 `aerlyn_wire::Connection`，每次消息前加 `u32` 大端长度前缀，
//! 与会话层 `channel` 的帧格式保持一致。
//!
//! 同一个连接当前使用一条双向流承载 control + 六平面（单流兼容模式）。
//! 这样 `PlaneIo` 的 `[ch][type][flags][len]` 头仍然有效；后续如果拆成
//! 每平面一条流，只需要替换本适配层的路由，不影响 `aerlyn_wire` 会话 API。
//!
//! 阻塞边界：`recv/send` 用 `Handle::block_on`。调用方必须在 tokio
//! runtime 的工作线程之外使用 `QuicConnection`；在 async 任务里直接调用
//! 会 panic。典型用法是 runtime 负责 QUIC 驱动，会话在独立线程上跑。

use std::io;

use bytes::Bytes;
use quinn::{Connection, ReadExactError, RecvStream, SendStream};
use tokio::runtime::Handle;

const MAX_MESSAGE: usize = 64 << 20;

/// 一条 QUIC 双向流上的同步消息连接。
pub struct QuicConnection {
    conn: Connection,
    send: SendStream,
    recv: RecvStream,
    handle: Handle,
}

impl QuicConnection {
    /// 客户端：在 async 上下文里打开一条双向流。
    pub async fn open_async(conn: Connection) -> io::Result<Self> {
        let (send, recv) = conn
            .open_bi()
            .await
            .map_err(|e| io::Error::new(io::ErrorKind::ConnectionRefused, e))?;
        Ok(Self {
            conn,
            send,
            recv,
            handle: Handle::current(),
        })
    }

    /// 服务端：在 async 上下文里接受对端打开的双向流。
    pub async fn accept_async(conn: Connection) -> io::Result<Self> {
        let (send, recv) = conn
            .accept_bi()
            .await
            .map_err(|e| io::Error::new(io::ErrorKind::ConnectionAborted, e))?;
        Ok(Self {
            conn,
            send,
            recv,
            handle: Handle::current(),
        })
    }

    /// 客户端：同步阻塞版，必须在 runtime 工作线程之外调用。
    pub fn open(conn: Connection, handle: Handle) -> io::Result<Self> {
        handle.block_on(Self::open_async(conn))
    }

    /// 服务端：同步阻塞版，必须在 runtime 工作线程之外调用。
    pub fn accept(conn: Connection, handle: Handle) -> io::Result<Self> {
        handle.block_on(Self::accept_async(conn))
    }

    pub fn quic(&self) -> &Connection {
        &self.conn
    }

    /// async 上下文里的数据报接收；不要在 runtime 工作线程里用同步 `recv_datagram`。
    pub async fn recv_datagram_async(&self) -> io::Result<Option<Vec<u8>>> {
        match self.conn.read_datagram().await {
            Ok(bytes) => Ok(Some(bytes.to_vec())),
            Err(e) => Err(io::Error::new(io::ErrorKind::ConnectionAborted, e)),
        }
    }

    /// 拆出底层流，供按平面多流适配器复用。
    pub(crate) fn into_parts(self) -> (Connection, SendStream, RecvStream, Handle) {
        (self.conn, self.send, self.recv, self.handle)
    }
}

fn eof_or(err: ReadExactError) -> io::Error {
    match err {
        ReadExactError::FinishedEarly(0) => {
            io::Error::new(io::ErrorKind::UnexpectedEof, "peer closed")
        }
        ReadExactError::FinishedEarly(n) => io::Error::new(
            io::ErrorKind::UnexpectedEof,
            format!("peer closed after {n} length bytes"),
        ),
        ReadExactError::ReadError(e) => io::Error::new(io::ErrorKind::Other, e),
    }
}

impl aerlyn_wire::MessageIo for QuicConnection {
    fn recv(&mut self) -> io::Result<Option<Vec<u8>>> {
        let mut len = [0u8; 4];
        match self.handle.block_on(self.recv.read_exact(&mut len)) {
            Ok(()) => {}
            Err(ReadExactError::FinishedEarly(0)) => return Ok(None),
            Err(e) => return Err(eof_or(e)),
        }
        let n = u32::from_be_bytes(len) as usize;
        if n > MAX_MESSAGE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("message too large: {n}"),
            ));
        }
        let mut body = vec![0u8; n];
        self.handle
            .block_on(self.recv.read_exact(&mut body))
            .map_err(eof_or)?;
        Ok(Some(body))
    }

    fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        if bytes.len() > MAX_MESSAGE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "message too large",
            ));
        }
        let len = (bytes.len() as u32).to_be_bytes();
        self.handle
            .block_on(async {
                self.send.write_all(&len).await?;
                self.send.write_all(bytes).await?;
                Ok::<(), quinn::WriteError>(())
            })
            .map_err(|e| io::Error::new(io::ErrorKind::BrokenPipe, e))
    }

    fn close(&mut self) -> io::Result<()> {
        self.send
            .finish()
            .map_err(|e| io::Error::new(io::ErrorKind::BrokenPipe, e))?;
        self.conn.close(0u32.into(), b"aerlyn closed");
        Ok(())
    }
}

impl crate::Transport for QuicConnection {
    fn send_datagram(&mut self, data: &[u8]) -> io::Result<()> {
        if data.len() > crate::transport::DEFAULT_MAX_DATAGRAM_SIZE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "datagram exceeds 1200 bytes",
            ));
        }
        self.conn
            .send_datagram(Bytes::copy_from_slice(data))
            .map_err(|e| io::Error::new(io::ErrorKind::WouldBlock, e))
    }

    fn recv_datagram(&mut self) -> io::Result<Option<Vec<u8>>> {
        match self.handle.block_on(self.conn.read_datagram()) {
            Ok(bytes) => Ok(Some(bytes.to_vec())),
            Err(e) => Err(io::Error::new(io::ErrorKind::ConnectionAborted, e)),
        }
    }

    fn max_datagram_size(&self) -> usize {
        crate::transport::DEFAULT_MAX_DATAGRAM_SIZE
    }
}

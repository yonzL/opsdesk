//! 按平面拆分的 QUIC 连接。
//!
//! 单流兼容模式仍由 [`crate::sync_conn::QuicConnection`] 提供；本模块在同一个
//! QUIC 连接上开 8 条双向流，第 `ch` 条流承载 `opsdesk_proto` 的 channel `ch`：
//!
//! - ch0 control（JSON）
//! - ch1 input
//! - ch2 video
//! - ch3 file
//! - ch4 cursor
//! - ch5 audio
//! - ch6 feedback
//! - ch7 clipboard
//!
//! 为了让服务端能看到客户端打开的流，客户端在每条流上先写一个零长度
//! 握手帧；读取线程会丢弃零长度帧。之后每个 `opsdesk_proto::Connection::send` 按
//! 首字节 channel 路由到对应流，`recv` 由后台读取线程汇聚。
//!
//! 阻塞边界与 `sync_conn` 相同：`send/recv` 不能在 tokio worker 内调用。

use std::io;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use opsdesk_proto::Connection as _;
use quinn::{Connection, ReadExactError, RecvStream, SendStream};
use tokio::runtime::Handle;

use crate::sync_conn::QuicConnection;

const PLANES: usize = 8;
const MAX_MESSAGE: usize = 64 << 20;

/// 发送优先级：control 最高，文件最低；数值越大越先发。
const PRIORITIES: [i32; PLANES] = [100, 90, 50, 10, 60, 40, 30, 20];

/// 8 条 QUIC bidi 流上的同步多平面连接。
pub struct PlaneConnection {
    conn: Connection,
    handle: Handle,
    senders: Vec<SendStream>,
    tx: mpsc::Sender<(u8, Vec<u8>)>,
    rx: Receiver<(u8, Vec<u8>)>,
    active_readers: Arc<AtomicUsize>,
    readers: Vec<JoinHandle<()>>,
}

impl PlaneConnection {
    /// 客户端：打开 8 条流并写入零长度握手帧。
    pub fn open(conn: Connection, handle: Handle) -> io::Result<Self> {
        let mut streams = Vec::with_capacity(PLANES);
        for _ in 0..PLANES {
            streams.push(QuicConnection::open(conn.clone(), handle.clone())?);
        }
        for stream in &mut streams {
            stream.send(&[])?;
        }
        Self::from_streams(conn, handle, streams)
    }

    /// 当前 8 条发送流的 QUIC 优先级；closed 流按 0 返回。
    pub fn priorities(&self) -> [i32; PLANES] {
        std::array::from_fn(|i| self.senders[i].priority().unwrap_or(0))
    }

    /// 动态调整某条发送流的优先级；channel 越界返回 `InvalidInput`。
    pub fn set_priority(&mut self, channel: usize, priority: i32) -> io::Result<()> {
        if channel >= PLANES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("channel {channel} out of range"),
            ));
        }
        self.senders[channel].set_priority(priority).map_err(|e| {
            io::Error::new(
                io::ErrorKind::BrokenPipe,
                format!("set stream priority: {e}"),
            )
        })
    }

    /// 一次性设置 8 条流的优先级；任一失败前的改动保留。
    pub fn set_priorities(&mut self, priorities: [i32; PLANES]) -> io::Result<()> {
        for (channel, priority) in priorities.into_iter().enumerate() {
            self.set_priority(channel, priority)?;
        }
        Ok(())
    }

    /// 主动为某 channel 开一条额外 bidi 流；对端用 [`Self::accept_extra`] 接收。
    ///
    /// 新流首帧是一个字节的 channel，用作对端路由提示；之后该 channel 的
    /// 发送改走新流，旧写流被替换并关闭。
    pub fn open_extra(&mut self, channel: usize) -> io::Result<()> {
        if channel >= PLANES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("channel {channel} out of range"),
            ));
        }
        let mut stream = QuicConnection::open(self.conn.clone(), self.handle.clone())?;
        stream.send(&[channel as u8])?;
        let (_conn, send, recv, stream_handle) = stream.into_parts();
        send.set_priority(PRIORITIES[channel]).map_err(|e| {
            io::Error::new(
                io::ErrorKind::BrokenPipe,
                format!("set stream priority: {e}"),
            )
        })?;
        let tx = self.tx.clone();
        let active = self.active_readers.clone();
        active.fetch_add(1, Ordering::SeqCst);
        self.readers.push(thread::spawn(move || {
            read_loop(channel as u8, recv, stream_handle, tx, active);
        }));
        self.senders[channel] = send;
        Ok(())
    }

    /// 接受对端 [`Self::open_extra`] 打开的额外流，返回 channel。
    pub fn accept_extra(&mut self) -> io::Result<u8> {
        let mut stream = QuicConnection::accept(self.conn.clone(), self.handle.clone())?;
        let hint = stream
            .recv()?
            .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "missing channel hint"))?;
        if hint.len() != 1 || hint[0] as usize >= PLANES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "bad channel hint",
            ));
        }
        let channel = hint[0];
        let (_conn, send, recv, stream_handle) = stream.into_parts();
        send.set_priority(PRIORITIES[channel as usize])
            .map_err(|e| {
                io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    format!("set stream priority: {e}"),
                )
            })?;
        let tx = self.tx.clone();
        let active = self.active_readers.clone();
        active.fetch_add(1, Ordering::SeqCst);
        self.readers.push(thread::spawn(move || {
            read_loop(channel, recv, stream_handle, tx, active);
        }));
        self.senders[channel as usize] = send;
        Ok(channel)
    }

    /// 服务端：接受客户端打开的 8 条流。
    pub fn accept(conn: Connection, handle: Handle) -> io::Result<Self> {
        let mut streams = Vec::with_capacity(PLANES);
        for _ in 0..PLANES {
            streams.push(QuicConnection::accept(conn.clone(), handle.clone())?);
        }
        Self::from_streams(conn, handle, streams)
    }

    fn from_streams(
        conn: Connection,
        handle: Handle,
        streams: Vec<QuicConnection>,
    ) -> io::Result<Self> {
        let mut senders = Vec::with_capacity(PLANES);
        let mut readers = Vec::with_capacity(PLANES);
        let (tx, rx) = mpsc::channel();
        let active_readers = Arc::new(AtomicUsize::new(0));

        for (channel, stream) in streams.into_iter().enumerate() {
            let (_conn, send, recv, stream_handle) = stream.into_parts();
            send.set_priority(PRIORITIES[channel]).map_err(|e| {
                io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    format!("set stream priority: {e}"),
                )
            })?;
            senders.push(send);
            let tx = tx.clone();
            let active = active_readers.clone();
            active.fetch_add(1, Ordering::SeqCst);
            readers.push(thread::spawn(move || {
                read_loop(channel as u8, recv, stream_handle, tx, active);
            }));
        }

        Ok(Self {
            conn,
            handle,
            senders,
            tx,
            rx,
            active_readers,
            readers,
        })
    }

    fn write_message(send: &mut SendStream, handle: &Handle, body: &[u8]) -> io::Result<()> {
        if body.len() > MAX_MESSAGE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "message too large",
            ));
        }
        let len = (body.len() as u32).to_be_bytes();
        handle
            .block_on(async {
                send.write_all(&len).await?;
                send.write_all(body).await?;
                Ok::<(), quinn::WriteError>(())
            })
            .map_err(|e| io::Error::new(io::ErrorKind::BrokenPipe, e))
    }
}

fn read_loop(
    channel: u8,
    mut recv: RecvStream,
    handle: Handle,
    tx: mpsc::Sender<(u8, Vec<u8>)>,
    active: Arc<AtomicUsize>,
) {
    loop {
        match read_message(&mut recv, &handle) {
            Ok(Some(body)) if !body.is_empty() => {
                if tx.send((channel, body)).is_err() {
                    break;
                }
            }
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => break,
        }
    }
    active.fetch_sub(1, Ordering::SeqCst);
}

fn read_message(recv: &mut RecvStream, handle: &Handle) -> io::Result<Option<Vec<u8>>> {
    let mut len = [0u8; 4];
    match handle.block_on(recv.read_exact(&mut len)) {
        Ok(()) => {}
        Err(ReadExactError::FinishedEarly(0)) => return Ok(None),
        Err(ReadExactError::FinishedEarly(n)) => {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("peer closed after {n} length bytes"),
            ))
        }
        Err(ReadExactError::ReadError(e)) => return Err(io::Error::new(io::ErrorKind::Other, e)),
    }
    let n = u32::from_be_bytes(len) as usize;
    if n > MAX_MESSAGE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("message too large: {n}"),
        ));
    }
    let mut body = vec![0u8; n];
    handle
        .block_on(recv.read_exact(&mut body))
        .map_err(|e| match e {
            ReadExactError::FinishedEarly(0) => {
                io::Error::new(io::ErrorKind::UnexpectedEof, "peer closed")
            }
            ReadExactError::FinishedEarly(n) => io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!("peer closed after {n} body bytes"),
            ),
            ReadExactError::ReadError(e) => io::Error::new(io::ErrorKind::Other, e),
        })?;
    Ok(Some(body))
}

impl opsdesk_proto::Connection for PlaneConnection {
    fn recv(&mut self) -> io::Result<Option<Vec<u8>>> {
        loop {
            match self.rx.recv_timeout(Duration::from_millis(10)) {
                Ok((_, body)) => return Ok(Some(body)),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if self.active_readers.load(Ordering::SeqCst) == 0 {
                        return Ok(None);
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(None),
            }
        }
    }

    fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        let Some(&channel) = bytes.first() else {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty message"));
        };
        let send = self
            .senders
            .get_mut(channel as usize)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "channel > 7"))?;
        Self::write_message(send, &self.handle, bytes)
    }

    fn close(&mut self) -> io::Result<()> {
        for send in &mut self.senders {
            let _ = send.finish();
        }
        self.conn.close(0u32.into(), b"opsdesk plane closed");
        for reader in self.readers.drain(..) {
            let _ = reader.join();
        }
        Ok(())
    }
}

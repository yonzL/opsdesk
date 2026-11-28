//! 按平面拆分的 QUIC 连接。
//!
//! 单流兼容模式仍由 [`crate::sync_conn::QuicConnection`] 提供；本模块在同一个
//! QUIC 连接上开 8 条双向流，第 `ch` 条流承载 `aerlyn_wire` 的 channel `ch`：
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
//! 握手帧；读取线程会丢弃零长度帧。之后每个 `aerlyn_wire::Connection::send` 按
//! 首字节 channel 路由到对应流，`recv` 由后台读取线程汇聚。
//!
//! 阻塞边界与 `sync_conn` 相同：`send/recv` 不能在 tokio worker 内调用。

use std::collections::VecDeque;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use aerlyn_wire::MessageIo as _;
use quinn::{Connection, ReadExactError, RecvStream, SendStream};
use tokio::runtime::Handle;

use crate::sync_conn::QuicConnection;

const PLANES: usize = 8;
const MAX_MESSAGE: usize = 64 << 20;

/// 发送优先级：control 最高，文件最低；数值越大越先发。
const PRIORITIES: [i32; PLANES] = [100, 90, 50, 10, 60, 40, 30, 20];
pub const DEFAULT_MULTISTREAM: bool = true;

/// 视频发送泵的整帧邮箱：容量 1，满时丢弃最旧整帧。
struct VideoMailbox {
    queue: Mutex<VecDeque<Vec<Vec<u8>>>>,
    ready: Condvar,
    closed: AtomicBool,
    dropped: AtomicU64,
}

impl VideoMailbox {
    fn new() -> Self {
        Self {
            queue: Mutex::new(VecDeque::new()),
            ready: Condvar::new(),
            closed: AtomicBool::new(false),
            dropped: AtomicU64::new(0),
        }
    }

    fn push(&self, frames: Vec<Vec<u8>>) -> io::Result<()> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "video writer is closed",
            ));
        }
        let mut queue = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        while queue.len() >= 1 {
            queue.pop_front();
            self.dropped.fetch_add(1, Ordering::SeqCst);
        }
        queue.push_back(frames);
        self.ready.notify_one();
        Ok(())
    }

    fn try_pop(&self) -> Option<Vec<Vec<u8>>> {
        let mut queue = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        queue.pop_front()
    }

    /// 阻塞取下一批，直到有内容或邮箱被关闭。
    fn pop_blocking(&self) -> Option<Vec<Vec<u8>>> {
        let mut queue = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(frames) = queue.pop_front() {
                return Some(frames);
            }
            if self.closed.load(Ordering::SeqCst) {
                return None;
            }
            let (guard, _) = self
                .ready
                .wait_timeout(queue, Duration::from_millis(50))
                .unwrap_or_else(|e| e.into_inner());
            queue = guard;
        }
    }

    fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.ready.notify_all();
    }

    fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::SeqCst)
    }
}

enum WriteCommand {
    Message(Vec<u8>),
    Wake,
    Replace {
        channel: usize,
        send: Arc<Mutex<SendStream>>,
    },
    Flush(mpsc::Sender<()>),
    Shutdown,
}

struct PlaneWriter {
    handle: Handle,
    senders: Vec<Arc<Mutex<SendStream>>>,
    rx: Receiver<WriteCommand>,
    bulk_rx: Receiver<WriteCommand>,
    error: Arc<Mutex<Option<String>>>,
}

impl PlaneWriter {
    fn set_error(&self, error: impl std::fmt::Display) {
        let mut slot = self.error.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_none() {
            *slot = Some(error.to_string());
        }
    }

    fn write_message(&mut self, bytes: &[u8], channel: usize) -> io::Result<()> {
        let send = self
            .senders
            .get_mut(channel)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "channel > 7"))?;
        let mut send = send.lock().unwrap_or_else(|e| e.into_inner());
        PlaneConnection::write_message(&mut send, &self.handle, bytes)
    }

    fn write_video(&mut self, frames: Vec<Vec<u8>>) -> io::Result<()> {
        for frame in frames {
            self.write_message(&frame, 2)?;
        }
        Ok(())
    }

    fn write_command(&mut self, command: WriteCommand) -> io::Result<()> {
        match command {
            WriteCommand::Message(bytes) => {
                let Some(&channel) = bytes.first() else {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, "empty message"));
                };
                self.write_message(&bytes, channel as usize)
            }
            WriteCommand::Wake => Ok(()),
            WriteCommand::Replace { channel, send } => {
                self.senders[channel] = send;
                Ok(())
            }
            WriteCommand::Flush(done) => {
                self.drain_queues()?;
                let _ = done.send(());
                Ok(())
            }
            WriteCommand::Shutdown => Ok(()),
        }
    }

    fn drain_queues(&mut self) -> io::Result<()> {
        while let Ok(command) = self.rx.try_recv() {
            if let WriteCommand::Flush(done) = command {
                let _ = done.send(());
            } else {
                self.write_command(command)?;
            }
        }
        while let Ok(command) = self.bulk_rx.try_recv() {
            if let WriteCommand::Flush(done) = command {
                let _ = done.send(());
            } else {
                self.write_command(command)?;
            }
        }
        Ok(())
    }

    fn run(mut self) {
        loop {
            let command = match self.rx.try_recv() {
                Ok(command) => Some(command),
                Err(mpsc::TryRecvError::Empty) => match self.bulk_rx.try_recv() {
                    Ok(command) => Some(command),
                    Err(mpsc::TryRecvError::Empty) => None,
                    Err(mpsc::TryRecvError::Disconnected) => break,
                },
                Err(mpsc::TryRecvError::Disconnected) => break,
            };
            let command = match command {
                Some(command) => command,
                None => match self.rx.recv_timeout(Duration::from_millis(10)) {
                    Ok(command) => command,
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                },
            };
            if matches!(&command, WriteCommand::Shutdown) {
                break;
            }
            if let Err(e) = self.write_command(command) {
                self.set_error(e);
                break;
            }
        }
        for send in &self.senders {
            let mut send = send.lock().unwrap_or_else(|e| e.into_inner());
            let _ = send.finish();
        }
    }
}

/// 8 条 QUIC bidi 流上的同步多平面连接。
pub struct PlaneConnection {
    conn: Connection,
    handle: Handle,
    senders: Vec<Arc<Mutex<SendStream>>>,
    write_tx: mpsc::Sender<WriteCommand>,
    bulk_tx: mpsc::Sender<WriteCommand>,
    writer: Option<JoinHandle<()>>,
    video_writer: Option<JoinHandle<()>>,
    writer_error: Arc<Mutex<Option<String>>>,
    video_mailbox: Arc<VideoMailbox>,
    tx: mpsc::Sender<(u8, Vec<u8>)>,
    rx: Receiver<(u8, Vec<u8>)>,
    pending: VecDeque<(u8, Vec<u8>)>,
    active_readers: Arc<AtomicUsize>,
    readers: Vec<JoinHandle<()>>,
    reader_stops: Vec<Arc<AtomicBool>>,
    last_channel: Option<u8>,
}

impl PlaneConnection {
    /// 客户端：打开 8 条流并在每条流首帧写入 channel 号。
    ///
    /// 服务端接受 QUIC 流的顺序不保证等于 channel 顺序，因此必须显式路由。
    pub fn open(conn: Connection, handle: Handle) -> io::Result<Self> {
        let mut streams = Vec::with_capacity(PLANES);
        for channel in 0..PLANES {
            let mut stream = QuicConnection::open(conn.clone(), handle.clone())?;
            stream.send(&[channel as u8])?;
            streams.push(stream);
        }
        Self::from_streams(conn, handle, streams)
    }

    /// 异步视频泵因队列满而丢弃的整帧数量。
    pub fn video_dropped_frames(&self) -> u64 {
        self.video_mailbox.dropped()
    }

    /// 当前 8 条发送流的 QUIC 优先级；closed 流按 0 返回。
    pub fn priorities(&self) -> [i32; PLANES] {
        std::array::from_fn(|i| {
            self.senders[i]
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .priority()
                .unwrap_or(0)
        })
    }

    /// 动态调整某条发送流的优先级；channel 越界返回 `InvalidInput`。
    pub fn set_priority(&mut self, channel: usize, priority: i32) -> io::Result<()> {
        if channel >= PLANES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("channel {channel} out of range"),
            ));
        }
        self.senders[channel]
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .set_priority(priority)
            .map_err(|e| {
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
        self.reader_stops[channel].store(true, Ordering::SeqCst);
        let stop = Arc::new(AtomicBool::new(false));
        self.reader_stops[channel] = stop.clone();
        let tx = self.tx.clone();
        let active = self.active_readers.clone();
        active.fetch_add(1, Ordering::SeqCst);
        self.readers.push(thread::spawn(move || {
            read_loop(channel as u8, recv, stream_handle, tx, active, stop);
        }));
        let send = Arc::new(Mutex::new(send));
        self.senders[channel] = send.clone();
        self.writer_sender(channel)
            .send(WriteCommand::Replace { channel, send })
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "writer closed"))?;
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
        let channel_idx = channel as usize;
        self.reader_stops[channel_idx].store(true, Ordering::SeqCst);
        let stop = Arc::new(AtomicBool::new(false));
        self.reader_stops[channel_idx] = stop.clone();
        let tx = self.tx.clone();
        let active = self.active_readers.clone();
        active.fetch_add(1, Ordering::SeqCst);
        self.readers.push(thread::spawn(move || {
            read_loop(channel, recv, stream_handle, tx, active, stop);
        }));
        let send = Arc::new(Mutex::new(send));
        self.senders[channel_idx] = send.clone();
        self.writer_sender(channel_idx)
            .send(WriteCommand::Replace {
                channel: channel_idx,
                send,
            })
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "writer closed"))?;
        Ok(channel)
    }

    /// 服务端：接受客户端打开的 8 条流，并按首帧 channel 号路由。
    pub fn accept(conn: Connection, handle: Handle) -> io::Result<Self> {
        let mut streams: Vec<Option<QuicConnection>> = (0..PLANES).map(|_| None).collect();
        for _ in 0..PLANES {
            let mut stream = QuicConnection::accept(conn.clone(), handle.clone())?;
            let hint = stream.recv()?.ok_or_else(|| {
                io::Error::new(io::ErrorKind::UnexpectedEof, "missing channel hint")
            })?;
            if hint.len() != 1 || hint[0] as usize >= PLANES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "bad channel hint",
                ));
            }
            let channel = hint[0] as usize;
            if streams[channel].is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("duplicate channel {channel}"),
                ));
            }
            streams[channel] = Some(stream);
        }
        let streams = streams
            .into_iter()
            .map(|stream| {
                stream.ok_or_else(|| {
                    io::Error::new(io::ErrorKind::UnexpectedEof, "missing channel stream")
                })
            })
            .collect::<io::Result<Vec<_>>>()?;
        Self::from_streams(conn, handle, streams)
    }

    fn from_streams(
        conn: Connection,
        handle: Handle,
        streams: Vec<QuicConnection>,
    ) -> io::Result<Self> {
        let mut senders = Vec::with_capacity(PLANES);
        let mut readers = Vec::with_capacity(PLANES);
        let mut reader_stops = Vec::with_capacity(PLANES);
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
            senders.push(Arc::new(Mutex::new(send)));
            let tx = tx.clone();
            let active = active_readers.clone();
            let stop = Arc::new(AtomicBool::new(false));
            reader_stops.push(stop.clone());
            active.fetch_add(1, Ordering::SeqCst);
            readers.push(thread::spawn(move || {
                read_loop(channel as u8, recv, stream_handle, tx, active, stop);
            }));
        }

        let (write_tx, write_rx) = mpsc::channel();
        let (bulk_tx, bulk_rx) = mpsc::channel();
        let video_mailbox = Arc::new(VideoMailbox::new());
        let writer_error = Arc::new(Mutex::new(None));
        let writer = thread::spawn({
            let senders = senders.clone();
            let handle = handle.clone();
            let error = writer_error.clone();
            move || {
                PlaneWriter {
                    handle,
                    senders,
                    rx: write_rx,
                    bulk_rx,
                    error,
                }
                .run();
            }
        });

        // 视频有自己的流，也就该有自己的写线程：一帧视频写满流控窗口时，
        // `write_all` 会阻塞，若和控制/输入共用同一个线程，按键就得排队等它。
        let video_writer = thread::spawn({
            let send = senders[2].clone();
            let handle = handle.clone();
            let mailbox = video_mailbox.clone();
            let error = writer_error.clone();
            move || {
                while let Some(frames) = mailbox.pop_blocking() {
                    for frame in frames {
                        let mut send = send.lock().unwrap_or_else(|e| e.into_inner());
                        if let Err(e) = PlaneConnection::write_message(&mut send, &handle, &frame) {
                            let mut slot = error.lock().unwrap_or_else(|e| e.into_inner());
                            if slot.is_none() {
                                *slot = Some(e.to_string());
                            }
                            return;
                        }
                    }
                }
                let mut send = send.lock().unwrap_or_else(|e| e.into_inner());
                let _ = send.finish();
            }
        });

        Ok(Self {
            conn,
            handle,
            senders,
            write_tx,
            bulk_tx,
            writer: Some(writer),
            video_writer: Some(video_writer),
            writer_error,
            video_mailbox,
            tx,
            rx,
            pending: VecDeque::new(),
            active_readers,
            readers,
            reader_stops,
            last_channel: None,
        })
    }

    fn writer_sender(&self, channel: usize) -> &mpsc::Sender<WriteCommand> {
        if matches!(channel, 3 | 5 | 6 | 7) {
            &self.bulk_tx
        } else {
            &self.write_tx
        }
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
    stop: Arc<AtomicBool>,
) {
    loop {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        match read_message(&mut recv, &handle) {
            Ok(Some(body)) if !body.is_empty() => {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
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

impl aerlyn_wire::MessageIo for PlaneConnection {
    fn recv(&mut self) -> io::Result<Option<Vec<u8>>> {
        if let Some((channel, body)) = self.pending.pop_front() {
            self.last_channel = Some(channel);
            return Ok(Some(body));
        }
        loop {
            match self.rx.recv_timeout(Duration::from_millis(10)) {
                Ok((channel, body)) => {
                    self.last_channel = Some(channel);
                    return Ok(Some(body));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if self.active_readers.load(Ordering::SeqCst) == 0 {
                        return Ok(None);
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(None),
            }
        }
    }

    fn recv_control(&mut self) -> io::Result<Option<Vec<u8>>> {
        <Self as crate::Transport>::recv_channel(self, aerlyn_wire::channel::CH_CONTROL)
    }

    fn recv_timeout(&mut self, timeout: Duration) -> io::Result<Option<Vec<u8>>> {
        if let Some((channel, body)) = self.pending.pop_front() {
            self.last_channel = Some(channel);
            return Ok(Some(body));
        }
        if self.active_readers.load(Ordering::SeqCst) == 0 {
            return match self.rx.try_recv() {
                Ok((channel, body)) => {
                    self.last_channel = Some(channel);
                    Ok(Some(body))
                }
                Err(_) => Ok(None),
            };
        }
        match self.rx.recv_timeout(timeout) {
            Ok((channel, body)) => {
                self.last_channel = Some(channel);
                Ok(Some(body))
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if self.active_readers.load(Ordering::SeqCst) == 0 {
                    match self.rx.try_recv() {
                        Ok((channel, body)) => {
                            self.last_channel = Some(channel);
                            Ok(Some(body))
                        }
                        Err(_) => Ok(None),
                    }
                } else {
                    Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "plane receive timed out",
                    ))
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => Ok(None),
        }
    }

    fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        let Some(&channel) = bytes.first() else {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty message"));
        };
        if channel as usize >= PLANES {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "channel > 7"));
        }
        if let Some(error) = self
            .writer_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, error));
        }
        let tx = if matches!(channel, 3 | 5 | 6 | 7) {
            &self.bulk_tx
        } else {
            &self.write_tx
        };
        tx.send(WriteCommand::Message(bytes.to_vec()))
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "writer closed"))
    }

    fn flush(&mut self) -> io::Result<()> {
        let (tx, rx) = mpsc::channel();
        self.write_tx
            .send(WriteCommand::Flush(tx))
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "writer closed"))?;
        rx.recv()
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "writer closed while flushing"))
    }

    fn close(&mut self) -> io::Result<()> {
        for stop in &self.reader_stops {
            stop.store(true, Ordering::SeqCst);
        }
        let _ = self.write_tx.send(WriteCommand::Shutdown);
        // Let the writer finish every send stream first. Closing the QUIC
        // connection earlier discards the tail of the last stream (notably
        // FileEnd), which surfaces as UnexpectedEof on the peer.
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
        self.video_mailbox.close();
        if let Some(video) = self.video_writer.take() {
            let _ = video.join();
        }
        self.conn.close(0u32.into(), b"aerlyn plane closed");
        for reader in self.readers.drain(..) {
            let _ = reader.join();
        }
        if let Some(error) = self
            .writer_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, error));
        }
        Ok(())
    }
}

impl crate::Transport for PlaneConnection {
    fn last_channel(&self) -> Option<u8> {
        self.last_channel
    }

    fn set_stream_priorities(&mut self, priorities: [i32; 8]) -> io::Result<()> {
        self.set_priorities(priorities)
    }

    fn stream_priorities(&self) -> Option<[i32; 8]> {
        Some(self.priorities())
    }

    fn recv_channel(&mut self, channel: u8) -> io::Result<Option<Vec<u8>>> {
        if let Some(pos) = self
            .pending
            .iter()
            .position(|(queued, _)| *queued == channel)
        {
            let body = self.pending.remove(pos).map(|(_, body)| body);
            if body.is_some() {
                self.last_channel = Some(channel);
            }
            return Ok(body);
        }
        loop {
            match self.rx.recv_timeout(Duration::from_millis(10)) {
                Ok((queued, body)) if queued == channel => {
                    self.last_channel = Some(channel);
                    return Ok(Some(body));
                }
                Ok((queued, body)) => self.pending.push_back((queued, body)),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if self.active_readers.load(Ordering::SeqCst) == 0 && self.pending.is_empty() {
                        return Ok(None);
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(None),
            }
        }
    }

    fn supports_async_video(&self) -> bool {
        true
    }

    fn send_video_batch(&mut self, frames: Vec<Vec<u8>>) -> io::Result<()> {
        if frames.is_empty() {
            return Ok(());
        }
        self.video_mailbox.push(frames)?;
        let _ = self.write_tx.send(WriteCommand::Wake);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_mailbox_keeps_latest_whole_batch() {
        let mailbox = VideoMailbox::new();
        mailbox.push(vec![vec![1, 1], vec![1, 2]]).unwrap();
        mailbox.push(vec![vec![2, 1], vec![2, 2]]).unwrap();
        mailbox.push(vec![vec![3, 1], vec![3, 2]]).unwrap();
        assert_eq!(mailbox.dropped(), 2);
        let latest = mailbox.try_pop().expect("latest batch");
        assert_eq!(latest, vec![vec![3, 1], vec![3, 2]]);
        mailbox.close();
        assert!(mailbox.try_pop().is_none());
    }
}

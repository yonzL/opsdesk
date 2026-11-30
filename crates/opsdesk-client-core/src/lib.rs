//! opsdesk-client 的协议核心：基于 aerlyn_wire 完成握手、VideoConfig、VideoReady、
//! CodecConfig，并提供常驻 `ClientSession` 收发 control 与六个数据平面。
//! UI/渲染/解码器不在本 crate 范围。

use std::io;

pub mod heartbeat;
pub mod watchdog;

pub use heartbeat::{Heartbeat, HeartbeatAction, DEFAULT_INTERVAL_MS, DEFAULT_MAX_MISSES};
pub use watchdog::{
    run_session_with_watchdog, run_with_watchdog, SessionRunError, WatchdogError, WatchdogPolicy,
    WatchdogSession,
};

use aerlyn_wire::{
    channel, client_handshake, client_resume,
    data::{ClipAck, CursorPos, FileAck, InputBatch, InputError, InputEvent},
    payload::{AudioFrame, ClipData, FileChunk, FileChunkZstdPayload, PayloadError},
    plane::type_id,
    plane_message::PlaneMessage,
    transfer::{FileSendWindow, FileWindowConfig},
    ClientConfig as HandshakeClientConfig, CodecConfig, ControlMessage, FileDone, FileEnd, FileGet,
    FileOffer, FileResumeHint, FragmentError, FrameAck, HandshakeError, MachineError, MediaError,
    MediaHeader, NetReport, Pong, ReassembledFrame, RequestKeyframe, Role, Session, SessionMachine,
    Side, Signer, SliceNack, SliceRecovery, StreamEnd, StreamHello, VideoConfig, VideoDatagram,
    VideoDatagramError, VideoDatagramFrame, VideoDatagramReassembler, VideoReady, VideoReassembler,
    CH_AUDIO, CH_CLIPBOARD, CH_CURSOR, CH_FEEDBACK, CH_FILE, CH_INPUT, CH_VIDEO,
};
use sha2::{Digest, Sha256};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use opsdesk_net::{DecodedPlaneEvent, PlaneEvent, PlaneIo, Transport};

/// 等 `VideoReady`/`CodecConfig` 的总预算：握手完成后对端立即发，10 s 不回就是出了问题。
const SETUP_BUDGET: std::time::Duration = std::time::Duration::from_secs(10);
/// 文件类控制请求（`FileOffer` / `FileGet`）的等待时间。
const FILE_REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
/// 文件流里等下一块/下一条 ack 的最长时间。
///
/// 链路 0.5–0.8 MB/s 下 1 MiB 块约 2 s，留 5 倍余量；长时间收不到任何东西就把
/// 会话当死链处理，而不是像旧实现那样无限等下去。
const FILE_STALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

use std::io::ErrorKind as io_kind;

/// 带超时地拿一条平面事件。
///
/// 有的 transport（单流兼容适配器 `QuicConnection`）不支持读超时，`recv_timeout` 会
/// 回 `Unsupported`；那种情况下退回阻塞读——至少不比加超时之前更差。产品路径走
/// `PlaneConnection`，超时是真生效的。
fn recv_event_bounded<C: Transport>(
    io: &mut PlaneIo<C>,
    timeout: std::time::Duration,
) -> io::Result<PlaneEvent> {
    match io.recv_timeout(timeout) {
        Err(e) if e.kind() == io_kind::Unsupported => io.recv(),
        other => other,
    }
}

pub struct ClientConfig {
    pub handshake: HandshakeClientConfig,
    pub video: VideoConfig,
}

#[derive(Debug)]
pub struct Connected {
    pub session: Session,
    pub machine: SessionMachine,
    pub ready: VideoReady,
    pub codec_config: CodecConfig,
    pub frame: MediaHeader,
    pub ack: FrameAck,
}

#[derive(Debug)]
pub enum ClientError {
    Handshake(HandshakeError),
    Io(io::Error),
    Media(MediaError),
    Machine(MachineError),
    Input(InputError),
    Payload(PayloadError),
    Fragment(FragmentError),
    VideoDatagram(VideoDatagramError),
    Protocol(String),
}

impl From<HandshakeError> for ClientError {
    fn from(e: HandshakeError) -> Self {
        Self::Handshake(e)
    }
}
impl From<io::Error> for ClientError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}
impl From<MediaError> for ClientError {
    fn from(e: MediaError) -> Self {
        Self::Media(e)
    }
}
impl From<MachineError> for ClientError {
    fn from(e: MachineError) -> Self {
        Self::Machine(e)
    }
}
impl From<InputError> for ClientError {
    fn from(e: InputError) -> Self {
        Self::Input(e)
    }
}
impl From<FragmentError> for ClientError {
    fn from(e: FragmentError) -> Self {
        Self::Fragment(e)
    }
}
impl From<PayloadError> for ClientError {
    fn from(e: PayloadError) -> Self {
        Self::Payload(e)
    }
}

impl From<VideoDatagramError> for ClientError {
    fn from(e: VideoDatagramError) -> Self {
        Self::VideoDatagram(e)
    }
}

pub fn connect<C: Transport>(
    mut conn: C,
    cfg: &ClientConfig,
    signer: &dyn Signer,
) -> Result<Connected, ClientError> {
    let session = client_handshake(&mut conn, &cfg.handshake, signer)?;
    let mut machine = SessionMachine::new(Side::Client, Role::Control);

    channel::write_control_msg(&mut conn, &ControlMessage::VideoConfig(cfg.video.clone()))?;
    machine.begin_local_video(&cfg.video);

    let mut ready: Option<VideoReady> = None;
    let mut codec_config: Option<CodecConfig> = None;
    while ready.is_none() || codec_config.is_none() {
        let msg = channel::read_control_msg(&mut conn)?;
        let replies = machine.handle(&msg)?;
        for reply in replies {
            channel::write_control_msg(&mut conn, &reply)?;
        }
        match msg {
            ControlMessage::VideoReady(r) => ready = Some(r),
            ControlMessage::CodecConfig(c) => codec_config = Some(c),
            ControlMessage::Bye(b) => {
                return Err(ClientError::Protocol(format!(
                    "server bye {}: {}",
                    b.code, b.reason
                )))
            }
            _ => {}
        }
    }

    let frame = channel::read_frame(&mut conn)?;
    if frame.channel != CH_VIDEO || frame.type_id != 1 {
        return Err(ClientError::Protocol("expected video frame".into()));
    }
    let header = MediaHeader::decode(&frame.payload)?;
    let ack = FrameAck {
        ack_frame_id: header.frame_id,
        recv_ts_us: 1_000_010,
        decode_done_us: 3_000,
        queue_depth: 0,
        dropped: 0,
    };
    channel::write_frame(
        &mut conn,
        CH_FEEDBACK,
        type_id::feedback::FRAME_ACK,
        0,
        &ack.encode(),
    )?;
    conn.flush()?;

    Ok(Connected {
        session,
        machine,
        ready: ready.expect("ready set"),
        codec_config: codec_config.expect("codec config set"),
        frame: header,
        ack,
    })
}

/// 断线重建时客户端需要保留的最小会话状态。
///
/// 只保存恢复所需字段；`PlaneIo`、连接和在途窗口必须由新连接重建。
#[derive(Debug, Clone)]
pub struct ClientResumeState {
    pub session: Session,
    pub ready: VideoReady,
    pub codec_config: CodecConfig,
    pub last_frame_id: u32,
    pub last_input_seq: u32,
}

/// 常驻 client 会话：协商只做一次，之后 control 与六个数据平面共用一条连接。
pub struct ClientSession<C: Transport> {
    pub session: Session,
    pub ready: VideoReady,
    pub codec_config: CodecConfig,
    pub io: PlaneIo<C>,
    /// 默认可靠视频路径的缺片恢复状态；收帧时自动 NACK/20 ms 请求关键帧。
    pub recovery: SliceRecovery,
}

impl<C: Transport> ClientSession<C> {
    pub fn connect(
        mut conn: C,
        cfg: &ClientConfig,
        signer: &dyn Signer,
    ) -> Result<Self, ClientError> {
        let session = client_handshake(&mut conn, &cfg.handshake, signer)?;
        let mut io = PlaneIo::new(conn, Side::Client, Role::Control);
        io.send_control(&ControlMessage::VideoConfig(cfg.video.clone()))?;
        io.machine_mut().begin_local_video(&cfg.video);

        let mut ready: Option<VideoReady> = None;
        let mut codec_config: Option<CodecConfig> = None;
        // 协商结果也要有截止时间：`recv()` 是阻塞的，被控端不回就永远转圈。
        let deadline = std::time::Instant::now() + SETUP_BUDGET;
        while ready.is_none() || codec_config.is_none() {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return Err(ClientError::Protocol(
                    "等待被控端 VideoReady/CodecConfig 超时".into(),
                ));
            }
            let event = match recv_event_bounded(&mut io, left) {
                Ok(ev) => ev,
                Err(e) if e.kind() == io_kind::WouldBlock => {
                    return Err(ClientError::Protocol(
                        "等待被控端 VideoReady/CodecConfig 超时".into(),
                    ))
                }
                Err(e) => return Err(ClientError::Io(e)),
            };
            match event {
                PlaneEvent::Control(ControlMessage::VideoReady(r)) => ready = Some(r),
                PlaneEvent::Control(ControlMessage::CodecConfig(c)) => codec_config = Some(c),
                PlaneEvent::Control(ControlMessage::Bye(b)) => {
                    return Err(ClientError::Protocol(format!(
                        "server bye {}: {}",
                        b.code, b.reason
                    )))
                }
                _ => {}
            }
        }

        Ok(Self {
            session,
            ready: ready.expect("ready set"),
            codec_config: codec_config.expect("codec config set"),
            io,
            recovery: SliceRecovery::new(),
        })
    }

    /// 在已建立的 TLS 连接上恢复上一会话；媒体描述沿用 `ready`/`codec_config`，
    /// 帧号与输入序号从上一会话继续。
    pub fn resume(
        mut conn: C,
        session: &Session,
        last_frame_id: u32,
        last_input_seq: u32,
        ready: VideoReady,
        codec_config: CodecConfig,
    ) -> Result<Self, ClientError> {
        let resumed = client_resume(&mut conn, session, last_frame_id, last_input_seq)?;
        let mut io = PlaneIo::new(conn, Side::Client, Role::Control);
        io.machine_mut().note_frame(last_frame_id);
        io.machine_mut().note_input(last_input_seq);
        Ok(Self {
            session: resumed,
            ready,
            codec_config,
            io,
            recovery: SliceRecovery::new(),
        })
    }

    /// 恢复被拒绝时在同一连接上回退到完整 `Hello`。
    ///
    /// `ResumeDenied` 表示服务端拒绝了票据；此时连接仍可用，重新走
    /// [`ClientSession::connect`]。TLS/IO/协议错误不回退。
    pub fn resume_or_connect(
        mut conn: C,
        cfg: &ClientConfig,
        signer: &dyn Signer,
        session: &Session,
        last_frame_id: u32,
        last_input_seq: u32,
        ready: VideoReady,
        codec_config: CodecConfig,
    ) -> Result<Self, ClientError> {
        match client_resume(&mut conn, session, last_frame_id, last_input_seq) {
            Ok(resumed) => {
                let mut io = PlaneIo::new(conn, Side::Client, Role::Control);
                io.machine_mut().note_frame(last_frame_id);
                io.machine_mut().note_input(last_input_seq);
                Ok(Self {
                    session: resumed,
                    ready,
                    codec_config,
                    io,
                    recovery: SliceRecovery::new(),
                })
            }
            Err(HandshakeError::ResumeDenied(_)) => Self::connect(conn, cfg, signer),
            Err(e) => Err(e.into()),
        }
    }

    /// 摘出自动重连所需的会话状态；连接本身不进入状态。
    pub fn resume_state(&self) -> ClientResumeState {
        ClientResumeState {
            session: self.session.clone(),
            ready: self.ready.clone(),
            codec_config: self.codec_config.clone(),
            last_frame_id: self.io.machine().last_frame_id,
            last_input_seq: self.io.machine().last_input_seq.unwrap_or(0),
        }
    }

    /// 用新连接尝试恢复；服务端拒绝票据时在同一新连接上回退完整 `Hello`。
    pub fn resume_or_connect_from_state(
        conn: C,
        cfg: &ClientConfig,
        signer: &dyn Signer,
        state: ClientResumeState,
    ) -> Result<Self, ClientError> {
        Self::resume_or_connect(
            conn,
            cfg,
            signer,
            &state.session,
            state.last_frame_id,
            state.last_input_seq,
            state.ready,
            state.codec_config,
        )
    }

    pub fn send_control(&mut self, msg: &ControlMessage) -> Result<(), ClientError> {
        self.io.send_control(msg)?;
        Ok(())
    }

    /// Drive the R3 heartbeat; returns the ping sequence when one was sent.
    pub fn heartbeat_poll(
        &mut self,
        heartbeat: &mut Heartbeat,
        now_ms: u64,
    ) -> Result<Option<u32>, ClientError> {
        match heartbeat.poll(now_ms) {
            HeartbeatAction::Idle => Ok(None),
            HeartbeatAction::SendPing(ping) => {
                let seq = ping.seq;
                self.send_control(&ControlMessage::Ping(ping))?;
                Ok(Some(seq))
            }
            HeartbeatAction::Dead { misses, last_seq } => Err(ClientError::Protocol(format!(
                "heartbeat timeout after {misses} misses (last seq {last_seq:?})"
            ))),
        }
    }

    /// Feed a received pong back into the heartbeat monitor.
    pub fn heartbeat_on_pong(
        &mut self,
        heartbeat: &mut Heartbeat,
        pong: &Pong,
        now_ms: u64,
    ) -> bool {
        let matched = heartbeat.on_pong(pong, now_ms);
        if matched {
            if let Some(rtt_ms) = heartbeat.last_rtt_ms() {
                self.io.machine_mut().sample_rtt(rtt_ms);
            }
        }
        matched
    }

    pub fn send_frame(
        &mut self,
        channel: u8,
        type_id: u16,
        flags: u16,
        payload: &[u8],
    ) -> Result<(), ClientError> {
        self.io.send_frame(channel, type_id, flags, payload)?;
        Ok(())
    }

    /// 排空异步写队列（文件/音频/剪贴板与视频泵）。
    pub fn flush(&mut self) -> Result<(), ClientError> {
        self.io.flush()?;
        Ok(())
    }

    /// 优雅关闭：排空写队列并结束所有发送流。
    pub fn close(&mut self) -> Result<(), ClientError> {
        self.io.close()?;
        Ok(())
    }

    pub fn send_ack(&mut self, ack: &FrameAck) -> Result<(), ClientError> {
        self.send_frame(CH_FEEDBACK, type_id::feedback::FRAME_ACK, 0, &ack.encode())?;
        self.io.machine_mut().note_frame(ack.ack_frame_id);
        Ok(())
    }

    pub fn send_input(&mut self, input: &InputBatch) -> Result<(), ClientError> {
        let body = input.encode()?;
        self.send_frame(CH_INPUT, type_id::input::INPUT_BATCH, 0, &body)?;
        self.io.machine_mut().note_input(input.seq);
        Ok(())
    }

    /// 自动递增输入序号；返回实际使用的 `seq`。
    pub fn send_next_input(
        &mut self,
        ts_us: u64,
        monitor: u8,
        events: Vec<InputEvent>,
    ) -> Result<u32, ClientError> {
        let seq = self
            .io
            .machine()
            .last_input_seq
            .map(|s| s.wrapping_add(1))
            .unwrap_or(1);
        self.send_input(&InputBatch {
            seq,
            ts_us,
            monitor,
            events,
        })?;
        Ok(seq)
    }

    pub fn send_file_chunk(&mut self, chunk: &FileChunk) -> Result<(), ClientError> {
        let body = chunk.encode()?;
        self.send_frame(CH_FILE, type_id::file::FILE_CHUNK, 0, &body)
    }

    pub fn send_file_chunk_zstd(
        &mut self,
        chunk: &FileChunkZstdPayload,
    ) -> Result<(), ClientError> {
        let body = chunk.encode()?;
        self.send_frame(CH_FILE, type_id::file::FILE_CHUNK_ZSTD, 0, &body)
    }

    pub fn send_file_ack(&mut self, ack: &FileAck) -> Result<(), ClientError> {
        self.send_frame(CH_FILE, type_id::file::FILE_ACK, 0, &ack.encode())
    }

    pub fn send_file_resume_hint(&mut self, hint: &FileResumeHint) -> Result<(), ClientError> {
        self.send_frame(CH_FILE, type_id::file::FILE_RESUME_HINT, 0, &hint.encode())
    }

    pub fn send_file_end(&mut self, end: &FileEnd) -> Result<(), ClientError> {
        self.send_frame(CH_FILE, type_id::file::FILE_END, 0, &end.encode())
    }

    /// 文件请求里等一条回复：有截止时间，且把被控端的 `Error`/`Bye` 当失败返回。
    ///
    /// 旧实现只认 `FileError`/`FileDone`，而被控端对非法路径、磁盘不足这类错误用的是
    /// 控制面的 `Error`（`req_id` = task_id）——客户端于是在 `recv()` 上永远等下去，
    /// 传输队列卡在“进行中”。
    fn recv_file_event(
        &mut self,
        task_id: u32,
        budget: std::time::Duration,
    ) -> Result<PlaneEvent, ClientError> {
        let deadline = std::time::Instant::now() + budget;
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return Err(ClientError::Protocol(format!(
                    "文件任务 {task_id} 等待超时（{} s）",
                    budget.as_secs()
                )));
            }
            match recv_event_bounded(&mut self.io, left) {
                Ok(PlaneEvent::Control(ControlMessage::Error(e))) if e.req_id == task_id => {
                    return Err(ClientError::Protocol(format!(
                        "被控端拒绝文件任务 {task_id}：code {}",
                        e.code
                    )))
                }
                Ok(PlaneEvent::Control(ControlMessage::Bye(b))) => {
                    return Err(ClientError::Protocol(format!(
                        "被控端在文件任务 {task_id} 中断开：{}",
                        b.reason
                    )))
                }
                Ok(ev) => return Ok(ev),
                Err(e) if e.kind() == io_kind::WouldBlock => continue,
                Err(e) => return Err(ClientError::Io(e)),
            }
        }
    }

    /// 控制端发起的完整文件上传（push）。
    ///
    /// 发送 `FileOffer`，等待 `FileAccept`，按窗口读取本地文件并发送
    /// `FILE_CHUNK`，最终发送 `FILE_END` 并等待 `FileDone`。只走原始块；
    /// zstd 上传仍由调用方用 `send_file_chunk_zstd` 自行编排。
    pub fn send_file_stream(
        &mut self,
        path: impl AsRef<Path>,
        dir: &str,
        name: &str,
        task_id: u32,
        block_size: u32,
        credit: u16,
    ) -> Result<FileEnd, ClientError> {
        let path = path.as_ref();
        let size = std::fs::metadata(path)?.len();
        let config = FileWindowConfig::with_block(size, block_size, credit)
            .map_err(|e| ClientError::Protocol(e.to_string()))?;
        let mut sha = Sha256::new();
        {
            let mut source = File::open(path)?;
            let mut buf = [0u8; 256 << 10];
            loop {
                let n = source.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                sha.update(&buf[..n]);
            }
        }
        let digest: [u8; 32] = sha.finalize().into();
        let offer = FileOffer {
            task_id,
            dir: dir.to_owned(),
            name: name.to_owned(),
            size,
            sha256: digest.to_vec(),
            block_size: config.block_size,
            credit: config.credit,
            block_sha_root: Vec::new(),
            mtime_ms: 0,
            conflict: 1,
            compress: false,
            resume: false,
            extensions: Vec::new(),
        };
        self.send_control(&ControlMessage::FileOffer(offer))?;
        let accept = loop {
            match self.recv_file_event(task_id, FILE_REQUEST_TIMEOUT)? {
                PlaneEvent::Control(ControlMessage::FileAccept(accept)) => break accept,
                PlaneEvent::Control(ControlMessage::FileError(info)) => {
                    return Err(ClientError::Protocol(format!(
                        "file offer rejected: {} {}",
                        info.code, info.detail
                    )))
                }
                PlaneEvent::Control(ControlMessage::Bye(bye)) => {
                    return Err(ClientError::Protocol(format!(
                        "host closed during file offer: {}",
                        bye.reason
                    )))
                }
                _ => {}
            }
        };
        let mut window = FileSendWindow::new(config);
        window
            .resume_at(accept.resume_offset)
            .map_err(|e| ClientError::Protocol(e.to_string()))?;
        let mut source = File::open(path)?;
        loop {
            let mut sent = false;
            while let Some((offset, len)) = window.next_chunk() {
                source.seek(SeekFrom::Start(offset))?;
                let mut data = vec![0u8; len as usize];
                source.read_exact(&mut data)?;
                self.send_file_chunk(&FileChunk { offset, data })?;
                sent = true;
            }
            if window.is_complete() {
                break;
            }
            if sent {
                self.flush()?;
                continue;
            }
            match self.recv_file_event(task_id, FILE_STALL_TIMEOUT)? {
                PlaneEvent::Frame(frame)
                    if frame.channel == CH_FILE && frame.type_id == type_id::file::FILE_ACK =>
                {
                    let ack = FileAck::decode(&frame.payload)?;
                    window
                        .on_ack(ack)
                        .map_err(|e| ClientError::Protocol(e.to_string()))?;
                }
                PlaneEvent::Control(ControlMessage::FileError(info)) => {
                    return Err(ClientError::Protocol(format!(
                        "file transfer failed: {} {}",
                        info.code, info.detail
                    )))
                }
                _ => {}
            }
        }
        let end = FileEnd { sha256: digest };
        self.send_file_end(&end)?;
        self.flush()?;
        loop {
            match self.recv_file_event(task_id, FILE_STALL_TIMEOUT)? {
                PlaneEvent::Control(ControlMessage::FileDone(done)) if done.task_id == task_id => {
                    if !done.ok {
                        return Err(ClientError::Protocol(format!(
                            "file upload rejected: {:?}",
                            done.error_code
                        )));
                    }
                    return Ok(end);
                }
                PlaneEvent::Control(ControlMessage::FileError(info)) => {
                    return Err(ClientError::Protocol(format!(
                        "file upload failed: {} {}",
                        info.code, info.detail
                    )))
                }
                _ => {}
            }
        }
    }

    /// 控制端下载：发送 `FileGet`，等待 `FileMeta`，按顺序块写入本地文件，
    /// 最后发 `FileDone`。只处理原始 `FILE_CHUNK`。
    pub fn download_file(
        &mut self,
        task_id: u32,
        dir: &str,
        name: &str,
        offset: u64,
        path: impl AsRef<Path>,
    ) -> Result<FileEnd, ClientError> {
        self.send_control(&ControlMessage::FileGet(FileGet {
            task_id,
            dir: dir.to_owned(),
            name: name.to_owned(),
            offset,
        }))?;
        // 记下元信息：收完块后要用它校验整体摘要（A-6）
        let (expect_size, expect_sha) = loop {
            match self.recv_file_event(task_id, FILE_REQUEST_TIMEOUT)? {
                PlaneEvent::Control(ControlMessage::FileMeta(meta)) if meta.task_id == task_id => {
                    break (meta.size, meta.sha256.clone())
                }
                PlaneEvent::Control(ControlMessage::FileError(info)) => {
                    return Err(ClientError::Protocol(format!(
                        "file download rejected: {} {}",
                        info.code, info.detail
                    )))
                }
                _ => {}
            }
        };
        let mut file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(path.as_ref())?;
        file.set_len(offset)?;
        file.seek(SeekFrom::Start(offset))?;
        let mut next = offset;
        let end = self.recv_file_chunks(|chunk| {
            file.seek(SeekFrom::Start(chunk.offset))?;
            file.write_all(&chunk.data)?;
            next = chunk.offset + chunk.data.len() as u64;
            Ok::<_, std::io::Error>(FileAck {
                received_upto: next,
                credit: 4,
            })
        })?;
        file.sync_all()?;
        // A-6：整体校验。`FileMeta.sha256` 为空表示对端是老实现（或协议未提供），
        // 此时跳过比对但不假装成功——返回值里仍然是 host 报的 `FileEnd`。
        if !expect_sha.is_empty() {
            let actual = sha256_of_path(&path)?;
            if actual != expect_sha {
                return Err(ClientError::Protocol(format!(
                    "file download digest mismatch: expected {} bytes={} got {} (size {} vs {})",
                    hex32(&expect_sha),
                    expect_sha.len(),
                    hex32(&actual),
                    expect_size,
                    next
                )));
            }
        }
        self.send_control(&ControlMessage::FileDone(FileDone {
            task_id,
            ok: true,
            size: next,
            error_code: None,
        }))?;
        self.flush()?;
        Ok(end)
    }

    pub fn send_cursor_pos(&mut self, pos: &CursorPos) -> Result<(), ClientError> {
        self.send_frame(CH_CURSOR, type_id::cursor::CURSOR_POS, 0, &pos.encode())
    }

    pub fn send_clip(&mut self, clip: &ClipData) -> Result<(), ClientError> {
        let body = clip.encode()?;
        self.send_frame(CH_CLIPBOARD, type_id::clipboard::CLIP_DATA, 0, &body)
    }

    pub fn send_clip_ack(&mut self, ack: &ClipAck) -> Result<(), ClientError> {
        self.send_frame(CH_CLIPBOARD, type_id::clipboard::CLIP_ACK, 0, &ack.encode())
    }

    pub fn send_audio_frame(&mut self, frame: &AudioFrame) -> Result<(), ClientError> {
        let body = frame.encode()?;
        self.send_frame(CH_AUDIO, type_id::audio::AUDIO_FRAME, 0, &body)
    }

    /// 通过 QUIC DATAGRAM 发送一个音频帧（不重传，RED/jitter 由上层负责）。
    pub fn send_audio_datagram(&mut self, frame: &AudioFrame) -> Result<(), ClientError> {
        let body = frame.encode()?;
        self.io.send_datagram(&body)?;
        Ok(())
    }

    /// 接收一个音频 DATAGRAM；没有可读 datagram 时返回 None。
    pub fn recv_audio_datagram(&mut self) -> Result<Option<AudioFrame>, ClientError> {
        let Some(body) = self.io.recv_datagram()? else {
            return Ok(None);
        };
        Ok(Some(AudioFrame::decode(&body)?))
    }

    pub fn send_stream_hello(&mut self, hello: &StreamHello) -> Result<(), ClientError> {
        self.send_frame(CH_VIDEO, type_id::video::STREAM_HELLO, 0, &hello.encode())
    }

    pub fn send_stream_end(&mut self, end: &StreamEnd) -> Result<(), ClientError> {
        self.send_frame(CH_VIDEO, type_id::video::STREAM_END, 0, &end.encode())
    }

    pub fn send_net_report(&mut self, report: &NetReport) -> Result<(), ClientError> {
        self.send_frame(
            CH_FEEDBACK,
            type_id::feedback::NET_REPORT,
            0,
            &report.encode(),
        )
    }

    pub fn send_slice_nack(&mut self, nack: &SliceNack) -> Result<(), ClientError> {
        self.send_frame(
            CH_FEEDBACK,
            type_id::feedback::SLICE_NACK,
            0,
            &nack.encode(),
        )
    }

    pub fn request_keyframe(&mut self, request: &RequestKeyframe) -> Result<(), ClientError> {
        self.send_control(&ControlMessage::RequestKeyframe(*request))
    }

    /// 记录缺片并在首次发现时发送 `SliceNack`。
    pub fn observe_slice_recovery(
        &mut self,
        recovery: &mut SliceRecovery,
        frame_id: u32,
        missing_bitmap: u64,
        now_ms: u64,
    ) -> Result<Option<SliceNack>, ClientError> {
        let nack = recovery.observe(frame_id, missing_bitmap, now_ms);
        if let Some(nack) = &nack {
            self.send_slice_nack(nack)?;
        }
        Ok(nack)
    }

    /// 20 ms 仍未补齐时发送一次 `RequestKeyframe`。
    pub fn poll_slice_recovery(
        &mut self,
        recovery: &mut SliceRecovery,
        now_ms: u64,
    ) -> Result<Option<RequestKeyframe>, ClientError> {
        let request = recovery.poll(now_ms);
        if let Some(request) = &request {
            self.request_keyframe(request)?;
        }
        Ok(request)
    }

    /// 接收一个原始（未压缩）文件流，把每个块交给 `accept` 并回 `FileAck`。
    ///
    /// 返回发送方的 `FileEnd`；调用方用 `accept` 的 sink 调 `finish(end)` 落盘。
    /// zstd 块需要调用方先解压，当前驱动只处理 `FILE_CHUNK`。
    pub fn recv_file_chunks<E, F>(&mut self, mut accept: F) -> Result<FileEnd, ClientError>
    where
        E: std::fmt::Display,
        F: FnMut(&FileChunk) -> Result<FileAck, E>,
    {
        loop {
            let event = match recv_event_bounded(&mut self.io, FILE_STALL_TIMEOUT) {
                Ok(ev) => ev,
                Err(e) if e.kind() == io_kind::WouldBlock => {
                    return Err(ClientError::Protocol(
                        "文件流等待超时（对端不再发块）".into(),
                    ))
                }
                Err(e) => return Err(ClientError::Io(e)),
            };
            match event {
                PlaneEvent::Control(ControlMessage::Error(e)) => {
                    return Err(ClientError::Protocol(format!(
                        "被控端拒绝文件流：code {}",
                        e.code
                    )))
                }
                PlaneEvent::Control(ControlMessage::Bye(b)) => {
                    return Err(ClientError::Protocol(format!(
                        "被控端在文件流中断开：{}",
                        b.reason
                    )))
                }
                PlaneEvent::Control(_) => {}
                PlaneEvent::Frame(frame) if frame.channel == CH_FILE => match frame.type_id {
                    type_id::file::FILE_CHUNK => {
                        let chunk = FileChunk::decode(&frame.payload)?;
                        let ack =
                            accept(&chunk).map_err(|e| ClientError::Protocol(e.to_string()))?;
                        self.send_file_ack(&ack)?;
                    }
                    type_id::file::FILE_END => {
                        return FileEnd::decode(&frame.payload).map_err(|e| {
                            ClientError::Protocol(format!("bad file end payload: {e}"))
                        })
                    }
                    type_id::file::FILE_CHUNK_ZSTD => {
                        return Err(ClientError::Protocol(
                            "zstd file chunk needs an explicit decompressor".into(),
                        ))
                    }
                    other => {
                        return Err(ClientError::Protocol(format!(
                            "unexpected file type {other} in raw file driver"
                        )))
                    }
                },
                PlaneEvent::Frame(_) => {}
            }
        }
    }

    /// 接收一个按位图稀疏的文件流，把每个块交给 `accept` 并回 `FileAck`。
    ///
    /// 与 `recv_file_chunks` 相同，只是调用方应使用 `FileSparseRecvSink`：
    /// 块可以乱序到达，ack 只累计连续前缀。返回发送方的 `FileEnd`。
    pub fn recv_file_chunks_sparse<E, F>(&mut self, mut accept: F) -> Result<FileEnd, ClientError>
    where
        E: std::fmt::Display,
        F: FnMut(&FileChunk) -> Result<FileAck, E>,
    {
        loop {
            let event = match recv_event_bounded(&mut self.io, FILE_STALL_TIMEOUT) {
                Ok(ev) => ev,
                Err(e) if e.kind() == io_kind::WouldBlock => {
                    return Err(ClientError::Protocol(
                        "文件流等待超时（对端不再发块）".into(),
                    ))
                }
                Err(e) => return Err(ClientError::Io(e)),
            };
            match event {
                PlaneEvent::Control(ControlMessage::Error(e)) => {
                    return Err(ClientError::Protocol(format!(
                        "被控端拒绝文件流：code {}",
                        e.code
                    )))
                }
                PlaneEvent::Control(ControlMessage::Bye(b)) => {
                    return Err(ClientError::Protocol(format!(
                        "被控端在文件流中断开：{}",
                        b.reason
                    )))
                }
                PlaneEvent::Control(_) => {}
                PlaneEvent::Frame(frame) if frame.channel == CH_FILE => match frame.type_id {
                    type_id::file::FILE_CHUNK => {
                        let chunk = FileChunk::decode(&frame.payload)?;
                        let ack =
                            accept(&chunk).map_err(|e| ClientError::Protocol(e.to_string()))?;
                        self.send_file_ack(&ack)?;
                    }
                    type_id::file::FILE_END => {
                        return FileEnd::decode(&frame.payload).map_err(|e| {
                            ClientError::Protocol(format!("bad file end payload: {e}"))
                        })
                    }
                    type_id::file::FILE_CHUNK_ZSTD => {
                        return Err(ClientError::Protocol(
                            "zstd file chunk needs an explicit decompressor".into(),
                        ))
                    }
                    other => {
                        return Err(ClientError::Protocol(format!(
                            "unexpected file type {other} in sparse file driver"
                        )))
                    }
                },
                PlaneEvent::Frame(_) => {}
            }
        }
    }

    /// 接收一个 zstd 文件流，把每个压缩块交给 `accept` 并回 `FileAck`。
    ///
    /// `accept` 负责解压（例如 `FileRecvSink::accept_zstd`）；返回发送方的 `FileEnd`。
    pub fn recv_file_chunks_zstd<E, F>(&mut self, mut accept: F) -> Result<FileEnd, ClientError>
    where
        E: std::fmt::Display,
        F: FnMut(&FileChunkZstdPayload) -> Result<FileAck, E>,
    {
        loop {
            let event = match recv_event_bounded(&mut self.io, FILE_STALL_TIMEOUT) {
                Ok(ev) => ev,
                Err(e) if e.kind() == io_kind::WouldBlock => {
                    return Err(ClientError::Protocol(
                        "文件流等待超时（对端不再发块）".into(),
                    ))
                }
                Err(e) => return Err(ClientError::Io(e)),
            };
            match event {
                PlaneEvent::Control(ControlMessage::Error(e)) => {
                    return Err(ClientError::Protocol(format!(
                        "被控端拒绝文件流：code {}",
                        e.code
                    )))
                }
                PlaneEvent::Control(ControlMessage::Bye(b)) => {
                    return Err(ClientError::Protocol(format!(
                        "被控端在文件流中断开：{}",
                        b.reason
                    )))
                }
                PlaneEvent::Control(_) => {}
                PlaneEvent::Frame(frame) if frame.channel == CH_FILE => match frame.type_id {
                    type_id::file::FILE_CHUNK_ZSTD => {
                        let payload = FileChunkZstdPayload::decode(&frame.payload)?;
                        let ack =
                            accept(&payload).map_err(|e| ClientError::Protocol(e.to_string()))?;
                        self.send_file_ack(&ack)?;
                    }
                    type_id::file::FILE_END => {
                        return FileEnd::decode(&frame.payload).map_err(|e| {
                            ClientError::Protocol(format!("bad file end payload: {e}"))
                        })
                    }
                    type_id::file::FILE_CHUNK => {
                        return Err(ClientError::Protocol(
                            "raw file chunk in zstd file driver".into(),
                        ))
                    }
                    other => {
                        return Err(ClientError::Protocol(format!(
                            "unexpected file type {other} in zstd file driver"
                        )))
                    }
                },
                PlaneEvent::Frame(_) => {}
            }
        }
    }

    pub fn recv(&mut self) -> Result<PlaneEvent, ClientError> {
        let event = self.io.recv()?;
        self.post_recv(event)
    }

    /// 带超时接收；超时返回 `ClientError::Io(WouldBlock)`。
    pub fn recv_timeout(
        &mut self,
        timeout: std::time::Duration,
    ) -> Result<PlaneEvent, ClientError> {
        let event = self.io.recv_timeout(timeout)?;
        self.post_recv(event)
    }

    fn post_recv(&mut self, event: PlaneEvent) -> Result<PlaneEvent, ClientError> {
        if let PlaneEvent::Frame(frame) = &event {
            if frame.channel == CH_VIDEO && frame.type_id == type_id::video::VIDEO_FRAME {
                if let Ok(header) = MediaHeader::decode(&frame.payload) {
                    self.io.machine_mut().note_frame(header.frame_id);
                }
            }
        }
        Ok(event)
    }

    /// 收一个完整的视频帧；控制消息/其它平面帧在循环中跳过。
    /// 同一 `frame_id` 的切片由调用方持有的 `VideoReassembler` 重组。
    pub fn recv_video_frame(
        &mut self,
        reassembler: &mut VideoReassembler,
    ) -> Result<Option<ReassembledFrame>, ClientError> {
        loop {
            let now_ms = aerlyn_wire::timeouts::unix_ms();
            if let Some(request) = self.recovery.poll(now_ms) {
                self.request_keyframe(&request)?;
            }
            match self.recv()? {
                PlaneEvent::Control(_) => {}
                PlaneEvent::Frame(frame) => {
                    if frame.channel != CH_VIDEO || frame.type_id != type_id::video::VIDEO_FRAME {
                        continue;
                    }
                    let header = MediaHeader::decode(&frame.payload)?;
                    let hdr_len = header.hdr_len();
                    if hdr_len > frame.payload.len() {
                        return Err(ClientError::Protocol(
                            "video header exceeds frame payload".into(),
                        ));
                    }
                    if let Some(done) = reassembler.push(&header, &frame.payload[hdr_len..])? {
                        self.recovery.complete(header.frame_id);
                        return Ok(Some(done));
                    }
                    let missing = reassembler.missing_bitmap();
                    if let Some(nack) = self.recovery.observe(header.frame_id, missing, now_ms) {
                        self.send_slice_nack(&nack)?;
                    }
                }
            }
        }
    }

    /// 收一个视频 DATAGRAM 并尝试重组；没有完整帧时返回 None。
    ///
    /// 视频 datagram 与可靠视频流是两条路径；调用方应循环拉取，直到
    /// 重组器返回完整帧或本轮 datagram 读空。
    pub fn recv_video_datagram(
        &mut self,
        reassembler: &mut VideoDatagramReassembler,
    ) -> Result<Option<VideoDatagramFrame>, ClientError> {
        let Some(bytes) = self.io.recv_datagram()? else {
            return Ok(None);
        };
        let datagram = VideoDatagram::decode(&bytes)?;
        Ok(reassembler.push(datagram)?)
    }

    /// 接收视频 DATAGRAM，并自动用扩展 `SliceNack` 报告 >64 片大帧的缺片。
    ///
    /// 20 ms 仍未补齐时发送一次 `RequestKeyframe`；无 datagram 时只轮询恢复状态。
    pub fn recv_video_datagram_with_recovery(
        &mut self,
        reassembler: &mut VideoDatagramReassembler,
        recovery: &mut SliceRecovery,
        now_ms: u64,
    ) -> Result<Option<VideoDatagramFrame>, ClientError> {
        let Some(bytes) = self.io.recv_datagram()? else {
            if let Some(request) = recovery.poll(now_ms) {
                self.request_keyframe(&request)?;
            }
            return Ok(None);
        };
        let datagram = VideoDatagram::decode(&bytes)?;
        let frame_id = datagram.header.frame_id;
        let complete = reassembler.push(datagram)?;
        if complete.is_some() {
            recovery.complete(frame_id);
            return Ok(complete);
        }
        let missing = reassembler.missing_words(frame_id);
        if let Some(nack) = recovery.observe_words(frame_id, &missing, now_ms) {
            self.send_slice_nack(&nack)?;
        }
        if let Some(request) = recovery.poll(now_ms) {
            self.request_keyframe(&request)?;
        }
        Ok(None)
    }

    pub fn recv_decoded(&mut self) -> Result<DecodedPlaneEvent, ClientError> {
        match self.recv()? {
            PlaneEvent::Control(msg) => Ok(DecodedPlaneEvent::Control(msg)),
            PlaneEvent::Frame(frame) => PlaneMessage::decode(&frame)
                .map(DecodedPlaneEvent::Plane)
                .map_err(|e| ClientError::Protocol(e.to_string())),
        }
    }
}

/// 整文件 SHA-256。下载收尾校验用（A-6）。
fn sha256_of_path(path: impl AsRef<Path>) -> Result<Vec<u8>, ClientError> {
    use std::io::Read;
    let mut f = std::fs::File::open(path.as_ref())?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().to_vec())
}

/// 摘要转小写十六进制，只用于错误信息。
fn hex32(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use aerlyn_wire::memory::{pair, MemoryConnection};
    use aerlyn_wire::{ErrorCode, ErrorInfo, ErrorReply};

    fn session(io: PlaneIo<MemoryConnection>) -> ClientSession<MemoryConnection> {
        ClientSession {
            session: Session {
                version: 400,
                caps: 0,
                session_id: 1,
                token: vec![1; 32],
                token_issued_ms: 0,
                host_fp: vec![2; 32],
                public_key: vec![3; 32],
                codec_caps: Vec::new(),
                resume_ticket: None,
            },
            ready: VideoReady {
                req_id: 1,
                display: 1,
                codec: 0,
                profile: 0,
                level: 0,
                chroma: 0,
                bit_depth: 8,
                width: 1920,
                height: 1080,
                max_fps: 30,
                max_kbps: 4000,
                hw: false,
            },
            codec_config: CodecConfig {
                display: 1,
                codec: 0,
                profile: 0,
                level: 0,
                chroma: 0,
                bit_depth: 8,
                extradata: Vec::new(),
            },
            io,
            recovery: SliceRecovery::new(),
        }
    }

    fn reject(peer: &mut MemoryConnection, req_id: u32) {
        let msg = ControlMessage::Error(ErrorReply::from_info(
            req_id,
            &ErrorInfo::new(ErrorCode::PathInvalid),
        ));
        aerlyn_wire::channel::write_control_msg(peer, &msg).expect("write error reply");
    }

    /// 被控端对非法路径用的是控制面的 `Error`（`req_id` = task_id），不是 `FileError`。
    /// 旧实现只认 `FileError`/`FileDone`，于是永远等在 `recv()` 上。
    #[test]
    fn a_file_offer_rejected_by_a_control_error_returns_instead_of_waiting() {
        let (mine, mut peer) = pair();
        let mut s = session(PlaneIo::new(mine, Side::Client, Role::Control));
        let path = std::env::temp_dir().join(format!(
            "opsdesk-client-core-offer-{}.bin",
            std::process::id()
        ));
        std::fs::write(&path, b"hello").expect("write temp");
        reject(&mut peer, 7);
        let err = s
            .send_file_stream(&path, "upgrade", "x.bin", 7, 1 << 20, 8)
            .expect_err("必须返回错误而不是挂住");
        let _ = std::fs::remove_file(&path);
        assert!(format!("{err:?}").contains("拒绝"), "{err:?}");
    }

    /// 下载方向同理：中途收到 `Error` 要立刻失败，而不是在一堆 `_ => {}` 里空转。
    #[test]
    fn a_file_stream_error_returns_instead_of_looping() {
        let (mine, mut peer) = pair();
        let mut s = session(PlaneIo::new(mine, Side::Client, Role::Control));
        reject(&mut peer, 9);
        let err = s
            .recv_file_chunks(|_chunk| {
                Ok::<_, String>(FileAck {
                    received_upto: 0,
                    credit: 4,
                })
            })
            .expect_err("必须返回错误");
        assert!(format!("{err:?}").contains("文件流"), "{err:?}");
    }
}

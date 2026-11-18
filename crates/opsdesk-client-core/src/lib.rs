//! opsdesk-client 的协议核心：基于 opsdesk_proto 完成握手、VideoConfig、VideoReady、
//! CodecConfig，并提供常驻 `ClientSession` 收发 control 与六个数据平面。
//! UI/渲染/解码器不在本 crate 范围。

use std::io;

pub mod watchdog;

pub use watchdog::{
    run_session_with_watchdog, run_with_watchdog, SessionRunError, WatchdogError, WatchdogPolicy,
    WatchdogSession,
};

use opsdesk_proto::{
    channel, client_handshake, client_resume,
    data::{ClipAck, CursorPos, FileAck, InputBatch, InputError, InputEvent},
    payload::{AudioFrame, ClipData, FileChunk, FileChunkZstdPayload, PayloadError},
    plane::type_id,
    plane_message::PlaneMessage,
    ClientConfig as HandshakeClientConfig, CodecConfig, Connection, ControlMessage,
    DecodedPlaneEvent, FileEnd, FileResumeHint, FrameAck, HandshakeError, MachineError, MediaError,
    MediaHeader, NetReport, PlaneEvent, PlaneIo, RequestKeyframe, Role, Session, SessionMachine,
    Side, Signer, SliceNack, StreamEnd, StreamHello, VideoConfig, VideoReady, CH_AUDIO,
    CH_CLIPBOARD, CH_CURSOR, CH_FEEDBACK, CH_FILE, CH_INPUT, CH_VIDEO,
};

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
impl From<PayloadError> for ClientError {
    fn from(e: PayloadError) -> Self {
        Self::Payload(e)
    }
}

pub fn connect<C: Connection>(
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
pub struct ClientSession<C: Connection> {
    pub session: Session,
    pub ready: VideoReady,
    pub codec_config: CodecConfig,
    pub io: PlaneIo<C>,
}

impl<C: Connection> ClientSession<C> {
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
        while ready.is_none() || codec_config.is_none() {
            match io.recv()? {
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
            match self.recv()? {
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
            match self.recv()? {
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
            match self.recv()? {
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
        if let PlaneEvent::Frame(frame) = &event {
            if frame.channel == CH_VIDEO && frame.type_id == type_id::video::VIDEO_FRAME {
                if let Ok(header) = MediaHeader::decode(&frame.payload) {
                    self.io.machine_mut().note_frame(header.frame_id);
                }
            }
        }
        Ok(event)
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

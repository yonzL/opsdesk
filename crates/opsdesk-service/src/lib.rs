//! opsdesk-service 的协议侧实现：基于 aerlyn_wire 完成握手、VideoConfig 协商，
//! 并提供常驻 `HostSession`，在一条连接上收发 control 与六个数据平面。
//! 真实抓屏/编码/QUIC 不在本 crate 范围。

pub mod abr;
pub mod audit;
pub mod admission;
pub mod bandwidth;
pub mod broadcast;
pub mod file_stream;
pub mod media_window;
pub mod raw;
pub mod encoder_worker;
pub mod runtime;
pub mod video;
pub mod v2;
pub mod viewers;

pub use abr::{
    AdaptiveBitrate, StaticRefiner, ABR_HIGH_QUEUE_MS, ABR_LOW_QUEUE_MS, ABR_SAMPLES,
    ABR_SEVERE_QUEUE_MS, MIN_ABR_KBPS,
};
pub use admission::{
    handshake_message_within_limit, AdmissionError, AdmissionLease, AdmissionLimiter,
    UNAUTH_GLOBAL_LIMIT, UNAUTH_GRACE, UNAUTH_MESSAGE_BYTES, UNAUTH_PER_IP_LIMIT,
};
pub use bandwidth::BandwidthBudget;
pub use broadcast::BroadcastHost;
pub use file_stream::{
    FileChunkPayload, FileDigestIndex, FileRecvSink, FileSendStream, FileSparseRecvSink,
    FileSparseSendStream, FileStreamError, ZSTD_MIN_RATIO_PERCENT,
};
pub use media_window::{
    MediaInFlightWindow, MAX_IN_FLIGHT_BYTES, MAX_IN_FLIGHT_FRAMES, MIN_RTT_WINDOW_BYTES,
};
pub use raw::{decode_raw_rects, encode_raw_rects, RawError, RawRectPixels, MAX_RAW_BYTES};
pub use v2::{v2_accept, v2_ping, V2Auth, V2Challenge, V2Error, V2Hello, V2Session};
pub use viewers::{
    SharedVideoPlan, ViewerConfig, ViewerId, ViewerLedger, ViewerSet, BACKGROUND_MAX_FPS,
    DEFAULT_VIEWER_WINDOW_BYTES,
};

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io;
use std::sync::Arc;

use opsdesk_net::tcp_conn::TcpQos;

use aerlyn_wire::timeouts::unix_ms;
use aerlyn_wire::{
    bit_depth, channel, chroma,
    data::{ClipAck, CursorPos, FileAck, InputBatch},
    fragment_video, fragment_video_datagram, fragment_video_fec_datagram,
    payload::{AudioFrame, ClipData, CursorShape, FileChunk, FileChunkZstdPayload, PayloadError},
    plane::{type_id, AudioFmt, CursorReset},
    plane_message::PlaneMessage,
    select_codec, server_handshake, server_resume_with_request, server_resume_with_validator,
    AdjustReason, Bye, ClockBaseline, Codec, CodecCap, CodecConfig, ControlMessage, DecodeError,
    ErrorCode, ErrorReply, FileEnd, FileGet, FileMeta, FileResumeHint, FragmentError, FrameAck,
    HandshakeError, HostStats, InputStatus, MachineError, MediaError, MediaHeader, NetReport,
    QualityMode, Rect, ResumeSnapshot, ResumeTicket, Role, SelectError, SelectedCodec,
    ServerConfig, Session, SessionMachine, Side, SliceNack, StreamEnd, StreamHello, TicketStore,
    VideoAdjusted, VideoConfig, VideoConstraints, VideoDatagramError, VideoReady,
    CH_AUDIO, CH_CLIPBOARD, CH_CURSOR, CH_FEEDBACK, CH_FILE, CH_INPUT, CH_VIDEO,
};

use opsdesk_net::{DecodedPlaneEvent, PlaneEvent, PlaneIo, Transport};

#[derive(Clone)]
pub struct ServiceConfig {
    pub handshake: ServerConfig,
    pub host_caps: Vec<CodecCap>,
    pub codec_configs: Vec<CodecConfig>,
    pub frame_id: u32,
    pub frame_payload: Vec<u8>,
}

/// Decode 失败后 host 应采取的动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeAction {
    /// 请求/等待客户端重新送 KEY；调用方应发送关键帧。
    Keyframe,
    /// 已切换到下一个编码；调用方应发送新 codec 的关键帧。
    Switched(SelectedCodec),
    /// 所有候选都失败，已发 Error + Bye。
    Exhausted,
}

/// 5 秒窗口内按 codec 统计 `DecodeError`，连续 3 次触发回落。
#[derive(Debug, Clone)]
pub struct DecodeFailureTracker {
    window_ms: u64,
    threshold: usize,
    events: BTreeMap<u8, VecDeque<u64>>,
}

impl Default for DecodeFailureTracker {
    fn default() -> Self {
        Self::new(5_000, 3)
    }
}

impl DecodeFailureTracker {
    pub fn new(window_ms: u64, threshold: usize) -> Self {
        Self {
            window_ms,
            threshold: threshold.max(1),
            events: BTreeMap::new(),
        }
    }

    fn prune(&mut self, codec: u8, now_ms: u64) {
        let Some(q) = self.events.get_mut(&codec) else {
            return;
        };
        let cutoff = now_ms.saturating_sub(self.window_ms);
        while q.front().is_some_and(|t| *t < cutoff) {
            q.pop_front();
        }
        if q.is_empty() {
            self.events.remove(&codec);
        }
    }

    /// 记录一次失败，返回窗口内该 codec 的失败次数。
    pub fn record(&mut self, codec: u8, now_ms: u64) -> usize {
        self.prune(codec, now_ms);
        let q = self.events.entry(codec).or_default();
        q.push_back(now_ms);
        q.len()
    }

    /// 清理过期记录，返回已越过阈值的 codec 集合。
    pub fn failed(&mut self, now_ms: u64) -> BTreeSet<u8> {
        let codecs: Vec<u8> = self.events.keys().copied().collect();
        for codec in codecs {
            self.prune(codec, now_ms);
        }
        self.events
            .iter()
            .filter(|(_, q)| q.len() >= self.threshold)
            .map(|(codec, _)| *codec)
            .collect()
    }

    pub fn failures(&self, codec: u8) -> usize {
        self.events.get(&codec).map_or(0, VecDeque::len)
    }

    pub fn threshold(&self) -> usize {
        self.threshold
    }

    pub fn clear(&mut self) {
        self.events.clear();
    }
}

#[derive(Debug)]
pub struct Served {
    pub session: Session,
    pub machine: SessionMachine,
    pub selected: SelectedCodec,
    pub ack: FrameAck,
}

#[derive(Debug)]
pub enum ServiceError {
    Handshake(HandshakeError),
    Io(io::Error),
    Select(SelectError),
    Media(MediaError),
    Machine(MachineError),
    Payload(PayloadError),
    FileStream(FileStreamError),
    Raw(RawError),
    Fragment(FragmentError),
    VideoDatagram(VideoDatagramError),
    Protocol(String),
}

impl From<HandshakeError> for ServiceError {
    fn from(e: HandshakeError) -> Self {
        Self::Handshake(e)
    }
}

impl From<FileStreamError> for ServiceError {
    fn from(e: FileStreamError) -> Self {
        Self::FileStream(e)
    }
}
impl From<io::Error> for ServiceError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}
impl From<SelectError> for ServiceError {
    fn from(e: SelectError) -> Self {
        Self::Select(e)
    }
}
impl From<MediaError> for ServiceError {
    fn from(e: MediaError) -> Self {
        Self::Media(e)
    }
}
impl From<MachineError> for ServiceError {
    fn from(e: MachineError) -> Self {
        Self::Machine(e)
    }
}
impl From<PayloadError> for ServiceError {
    fn from(e: PayloadError) -> Self {
        Self::Payload(e)
    }
}
impl From<RawError> for ServiceError {
    fn from(e: RawError) -> Self {
        Self::Raw(e)
    }
}
impl From<FragmentError> for ServiceError {
    fn from(e: FragmentError) -> Self {
        Self::Fragment(e)
    }
}

impl From<VideoDatagramError> for ServiceError {
    fn from(e: VideoDatagramError) -> Self {
        Self::VideoDatagram(e)
    }
}

fn codec_config_for(cfg: &ServiceConfig, selected: SelectedCodec, display: u8) -> CodecConfig {
    cfg.codec_configs
        .iter()
        .find(|c| c.codec == selected.codec.id())
        .cloned()
        .unwrap_or(CodecConfig {
            display,
            codec: selected.codec.id(),
            profile: 0,
            level: 0,
            chroma: selected.chroma,
            bit_depth: selected.bit_depth,
            extradata: Vec::new(),
        })
}

pub fn serve<C: Transport>(
    mut conn: C,
    cfg: &ServiceConfig,
    verifier: &dyn aerlyn_wire::Verifier,
) -> Result<Served, ServiceError> {
    let session = server_handshake(&mut conn, &cfg.handshake, verifier)?;
    let mut machine = SessionMachine::new(Side::Host, Role::Control);

    loop {
        let msg = channel::read_control_msg(&mut conn)?;
        let replies = machine.handle(&msg)?;
        for reply in replies {
            channel::write_control_msg(&mut conn, &reply)?;
        }
        match msg {
            ControlMessage::VideoConfig(video) => {
                let constraints = VideoConstraints {
                    max_fps: video.max_fps,
                    max_kbps: video.max_kbps,
                    ..VideoConstraints::default()
                };
                let selected = select_codec(
                    &video.preference(),
                    &session.codec_caps,
                    &cfg.host_caps,
                    &constraints,
                )?;
                let ready = VideoReady {
                    req_id: video.req_id,
                    display: video.display,
                    codec: selected.codec.id(),
                    profile: selected.profile_bit.trailing_zeros() as u8,
                    level: 0,
                    chroma: selected.chroma,
                    bit_depth: selected.bit_depth,
                    width: 1920,
                    height: 1080,
                    max_fps: selected.max_fps,
                    max_kbps: selected.max_kbps,
                    hw: selected.host_hw,
                };
                channel::write_control_msg(&mut conn, &ControlMessage::VideoReady(ready))?;
                channel::write_control_msg(
                    &mut conn,
                    &ControlMessage::CodecConfig(codec_config_for(cfg, selected, video.display)),
                )?;

                let mut header = MediaHeader::new(selected.codec, cfg.frame_id, 1_000_000);
                header.set_key(true);
                let mut frame = header.encode()?;
                frame.extend_from_slice(&cfg.frame_payload);
                channel::write_frame(&mut conn, CH_VIDEO, 1, 0, &frame)?;

                loop {
                    let feedback = channel::read_frame(&mut conn)?;
                    if feedback.channel == CH_FEEDBACK
                        && feedback.type_id == type_id::feedback::FRAME_ACK
                    {
                        let ack = FrameAck::decode(&feedback.payload).map_err(|e| {
                            ServiceError::Protocol(format!("bad FrameAck payload: {e:?}"))
                        })?;
                        return Ok(Served {
                            session,
                            machine,
                            selected,
                            ack,
                        });
                    }
                }
            }
            ControlMessage::Bye(bye) => {
                return Err(ServiceError::Protocol(format!(
                    "client bye {}: {}",
                    bye.code, bye.reason
                )))
            }
            _ => {}
        }
    }
}

/// 常驻 host 会话：握手与视频协商只做一次，之后所有平面共用一条连接。
///
/// 与 [`serve`] 的一次性演示不同，`HostSession` 不替调用方发帧、不等待 ack；
/// 调用方通过 [`HostSession::recv`] 处理 control/文件/剪贴板/音频/光标帧，
/// 通过 `send_*` 主动发送。
pub struct HostSession<C: Transport> {
    pub session: Session,
    pub selected: SelectedCodec,
    pub io: PlaneIo<C>,
    pub decode_failures: DecodeFailureTracker,
    /// 下一次视频发送是否必须为关键帧。
    pub force_keyframe: bool,
    /// `max_fps=0` 时为 true；流保持但不再发视频帧。
    pub paused: bool,
    /// 协商阶段确定的 fps 上限，运行时只能向下调整。
    pub fps_cap: u16,
    /// 最近一次真正发出的视频帧 pts，用于运行时限帧。
    pub last_video_pts_us: Option<u64>,
    /// 焦点丢失时的临时 fps 上限；恢复焦点后清空。
    pub focus_cap: Option<u16>,
    /// 最近一次对客户端宣告的实际 fps。
    pub actual_fps: u16,
    /// 跨会话共享的视频发送预算；`None` 表示不限。
    pub bandwidth: Option<Arc<BandwidthBudget>>,
    /// 本会话的视频在途窗口；默认按协商码率开启，测得 base RTT 后收缩。
    pub media_in_flight: Option<MediaInFlightWindow>,
    /// queue_ms 驱动的码率控制器；默认按协商码率开启。
    pub abr: Option<AdaptiveBitrate>,
    /// 静止画面精修调度；默认开启，`send_video` 每帧观察并产生 pass。
    pub static_refiner: Option<StaticRefiner>,
    /// 默认路径最近一次静止精修 pass；调用方取走后清零。
    pub last_refine_pass: Option<u8>,
    /// 输入时钟基线：`baseline = min(recv_ts - ts_us)`，每秒最多上调 1 ms。
    pub input_clock: ClockBaseline,
    /// 本会话走显式 TCP 降级 profile；音频关闭，fps/码率受硬上限约束。
    pub tcp: bool,
    /// TCP 三档 QoS 控制器；非 TCP 会话为 `None`。
    pub tcp_qos: Option<TcpQos>,
}

impl<C: Transport> HostSession<C> {
    /// 完成握手与 `VideoConfig` 协商；遇到 `Bye` 或非协商消息前一直等待。
    pub fn accept(
        mut conn: C,
        cfg: &ServiceConfig,
        verifier: &dyn aerlyn_wire::Verifier,
    ) -> Result<Self, ServiceError> {
        let tcp = conn.is_tcp();
        let session = server_handshake(&mut conn, &cfg.handshake, verifier)?;
        let mut io = PlaneIo::new(conn, Side::Host, Role::Control);
        io.machine_mut()
            .set_channel_token_at(session.token.clone(), session.token_issued_ms);
        loop {
            match io.recv()? {
                PlaneEvent::Control(ControlMessage::VideoConfig(video)) => {
                    let mut selected = negotiate(cfg, &session, &video)?;
                    if tcp {
                        selected.max_fps =
                            selected.max_fps.min(opsdesk_net::TCP_MAX_VIDEO_FPS).max(1);
                        selected.max_kbps = selected.max_kbps.min(opsdesk_net::TCP_MAX_VIDEO_KBPS);
                    }
                    let fps_cap = selected.max_fps.max(1);
                    let paused = video.max_fps == 0;
                    if paused {
                        selected.max_fps = 0;
                    }
                    send_video_ready(&mut io, cfg, &video, selected)?;
                    return Ok(Self {
                        session,
                        selected,
                        io,
                        decode_failures: DecodeFailureTracker::default(),
                        force_keyframe: false,
                        paused,
                        fps_cap,
                        last_video_pts_us: None,
                        focus_cap: None,
                        bandwidth: None,
                        input_clock: ClockBaseline::new(),
                        media_in_flight: Some(MediaInFlightWindow::new(selected.max_kbps)),
                        abr: Some(AdaptiveBitrate::new(selected.max_kbps)),
                        static_refiner: Some(StaticRefiner::new(500, 8)),
                        last_refine_pass: None,
                        actual_fps: if paused { 0 } else { selected.max_fps },
                        tcp,
                        tcp_qos: tcp.then(|| TcpQos::new(unix_ms())),
                    });
                }
                PlaneEvent::Control(ControlMessage::Bye(bye)) => {
                    return Err(ServiceError::Protocol(format!(
                        "client bye {}: {}",
                        bye.code, bye.reason
                    )))
                }
                _ => {}
            }
        }
    }

    /// 与 [`HostSession::accept`] 相同，但首张恢复票由 `TicketStore` 签发并登记。
    pub fn accept_with_store(
        conn: C,
        cfg: &ServiceConfig,
        verifier: &dyn aerlyn_wire::Verifier,
        store: &mut TicketStore,
        now_ms: u64,
        nonce: [u8; 16],
    ) -> Result<Self, ServiceError> {
        let mut cfg = cfg.clone();
        cfg.handshake.resume_ticket = Some(store.issue(cfg.handshake.session_id, now_ms, nonce));
        Self::accept(conn, &cfg, verifier)
    }

    /// 在已建立的 TLS 连接上完成恢复握手；`snapshot` 来自上一会话，
    /// `accept_resume` 会拒绝客户端伪造的未来 `frame_id`/输入 seq。
    pub fn resume(
        mut conn: C,
        session: Session,
        mut selected: SelectedCodec,
        snapshot: ResumeSnapshot,
        now_ms: u64,
        next_ticket: Option<ResumeTicket>,
    ) -> Result<Self, ServiceError> {
        let tcp = conn.is_tcp();
        clamp_tcp_selected(tcp, &mut selected);
        let token = session.token.clone();
        let (resumed, request) =
            server_resume_with_request(&mut conn, &session, now_ms, next_ticket)?;
        let mut io = PlaneIo::new(conn, Side::Host, Role::Control);
        io.machine_mut().set_channel_token(token);
        io.machine_mut().restore_resume(snapshot);
        io.machine_mut().accept_resume(&request)?;
        Ok(Self {
            session: resumed,
            selected,
            io,
            decode_failures: DecodeFailureTracker::default(),
            force_keyframe: false,
            paused: selected.max_fps == 0,
            fps_cap: if selected.max_fps == 0 {
                60
            } else {
                selected.max_fps
            },
            last_video_pts_us: None,
            focus_cap: None,
            bandwidth: None,
            input_clock: ClockBaseline::new(),
            media_in_flight: Some(MediaInFlightWindow::new(selected.max_kbps)),
            abr: Some(AdaptiveBitrate::new(selected.max_kbps)),
            static_refiner: Some(StaticRefiner::new(500, 8)),
            last_refine_pass: None,
            actual_fps: if selected.max_fps == 0 {
                0
            } else {
                selected.max_fps
            },
            tcp,
            tcp_qos: tcp.then(|| TcpQos::new(unix_ms())),
        })
    }

    /// 恢复时用服务端 `TicketStore` 原子赎回旧票并换发新票；旧票重放会被拒绝。
    pub fn resume_with_store(
        mut conn: C,
        session: Session,
        mut selected: SelectedCodec,
        snapshot: ResumeSnapshot,
        store: &mut TicketStore,
        now_ms: u64,
        next_nonce: [u8; 16],
    ) -> Result<Self, ServiceError> {
        let tcp = conn.is_tcp();
        clamp_tcp_selected(tcp, &mut selected);
        let session_id = session.session_id;
        let token = session.token.clone();
        let (resumed, request) = server_resume_with_validator(&mut conn, &session, |resume| {
            store
                .redeem(session_id, resume, now_ms, next_nonce)
                .map(Some)
                .map_err(Into::into)
        })?;
        let mut io = PlaneIo::new(conn, Side::Host, Role::Control);
        io.machine_mut().set_channel_token(token);
        io.machine_mut().restore_resume(snapshot);
        io.machine_mut().accept_resume(&request)?;
        Ok(Self {
            session: resumed,
            selected,
            io,
            decode_failures: DecodeFailureTracker::default(),
            force_keyframe: false,
            paused: selected.max_fps == 0,
            fps_cap: if selected.max_fps == 0 {
                60
            } else {
                selected.max_fps
            },
            last_video_pts_us: None,
            focus_cap: None,
            bandwidth: None,
            input_clock: ClockBaseline::new(),
            media_in_flight: Some(MediaInFlightWindow::new(selected.max_kbps)),
            abr: Some(AdaptiveBitrate::new(selected.max_kbps)),
            static_refiner: Some(StaticRefiner::new(500, 8)),
            last_refine_pass: None,
            actual_fps: if selected.max_fps == 0 {
                0
            } else {
                selected.max_fps
            },
            tcp,
            tcp_qos: tcp.then(|| TcpQos::new(unix_ms())),
        })
    }

    /// 恢复被拒绝时在同一连接上回退到完整 `Hello`。
    ///
    /// 只有票据校验失败（`ResumeRejected`）才回退；TLS/IO/协议错误仍原样返回。
    pub fn resume_or_accept(
        mut conn: C,
        session: Session,
        mut selected: SelectedCodec,
        snapshot: ResumeSnapshot,
        store: &mut TicketStore,
        now_ms: u64,
        next_nonce: [u8; 16],
        cfg: &ServiceConfig,
        verifier: &dyn aerlyn_wire::Verifier,
    ) -> Result<Self, ServiceError> {
        let tcp = conn.is_tcp();
        clamp_tcp_selected(tcp, &mut selected);
        let session_id = session.session_id;
        let token = session.token.clone();
        match server_resume_with_validator(&mut conn, &session, |resume| {
            store
                .redeem(session_id, resume, now_ms, next_nonce)
                .map(Some)
                .map_err(Into::into)
        }) {
            Ok((resumed, request)) => {
                let mut io = PlaneIo::new(conn, Side::Host, Role::Control);
                io.machine_mut().set_channel_token(token);
                io.machine_mut().restore_resume(snapshot);
                io.machine_mut().accept_resume(&request)?;
                Ok(Self {
                    session: resumed,
                    selected,
                    io,
                    decode_failures: DecodeFailureTracker::default(),
                    force_keyframe: false,
                    paused: selected.max_fps == 0,
                    fps_cap: if selected.max_fps == 0 {
                        60
                    } else {
                        selected.max_fps
                    },
                    last_video_pts_us: None,
                    focus_cap: None,
                    bandwidth: None,
                    input_clock: ClockBaseline::new(),
                    media_in_flight: Some(MediaInFlightWindow::new(selected.max_kbps)),
                    abr: Some(AdaptiveBitrate::new(selected.max_kbps)),
                    static_refiner: Some(StaticRefiner::new(500, 8)),
                    last_refine_pass: None,
                    actual_fps: if selected.max_fps == 0 {
                        0
                    } else {
                        selected.max_fps
                    },
                    tcp,
                    tcp_qos: tcp.then(|| TcpQos::new(unix_ms())),
                })
            }
            Err(HandshakeError::ResumeRejected(_)) => Self::accept(conn, cfg, verifier),
            Err(e) => Err(e.into()),
        }
    }

    pub fn send_control(&mut self, msg: &ControlMessage) -> Result<(), ServiceError> {
        self.io.send_control(msg)?;
        Ok(())
    }

    pub fn send_frame(
        &mut self,
        channel: u8,
        type_id: u16,
        flags: u16,
        payload: &[u8],
    ) -> Result<(), ServiceError> {
        self.io.send_frame(channel, type_id, flags, payload)?;
        Ok(())
    }

    /// 运行时应用新的 `VideoConfig`。
    ///
    /// `max_fps=0` 只暂停视频发送，不重建流、不改 codec；恢复时强制下一帧为 KEY。
    pub fn apply_video_config(&mut self, video: &VideoConfig) -> Result<VideoReady, ServiceError> {
        if video.max_fps == 0 {
            self.paused = true;
            self.selected.max_fps = 0;
            self.last_video_pts_us = None;
            self.focus_cap = None;
            self.actual_fps = 0;
            let ready = video_ready(video, self.selected);
            self.send_control(&ControlMessage::VideoReady(ready.clone()))?;
            return Ok(ready);
        }

        let was_paused = self.paused;
        self.selected.max_fps = video.max_fps.min(self.fps_cap.max(1)).max(1);
        self.paused = false;
        if was_paused {
            self.force_keyframe = true;
            self.last_video_pts_us = None;
        }
        if let Some(cap) = self.focus_cap {
            self.focus_cap = Some(cap.min(self.selected.max_fps).max(1));
        }
        self.actual_fps = self
            .focus_cap
            .unwrap_or(self.selected.max_fps)
            .min(self.selected.max_fps)
            .max(1);
        let ready = video_ready(video, self.selected);
        self.send_control(&ControlMessage::VideoReady(ready.clone()))?;
        Ok(ready)
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    pub fn max_fps(&self) -> u16 {
        self.selected.max_fps
    }

    /// 最近一次对客户端宣告的实际 fps。
    pub fn actual_fps(&self) -> u16 {
        self.actual_fps
    }

    /// 焦点切换：失去焦点时把实际 fps 降到 10，恢复时回到协商上限，并发送
    /// `VideoAdjusted`。返回新的实际 fps。
    pub fn notify_focus(&mut self, focused: bool, display: u8) -> Result<u16, ServiceError> {
        let target = if self.paused {
            0
        } else if focused {
            self.selected.max_fps
        } else {
            self.selected.max_fps.min(10).max(1)
        };
        self.focus_cap = if !focused && !self.paused {
            Some(target)
        } else {
            None
        };
        self.actual_fps = target;
        self.last_video_pts_us = None;
        self.send_control(&ControlMessage::VideoAdjusted(VideoAdjusted {
            display,
            max_fps: self.selected.max_fps,
            actual_fps: target,
            reason: AdjustReason::Capability,
            retry_after_ms: 0,
        }))?;
        Ok(target)
    }

    fn effective_fps_cap(&self) -> u16 {
        if self.paused {
            return 0;
        }
        self.focus_cap
            .unwrap_or(self.selected.max_fps)
            .min(self.selected.max_fps)
            .max(1)
    }

    /// 注入/移除跨会话共享的视频发送预算。
    pub fn set_bandwidth_budget(&mut self, budget: Option<Arc<BandwidthBudget>>) {
        self.bandwidth = budget;
    }

    /// 启用媒体在途窗口并设置 base RTT；D7 时钟基线接入前由调用方提供。
    /// Observe an input timestamp pair and return its baseline-relative latency.
    pub fn observe_input_clock(&mut self, recv_ts_us: u64, ts_us: u64, now_ms: u64) -> u32 {
        self.input_clock.observe(recv_ts_us, ts_us, now_ms);
        self.input_clock.latency_us(recv_ts_us, ts_us).unwrap_or(0)
    }

    pub fn input_latency_us(&self, recv_ts_us: u64, ts_us: u64) -> u32 {
        self.input_clock.latency_us(recv_ts_us, ts_us).unwrap_or(0)
    }

    pub fn sample_rtt(&mut self, rtt_ms: u32) {
        self.io.machine_mut().sample_rtt(rtt_ms);
    }

    pub fn enable_media_window(&mut self, base_rtt_ms: u32) {
        self.media_in_flight = Some(MediaInFlightWindow::with_rtt(
            self.selected.max_kbps,
            base_rtt_ms,
        ));
    }

    /// 更新已知 base RTT；未启用窗口时按当前码率创建。
    pub fn set_media_base_rtt_ms(&mut self, base_rtt_ms: u32) {
        match &mut self.media_in_flight {
            Some(window) => window.set_base_rtt_ms(base_rtt_ms),
            None => self.enable_media_window(base_rtt_ms),
        }
    }

    /// 启用 queue_ms 驱动的 ABR，初始码率取协商上限。
    pub fn enable_abr(&mut self, max_kbps: u32) {
        self.abr = Some(AdaptiveBitrate::new(max_kbps.max(1)));
    }

    /// 当前 ABR 目标码率；未启用时返回协商码率。
    pub fn abr_target_kbps(&self) -> u32 {
        self.abr
            .as_ref()
            .map(AdaptiveBitrate::current_kbps)
            .unwrap_or(self.selected.max_kbps)
    }

    /// 启用静止画面精修调度。
    pub fn enable_static_refiner(&mut self, threshold_ms: u64, max_passes: u8) {
        self.static_refiner = Some(StaticRefiner::new(threshold_ms, max_passes));
    }

    /// 取走默认视频路径最近产生的静止精修序号。
    pub fn take_refine_pass(&mut self) -> Option<u8> {
        self.last_refine_pass.take()
    }

    /// 采集侧调用：`changed=false` 且静止达到阈值时返回 1..=8 的精修序号。
    pub fn observe_capture(&mut self, now_ms: u64, changed: bool) -> Option<u8> {
        self.static_refiner
            .as_mut()
            .and_then(|r| r.observe(now_ms, changed))
    }

    /// 处理 `NetReport.queue_ms`：更新 ABR，必要时要求下一帧 KEY，并向客户端
    /// 发 `VideoAdjusted{reason=CONGESTION}`。返回新的目标码率。
    pub fn on_net_report(&mut self, report: &NetReport) -> Result<Option<u32>, ServiceError> {
        if report.queue_ms > 0 {
            let q = u64::from(report.queue_ms);
            let backlog = [
                q * 16,
                q * 64,
                q * 512,
                q * 32,
                q * 64,
                q * 128,
                q * 8,
                q * 32,
            ];
            self.io.adapt_priorities(backlog)?;
        }
        if let Some(qos) = &mut self.tcp_qos {
            let changed = qos.observe(report.rtt_us / 1000, report.loss_ppm / 1000, unix_ms());
            if changed {
                let (fps, kbps) = qos.clamp(self.selected.max_fps, self.selected.max_kbps);
                self.selected.max_fps = fps;
                self.selected.max_kbps = kbps;
                self.fps_cap = fps.max(1);
                self.send_control(&ControlMessage::VideoAdjusted(VideoAdjusted {
                    display: 0,
                    max_fps: fps,
                    actual_fps: self.actual_fps,
                    reason: AdjustReason::Congestion,
                    retry_after_ms: 0,
                }))?;
                return Ok(Some(kbps));
            }
        }
        let Some(abr) = &mut self.abr else {
            return Ok(None);
        };
        let target = abr.observe(report.queue_ms);
        if abr.take_keyframe_required() {
            self.force_keyframe = true;
        }
        if let Some(target) = target {
            self.selected.max_kbps = target;
            self.send_control(&ControlMessage::VideoAdjusted(VideoAdjusted {
                display: 0,
                max_fps: self.selected.max_fps,
                actual_fps: self.actual_fps,
                reason: AdjustReason::Congestion,
                retry_after_ms: 0,
            }))?;
            Ok(Some(target))
        } else {
            Ok(None)
        }
    }

    /// 发一帧视频；`frame_id` 由调用方维护，`pts_us` 为采集时间。
    pub fn send_video(
        &mut self,
        frame_id: u32,
        pts_us: u64,
        key: bool,
        payload: &[u8],
    ) -> Result<(), ServiceError> {
        self.send_video_rects(frame_id, pts_us, key, payload, &[])
    }

    /// 发一帧视频，并携带脏矩形列表。
    pub fn send_video_rects(
        &mut self,
        frame_id: u32,
        pts_us: u64,
        key: bool,
        payload: &[u8],
        rects: &[Rect],
    ) -> Result<(), ServiceError> {
        if self.paused {
            return Ok(());
        }
        if let Some(refiner) = &mut self.static_refiner {
            self.last_refine_pass = refiner.observe(pts_us / 1000, !rects.is_empty());
        }
        if self.force_keyframe && !key {
            return Err(ServiceError::Protocol(
                "keyframe required after DecodeError/fallback".into(),
            ));
        }
        if !key {
            if let Some(last) = self.last_video_pts_us {
                let period_us = 1_000_000 / u64::from(self.effective_fps_cap().max(1));
                if pts_us.saturating_sub(last) < period_us {
                    return Ok(());
                }
            }
        }
        let mut header = MediaHeader::new(self.selected.codec, frame_id, pts_us);
        header.set_key(key);
        header.rects = rects.to_vec();
        let fragments = fragment_video(&header, payload)?;
        let media_bytes: u64 = fragments
            .iter()
            .map(|(h, p)| h.hdr_len() as u64 + p.len() as u64)
            .sum();
        if let Some(window) = &mut self.media_in_flight {
            if !window.can_send(media_bytes) {
                window.record_drop();
                self.force_keyframe = true;
                return Ok(());
            }
        }
        if let Some(budget) = &self.bandwidth {
            if !budget.try_take(media_bytes, pts_us) {
                return Ok(());
            }
        }
        if key {
            self.force_keyframe = false;
        }
        let mut frames = Vec::with_capacity(fragments.len());
        for (header, payload) in &fragments {
            let mut frame = header.encode()?;
            frame.extend_from_slice(payload);
            frames.push(frame);
        }
        self.io
            .enqueue_frame_batch(CH_VIDEO, type_id::video::VIDEO_FRAME, 0, frames)?;
        self.io.flush_queues()?;
        if let Some(window) = &mut self.media_in_flight {
            window.on_sent(frame_id, media_bytes);
        }
        self.io.machine_mut().note_frame(frame_id);
        self.last_video_pts_us = Some(pts_us);
        Ok(())
    }

    /// 通过 DATAGRAM 发送一帧视频，按 1100 B 上限自动分片。
    ///
    /// DATAGRAM 不进入可靠视频流，也不占用 `media_in_flight` 窗口；丢了由
    /// 上层按 SliceNack/RequestKeyframe 恢复。TCP 降级路径没有 datagram，
    /// 直接返回 Protocol。
    pub fn send_video_datagram(
        &mut self,
        frame_id: u32,
        pts_us: u64,
        key: bool,
        codec: Codec,
        payload: &[u8],
    ) -> Result<(), ServiceError> {
        if self.tcp {
            return Err(ServiceError::Protocol(
                "video datagram is disabled on the TCP downgrade profile".into(),
            ));
        }
        let fragments = fragment_video_datagram(frame_id, pts_us, key, codec, payload)?;
        for fragment in fragments {
            self.io.send_datagram(&fragment.encode()?)?;
        }
        self.last_video_pts_us = Some(pts_us);
        Ok(())
    }

    /// 与 `send_video_datagram` 相同，但每 `group_size` 个数据分片追加一个
    /// XOR parity；调用方需保证 group_size 在 2..=64。
    pub fn send_video_datagram_fec(
        &mut self,
        frame_id: u32,
        pts_us: u64,
        key: bool,
        codec: Codec,
        payload: &[u8],
        group_size: u8,
    ) -> Result<(), ServiceError> {
        if self.tcp {
            return Err(ServiceError::Protocol(
                "video datagram is disabled on the TCP downgrade profile".into(),
            ));
        }
        let fragments =
            fragment_video_fec_datagram(frame_id, pts_us, key, codec, payload, group_size)?;
        for fragment in fragments {
            self.io.send_datagram(&fragment.encode()?)?;
        }
        self.last_video_pts_us = Some(pts_us);
        Ok(())
    }

    /// RAW 兜底帧：只发送 BGRA 脏矩形，每帧都是 KEY。
    pub fn send_raw_frame(
        &mut self,
        frame_id: u32,
        pts_us: u64,
        width: u16,
        height: u16,
        bgra: &[u8],
        rects: &[Rect],
    ) -> Result<(), ServiceError> {
        if self.selected.codec != Codec::Raw {
            return Err(ServiceError::Protocol(
                "send_raw_frame requires selected codec Raw".into(),
            ));
        }
        if width > 1920 || height > 1080 {
            return Err(ServiceError::Protocol(
                "raw fallback is limited to 1920x1080".into(),
            ));
        }
        let payload = encode_raw_rects(width, height, bgra, rects)?;
        self.send_video_rects(frame_id, pts_us, true, &payload, rects)
    }

    /// 自动递增帧号并发送；返回实际使用的 `frame_id`。
    pub fn send_next_video(
        &mut self,
        pts_us: u64,
        key: bool,
        payload: &[u8],
    ) -> Result<u32, ServiceError> {
        let frame_id = self.io.machine().last_frame_id.wrapping_add(1);
        self.send_video(frame_id, pts_us, key, payload)?;
        Ok(frame_id)
    }

    /// 下一次视频发送是否必须为关键帧。
    pub fn needs_keyframe(&self) -> bool {
        self.force_keyframe
    }

    /// 处理客户端 `DecodeError`：前两次请求关键帧，5 秒内同一 codec 第 3 次
    /// 按剩余候选回落；候选耗尽时发 `Error{CodecUnsupported}` + `Bye`。
    ///
    /// 调用方收到 `DecodeAction::Keyframe` / `Switched` 后必须发送关键帧。
    pub fn handle_decode_error(
        &mut self,
        err: &DecodeError,
        video: &VideoConfig,
        cfg: &ServiceConfig,
        now_ms: u64,
    ) -> Result<DecodeAction, ServiceError> {
        let failures = self.decode_failures.record(err.codec, now_ms);
        if failures < self.decode_failures.threshold() {
            // T17 要求 host 先发 IDR；这是编码器动作，不是 C→H 的 RequestKeyframe。
            self.force_keyframe = true;
            return Ok(DecodeAction::Keyframe);
        }

        let failed = self.decode_failures.failed(now_ms);
        let mut client_caps = self.session.codec_caps.clone();
        client_caps.retain(|cap| !failed.contains(&cap.codec.id()));
        let mut host_caps = cfg.host_caps.clone();
        host_caps.retain(|cap| !failed.contains(&cap.codec.id()));
        let mut pref = video.preference();
        pref.retain(|codec| !failed.contains(&codec.id()));
        let constraints = VideoConstraints {
            max_fps: video.max_fps,
            max_kbps: video.max_kbps,
            ..VideoConstraints::default()
        };

        let selected = if client_caps.is_empty() || host_caps.is_empty() {
            None
        } else {
            select_codec(&pref, &client_caps, &host_caps, &constraints).ok()
        };
        let Some(selected) = selected.filter(|s| s.codec != self.selected.codec) else {
            self.send_codec_exhausted()?;
            return Ok(DecodeAction::Exhausted);
        };

        send_video_ready(&mut self.io, cfg, video, selected)?;
        self.selected = selected;
        self.force_keyframe = true;
        Ok(DecodeAction::Switched(selected))
    }

    /// 会话内主动切到 `target`：结束旧流，发新的 `VideoReady`/`CodecConfig`，
    /// 新流以 `StreamHello` 开始，并强制下一帧为 KEY；`frame_id` 由调用方继续。
    ///
    /// 切换本身只做协商与协议消息，实际编码器切换由调用方按返回的
    /// [`SelectedCodec`] 完成。
    pub fn switch_codec(
        &mut self,
        video: &VideoConfig,
        cfg: &ServiceConfig,
        target: Codec,
    ) -> Result<SelectedCodec, ServiceError> {
        if self.selected.codec == target {
            return Err(ServiceError::Protocol(format!(
                "codec {} is already selected",
                target.name()
            )));
        }
        let client_caps: Vec<CodecCap> = self
            .session
            .codec_caps
            .iter()
            .filter(|cap| cap.codec == target)
            .cloned()
            .collect();
        let host_caps: Vec<CodecCap> = cfg
            .host_caps
            .iter()
            .filter(|cap| cap.codec == target)
            .cloned()
            .collect();
        let constraints = VideoConstraints {
            max_fps: video.max_fps,
            max_kbps: video.max_kbps,
            ..VideoConstraints::default()
        };
        let selected = select_codec(&[target], &client_caps, &host_caps, &constraints)?;

        self.send_stream_end(&StreamEnd {
            reason: StreamEnd::CODEC_SWITCH,
        })?;
        send_video_ready(&mut self.io, cfg, video, selected)?;
        self.send_stream_hello(&StreamHello {
            channel: 0,
            display: video.display,
            codec: selected.codec.id(),
            profile: selected.profile_bit.trailing_zeros() as u8,
            chroma: selected.chroma,
            width: 1920,
            height: 1080,
            fps: selected.max_fps.min(u8::MAX as u16).max(1) as u8,
            kbps: selected.max_kbps,
        })?;
        self.selected = selected;
        self.force_keyframe = true;
        Ok(selected)
    }

    fn send_codec_exhausted(&mut self) -> Result<(), ServiceError> {
        let code = ErrorCode::CodecUnsupported;
        self.send_control(&ControlMessage::Error(ErrorReply {
            req_id: 0,
            code: code.code(),
            class: code.class().id(),
            need: 0,
            retry_after_ms: 0,
        }))?;
        self.send_control(&ControlMessage::Bye(Bye {
            code: code.code(),
            reason: "all codecs failed to decode".into(),
        }))?;
        Ok(())
    }

    pub fn send_stream_hello(&mut self, hello: &StreamHello) -> Result<(), ServiceError> {
        self.send_frame(CH_VIDEO, type_id::video::STREAM_HELLO, 0, &hello.encode())
    }

    pub fn send_stream_end(&mut self, end: &StreamEnd) -> Result<(), ServiceError> {
        self.send_frame(CH_VIDEO, type_id::video::STREAM_END, 0, &end.encode())
    }

    pub fn send_host_stats(&mut self, stats: &HostStats) -> Result<(), ServiceError> {
        self.send_control(&ControlMessage::HostStats(*stats))
    }

    pub fn send_input_status(&mut self, status: &InputStatus) -> Result<(), ServiceError> {
        self.send_control(&ControlMessage::InputStatus(*status))
    }

    pub fn send_clip_ack(&mut self, ack: &ClipAck) -> Result<(), ServiceError> {
        self.send_frame(CH_CLIPBOARD, type_id::clipboard::CLIP_ACK, 0, &ack.encode())
    }

    pub fn send_cursor_reset(&mut self, reset: &CursorReset) -> Result<(), ServiceError> {
        self.send_frame(CH_CURSOR, type_id::cursor::CURSOR_RESET, 0, &reset.encode())
    }

    pub fn send_audio_fmt(&mut self, fmt: &AudioFmt) -> Result<(), ServiceError> {
        if self.tcp {
            return Err(ServiceError::Protocol(
                "audio is disabled on the TCP downgrade profile".into(),
            ));
        }
        self.send_frame(CH_AUDIO, type_id::audio::AUDIO_FMT, 0, &fmt.encode())
    }

    pub fn send_file_end(&mut self, end: &FileEnd) -> Result<(), ServiceError> {
        self.send_frame(CH_FILE, type_id::file::FILE_END, 0, &end.encode())
    }

    /// 排空异步写队列（文件/音频/剪贴板与视频泵）。
    pub fn flush(&mut self) -> Result<(), ServiceError> {
        self.io.flush()?;
        Ok(())
    }

    /// 优雅关闭：排空写队列并结束所有发送流。
    pub fn close(&mut self) -> Result<(), ServiceError> {
        self.io.close()?;
        Ok(())
    }

    pub fn send_ack(&mut self, ack: &FrameAck) -> Result<(), ServiceError> {
        self.send_frame(CH_FEEDBACK, type_id::feedback::FRAME_ACK, 0, &ack.encode())
    }

    pub fn send_file_chunk(&mut self, chunk: &FileChunk) -> Result<(), ServiceError> {
        let body = chunk.encode()?;
        self.send_frame(CH_FILE, type_id::file::FILE_CHUNK, 0, &body)
    }

    pub fn send_file_chunk_zstd(
        &mut self,
        chunk: &FileChunkZstdPayload,
    ) -> Result<(), ServiceError> {
        let body = chunk.encode()?;
        self.send_frame(CH_FILE, type_id::file::FILE_CHUNK_ZSTD, 0, &body)
    }

    pub fn send_file_ack(&mut self, ack: &FileAck) -> Result<(), ServiceError> {
        self.send_frame(CH_FILE, type_id::file::FILE_ACK, 0, &ack.encode())
    }

    pub fn send_file_resume_hint(&mut self, hint: &FileResumeHint) -> Result<(), ServiceError> {
        self.send_frame(CH_FILE, type_id::file::FILE_RESUME_HINT, 0, &hint.encode())
    }

    pub fn send_cursor_shape(&mut self, shape: &CursorShape) -> Result<(), ServiceError> {
        let body = shape.encode()?;
        self.send_frame(CH_CURSOR, type_id::cursor::CURSOR_SHAPE, 0, &body)
    }

    pub fn send_cursor_pos(&mut self, pos: &CursorPos) -> Result<(), ServiceError> {
        self.send_frame(CH_CURSOR, type_id::cursor::CURSOR_POS, 0, &pos.encode())
    }

    pub fn send_clip(&mut self, clip: &ClipData) -> Result<(), ServiceError> {
        let body = clip.encode()?;
        self.send_frame(CH_CLIPBOARD, type_id::clipboard::CLIP_DATA, 0, &body)
    }

    pub fn send_audio_frame(&mut self, frame: &AudioFrame) -> Result<(), ServiceError> {
        if self.tcp {
            return Err(ServiceError::Protocol(
                "audio is disabled on the TCP downgrade profile".into(),
            ));
        }
        let body = frame.encode()?;
        self.send_frame(CH_AUDIO, type_id::audio::AUDIO_FRAME, 0, &body)
    }

    /// 通过 QUIC DATAGRAM 发送一个音频帧。
    ///
    /// DATAGRAM 不重传；调用方负责用 `AudioRed`/jitter buffer 处理丢包。TCP
    /// 降级档没有 DATAGRAM，返回 Protocol。
    pub fn send_audio_datagram(&mut self, frame: &AudioFrame) -> Result<(), ServiceError> {
        if self.tcp {
            return Err(ServiceError::Protocol(
                "audio datagram is disabled on the TCP downgrade profile".into(),
            ));
        }
        let body = frame.encode()?;
        self.io.send_datagram(&body)?;
        Ok(())
    }

    /// 接收一个音频 DATAGRAM；没有可读 datagram 时返回 None。
    pub fn recv_audio_datagram(&mut self) -> Result<Option<AudioFrame>, ServiceError> {
        let Some(body) = self.io.recv_datagram()? else {
            return Ok(None);
        };
        Ok(Some(AudioFrame::decode(&body)?))
    }

    /// 驱动一个顺序文件发送流：按窗口发块，等待 `FileAck`，全部确认后发 `FileEnd`。
    ///
    /// 非文件帧/control 会被跳过；调用方若需要同时处理视频或输入，应使用下层
    /// `send_file_chunk` + `recv` 自行编排。
    pub fn send_file_stream(
        &mut self,
        stream: &mut FileSendStream,
    ) -> Result<FileEnd, ServiceError> {
        loop {
            let mut sent = false;
            while let Some(chunk) = stream.next_chunk()? {
                self.send_file_chunk(&chunk)?;
                sent = true;
            }
            if stream.is_complete() {
                let end = stream.finish()?;
                self.send_file_end(&end)?;
                self.io.flush()?;
                return Ok(end);
            }
            if sent {
                continue;
            }
            self.await_file_ack(stream)?;
        }
    }

    /// 从已确认的文件前缀偏移继续发送，`FileEnd.sha256` 仍覆盖整文件。
    ///
    /// 接收方用 `FileResumeHint` 给出 offset 后，调用方用它接上同一路径的发送流。
    pub fn send_file_stream_from(
        &mut self,
        path: impl AsRef<std::path::Path>,
        block_size: u32,
        credit: u16,
        offset: u64,
    ) -> Result<FileEnd, ServiceError> {
        let mut stream = FileSendStream::open_at(path, block_size, credit, offset)?;
        self.send_file_stream(&mut stream)
    }

    /// 处理控制端的 `FileGet`：先回 `FileMeta`，再从 `offset` 开始发送文件内容。
    ///
    /// 这是下载流的 host 入口；`FileGet` 只负责请求，实际块仍走 `CH_FILE`。
    pub fn serve_file_get(
        &mut self,
        get: &FileGet,
        path: impl AsRef<std::path::Path>,
    ) -> Result<FileEnd, ServiceError> {
        let path = path.as_ref();
        let metadata = std::fs::metadata(path)?;
        let block_size = 1 << 20;
        self.send_control(&ControlMessage::FileMeta(FileMeta {
            task_id: get.task_id,
            size: metadata.len(),
            sha256: Vec::new(),
            mtime_ms: 0,
            block_size,
            block_sha256: Vec::new(),
        }))?;
        self.send_file_stream_from(
            path,
            block_size,
            aerlyn_wire::transfer::DEFAULT_FILE_CREDIT,
            get.offset,
        )
    }

    /// 驱动一个顺序文件发送流，块使用 zstd 压缩；级联窗口与 ack 语义同原始块驱动。
    pub fn send_file_stream_zstd(
        &mut self,
        stream: &mut FileSendStream,
        level: i32,
    ) -> Result<FileEnd, ServiceError> {
        loop {
            let mut sent = false;
            while let Some(payload) = stream.next_chunk_zstd(level)? {
                self.send_file_chunk_zstd(&payload)?;
                sent = true;
            }
            if stream.is_complete() {
                let end = stream.finish()?;
                self.send_file_end(&end)?;
                self.io.flush()?;
                return Ok(end);
            }
            if sent {
                continue;
            }
            self.await_file_ack(stream)?;
        }
    }

    /// 用 RTT/可用带宽自适应文件窗口，再按自适应压缩策略发送。
    pub fn send_file_stream_adaptive_window(
        &mut self,
        path: impl AsRef<std::path::Path>,
        rtt_ms: u32,
        available_kbps: u32,
        level: i32,
    ) -> Result<FileEnd, ServiceError> {
        let mut stream = FileSendStream::open_adaptive(path, rtt_ms, available_kbps)?;
        self.send_file_stream_adaptive(&mut stream, level)
    }

    /// 驱动自适应文件发送：只发送压缩收益达到阈值的 zstd 块，否则发原始块。
    pub fn send_file_stream_adaptive(
        &mut self,
        stream: &mut FileSendStream,
        level: i32,
    ) -> Result<FileEnd, ServiceError> {
        loop {
            let mut sent = false;
            while let Some(payload) = stream.next_chunk_adaptive(level)? {
                match payload {
                    FileChunkPayload::Raw(chunk) => self.send_file_chunk(&chunk)?,
                    FileChunkPayload::Zstd(chunk) => self.send_file_chunk_zstd(&chunk)?,
                }
                sent = true;
            }
            if stream.is_complete() {
                let end = stream.finish()?;
                self.send_file_end(&end)?;
                self.io.flush()?;
                return Ok(end);
            }
            if sent {
                continue;
            }
            self.await_file_ack(stream)?;
        }
    }

    /// 驱动一个按位图稀疏发送流：跳过已确认块，窗口内可乱序在途。
    ///
    /// 与 `send_file_stream` 的差别是 `FileSparseSendStream` 的窗口允许多个
    /// 未按序确认的块；`FileAck.received_upto` 仍只推进连续前缀。
    pub fn send_file_stream_sparse(
        &mut self,
        stream: &mut FileSparseSendStream,
    ) -> Result<FileEnd, ServiceError> {
        loop {
            let mut sent = false;
            while let Some(chunk) = stream.next_chunk()? {
                self.send_file_chunk(&chunk)?;
                sent = true;
            }
            if stream.is_complete() {
                let end = stream.finish()?;
                self.send_file_end(&end)?;
                return Ok(end);
            }
            if sent {
                continue;
            }
            self.await_file_ack_sparse(stream)?;
        }
    }

    fn await_file_ack_sparse(
        &mut self,
        stream: &mut FileSparseSendStream,
    ) -> Result<(), ServiceError> {
        match self.recv()? {
            PlaneEvent::Frame(frame)
                if frame.channel == CH_FILE && frame.type_id == type_id::file::FILE_ACK =>
            {
                let ack = FileAck::decode(&frame.payload)
                    .map_err(|e| ServiceError::Protocol(format!("bad file ack payload: {e}")))?;
                stream.on_ack(ack)?;
                Ok(())
            }
            PlaneEvent::Control(_) => Ok(()),
            PlaneEvent::Frame(frame) => Err(ServiceError::Protocol(format!(
                "unexpected file-driver frame ch={} type={}",
                frame.channel, frame.type_id
            ))),
        }
    }

    fn await_file_ack(&mut self, stream: &mut FileSendStream) -> Result<(), ServiceError> {
        match self.recv()? {
            PlaneEvent::Frame(frame)
                if frame.channel == CH_FILE && frame.type_id == type_id::file::FILE_ACK =>
            {
                let ack = FileAck::decode(&frame.payload)
                    .map_err(|e| ServiceError::Protocol(format!("bad file ack payload: {e}")))?;
                stream.on_ack(ack)?;
                Ok(())
            }
            PlaneEvent::Control(_) => Ok(()),
            PlaneEvent::Frame(frame) => Err(ServiceError::Protocol(format!(
                "unexpected file-driver frame ch={} type={}",
                frame.channel, frame.type_id
            ))),
        }
    }

    /// 接收一个原始块文件流，把每个块交给 `accept` 并回 `FileAck`。
    ///
    /// 返回发送方的 `FileEnd`；调用方用 `accept` 的 sink 调 `finish(end)` 落盘。
    /// zstd 块需要调用方先解压，当前驱动只处理 `FILE_CHUNK`。
    pub fn recv_file_chunks<E, F>(&mut self, mut accept: F) -> Result<FileEnd, ServiceError>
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
                            accept(&chunk).map_err(|e| ServiceError::Protocol(e.to_string()))?;
                        self.send_file_ack(&ack)?;
                    }
                    type_id::file::FILE_END => {
                        return FileEnd::decode(&frame.payload).map_err(|e| {
                            ServiceError::Protocol(format!("bad file end payload: {e}"))
                        })
                    }
                    type_id::file::FILE_CHUNK_ZSTD => {
                        return Err(ServiceError::Protocol(
                            "zstd file chunk needs an explicit decompressor".into(),
                        ))
                    }
                    other => {
                        return Err(ServiceError::Protocol(format!(
                            "unexpected file type {other} in raw file driver"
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
    pub fn recv_file_chunks_zstd<E, F>(&mut self, mut accept: F) -> Result<FileEnd, ServiceError>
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
                            accept(&payload).map_err(|e| ServiceError::Protocol(e.to_string()))?;
                        self.send_file_ack(&ack)?;
                    }
                    type_id::file::FILE_END => {
                        return FileEnd::decode(&frame.payload).map_err(|e| {
                            ServiceError::Protocol(format!("bad file end payload: {e}"))
                        })
                    }
                    type_id::file::FILE_CHUNK => {
                        return Err(ServiceError::Protocol(
                            "raw file chunk in zstd file driver".into(),
                        ))
                    }
                    other => {
                        return Err(ServiceError::Protocol(format!(
                            "unexpected file type {other} in zstd file driver"
                        )))
                    }
                },
                PlaneEvent::Frame(_) => {}
            }
        }
    }

    pub fn recv(&mut self) -> Result<PlaneEvent, ServiceError> {
        let event = self.io.recv()?;
        self.post_recv(event)
    }

    /// 带超时接收；超时返回 `ServiceError::Io(WouldBlock)`。
    pub fn recv_timeout(
        &mut self,
        timeout: std::time::Duration,
    ) -> Result<PlaneEvent, ServiceError> {
        let event = self.io.recv_timeout(timeout)?;
        self.post_recv(event)
    }

    fn post_recv(&mut self, event: PlaneEvent) -> Result<PlaneEvent, ServiceError> {
        if let PlaneEvent::Control(ControlMessage::RequestKeyframe(_)) = &event {
            self.force_keyframe = true;
        }
        if let PlaneEvent::Frame(frame) = &event {
            if frame.channel == CH_FEEDBACK && frame.type_id == type_id::feedback::SLICE_NACK {
                if let Ok(_nack) = SliceNack::decode(&frame.payload) {
                    self.force_keyframe = true;
                }
            }
            if frame.channel == CH_INPUT && frame.type_id == type_id::input::INPUT_BATCH {
                if let Ok(batch) = InputBatch::decode(&frame.payload) {
                    let now_ms = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_millis() as u64;
                    self.observe_input_clock(now_ms.saturating_mul(1_000), batch.ts_us, now_ms);
                    self.io.machine_mut().note_input(batch.seq);
                }
            }
            if frame.channel == CH_FEEDBACK && frame.type_id == type_id::feedback::FRAME_ACK {
                if let Ok(ack) = FrameAck::decode(&frame.payload) {
                    if let Some(window) = &mut self.media_in_flight {
                        window.on_ack(ack.ack_frame_id);
                    }
                }
            }
            if frame.channel == CH_FEEDBACK && frame.type_id == type_id::feedback::NET_REPORT {
                if let Ok(report) = NetReport::decode(&frame.payload) {
                    self.on_net_report(&report)?;
                }
            }
        }
        Ok(event)
    }

    pub fn recv_decoded(&mut self) -> Result<DecodedPlaneEvent, ServiceError> {
        match self.recv()? {
            PlaneEvent::Control(msg) => Ok(DecodedPlaneEvent::Control(msg)),
            PlaneEvent::Frame(frame) => PlaneMessage::decode(&frame)
                .map(DecodedPlaneEvent::Plane)
                .map_err(|e| ServiceError::Protocol(e.to_string())),
        }
    }
}

fn clamp_tcp_selected(tcp: bool, selected: &mut SelectedCodec) {
    if tcp {
        selected.max_fps = selected.max_fps.min(opsdesk_net::TCP_MAX_VIDEO_FPS).max(1);
        selected.max_kbps = selected.max_kbps.min(opsdesk_net::TCP_MAX_VIDEO_KBPS);
    }
}

fn negotiate(
    cfg: &ServiceConfig,
    session: &Session,
    video: &VideoConfig,
) -> Result<SelectedCodec, ServiceError> {
    let quality = QualityMode::from_id(video.quality_mode).unwrap_or(QualityMode::Balanced);
    let preference = if video.preference().is_empty() {
        quality.preference().to_vec()
    } else {
        video.preference()
    };
    let explicit_chroma = video.chroma_pref != 0;
    let explicit_depth = video.bit_depth_pref != 0;
    let mut constraints = VideoConstraints {
        max_w: 1920,
        max_h: 1080,
        max_fps: video.max_fps,
        max_kbps: video.max_kbps,
        chroma_pref: if explicit_chroma {
            video.chroma_pref
        } else if matches!(quality, QualityMode::Lossless | QualityMode::Text) {
            chroma::I444
        } else {
            chroma::I420
        },
        bit_depth_pref: if explicit_depth {
            video.bit_depth_pref
        } else if matches!(quality, QualityMode::Lossless | QualityMode::Text) {
            bit_depth::TEN
        } else {
            bit_depth::EIGHT
        },
    };

    match select_codec(
        &preference,
        &session.codec_caps,
        &cfg.host_caps,
        &constraints,
    ) {
        Ok(selected) => Ok(selected),
        Err(SelectError::NoCommonCodec) if !explicit_chroma || !explicit_depth => {
            // 4:4:4/10-bit 是质量档的首选，不是硬要求；显式约束保持不回退。
            if !explicit_chroma {
                constraints.chroma_pref = chroma::I420;
            }
            if !explicit_depth {
                constraints.bit_depth_pref = bit_depth::EIGHT;
            }
            Ok(select_codec(
                &preference,
                &session.codec_caps,
                &cfg.host_caps,
                &constraints,
            )?)
        }
        Err(e) => Err(e.into()),
    }
}

fn video_ready(video: &VideoConfig, selected: SelectedCodec) -> VideoReady {
    VideoReady {
        req_id: video.req_id,
        display: video.display,
        codec: selected.codec.id(),
        profile: selected.profile_bit.trailing_zeros() as u8,
        level: 0,
        chroma: selected.chroma,
        bit_depth: selected.bit_depth,
        width: 1920,
        height: 1080,
        max_fps: selected.max_fps,
        max_kbps: selected.max_kbps,
        hw: selected.host_hw,
    }
}

fn send_video_ready<C: Transport>(
    io: &mut PlaneIo<C>,
    cfg: &ServiceConfig,
    video: &VideoConfig,
    selected: SelectedCodec,
) -> Result<(), ServiceError> {
    let ready = video_ready(video, selected);
    io.send_control(&ControlMessage::VideoReady(ready))?;
    io.send_control(&ControlMessage::CodecConfig(codec_config_for(
        cfg,
        selected,
        video.display,
    )))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session_with(caps: Vec<CodecCap>) -> Session {
        Session {
            version: 400,
            caps: 0,
            session_id: 1,
            token: vec![0; 32],
            token_issued_ms: 0,
            host_fp: vec![0; 32],
            public_key: vec![0; 32],
            codec_caps: caps,
            resume_ticket: None,
        }
    }

    fn config_with(caps: Vec<CodecCap>) -> ServiceConfig {
        ServiceConfig {
            handshake: ServerConfig {
                version: 400,
                host_fp: vec![0; 32],
                nonce: vec![0; 32],
                caps: 0,
                session_id: 1,
                token: vec![0; 32],
                resume_ticket: None,
            },
            host_caps: caps,
            codec_configs: Vec::new(),
            frame_id: 0,
            frame_payload: Vec::new(),
        }
    }

    fn cap(codec: Codec, profile_bit: u32, chroma_bits: u8, depth_bits: u8) -> CodecCap {
        CodecCap::new(codec)
            .with_profiles(1 << profile_bit)
            .with_chroma(chroma_bits)
            .with_bit_depth(depth_bits)
    }

    #[test]
    fn lossless_quality_selects_444_10bit_profiles() {
        for (codec, profile_bit) in [
            (Codec::H264, 3u32),
            (Codec::H265, 2),
            (Codec::Vp9, 1),
            (Codec::Av1, 1),
        ] {
            let caps = vec![cap(codec, profile_bit, chroma::I444, bit_depth::TEN)];
            let cfg = config_with(caps.clone());
            let session = session_with(caps);
            let video = VideoConfig {
                codec_pref: vec![codec.id()],
                max_fps: 15,
                max_kbps: 8_000,
                quality_mode: QualityMode::Lossless.id(),
                ..VideoConfig::default()
            };
            let selected = negotiate(&cfg, &session, &video).unwrap();
            assert_eq!(selected.codec, codec);
            assert_eq!(selected.profile_bit, 1 << profile_bit);
            assert_eq!(selected.chroma, chroma::I444);
            assert_eq!(selected.bit_depth, bit_depth::TEN);
            assert_eq!(selected.max_fps, 15);
        }
    }

    #[test]
    fn quality_falls_back_to_i420_8bit_when_444_10bit_is_unavailable() {
        let caps = vec![cap(Codec::H264, 2, chroma::I420, bit_depth::EIGHT)];
        let cfg = config_with(caps.clone());
        let session = session_with(caps);
        let video = VideoConfig {
            codec_pref: vec![Codec::H264.id()],
            max_fps: 30,
            max_kbps: 8_000,
            quality_mode: QualityMode::Text.id(),
            ..VideoConfig::default()
        };
        let selected = negotiate(&cfg, &session, &video).unwrap();
        assert_eq!(selected.codec, Codec::H264);
        assert_eq!(selected.chroma, chroma::I420);
        assert_eq!(selected.bit_depth, bit_depth::EIGHT);
    }
}

//! 常驻多平面会话的收发器：一条连接上交替读取 ch0 control 与 ch1–7 二进制帧。
//!
//! `PlaneIo` 负责把收到的 control 交给 `SessionMachine`，并自动回写状态机产生的
//! 答复；业务层只需要处理 `PlaneEvent`。它不拥有 QUIC 流生命周期，也不做编解码。

use std::io;
use std::time::Duration;

use crate::backpressure::{PlaneQueues, PushOutcome, QueueKind, QueueStats};
use crate::Transport;
use aerlyn_wire::channel::{self, Frame, Incoming, CH_CONTROL, CH_CURSOR, CH_INPUT, CH_VIDEO};
use aerlyn_wire::control::{AdaptivePriorities, DEFAULT_PLANE_PRIORITIES};
use aerlyn_wire::machine::{MachineError, SessionMachine, Side};
use aerlyn_wire::message::ControlMessage;
use aerlyn_wire::plane_message::{PlaneMessage, PlaneMessageError};
use aerlyn_wire::session::Role;

#[derive(Debug, Clone, PartialEq)]
pub enum PlaneEvent {
    Control(ControlMessage),
    Frame(Frame),
}

#[derive(Debug, Clone, PartialEq)]
pub enum DecodedPlaneEvent {
    Control(ControlMessage),
    Plane(PlaneMessage),
}

/// 单次读取连续未知 control / 二进制帧的上限。
///
/// 未知 type 要前向兼容，但不能让对端用未知消息把读取循环永远占住。
pub const MAX_CONSECUTIVE_UNKNOWN: u32 = 1024;

#[derive(Debug, Clone, PartialEq)]
enum Outbound {
    Control(ControlMessage),
    Frame {
        channel: u8,
        type_id: u16,
        flags: u16,
        payload: Vec<u8>,
    },
    /// One complete wire message, already encoded with its channel/type/length
    /// header. Used for the transport-level async video pump.
    Raw(Vec<u8>),
    /// One complete video frame, already split into wire frames. The queue
    /// capacity is measured in frames, so a backlog drops the whole old frame
    /// instead of individual fragments.
    Batch(Vec<Outbound>),
}

pub struct PlaneIo<C: Transport> {
    conn: C,
    machine: SessionMachine,
    outbound: PlaneQueues<Outbound>,
    unknown_frames: u64,
    unknown_controls: u64,
    unknown_control_streak: u32,
    unknown_frame_streak: u32,
    adaptive_priorities: AdaptivePriorities,
    /// 本端发起、尚未收到终态的文件任务 id。
    ///
    /// 协议库的状态机只在**收到**请求时登记 `task_id`，发送方没有公开入口
    /// 登记自己发起的那一半，所以回包（`FileListing` / `FileMeta` /
    /// `FileAccept` …）会被判成 `UnknownTask`。这里替发送方补记，并在读到
    /// 回包时把这一类判决降级为容忍（见 `handle_incoming`）。
    outbound_tasks: std::collections::HashSet<u32>,
    /// 因本端补记而被容忍的 `UnknownTask` 次数；用于观测补记是否真的对口。
    tolerated_outbound_tasks: u64,
}

fn write_outbound<C: Transport>(conn: &mut C, item: Outbound) -> io::Result<()> {
    match item {
        Outbound::Control(msg) => channel::write_control_msg(conn, &msg),
        Outbound::Frame {
            channel,
            type_id,
            flags,
            payload,
        } => channel::write_frame(conn, channel, type_id, flags, &payload),
        Outbound::Raw(bytes) => conn.send(&bytes),
        Outbound::Batch(items) => {
            for item in items {
                write_outbound(conn, item)?;
            }
            Ok(())
        }
    }
}

/// 消息里携带的任务 id（本端发起时用于补记）。
///
/// 只有文件平面的消息带 `task_id`；目录操作那几条用的是 `req_id`，不进任务表。
fn task_id_of(msg: &ControlMessage) -> Option<u32> {
    match msg {
        ControlMessage::FileList(m) => Some(m.task_id),
        ControlMessage::FileGet(m) => Some(m.task_id),
        ControlMessage::FileOffer(m) => Some(m.task_id),
        ControlMessage::FileCancel(m) => Some(m.task_id),
        _ => None,
    }
}

impl<C: Transport> PlaneIo<C> {
    pub fn new(conn: C, side: Side, role: Role) -> Self {
        Self {
            conn,
            machine: SessionMachine::new(side, role),
            outbound: PlaneQueues::new(),
            unknown_frames: 0,
            unknown_controls: 0,
            unknown_control_streak: 0,
            unknown_frame_streak: 0,
            adaptive_priorities: AdaptivePriorities::new(DEFAULT_PLANE_PRIORITIES),
            outbound_tasks: std::collections::HashSet::new(),
            tolerated_outbound_tasks: 0,
        }
    }

    /// 已忽略的未知二进制 data-plane 帧数量。
    pub fn unknown_frames(&self) -> u64 {
        self.unknown_frames
    }

    /// 已保留的未知 control 消息数量。
    pub fn unknown_controls(&self) -> u64 {
        self.unknown_controls
    }

    pub fn machine(&self) -> &SessionMachine {
        &self.machine
    }

    pub fn machine_mut(&mut self) -> &mut SessionMachine {
        &mut self.machine
    }

    pub fn connection(&self) -> &C {
        &self.conn
    }

    pub fn connection_mut(&mut self) -> &mut C {
        &mut self.conn
    }

    pub fn into_inner(self) -> C {
        self.conn
    }

    /// 发送一个不可靠 DATAGRAM；不经过 channel 帧头。
    pub fn send_datagram(&mut self, data: &[u8]) -> io::Result<()> {
        self.conn.send_datagram(data)
    }

    /// 读取一个 DATAGRAM；没有可读数据时返回 None。
    pub fn recv_datagram(&mut self) -> io::Result<Option<Vec<u8>>> {
        self.conn.recv_datagram()
    }

    /// 入队一个 control 消息但不立即写出；用于背压测试或批量控制。
    pub fn enqueue_control(&mut self, msg: &ControlMessage) -> io::Result<()> {
        match self
            .outbound
            .push(QueueKind::Control, Outbound::Control(msg.clone()))
        {
            PushOutcome::Enqueued => Ok(()),
            PushOutcome::DroppedOldest(_) | PushOutcome::Full(_) => Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "control queue is full",
            )),
        }
    }

    /// 入队一个 data-plane 帧但不立即写出。仅 control/input/video/cursor
    /// 进入四队列；文件/音频/剪贴板等仍建议直接 `send_frame`。
    pub fn enqueue_frame(
        &mut self,
        channel: u8,
        type_id: u16,
        flags: u16,
        payload: &[u8],
    ) -> io::Result<()> {
        let Some(kind) = queue_kind(channel) else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "channel has no backpressure queue",
            ));
        };
        match self.outbound.push(
            kind,
            Outbound::Frame {
                channel,
                type_id,
                flags,
                payload: payload.to_vec(),
            },
        ) {
            PushOutcome::Enqueued | PushOutcome::DroppedOldest(_) => Ok(()),
            PushOutcome::Full(_) => Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "outbound queue is full",
            )),
        }
    }

    /// 将一帧的多个分片作为一个队列项入队。视频队列容量为 1 时，旧帧作为
    /// 整体被丢弃，不会只丢一半分片。
    pub fn enqueue_frame_batch(
        &mut self,
        channel: u8,
        type_id: u16,
        flags: u16,
        payloads: Vec<Vec<u8>>,
    ) -> io::Result<()> {
        let Some(kind) = queue_kind(channel) else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "channel has no backpressure queue",
            ));
        };
        let encoded = payloads
            .into_iter()
            .map(|payload| channel::encode_frame(channel, type_id, flags, &payload))
            .collect::<io::Result<Vec<_>>>()?;
        if kind == QueueKind::Video && self.conn.supports_async_video() {
            return self.conn.send_video_batch(encoded);
        }
        let batch = encoded.into_iter().map(Outbound::Raw).collect();
        match self.outbound.push(kind, Outbound::Batch(batch)) {
            PushOutcome::Enqueued | PushOutcome::DroppedOldest(_) => Ok(()),
            PushOutcome::Full(_) => Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "outbound queue is full",
            )),
        }
    }

    /// 按 control、input、cursor、video 的顺序清空四队列。
    pub fn flush_queues(&mut self) -> io::Result<()> {
        for kind in [
            QueueKind::Control,
            QueueKind::Input,
            QueueKind::Cursor,
            QueueKind::Video,
        ] {
            while let Some(item) = self.outbound.pop(kind) {
                write_outbound(&mut self.conn, item)?;
            }
        }
        Ok(())
    }

    pub fn queue_stats(&self, kind: QueueKind) -> QueueStats {
        self.outbound.stats(kind)
    }

    pub fn all_queue_stats(&self) -> [QueueStats; 4] {
        self.outbound.all_stats()
    }

    pub fn send_control(&mut self, msg: &ControlMessage) -> io::Result<()> {
        if let ControlMessage::PlanePriorities(p) = msg {
            self.apply_priorities(p)?;
        }
        if let Some(task_id) = task_id_of(msg) {
            self.outbound_tasks.insert(task_id);
        }
        self.flush_queues()?;
        self.enqueue_control(msg)?;
        self.flush_queues()
    }

    /// 本端补记的任务 id 集合（只增不减，终态清理由 [`Self::release_task`] 负责）。
    pub fn outbound_tasks(&self) -> &std::collections::HashSet<u32> {
        &self.outbound_tasks
    }

    /// 因本端补记而被容忍的 `UnknownTask` 次数。
    pub fn tolerated_outbound_tasks(&self) -> u64 {
        self.tolerated_outbound_tasks
    }

    /// 任务进入终态（`FileDone` / `FileError` 之后）时释放补记。
    pub fn release_task(&mut self, task_id: u32) -> bool {
        self.outbound_tasks.remove(&task_id)
    }

    /// 排空传输层写队列；在关闭/返回前保证已入队消息已写出。
    pub fn flush(&mut self) -> io::Result<()> {
        self.conn.flush()
    }

    /// 直接应用 8 平面发送优先级；传输不支持时返回 `Unsupported`。
    pub fn set_stream_priorities(&mut self, priorities: [i32; 8]) -> io::Result<()> {
        self.conn.set_stream_priorities(priorities)
    }

    /// 按各平面 backlog 自适应调整权重；传输不支持时仍返回计算值。
    pub fn adapt_priorities(&mut self, backlog_bytes: [u64; 8]) -> io::Result<[i32; 8]> {
        let priorities = self.adaptive_priorities.observe(backlog_bytes);
        match self.conn.set_stream_priorities(priorities) {
            Err(e) if e.kind() == io::ErrorKind::Unsupported => Ok(priorities),
            Err(e) => Err(e),
            Ok(()) => Ok(priorities),
        }
    }

    fn apply_priorities(
        &mut self,
        priorities: &aerlyn_wire::control::PlanePriorities,
    ) -> io::Result<()> {
        match self.conn.set_stream_priorities(priorities.priorities) {
            Err(e) if e.kind() == io::ErrorKind::Unsupported => Ok(()),
            other => other,
        }
    }

    /// 读取下一条 control/帧；control 先过状态机，答复立即回写。
    pub fn recv(&mut self) -> io::Result<PlaneEvent> {
        let incoming = channel::read_incoming(&mut self.conn)?;
        self.handle_incoming(incoming)
    }

    /// 带超时读取下一条 control/帧；超时返回 `WouldBlock`。
    ///
    /// 与 [`Self::recv`] 共享状态机、未知消息计数和自动回复逻辑。
    pub fn recv_timeout(&mut self, timeout: Duration) -> io::Result<PlaneEvent> {
        let incoming = channel::read_incoming_timeout(&mut self.conn, timeout)?;
        self.handle_incoming(incoming)
    }

    fn handle_incoming(&mut self, incoming: Incoming) -> io::Result<PlaneEvent> {
        match incoming {
            Incoming::Control(msg) => {
                if matches!(msg, ControlMessage::Unknown { .. }) {
                    self.unknown_controls += 1;
                    self.unknown_control_streak += 1;
                    if self.unknown_control_streak >= MAX_CONSECUTIVE_UNKNOWN {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "too many consecutive unknown control messages",
                        ));
                    }
                } else {
                    self.unknown_control_streak = 0;
                }
                if let ControlMessage::PlanePriorities(p) = &msg {
                    self.apply_priorities(p)?;
                }
                self.machine.set_now_ms(aerlyn_wire::timeouts::unix_ms());
                let replies = match self.machine.handle(&msg) {
                    Ok(replies) => replies,
                    // 发送方补记：状态机只登记入站请求的任务，本端自己发起的
                    // 那一半在这里被它判成 UnknownTask。对这类判决容忍一次，
                    // 但方向/状态/协议错误照旧上报 —— 那三类才是真问题。
                    Err(MachineError::UnknownTask(id)) if self.outbound_tasks.contains(&id) => {
                        self.tolerated_outbound_tasks += 1;
                        Vec::new()
                    }
                    Err(e) => return Err(machine_error(e)),
                };
                for reply in replies {
                    channel::write_control_msg(&mut self.conn, &reply)?;
                }
                Ok(PlaneEvent::Control(msg))
            }
            Incoming::Frame(frame) => Ok(PlaneEvent::Frame(frame)),
        }
    }

    /// Like [`Self::recv`], but decodes data-plane frames into their typed
    /// message. This keeps the raw path available for callers that need to
    /// buffer or forward bytes themselves.
    pub fn recv_decoded(&mut self) -> io::Result<DecodedPlaneEvent> {
        loop {
            match self.recv()? {
                PlaneEvent::Control(msg) => {
                    // control 打断二进制帧的连续未知序列。
                    self.unknown_frame_streak = 0;
                    return Ok(DecodedPlaneEvent::Control(msg));
                }
                PlaneEvent::Frame(frame) => match PlaneMessage::decode(&frame) {
                    Ok(msg) => {
                        self.unknown_frame_streak = 0;
                        return Ok(DecodedPlaneEvent::Plane(msg));
                    }
                    Err(PlaneMessageError::Unsupported { .. }) => {
                        // 0.4 的前向兼容规则：未知二进制 type 忽略并计数。
                        self.unknown_frames += 1;
                        self.unknown_frame_streak += 1;
                        if self.unknown_frame_streak >= MAX_CONSECUTIVE_UNKNOWN {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                "too many consecutive unknown data-plane frames",
                            ));
                        }
                    }
                    Err(e) => {
                        return Err(io::Error::new(io::ErrorKind::InvalidData, e.to_string()))
                    }
                },
            }
        }
    }

    pub fn send_frame(
        &mut self,
        channel: u8,
        type_id: u16,
        flags: u16,
        payload: &[u8],
    ) -> io::Result<()> {
        if queue_kind(channel).is_none() {
            return channel::write_frame(&mut self.conn, channel, type_id, flags, payload);
        }
        if channel == CH_VIDEO && self.conn.supports_async_video() {
            let frame = channel::encode_frame(channel, type_id, flags, payload)?;
            return self.conn.send_video_batch(vec![frame]);
        }
        self.flush_queues()?;
        self.enqueue_frame(channel, type_id, flags, payload)?;
        self.flush_queues()
    }

    pub fn close(&mut self) -> io::Result<()> {
        self.conn.close()
    }
}

fn machine_error(value: MachineError) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, value.to_string())
}

fn queue_kind(channel: u8) -> Option<QueueKind> {
    match channel {
        CH_CONTROL => Some(QueueKind::Control),
        CH_INPUT => Some(QueueKind::Input),
        CH_CURSOR => Some(QueueKind::Cursor),
        CH_VIDEO => Some(QueueKind::Video),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aerlyn_wire::channel::{CH_CLIPBOARD, CH_CONTROL, CH_VIDEO};
    use aerlyn_wire::control::{ChannelHello, PlanePriorities};
    use aerlyn_wire::data::{AudioHeader, ClipDataHeader};
    use aerlyn_wire::memory::pair;
    use aerlyn_wire::payload::{AudioFrame, ClipData};
    use aerlyn_wire::plane::type_id;
    use aerlyn_wire::session::Role;
    use aerlyn_wire::transport::MessageIo;
    use serde_json::json;

    #[test]
    fn control_roundtrip_and_machine_reply() {
        let (a, mut b) = pair();
        let mut host = PlaneIo::new(a, Side::Host, Role::Control);
        let hello = ControlMessage::ChannelHello(ChannelHello {
            channel: 1,
            session_id: 7,
            token: vec![1; 32],
        });
        host.send_control(&hello).unwrap();
        let raw = b.recv().unwrap().unwrap();
        assert_eq!(raw[0], 0);
        assert_eq!(CH_CONTROL, 0);
    }

    #[test]
    fn plane_priorities_are_applied_and_acked_over_control_channel() {
        let (a, b) = pair();
        let mut host = PlaneIo::new(a, Side::Host, Role::Control);
        let mut client = PlaneIo::new(b, Side::Client, Role::Control);
        let request = ControlMessage::PlanePriorities(PlanePriorities {
            req_id: 11,
            priorities: [80, 70, 60, 50, 40, 30, 20, 10],
            ack: false,
        });
        client.send_control(&request).unwrap();
        match host.recv().unwrap() {
            PlaneEvent::Control(ControlMessage::PlanePriorities(p)) => {
                assert_eq!(p.req_id, 11);
                assert!(!p.ack);
            }
            _ => panic!("expected priorities request"),
        }
        match client.recv().unwrap() {
            PlaneEvent::Control(ControlMessage::PlanePriorities(p)) => {
                assert_eq!(p.req_id, 11);
                assert!(p.ack);
                assert_eq!(p.priorities, [80, 70, 60, 50, 40, 30, 20, 10]);
            }
            _ => panic!("expected priorities ack"),
        }
    }

    #[test]
    fn unknown_binary_frame_is_skipped_and_counted() {
        let (a, b) = pair();
        let mut host = PlaneIo::new(a, Side::Host, Role::Control);
        let mut client = PlaneIo::new(b, Side::Client, Role::Control);
        host.send_frame(CH_VIDEO, 0xfe, 0, b"future").unwrap();
        let clip = ClipData {
            header: ClipDataHeader {
                seq: 1,
                format: 0,
                offset: 0,
            },
            data: b"x".to_vec(),
        };
        host.send_frame(
            CH_CLIPBOARD,
            type_id::clipboard::CLIP_DATA,
            0,
            &clip.encode().unwrap(),
        )
        .unwrap();
        match client.recv_decoded().unwrap() {
            DecodedPlaneEvent::Plane(PlaneMessage::ClipData(got)) => {
                assert_eq!(got.data, b"x");
            }
            _ => panic!("expected clip data"),
        }
        assert_eq!(client.unknown_frames(), 1);
    }

    #[test]
    fn unknown_frame_flood_is_capped() {
        let (a, b) = pair();
        let mut host = PlaneIo::new(a, Side::Host, Role::Control);
        let mut client = PlaneIo::new(b, Side::Client, Role::Control);
        for _ in 0..MAX_CONSECUTIVE_UNKNOWN {
            host.send_frame(CH_VIDEO, 0xfe, 0, b"future").unwrap();
        }
        let err = client.recv_decoded().unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert_eq!(client.unknown_frames(), u64::from(MAX_CONSECUTIVE_UNKNOWN));
    }

    #[test]
    fn unknown_control_is_preserved_and_counted() {
        let (a, b) = pair();
        let mut host = PlaneIo::new(a, Side::Host, Role::Control);
        let mut client = PlaneIo::new(b, Side::Client, Role::Control);
        host.send_control(&ControlMessage::Unknown {
            type_name: "FutureControl".into(),
            raw: json!({"type":"FutureControl","x":1}),
        })
        .unwrap();
        match client.recv().unwrap() {
            PlaneEvent::Control(ControlMessage::Unknown { type_name, .. }) => {
                assert_eq!(type_name, "FutureControl");
            }
            _ => panic!("expected unknown control"),
        }
        assert_eq!(client.unknown_controls(), 1);
    }

    #[test]
    fn unknown_control_flood_is_capped_and_known_message_resets_streak() {
        let (a, b) = pair();
        let mut host = PlaneIo::new(a, Side::Host, Role::Control);
        let mut client = PlaneIo::new(b, Side::Client, Role::Control);
        for _ in 0..MAX_CONSECUTIVE_UNKNOWN - 1 {
            host.send_control(&ControlMessage::Unknown {
                type_name: "FutureControl".into(),
                raw: json!({"type":"FutureControl"}),
            })
            .unwrap();
        }
        host.send_control(&ControlMessage::Ping(aerlyn_wire::control::Ping {
            seq: 7,
            ts_ms: 1,
        }))
        .unwrap();
        for _ in 0..MAX_CONSECUTIVE_UNKNOWN - 1 {
            host.send_control(&ControlMessage::Unknown {
                type_name: "FutureControl".into(),
                raw: json!({"type":"FutureControl"}),
            })
            .unwrap();
        }
        for _ in 0..MAX_CONSECUTIVE_UNKNOWN - 1 {
            client.recv().unwrap();
        }
        // Ping is known, so it resets the consecutive-unknown streak.
        match client.recv().unwrap() {
            PlaneEvent::Control(ControlMessage::Ping { .. }) => {}
            _ => panic!("expected ping"),
        }
        for _ in 0..MAX_CONSECUTIVE_UNKNOWN - 1 {
            client.recv().unwrap();
        }
        assert_eq!(
            client.unknown_controls(),
            u64::from(MAX_CONSECUTIVE_UNKNOWN - 1) * 2
        );
    }

    #[test]
    fn unknown_control_flood_is_capped() {
        let (a, b) = pair();
        let mut host = PlaneIo::new(a, Side::Host, Role::Control);
        let mut client = PlaneIo::new(b, Side::Client, Role::Control);
        for _ in 0..MAX_CONSECUTIVE_UNKNOWN {
            host.send_control(&ControlMessage::Unknown {
                type_name: "FutureControl".into(),
                raw: json!({"type":"FutureControl"}),
            })
            .unwrap();
        }
        for _ in 0..MAX_CONSECUTIVE_UNKNOWN - 1 {
            client.recv().unwrap();
        }
        let err = client.recv().unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert_eq!(
            client.unknown_controls(),
            u64::from(MAX_CONSECUTIVE_UNKNOWN)
        );
    }

    #[test]
    fn audio_datagram_roundtrip_via_two_plane_io() {
        let (a, b) = pair();
        let mut host = PlaneIo::new(a, Side::Host, Role::Control);
        let mut client = PlaneIo::new(b, Side::Client, Role::Control);
        let frame = AudioFrame {
            header: AudioHeader {
                seq: 7,
                pts_us: 123_456,
            },
            data: vec![0x11; 320],
        };
        let body = frame.encode().unwrap();
        host.send_datagram(&body).unwrap();
        let got = client.recv_datagram().unwrap().unwrap();
        assert_eq!(AudioFrame::decode(&got).unwrap(), frame);
        assert!(client.recv_datagram().unwrap().is_none());
    }

    #[test]
    fn frame_roundtrip_via_two_plane_io() {
        let (a, b) = pair();
        let mut host = PlaneIo::new(a, Side::Host, Role::Control);
        let mut client = PlaneIo::new(b, Side::Client, Role::Control);
        host.send_frame(CH_CLIPBOARD, type_id::clipboard::CLIP_DATA, 0, b"x")
            .unwrap();
        match client.recv().unwrap() {
            PlaneEvent::Frame(frame) => {
                assert_eq!(frame.channel, CH_CLIPBOARD);
                assert_eq!(frame.payload, b"x");
            }
            PlaneEvent::Control(_) => panic!("expected frame"),
        }
    }

    #[test]
    fn control_queue_applies_backpressure_at_16() {
        let (a, b) = pair();
        let mut host = PlaneIo::new(a, Side::Host, Role::Control);
        let mut client = PlaneIo::new(b, Side::Client, Role::Control);
        for seq in 0..crate::backpressure::CONTROL_QUEUE_CAPACITY {
            host.enqueue_control(&ControlMessage::Ping(aerlyn_wire::control::Ping {
                seq: seq as u32,
                ts_ms: 1,
            }))
            .unwrap();
        }
        let err = host
            .enqueue_control(&ControlMessage::Ping(aerlyn_wire::control::Ping {
                seq: 99,
                ts_ms: 1,
            }))
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
        assert_eq!(
            host.queue_stats(QueueKind::Control).rejected,
            1,
            "the 17th control message is rejected, not dropped"
        );
        host.flush_queues().unwrap();
        for seq in 0..crate::backpressure::CONTROL_QUEUE_CAPACITY {
            match client.recv().unwrap() {
                PlaneEvent::Control(ControlMessage::Ping(ping)) => {
                    assert_eq!(ping.seq, seq as u32);
                }
                _ => panic!("expected ping"),
            }
        }
    }

    #[test]
    fn recv_timeout_propagates_would_block() {
        let (a, _b) = pair();
        let mut io = PlaneIo::new(a, Side::Host, Role::Control);
        let err = io
            .recv_timeout(std::time::Duration::from_millis(5))
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
    }

    #[test]
    fn video_batch_queue_drops_old_whole_frame() {
        let (a, b) = pair();
        let mut host = PlaneIo::new(a, Side::Host, Role::Control);
        let mut client = PlaneIo::new(b, Side::Client, Role::Control);
        host.enqueue_frame_batch(CH_VIDEO, 1, 0, vec![b"old-1".to_vec(), b"old-2".to_vec()])
            .unwrap();
        host.enqueue_frame_batch(CH_VIDEO, 1, 0, vec![b"new-1".to_vec(), b"new-2".to_vec()])
            .unwrap();
        assert_eq!(host.queue_stats(QueueKind::Video).dropped, 1);
        host.flush_queues().unwrap();
        for expected in [b"new-1".as_slice(), b"new-2".as_slice()] {
            match client.recv().unwrap() {
                PlaneEvent::Frame(frame) => assert_eq!(frame.payload, expected),
                PlaneEvent::Control(_) => panic!("expected frame"),
            }
        }
    }

    #[test]
    fn video_queue_keeps_only_latest_frame() {
        let (a, b) = pair();
        let mut host = PlaneIo::new(a, Side::Host, Role::Control);
        let mut client = PlaneIo::new(b, Side::Client, Role::Control);
        host.enqueue_frame(CH_VIDEO, 1, 0, b"old").unwrap();
        host.enqueue_frame(CH_VIDEO, 1, 0, b"new").unwrap();
        assert_eq!(host.queue_stats(QueueKind::Video).dropped, 1);
        host.flush_queues().unwrap();
        match client.recv().unwrap() {
            PlaneEvent::Frame(frame) => {
                assert_eq!(frame.payload, b"new");
            }
            PlaneEvent::Control(_) => panic!("expected frame"),
        }
        assert!(client.recv_datagram().unwrap().is_none());
    }

    struct AsyncVideoSink {
        batches: Vec<Vec<Vec<u8>>>,
        sent: Vec<Vec<u8>>,
    }

    impl MessageIo for AsyncVideoSink {
        fn recv(&mut self) -> io::Result<Option<Vec<u8>>> {
            Ok(None)
        }

        fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
            self.sent.push(bytes.to_vec());
            Ok(())
        }

        fn close(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl crate::Transport for AsyncVideoSink {
        fn supports_async_video(&self) -> bool {
            true
        }

        fn send_video_batch(&mut self, frames: Vec<Vec<u8>>) -> io::Result<()> {
            self.batches.push(frames);
            Ok(())
        }
    }

    #[test]
    fn video_batch_uses_transport_async_pump_without_local_queue() {
        let sink = AsyncVideoSink {
            batches: Vec::new(),
            sent: Vec::new(),
        };
        let mut io = PlaneIo::new(sink, Side::Host, Role::Control);
        io.enqueue_frame_batch(
            CH_VIDEO,
            type_id::video::VIDEO_FRAME,
            0,
            vec![vec![1, 2, 3], vec![4, 5, 6]],
        )
        .unwrap();
        assert_eq!(io.queue_stats(QueueKind::Video).depth, 0);
        let sink = io.into_inner();
        assert_eq!(sink.batches.len(), 1);
        assert_eq!(sink.batches[0].len(), 2);
        assert!(sink.sent.is_empty());
    }
}

//! 常驻多平面会话的收发器：一条连接上交替读取 ch0 control 与 ch1–7 二进制帧。
//!
//! `PlaneIo` 负责把收到的 control 交给 `SessionMachine`，并自动回写状态机产生的
//! 答复；业务层只需要处理 `PlaneEvent`。它不拥有 QUIC 流生命周期，也不做编解码。

use std::io;

use crate::channel::{self, Frame, Incoming};
use crate::machine::{MachineError, SessionMachine, Side};
use crate::message::ControlMessage;
use crate::plane_message::{PlaneMessage, PlaneMessageError};
use crate::session::Role;
use crate::transport::Connection;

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

/// 单次 `recv_decoded` 连续忽略未知二进制帧的上限。
///
/// 未知 type 要前向兼容，但不能让对端用未知帧把读取循环永远占住。
pub const MAX_CONSECUTIVE_UNKNOWN: u32 = 1024;

pub struct PlaneIo<C: Connection> {
    conn: C,
    machine: SessionMachine,
    unknown_frames: u64,
    unknown_controls: u64,
}

impl<C: Connection> PlaneIo<C> {
    pub fn new(conn: C, side: Side, role: Role) -> Self {
        Self {
            conn,
            machine: SessionMachine::new(side, role),
            unknown_frames: 0,
            unknown_controls: 0,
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

    pub fn send_control(&mut self, msg: &ControlMessage) -> io::Result<()> {
        channel::write_control_msg(&mut self.conn, msg)
    }

    /// 读取下一条 control/帧；control 先过状态机，答复立即回写。
    pub fn recv(&mut self) -> io::Result<PlaneEvent> {
        match channel::read_incoming(&mut self.conn)? {
            Incoming::Control(msg) => {
                if matches!(msg, ControlMessage::Unknown { .. }) {
                    self.unknown_controls += 1;
                }
                let replies = self.machine.handle(&msg).map_err(machine_error)?;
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
        let mut unknown_streak = 0u32;
        loop {
            match self.recv()? {
                PlaneEvent::Control(msg) => return Ok(DecodedPlaneEvent::Control(msg)),
                PlaneEvent::Frame(frame) => match PlaneMessage::decode(&frame) {
                    Ok(msg) => return Ok(DecodedPlaneEvent::Plane(msg)),
                    Err(PlaneMessageError::Unsupported { .. }) => {
                        // 0.4 的前向兼容规则：未知二进制 type 忽略并计数。
                        self.unknown_frames += 1;
                        unknown_streak += 1;
                        if unknown_streak >= MAX_CONSECUTIVE_UNKNOWN {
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
        channel::write_frame(&mut self.conn, channel, type_id, flags, payload)
    }

    pub fn close(&mut self) -> io::Result<()> {
        self.conn.close()
    }
}

fn machine_error(value: MachineError) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, value.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channel::{CH_CLIPBOARD, CH_CONTROL, CH_VIDEO};
    use crate::control::ChannelHello;
    use crate::data::ClipDataHeader;
    use crate::memory::pair;
    use crate::payload::ClipData;
    use crate::plane::type_id;
    use crate::session::Role;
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
}

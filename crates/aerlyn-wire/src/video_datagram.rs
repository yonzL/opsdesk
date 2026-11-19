//! 视频 DATAGRAM 分片与重组。
//!
//! 视频走 DATAGRAM 时，单个 datagram 限制在 1100 B 以内；本模块只负责
//! 分片头、分片顺序和重组，不解码视频，也不依赖 QUIC 类型。真正的
//! `send_datagram`/`recv_datagram` 由 `Connection` 实现。

use std::collections::BTreeMap;
use std::fmt;

use crate::codec::Codec;

/// 单个视频 DATAGRAM 的硬上限，含 20 B 分片头。
pub const VIDEO_DATAGRAM_MTU: usize = 1100;
/// 分片头长度：frame_id(4) + frag_index(2) + frag_count(2) + flags(2)
/// + codec(1) + reserved(1) + pts_us(8)。
pub const VIDEO_DATAGRAM_HEADER: usize = 20;
/// 单个分片可携带的视频字节数。
pub const VIDEO_DATAGRAM_PAYLOAD: usize = VIDEO_DATAGRAM_MTU - VIDEO_DATAGRAM_HEADER;
/// 单帧最多 1024 片，约 1.05 MiB；超出应走可靠视频流。
pub const MAX_VIDEO_FRAGMENTS: u16 = 1024;
/// 分片头 flags 的 KEY 位。
pub const VIDEO_DATAGRAM_KEY: u16 = 1 << 0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VideoDatagramHeader {
    pub frame_id: u32,
    pub frag_index: u16,
    pub frag_count: u16,
    pub flags: u16,
    pub codec: u8,
    pub reserved: u8,
    pub pts_us: u64,
}

impl VideoDatagramHeader {
    pub fn is_key(&self) -> bool {
        self.flags & VIDEO_DATAGRAM_KEY != 0
    }

    pub fn encode(&self) -> [u8; VIDEO_DATAGRAM_HEADER] {
        let mut out = [0u8; VIDEO_DATAGRAM_HEADER];
        out[0..4].copy_from_slice(&self.frame_id.to_be_bytes());
        out[4..6].copy_from_slice(&self.frag_index.to_be_bytes());
        out[6..8].copy_from_slice(&self.frag_count.to_be_bytes());
        out[8..10].copy_from_slice(&self.flags.to_be_bytes());
        out[10] = self.codec;
        out[11] = self.reserved;
        out[12..20].copy_from_slice(&self.pts_us.to_be_bytes());
        out
    }

    pub fn decode(data: &[u8]) -> Result<Self, VideoDatagramError> {
        if data.len() < VIDEO_DATAGRAM_HEADER {
            return Err(VideoDatagramError::ShortHeader);
        }
        let mut frame_id = [0u8; 4];
        frame_id.copy_from_slice(&data[0..4]);
        let mut frag_index = [0u8; 2];
        frag_index.copy_from_slice(&data[4..6]);
        let mut frag_count = [0u8; 2];
        frag_count.copy_from_slice(&data[6..8]);
        let mut flags = [0u8; 2];
        flags.copy_from_slice(&data[8..10]);
        let mut pts_us = [0u8; 8];
        pts_us.copy_from_slice(&data[12..20]);
        let header = Self {
            frame_id: u32::from_be_bytes(frame_id),
            frag_index: u16::from_be_bytes(frag_index),
            frag_count: u16::from_be_bytes(frag_count),
            flags: u16::from_be_bytes(flags),
            codec: data[10],
            reserved: data[11],
            pts_us: u64::from_be_bytes(pts_us),
        };
        header.validate()?;
        Ok(header)
    }

    fn validate(&self) -> Result<(), VideoDatagramError> {
        if self.frag_count == 0 || self.frag_count > MAX_VIDEO_FRAGMENTS {
            return Err(VideoDatagramError::BadFragmentCount(self.frag_count));
        }
        if self.frag_index >= self.frag_count {
            return Err(VideoDatagramError::BadFragmentIndex {
                index: self.frag_index,
                count: self.frag_count,
            });
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VideoDatagram {
    pub header: VideoDatagramHeader,
    pub payload: Vec<u8>,
}

impl VideoDatagram {
    pub fn encode(&self) -> Result<Vec<u8>, VideoDatagramError> {
        let total = VIDEO_DATAGRAM_HEADER + self.payload.len();
        if total > VIDEO_DATAGRAM_MTU {
            return Err(VideoDatagramError::TooLarge(total));
        }
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(&self.header.encode());
        out.extend_from_slice(&self.payload);
        Ok(out)
    }

    pub fn decode(data: &[u8]) -> Result<Self, VideoDatagramError> {
        if data.len() > VIDEO_DATAGRAM_MTU {
            return Err(VideoDatagramError::TooLarge(data.len()));
        }
        let header = VideoDatagramHeader::decode(data)?;
        Ok(Self {
            header,
            payload: data[VIDEO_DATAGRAM_HEADER..].to_vec(),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VideoDatagramFrame {
    pub frame_id: u32,
    pub key: bool,
    pub codec: u8,
    pub pts_us: u64,
    pub payload: Vec<u8>,
}

/// 把一帧视频切成不超过 1100 B 的 datagram。
pub fn fragment_video(
    frame_id: u32,
    pts_us: u64,
    key: bool,
    codec: Codec,
    payload: &[u8],
) -> Result<Vec<VideoDatagram>, VideoDatagramError> {
    let count = if payload.is_empty() {
        1
    } else {
        payload.len().div_ceil(VIDEO_DATAGRAM_PAYLOAD)
    };
    if count > MAX_VIDEO_FRAGMENTS as usize {
        return Err(VideoDatagramError::FrameTooLarge(payload.len()));
    }
    let frag_count = count as u16;
    let flags = if key { VIDEO_DATAGRAM_KEY } else { 0 };
    let mut out = Vec::with_capacity(count);
    for index in 0..count {
        let begin = index * VIDEO_DATAGRAM_PAYLOAD;
        let end = (begin + VIDEO_DATAGRAM_PAYLOAD).min(payload.len());
        out.push(VideoDatagram {
            header: VideoDatagramHeader {
                frame_id,
                frag_index: index as u16,
                frag_count,
                flags,
                codec: codec.id(),
                reserved: 0,
                pts_us,
            },
            payload: payload[begin..end].to_vec(),
        });
    }
    Ok(out)
}

#[derive(Debug, Default)]
pub struct VideoDatagramReassembler {
    pending: BTreeMap<u32, PendingFrame>,
}

#[derive(Debug)]
struct PendingFrame {
    key: bool,
    codec: u8,
    pts_us: u64,
    frag_count: u16,
    parts: Vec<Option<Vec<u8>>>,
    received: usize,
}

impl VideoDatagramReassembler {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn pending_frames(&self) -> usize {
        self.pending.len()
    }

    pub fn push(
        &mut self,
        datagram: VideoDatagram,
    ) -> Result<Option<VideoDatagramFrame>, VideoDatagramError> {
        let header = datagram.header;
        header.validate()?;
        let entry = self
            .pending
            .entry(header.frame_id)
            .or_insert_with(|| PendingFrame {
                key: header.is_key(),
                codec: header.codec,
                pts_us: header.pts_us,
                frag_count: header.frag_count,
                parts: vec![None; header.frag_count as usize],
                received: 0,
            });
        if entry.frag_count != header.frag_count
            || entry.key != header.is_key()
            || entry.codec != header.codec
            || entry.pts_us != header.pts_us
        {
            return Err(VideoDatagramError::FrameMismatch(header.frame_id));
        }
        let slot = &mut entry.parts[header.frag_index as usize];
        match slot {
            Some(existing) if existing == &datagram.payload => return Ok(None),
            Some(_) => return Err(VideoDatagramError::DuplicateConflict(header.frame_id)),
            None => {
                *slot = Some(datagram.payload);
                entry.received += 1;
            }
        }
        if entry.received != entry.parts.len() {
            return Ok(None);
        }
        let pending = self.pending.remove(&header.frame_id).expect("entry exists");
        let mut payload = Vec::new();
        for part in pending.parts {
            payload.extend_from_slice(&part.expect("complete frame"));
        }
        Ok(Some(VideoDatagramFrame {
            frame_id: header.frame_id,
            key: pending.key,
            codec: pending.codec,
            pts_us: pending.pts_us,
            payload,
        }))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VideoDatagramError {
    ShortHeader,
    TooLarge(usize),
    BadFragmentCount(u16),
    BadFragmentIndex { index: u16, count: u16 },
    FrameTooLarge(usize),
    FrameMismatch(u32),
    DuplicateConflict(u32),
}

impl fmt::Display for VideoDatagramError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ShortHeader => write!(f, "video datagram shorter than header"),
            Self::TooLarge(n) => {
                write!(f, "video datagram is {n} bytes, limit {VIDEO_DATAGRAM_MTU}")
            }
            Self::BadFragmentCount(n) => write!(f, "invalid video fragment count {n}"),
            Self::BadFragmentIndex { index, count } => {
                write!(f, "video fragment index {index} out of range {count}")
            }
            Self::FrameTooLarge(n) => write!(
                f,
                "video frame is {n} bytes, exceeds datagram fragment limit"
            ),
            Self::FrameMismatch(id) => write!(f, "video frame {id} fragment metadata mismatch"),
            Self::DuplicateConflict(id) => {
                write!(f, "video frame {id} has conflicting duplicate fragment")
            }
        }
    }
}

impl std::error::Error for VideoDatagramError {}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame_payload(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i % 251) as u8).collect()
    }

    #[test]
    fn fragments_roundtrip_and_reassemble_out_of_order() {
        let payload = frame_payload(VIDEO_DATAGRAM_PAYLOAD * 2 + 17);
        let fragments = fragment_video(7, 123_456, true, Codec::H264, &payload).unwrap();
        assert_eq!(fragments.len(), 3);
        assert!(fragments.iter().all(|d| d.encode().unwrap().len() <= 1100));

        let mut reassembler = VideoDatagramReassembler::new();
        assert!(reassembler.push(fragments[2].clone()).unwrap().is_none());
        assert!(reassembler.push(fragments[0].clone()).unwrap().is_none());
        let frame = reassembler.push(fragments[1].clone()).unwrap().unwrap();
        assert_eq!(frame.frame_id, 7);
        assert!(frame.key);
        assert_eq!(frame.codec, Codec::H264.id());
        assert_eq!(frame.pts_us, 123_456);
        assert_eq!(frame.payload, payload);
        assert_eq!(reassembler.pending_frames(), 0);
    }

    #[test]
    fn duplicate_fragment_is_idempotent_and_conflict_is_rejected() {
        let payload = frame_payload(VIDEO_DATAGRAM_PAYLOAD + 10);
        let fragments = fragment_video(9, 1, false, Codec::Av1, &payload).unwrap();
        assert!(fragments.len() >= 2);
        let mut reassembler = VideoDatagramReassembler::new();
        assert!(reassembler.push(fragments[0].clone()).unwrap().is_none());
        assert!(reassembler.push(fragments[0].clone()).unwrap().is_none());

        let mut changed = fragments[0].clone();
        changed.payload[0] ^= 0xff;
        assert_eq!(
            reassembler.push(changed),
            Err(VideoDatagramError::DuplicateConflict(9))
        );
    }

    #[test]
    fn frame_metadata_mismatch_is_rejected() {
        let payload = frame_payload(VIDEO_DATAGRAM_PAYLOAD + 10);
        let fragments = fragment_video(11, 1, false, Codec::Vp9, &payload).unwrap();
        assert!(fragments.len() >= 2);
        let mut reassembler = VideoDatagramReassembler::new();
        assert!(reassembler.push(fragments[0].clone()).unwrap().is_none());
        let mut changed = fragments[0].clone();
        changed.header.pts_us = 2;
        assert_eq!(
            reassembler.push(changed),
            Err(VideoDatagramError::FrameMismatch(11))
        );
    }

    #[test]
    fn oversize_datagram_is_rejected() {
        let err = VideoDatagram::decode(&vec![0u8; VIDEO_DATAGRAM_MTU + 1]).unwrap_err();
        assert_eq!(err, VideoDatagramError::TooLarge(VIDEO_DATAGRAM_MTU + 1));
    }
}

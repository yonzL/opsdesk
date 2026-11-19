//! 视频大帧切片/重组（V3 §11.2 / V4 §3）。
//!
//! 单个视频帧最多 16 MiB，按 256 KiB 切片，`frag_count <= 64`。同一
//! `frame_id` 的切片顺序发送，`LAST_FRAG` 只出现在最后一片。

use crate::channel::MAX_FRAME_LEN;
use crate::control::RequestKeyframe;
use crate::media::{frame_flags, MediaHeader};
use crate::plane::SliceNack;

/// 每片最大载荷。
pub const FRAGMENT_BYTES: usize = 256 << 10;
/// 每帧最大片数。
pub const MAX_FRAGMENTS: usize = 64;
/// 每帧最大载荷（64 × 256 KiB）。
pub const MAX_FRAGMENTED_FRAME_BYTES: usize = FRAGMENT_BYTES * MAX_FRAGMENTS;

/// 缺片后等待重传的时间；超时仍缺则请求关键帧。
pub const SLICE_RECOVERY_MS: u64 = 20;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FragmentError {
    EmptyFrame,
    TooLarge { bytes: usize },
    BadFragCount { count: u16 },
    BadFragIndex { index: u16, count: u16 },
    BadFragmentSize { index: u16, size: usize, max: usize },
    WrongFrameId { expected: u32, got: u32 },
    InconsistentCount { expected: u16, got: u16 },
    DuplicateFragment { index: u16 },
    MissingFragments { count: u16 },
    BadLastFlag { index: u16, count: u16 },
}

impl std::fmt::Display for FragmentError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptyFrame => write!(f, "empty video frame"),
            Self::TooLarge { bytes } => write!(f, "video frame too large: {bytes} bytes"),
            Self::BadFragCount { count } => write!(f, "bad fragment count: {count}"),
            Self::BadFragIndex { index, count } => {
                write!(f, "fragment index {index} out of range for count {count}")
            }
            Self::BadFragmentSize { index, size, max } => {
                write!(f, "fragment {index} size {size} exceeds {max}")
            }
            Self::WrongFrameId { expected, got } => {
                write!(f, "expected frame_id {expected}, got {got}")
            }
            Self::InconsistentCount { expected, got } => {
                write!(f, "expected frag_count {expected}, got {got}")
            }
            Self::DuplicateFragment { index } => write!(f, "duplicate fragment {index}"),
            Self::MissingFragments { count } => write!(f, "missing {count} fragments"),
            Self::BadLastFlag { index, count } => {
                write!(f, "LAST_FRAG mismatch at fragment {index}/{count}")
            }
        }
    }
}

impl std::error::Error for FragmentError {}

/// 把一帧切成 `(MediaHeader, payload)` 切片。输入 header 的 `frag_idx` /
/// `frag_count` 会被覆盖。单帧也返回 1 片并置 `LAST_FRAG`。
pub fn fragment_video(
    header: &MediaHeader,
    payload: &[u8],
) -> Result<Vec<(MediaHeader, Vec<u8>)>, FragmentError> {
    if payload.is_empty() {
        return Err(FragmentError::EmptyFrame);
    }
    if payload.len() > MAX_FRAGMENTED_FRAME_BYTES || payload.len() > MAX_FRAME_LEN {
        return Err(FragmentError::TooLarge {
            bytes: payload.len(),
        });
    }
    let count = payload.len().div_ceil(FRAGMENT_BYTES);
    if count == 0 || count > MAX_FRAGMENTS {
        return Err(FragmentError::BadFragCount {
            count: count as u16,
        });
    }
    let count = count as u16;
    let mut out = Vec::with_capacity(count as usize);
    for (index, chunk) in payload.chunks(FRAGMENT_BYTES).enumerate() {
        let mut h = header.clone();
        h.frag_idx = index as u16;
        h.frag_count = count;
        h.set_last_frag(index + 1 == count as usize);
        out.push((h, chunk.to_vec()));
    }
    Ok(out)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReassembledFrame {
    pub header: MediaHeader,
    pub payload: Vec<u8>,
}

/// 按 `frame_id` 重组视频切片。允许切片乱序到达，但同一时刻只跟踪一帧。
#[derive(Debug, Default)]
pub struct VideoReassembler {
    frame_id: Option<u32>,
    count: u16,
    header: Option<MediaHeader>,
    parts: Vec<Option<Vec<u8>>>,
    total: usize,
}

impl VideoReassembler {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.frame_id = None;
        self.count = 0;
        self.header = None;
        self.parts.clear();
        self.total = 0;
    }

    pub fn pending(&self) -> usize {
        self.parts.iter().filter(|p| p.is_some()).count()
    }

    pub fn frame_id(&self) -> Option<u32> {
        self.frame_id
    }

    /// 当前未到齐切片的位图（bit i = 第 i 片缺失）。
    ///
    /// 未开始重组或已完整时返回 0；位图只覆盖前 64 片，与 `MAX_FRAGMENTS` 对齐。
    pub fn missing_bitmap(&self) -> u64 {
        let mut bitmap = 0u64;
        for (index, part) in self.parts.iter().take(MAX_FRAGMENTS).enumerate() {
            if part.is_none() {
                bitmap |= 1u64 << index;
            }
        }
        bitmap
    }

    pub fn push(
        &mut self,
        header: &MediaHeader,
        payload: &[u8],
    ) -> Result<Option<ReassembledFrame>, FragmentError> {
        if payload.is_empty() {
            return Err(FragmentError::EmptyFrame);
        }
        if header.frag_count == 0 || header.frag_count as usize > MAX_FRAGMENTS {
            return Err(FragmentError::BadFragCount {
                count: header.frag_count,
            });
        }
        if header.frag_idx >= header.frag_count {
            return Err(FragmentError::BadFragIndex {
                index: header.frag_idx,
                count: header.frag_count,
            });
        }
        let is_last = header.frag_idx + 1 == header.frag_count;
        if header.last_frag() != is_last {
            return Err(FragmentError::BadLastFlag {
                index: header.frag_idx,
                count: header.frag_count,
            });
        }
        if payload.len() > FRAGMENT_BYTES {
            return Err(FragmentError::BadFragmentSize {
                index: header.frag_idx,
                size: payload.len(),
                max: FRAGMENT_BYTES,
            });
        }
        if !is_last && payload.len() != FRAGMENT_BYTES {
            return Err(FragmentError::BadFragmentSize {
                index: header.frag_idx,
                size: payload.len(),
                max: FRAGMENT_BYTES,
            });
        }
        match self.frame_id {
            None => {
                self.frame_id = Some(header.frame_id);
                self.count = header.frag_count;
                self.parts = vec![None; header.frag_count as usize];
                self.header = Some(header.clone());
            }
            Some(id) if id != header.frame_id => {
                return Err(FragmentError::WrongFrameId {
                    expected: id,
                    got: header.frame_id,
                });
            }
            Some(_) if self.count != header.frag_count => {
                return Err(FragmentError::InconsistentCount {
                    expected: self.count,
                    got: header.frag_count,
                });
            }
            Some(_) => {}
        }
        let slot = &mut self.parts[header.frag_idx as usize];
        if slot.is_some() {
            return Err(FragmentError::DuplicateFragment {
                index: header.frag_idx,
            });
        }
        self.total = self.total.saturating_add(payload.len());
        if self.total > MAX_FRAGMENTED_FRAME_BYTES {
            self.reset();
            return Err(FragmentError::TooLarge { bytes: self.total });
        }
        *slot = Some(payload.to_vec());
        let missing = self.parts.iter().filter(|p| p.is_none()).count();
        if missing != 0 {
            return Ok(None);
        }
        let mut out = Vec::with_capacity(self.total);
        for part in &self.parts {
            out.extend_from_slice(part.as_deref().expect("all parts present"));
        }
        let mut header = self.header.take().expect("header present");
        header.frag_idx = 0;
        header.frag_count = 1;
        header.flags &= !frame_flags::LAST_FRAG;
        self.reset();
        Ok(Some(ReassembledFrame {
            header,
            payload: out,
        }))
    }
}

/// 缺片恢复状态机：先发一次 `SliceNack`，20 ms 后仍缺则请求关键帧。
///
/// 它不持有连接，也不起后台线程；调用方在收到切片/定时轮询时驱动：
/// 1. 每次 `push` 后把 `missing_bitmap()`、当前时间交给 [`observe`]；
/// 2. 周期性调用 [`poll`]，返回 `RequestKeyframe` 时发送并清空该帧；
/// 3. 完整帧到达后调用 [`complete`]。
#[derive(Debug, Default)]
pub struct SliceRecovery {
    frame_id: Option<u32>,
    deadline_ms: u64,
    missing: u64,
    nack_sent: bool,
    requested: bool,
}

impl SliceRecovery {
    pub fn new() -> Self {
        Self::default()
    }

    /// 记录当前缺片；首次发现某帧缺片时返回应发送的 `SliceNack`。
    pub fn observe(&mut self, frame_id: u32, missing: u64, now_ms: u64) -> Option<SliceNack> {
        if missing == 0 {
            self.complete(frame_id);
            return None;
        }
        if self.frame_id != Some(frame_id) {
            self.frame_id = Some(frame_id);
            self.deadline_ms = now_ms.saturating_add(SLICE_RECOVERY_MS);
            self.missing = missing;
            self.nack_sent = false;
            self.requested = false;
        } else {
            self.missing |= missing;
        }
        if self.nack_sent {
            return None;
        }
        self.nack_sent = true;
        Some(SliceNack {
            frame_id,
            missing_bitmap: self.missing,
        })
    }

    /// 到 20 ms 仍未补齐时返回一次关键帧请求；同一帧只返回一次。
    pub fn poll(&mut self, now_ms: u64) -> Option<RequestKeyframe> {
        if self.frame_id.is_none() || self.requested || now_ms < self.deadline_ms {
            return None;
        }
        self.requested = true;
        Some(RequestKeyframe {
            display: 0,
            reason: 1,
        })
    }

    pub fn complete(&mut self, frame_id: u32) {
        if self.frame_id == Some(frame_id) {
            self.reset();
        }
    }

    pub fn reset(&mut self) {
        self.frame_id = None;
        self.deadline_ms = 0;
        self.missing = 0;
        self.nack_sent = false;
        self.requested = false;
    }

    pub fn pending_frame(&self) -> Option<u32> {
        self.frame_id
    }

    pub fn missing(&self) -> u64 {
        self.missing
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::Codec;

    fn header() -> MediaHeader {
        let mut h = MediaHeader::new(Codec::H264, 7, 1234);
        h.set_key(true);
        h
    }

    #[test]
    fn fragments_and_reassembles_large_frame() {
        let payload = vec![0xAB; FRAGMENT_BYTES * 2 + 77];
        let mut h = header();
        h.rects = vec![crate::media::Rect::new(1, 2, 3, 4)];
        let fragments = fragment_video(&h, &payload).unwrap();
        assert_eq!(fragments.len(), 3);
        assert_eq!(fragments[0].1.len(), FRAGMENT_BYTES);
        assert_eq!(fragments[1].1.len(), FRAGMENT_BYTES);
        assert_eq!(fragments[2].1.len(), 77);
        assert!(!fragments[0].0.last_frag());
        assert!(fragments[2].0.last_frag());
        assert_eq!(fragments[0].0.frag_count, 3);

        let mut r = VideoReassembler::new();
        assert!(r.push(&fragments[0].0, &fragments[0].1).unwrap().is_none());
        assert!(r.push(&fragments[2].0, &fragments[2].1).unwrap().is_none());
        let frame = r.push(&fragments[1].0, &fragments[1].1).unwrap().unwrap();
        assert_eq!(frame.payload, payload);
        assert_eq!(frame.header.frame_id, 7);
        assert_eq!(frame.header.frag_count, 1);
        assert_eq!(frame.header.rects, h.rects);
    }

    #[test]
    fn single_fragment_sets_last_and_reassembles() {
        let payload = vec![1u8; 17];
        let fragments = fragment_video(&header(), &payload).unwrap();
        assert_eq!(fragments.len(), 1);
        assert!(fragments[0].0.last_frag());
        let mut r = VideoReassembler::new();
        let got = r.push(&fragments[0].0, &fragments[0].1).unwrap().unwrap();
        assert_eq!(got.payload, payload);
    }

    #[test]
    fn rejects_bad_flags_sizes_and_duplicates() {
        let payload = vec![3u8; FRAGMENT_BYTES + 1];
        let fragments = fragment_video(&header(), &payload).unwrap();
        let mut r = VideoReassembler::new();
        let mut bad = fragments[0].0.clone();
        bad.set_last_frag(true);
        assert!(matches!(
            r.push(&bad, &fragments[0].1),
            Err(FragmentError::BadLastFlag { .. })
        ));

        let mut r = VideoReassembler::new();
        assert!(r.push(&fragments[0].0, &fragments[0].1).unwrap().is_none());
        assert!(matches!(
            r.push(&fragments[0].0, &fragments[0].1),
            Err(FragmentError::DuplicateFragment { .. })
        ));
    }

    #[test]
    fn recovery_nacks_then_requests_keyframe_after_20ms() {
        let payload = vec![0x5A; FRAGMENT_BYTES + 1];
        let fragments = fragment_video(&header(), &payload).unwrap();
        let mut reassembler = VideoReassembler::new();
        let mut recovery = SliceRecovery::new();

        assert!(reassembler
            .push(&fragments[0].0, &fragments[0].1)
            .unwrap()
            .is_none());
        let nack = recovery
            .observe(fragments[0].0.frame_id, reassembler.missing_bitmap(), 1_000)
            .unwrap();
        assert_eq!(nack.frame_id, fragments[0].0.frame_id);
        assert_eq!(nack.missing_bitmap.count_ones(), 1);
        assert!(recovery.observe(nack.frame_id, 0b10, 1_001).is_none());
        assert!(recovery.poll(1_019).is_none());
        let request = recovery.poll(1_020).unwrap();
        assert_eq!(request.display, 0);
        assert_eq!(request.reason, 1);
        assert!(recovery.poll(1_021).is_none());

        recovery.complete(nack.frame_id);
        assert_eq!(recovery.pending_frame(), None);
        assert_eq!(recovery.missing(), 0);
    }

    #[test]
    fn rejects_oversize_and_empty() {
        assert!(matches!(
            fragment_video(&header(), &[]),
            Err(FragmentError::EmptyFrame)
        ));
        let too_big = vec![0u8; MAX_FRAGMENTED_FRAME_BYTES + 1];
        assert!(matches!(
            fragment_video(&header(), &too_big),
            Err(FragmentError::TooLarge { .. })
        ));
    }
}

//! 视频发送在途窗口。
//!
//! 规范要求 `bitrate_kbps × (base_rtt_ms + 50) / 8` 的在途字节上限，
//! 并同时限制未确认帧数 ≤32、在途字节 ≤4 MiB。`base_rtt` 未知时
//! （D7 时钟基线尚未接入）窗口退化为 4 MiB，仍保留 32 帧上限；
//! 一旦调用方测得 RTT，用 [`MediaInFlightWindow::set_base_rtt_ms`] 收缩。

use std::collections::BTreeMap;

/// 未确认视频帧数上限。
pub const MAX_IN_FLIGHT_FRAMES: usize = 32;
/// 在途视频字节硬上限。
pub const MAX_IN_FLIGHT_BYTES: u64 = 4 << 20;
/// RTT 窗口的字节下限，避免极低码率把窗口压到无法发一帧。
pub const MIN_RTT_WINDOW_BYTES: u64 = 64 << 10;

/// 视频在途窗口。
#[derive(Debug, Clone)]
pub struct MediaInFlightWindow {
    bitrate_kbps: u32,
    base_rtt_ms: Option<u32>,
    window_bytes: u64,
    pending: BTreeMap<u32, u64>,
    pending_bytes: u64,
    dropped_frames: u64,
}

impl MediaInFlightWindow {
    /// base RTT 未知：使用 4 MiB 字节上限，仍限制 32 帧。
    pub fn new(bitrate_kbps: u32) -> Self {
        Self {
            bitrate_kbps,
            base_rtt_ms: None,
            window_bytes: MAX_IN_FLIGHT_BYTES,
            pending: BTreeMap::new(),
            pending_bytes: 0,
            dropped_frames: 0,
        }
    }

    /// 已知 base RTT：按 `bitrate_kbps × (rtt + 50) / 8` 收缩。
    pub fn with_rtt(bitrate_kbps: u32, base_rtt_ms: u32) -> Self {
        let mut window = Self::new(bitrate_kbps);
        window.set_base_rtt_ms(base_rtt_ms);
        window
    }

    /// 当前生效的在途字节上限。
    pub fn window_bytes(&self) -> u64 {
        self.window_bytes
    }

    pub fn base_rtt_ms(&self) -> Option<u32> {
        self.base_rtt_ms
    }

    pub fn pending_frames(&self) -> usize {
        self.pending.len()
    }

    pub fn pending_bytes(&self) -> u64 {
        self.pending_bytes
    }

    pub fn dropped_frames(&self) -> u64 {
        self.dropped_frames
    }

    /// 设置 base RTT，并重算窗口。`0` 仍会按 50 ms 计算。
    pub fn set_base_rtt_ms(&mut self, base_rtt_ms: u32) {
        self.base_rtt_ms = Some(base_rtt_ms);
        let bytes_per_sec = u64::from(self.bitrate_kbps.max(1)) * 1000 / 8;
        let window = bytes_per_sec.saturating_mul(u64::from(base_rtt_ms) + 50) / 1000;
        self.window_bytes = window.clamp(MIN_RTT_WINDOW_BYTES, MAX_IN_FLIGHT_BYTES);
    }

    /// 以当前窗口判断能否再发一帧 `bytes` 字节。
    ///
    /// 窗口为空时允许一帧超出 RTT 窗口（帧本身不可再切小），但仍受
    /// 4 MiB 硬上限约束；非空时严格按在途字节与帧数判断。
    pub fn can_send(&self, bytes: u64) -> bool {
        if bytes > MAX_IN_FLIGHT_BYTES {
            return false;
        }
        if self.pending.is_empty() {
            return true;
        }
        self.pending.len() < MAX_IN_FLIGHT_FRAMES
            && self.pending_bytes.saturating_add(bytes) <= self.window_bytes
    }

    /// 记录一帧已发出；返回 false 表示 `frame_id` 已存在。
    pub fn on_sent(&mut self, frame_id: u32, bytes: u64) -> bool {
        if self.pending.contains_key(&frame_id) {
            return false;
        }
        self.pending.insert(frame_id, bytes);
        self.pending_bytes = self.pending_bytes.saturating_add(bytes);
        true
    }

    /// 累计 ack：移除 `ack_frame_id` 及之前所有在途帧。
    pub fn on_ack(&mut self, ack_frame_id: u32) {
        let acknowledged: Vec<u32> = self
            .pending
            .range(..=ack_frame_id)
            .map(|(id, _)| *id)
            .collect();
        for id in acknowledged {
            if let Some(bytes) = self.pending.remove(&id) {
                self.pending_bytes = self.pending_bytes.saturating_sub(bytes);
            }
        }
    }

    /// 发送侧因窗口满丢弃一帧非关键帧。
    pub fn record_drop(&mut self) {
        self.dropped_frames = self.dropped_frames.saturating_add(1);
    }

    /// 清空在途状态（恢复/重新协商时用）。
    pub fn clear(&mut self) {
        self.pending.clear();
        self.pending_bytes = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rtt_window_uses_bitrate_and_clamps() {
        let mut w = MediaInFlightWindow::new(8_000);
        assert_eq!(w.window_bytes(), MAX_IN_FLIGHT_BYTES);
        w.set_base_rtt_ms(100);
        assert_eq!(w.window_bytes(), 150_000);
        w.set_base_rtt_ms(0);
        assert_eq!(w.window_bytes(), MIN_RTT_WINDOW_BYTES);
        w.set_base_rtt_ms(10_000);
        assert_eq!(w.window_bytes(), MAX_IN_FLIGHT_BYTES);
    }

    #[test]
    fn frame_cap_and_byte_cap_are_both_enforced() {
        let mut w = MediaInFlightWindow::with_rtt(8_000, 0);
        assert_eq!(w.window_bytes(), MIN_RTT_WINDOW_BYTES);
        assert!(w.can_send(60_000));
        assert!(w.on_sent(1, 60_000));
        assert!(!w.can_send(10_000));
        assert!(w.can_send(4_000));
        assert!(w.on_sent(2, 4_000));
        assert!(!w.can_send(2_000));
        w.on_ack(1);
        assert_eq!(w.pending_frames(), 1);
        assert_eq!(w.pending_bytes(), 4_000);
    }

    #[test]
    fn empty_window_allows_one_frame_and_ack_is_cumulative() {
        let mut w = MediaInFlightWindow::with_rtt(1_000, 0);
        assert_eq!(w.window_bytes(), MIN_RTT_WINDOW_BYTES);
        assert!(w.can_send(200_000));
        assert!(w.on_sent(10, 200_000));
        assert!(!w.can_send(1));
        w.on_ack(9);
        assert_eq!(w.pending_frames(), 1);
        w.on_ack(10);
        assert_eq!(w.pending_frames(), 0);
        assert_eq!(w.pending_bytes(), 0);
        assert_eq!(w.dropped_frames(), 0);
        w.record_drop();
        assert_eq!(w.dropped_frames(), 1);
    }

    #[test]
    fn frame_count_cap_is_32() {
        let mut w = MediaInFlightWindow::new(1_000_000);
        for id in 0..32 {
            assert!(w.can_send(1));
            assert!(w.on_sent(id, 1));
        }
        assert!(!w.can_send(1));
        w.on_ack(0);
        assert!(w.can_send(1));
    }
}

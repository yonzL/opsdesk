//! Per-viewer protocol ledgers.
//!
//! The encoder is shared, but flow control is not: a viewer that stops acking
//! only loses its own frames. The active viewer is protected by an independent
//! credit window and background viewers are capped at [`BACKGROUND_MAX_FPS`].

use std::collections::{BTreeMap, VecDeque};

use aerlyn_wire::{Codec, FrameAck};

pub type ViewerId = u64;

/// Default per-viewer in-flight credit.
pub const DEFAULT_VIEWER_WINDOW_BYTES: u64 = 1 << 20;
/// Background viewers are hints, not foreground participants.
pub const BACKGROUND_MAX_FPS: u16 = 10;

/// Static per-viewer subscription.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ViewerConfig {
    pub id: ViewerId,
    pub active: bool,
    pub paused: bool,
    pub max_fps: u16,
    pub max_kbps: u32,
    pub width: u16,
    pub height: u16,
    pub codec: Codec,
    /// In-flight byte credit for this viewer.
    pub window_bytes: u64,
}

impl ViewerConfig {
    pub fn new(id: ViewerId, active: bool, max_fps: u16, max_kbps: u32) -> Self {
        Self {
            id,
            active,
            paused: false,
            max_fps,
            max_kbps,
            width: 1920,
            height: 1080,
            codec: Codec::H264,
            window_bytes: DEFAULT_VIEWER_WINDOW_BYTES,
        }
    }

    pub fn with_paused(mut self, paused: bool) -> Self {
        self.paused = paused;
        self
    }

    pub fn with_resolution(mut self, width: u16, height: u16) -> Self {
        self.width = width;
        self.height = height;
        self
    }

    pub fn with_codec(mut self, codec: Codec) -> Self {
        self.codec = codec;
        self
    }

    pub fn with_window(mut self, window_bytes: u64) -> Self {
        self.window_bytes = window_bytes;
        self
    }

    /// FPS this viewer is allowed to receive. Background viewers are capped.
    pub fn effective_fps(&self) -> u16 {
        if self.paused || self.max_fps == 0 {
            0
        } else if self.active {
            self.max_fps
        } else {
            self.max_fps.min(BACKGROUND_MAX_FPS)
        }
    }
}

/// Per-viewer state. Every viewer owns its ack baseline, in-flight bytes and
/// last send timestamp; no field is shared with another viewer.
#[derive(Debug, Clone)]
pub struct ViewerLedger {
    pub config: ViewerConfig,
    pub in_flight_bytes: u64,
    pub bytes_sent: u64,
    pub frames_sent: u64,
    pub frames_skipped: u64,
    pub last_sent_frame: Option<u32>,
    pub last_ack_frame: u32,
    pub last_sent_us: Option<u64>,
    pub last_ack_us: Option<u64>,
    pub slow: bool,
    pending: VecDeque<(u32, u64)>,
}

impl ViewerLedger {
    pub fn new(config: ViewerConfig) -> Self {
        Self {
            config,
            in_flight_bytes: 0,
            bytes_sent: 0,
            frames_sent: 0,
            frames_skipped: 0,
            last_sent_frame: None,
            last_ack_frame: 0,
            last_sent_us: None,
            last_ack_us: None,
            slow: false,
            pending: VecDeque::new(),
        }
    }

    /// Apply a cumulative `FrameAck`; releases the credits for all frames up to
    /// and including `ack_frame_id`.
    pub fn on_ack(&mut self, ack: &FrameAck, now_us: u64) {
        while let Some((frame, bytes)) = self.pending.front().copied() {
            if frame > ack.ack_frame_id {
                break;
            }
            self.pending.pop_front();
            self.in_flight_bytes = self.in_flight_bytes.saturating_sub(bytes);
        }
        self.last_ack_frame = self.last_ack_frame.max(ack.ack_frame_id);
        self.last_ack_us = Some(now_us);
        if self.in_flight_bytes <= self.config.window_bytes / 2 {
            self.slow = false;
        }
    }

    /// Decide whether this viewer gets `frame_id`.
    ///
    /// KEY frames bypass the fps interval so a viewer can recover without
    /// waiting for the next 1/max_fps slot, but still respect a hard credit cap.
    pub fn should_send(&mut self, frame_id: u32, key: bool, bytes: u64, now_us: u64) -> bool {
        let fps = self.config.effective_fps();
        if fps == 0 {
            self.frames_skipped += 1;
            return false;
        }

        if key {
            // A keyframe may cost several frames of credit. Allow it only while
            // the viewer is within twice its window, so a dead viewer cannot
            // accumulate unbounded queued keyframes.
            if self.in_flight_bytes > self.config.window_bytes.saturating_mul(2) {
                self.slow = true;
                self.frames_skipped += 1;
                return false;
            }
        } else {
            if self.in_flight_bytes.saturating_add(bytes) > self.config.window_bytes {
                self.slow = true;
                self.frames_skipped += 1;
                return false;
            }
            let period_us = 1_000_000 / u64::from(fps);
            if self
                .last_sent_us
                .is_some_and(|last| now_us < last.saturating_add(period_us))
            {
                self.frames_skipped += 1;
                return false;
            }
        }

        self.frames_sent += 1;
        self.bytes_sent = self.bytes_sent.saturating_add(bytes);
        self.in_flight_bytes = self.in_flight_bytes.saturating_add(bytes);
        self.last_sent_frame = Some(frame_id);
        self.last_sent_us = Some(now_us);
        self.pending.push_back((frame_id, bytes));
        true
    }

    pub fn in_flight(&self) -> u64 {
        self.in_flight_bytes
    }
}

/// Shared encoder parameters derived from all live viewers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SharedVideoPlan {
    pub fps: u16,
    pub max_kbps: u32,
    pub width: u16,
    pub height: u16,
    pub codec: Codec,
}

/// One encoded frame plus the viewers that may receive it.
///
/// The payload is produced once and shared by all recipients. Per-viewer
/// ledgers still decide independently whether a viewer gets this frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedVideoFrame {
    pub frame_id: u32,
    pub key: bool,
    pub pts_us: u64,
    pub payload: std::sync::Arc<[u8]>,
    pub recipients: Vec<ViewerId>,
}

/// A set of independent viewer ledgers plus the shared encoder plan.
#[derive(Debug, Default)]
pub struct ViewerSet {
    viewers: BTreeMap<ViewerId, ViewerLedger>,
}

impl ViewerSet {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, config: ViewerConfig) -> Option<ViewerLedger> {
        self.viewers.insert(config.id, ViewerLedger::new(config))
    }

    pub fn get(&self, id: ViewerId) -> Option<&ViewerLedger> {
        self.viewers.get(&id)
    }

    pub fn get_mut(&mut self, id: ViewerId) -> Option<&mut ViewerLedger> {
        self.viewers.get_mut(&id)
    }

    /// Move the foreground role to `id`, demoting every other viewer to the
    /// background cap. Paused state is left untouched.
    pub fn switch_active(&mut self, id: ViewerId) -> bool {
        if !self.viewers.contains_key(&id) {
            return false;
        }
        for (viewer_id, viewer) in &mut self.viewers {
            viewer.config.active = *viewer_id == id;
        }
        true
    }

    pub fn len(&self) -> usize {
        self.viewers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.viewers.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &ViewerLedger> {
        self.viewers.values()
    }

    /// Select recipients for one encoded frame. The encoder produces one frame;
    /// each slow viewer may independently drop it.
    pub fn tick(&mut self, frame_id: u32, key: bool, bytes: u64, now_us: u64) -> Vec<ViewerId> {
        let mut selected = Vec::new();
        for (id, viewer) in &mut self.viewers {
            if viewer.should_send(frame_id, key, bytes, now_us) {
                selected.push(*id);
            }
        }
        selected
    }

    /// Encode one frame and select its recipients.
    ///
    /// `encode` is called at most once, even when several viewers receive the
    /// same frame. A paused/empty viewer set skips encoding entirely.
    pub fn encode_and_select<F, E>(
        &mut self,
        frame_id: u32,
        key: bool,
        pts_us: u64,
        now_us: u64,
        encode: F,
    ) -> Result<Option<SharedVideoFrame>, E>
    where
        F: FnOnce(&SharedVideoPlan) -> Result<Vec<u8>, E>,
    {
        let Some(plan) = self.plan() else {
            return Ok(None);
        };
        let payload = encode(&plan)?;
        let bytes = payload.len() as u64;
        let recipients = self.tick(frame_id, key, bytes, now_us);
        if recipients.is_empty() {
            return Ok(None);
        }
        Ok(Some(SharedVideoFrame {
            frame_id,
            key,
            pts_us,
            payload: std::sync::Arc::from(payload),
            recipients,
        }))
    }

    /// Merge live viewers into shared encoder parameters:
    /// highest fps, highest bitrate, strictest resolution, active codec first.
    pub fn plan(&self) -> Option<SharedVideoPlan> {
        let live: Vec<&ViewerLedger> = self
            .viewers
            .values()
            .filter(|v| !v.config.paused && v.config.effective_fps() > 0)
            .collect();
        if live.is_empty() {
            return None;
        }
        let fps = live
            .iter()
            .map(|v| v.config.effective_fps())
            .max()
            .unwrap_or(1);
        let max_kbps = live.iter().map(|v| v.config.max_kbps).max().unwrap_or(0);
        let width = live.iter().map(|v| v.config.width).min().unwrap_or(0);
        let height = live.iter().map(|v| v.config.height).min().unwrap_or(0);
        let codec = live
            .iter()
            .find(|v| v.config.active)
            .map(|v| v.config.codec)
            .unwrap_or(live[0].config.codec);
        Some(SharedVideoPlan {
            fps,
            max_kbps,
            width,
            height,
            codec,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ack(frame_id: u32) -> FrameAck {
        FrameAck {
            ack_frame_id: frame_id,
            recv_ts_us: 0,
            decode_done_us: 0,
            queue_depth: 0,
            dropped: 0,
        }
    }

    #[test]
    fn shared_encoder_runs_once_for_four_viewers() {
        let mut set = ViewerSet::new();
        for id in 1..=4 {
            set.insert(ViewerConfig::new(id, id == 1, 60, 8_000).with_window(1 << 20));
        }
        let mut calls = 0;
        let frame = set
            .encode_and_select(1, true, 1_000, 0, |plan| {
                calls += 1;
                assert_eq!(plan.codec, Codec::H264);
                assert_eq!((plan.width, plan.height), (1920, 1080));
                Ok::<_, ()>(vec![7; 4_096])
            })
            .unwrap()
            .expect("four live viewers should receive the frame");
        assert_eq!(calls, 1, "shared encoder must run exactly once");
        assert_eq!(frame.recipients.len(), 4);
        assert_eq!(&*frame.payload, &vec![7; 4_096][..]);
    }

    #[test]
    fn background_viewers_are_capped_and_do_not_starve_active() {
        let mut set = ViewerSet::new();
        set.insert(ViewerConfig::new(1, true, 60, 8_000).with_window(1 << 20));
        for id in 2..=4 {
            set.insert(ViewerConfig::new(id, false, 60, 8_000).with_window(256 << 10));
        }

        let mut active_sent = 0u64;
        let mut background_sent = [0u64; 3];
        let mut background_skipped = [0u64; 3];

        for frame in 1..=600u32 {
            let now_us = u64::from(frame - 1) * 16_666;
            let key = frame % 60 == 0;
            let selected = set.tick(frame, key, 50_000, now_us);
            if selected.contains(&1) {
                active_sent += 1;
            }
            for (idx, id) in (2..=4).enumerate() {
                if selected.contains(&id) {
                    background_sent[idx] += 1;
                }
            }

            // Active viewer acks every frame.
            if let Some(v) = set.get_mut(1) {
                if v.last_sent_frame == Some(frame) {
                    v.on_ack(&ack(frame), now_us);
                }
            }
            // Background viewers ack slowly: only every 15th frame.
            if frame % 15 == 0 {
                for id in 2..=4 {
                    if let Some(v) = set.get_mut(id) {
                        if let Some(last) = v.last_sent_frame {
                            v.on_ack(&ack(last), now_us);
                        }
                    }
                }
            }
        }

        assert!(active_sent >= 590, "active sent {active_sent}");
        for (idx, id) in (2..=4).enumerate() {
            let v = set.get(id).unwrap();
            background_skipped[idx] = v.frames_skipped;
            assert!(
                background_sent[idx] < 200,
                "background {id} sent {}",
                background_sent[idx]
            );
            assert!(background_skipped[idx] > 0, "background {id} never skipped");
        }
        assert!(!set.get(1).unwrap().slow, "active must not be marked slow");
    }

    #[test]
    fn slow_viewer_recovers_on_key_after_ack() {
        let mut v = ViewerLedger::new(ViewerConfig::new(9, false, 60, 4_000).with_window(100_000));
        assert!(v.should_send(1, false, 60_000, 0));
        assert!(!v.should_send(2, false, 60_000, 33_333)); // credit exhausted
        assert!(v.slow);
        v.on_ack(&ack(1), 40_000);
        assert!(!v.slow);
        assert!(v.should_send(3, true, 80_000, 50_000)); // key bypasses fps
    }

    #[test]
    fn active_switch_moves_foreground_budget_among_four_viewers() {
        let mut set = ViewerSet::new();
        set.insert(ViewerConfig::new(1, true, 60, 8_000).with_window(1 << 20));
        set.insert(
            ViewerConfig::new(2, false, 60, 8_000)
                .with_codec(Codec::H265)
                .with_window(1 << 20),
        );
        set.insert(ViewerConfig::new(3, false, 60, 8_000).with_window(1 << 20));
        set.insert(ViewerConfig::new(4, false, 60, 8_000).with_window(1 << 20));

        let run = |set: &mut ViewerSet, start: u32, end: u32, foreground: ViewerId| {
            for frame in start..=end {
                let now_us = u64::from(frame - 1) * 16_666;
                let selected = set.tick(frame, frame % 60 == 0, 50_000, now_us);
                if selected.contains(&foreground) {
                    if let Some(v) = set.get_mut(foreground) {
                        if let Some(last) = v.last_sent_frame {
                            v.on_ack(&ack(last), now_us);
                        }
                    }
                }
                if frame % 30 == 0 {
                    for id in 1..=4 {
                        if id == foreground {
                            continue;
                        }
                        if let Some(v) = set.get_mut(id) {
                            if let Some(last) = v.last_sent_frame {
                                v.on_ack(&ack(last), now_us);
                            }
                        }
                    }
                }
            }
        };

        run(&mut set, 1, 300, 1);
        let active_before = set.get(1).unwrap().frames_sent;
        assert!(active_before >= 290, "active sent {active_before}");

        assert!(set.switch_active(2));
        assert!(!set.switch_active(99));
        run(&mut set, 301, 600, 2);

        let old_active = set.get(1).unwrap().frames_sent - active_before;
        let new_active = set.get(2).unwrap().frames_sent;
        assert!(new_active >= 290, "new active sent {new_active}");
        assert!(old_active < 100, "demoted viewer sent {old_active}");
        assert_eq!(set.plan().unwrap().codec, Codec::H265);
        assert!(set.get(3).unwrap().frames_sent < 100);
        assert!(set.get(4).unwrap().frames_sent < 100);
    }

    #[test]
    fn shared_plan_uses_highest_fps_bitrate_and_strictest_resolution() {
        let mut set = ViewerSet::new();
        set.insert(
            ViewerConfig::new(1, true, 60, 8_000)
                .with_resolution(1920, 1080)
                .with_codec(Codec::H264),
        );
        set.insert(
            ViewerConfig::new(2, false, 30, 12_000)
                .with_resolution(1280, 720)
                .with_codec(Codec::H265),
        );
        set.insert(ViewerConfig::new(3, false, 60, 20_000).with_paused(true));

        let plan = set.plan().unwrap();
        assert_eq!(plan.fps, 60);
        assert_eq!(plan.max_kbps, 12_000);
        assert_eq!((plan.width, plan.height), (1280, 720));
        assert_eq!(plan.codec, Codec::H264);
    }
}

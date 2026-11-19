//! 自适应码率与静止精修。
//!
//! ABR 采用 V3 §11.3 的固定判据：最近 5 个 `NetReport.queue_ms` 的中位数
//! `>250` 时码率乘 0.6 并要求下一帧 KEY，`>100` 时乘 0.8；连续 5 次评估
//! `<40` 时乘 1.1，上限为协商的 `max_kbps`。

use std::collections::VecDeque;

/// 码率下限，避免拥塞时把码率压到不可用。
pub const MIN_ABR_KBPS: u32 = 64;
/// 每次评估使用的 queue_ms 样本数。
pub const ABR_SAMPLES: usize = 5;
/// 低于该 queue_ms 视为链路空闲。
pub const ABR_LOW_QUEUE_MS: u16 = 40;
/// 高于该 queue_ms 视为拥塞。
pub const ABR_HIGH_QUEUE_MS: u16 = 100;
/// 高于该 queue_ms 视为严重拥塞，需要 KEY。
pub const ABR_SEVERE_QUEUE_MS: u16 = 250;

/// 基于 queue_ms 的码率控制器。
#[derive(Debug, Clone)]
pub struct AdaptiveBitrate {
    current_kbps: u32,
    max_kbps: u32,
    queue: VecDeque<u16>,
    low_streak: u8,
    keyframe_required: bool,
}

impl AdaptiveBitrate {
    pub fn new(max_kbps: u32) -> Self {
        let max_kbps = max_kbps.max(MIN_ABR_KBPS);
        Self {
            current_kbps: max_kbps,
            max_kbps,
            queue: VecDeque::with_capacity(ABR_SAMPLES),
            low_streak: 0,
            keyframe_required: false,
        }
    }

    pub fn current_kbps(&self) -> u32 {
        self.current_kbps
    }

    pub fn max_kbps(&self) -> u32 {
        self.max_kbps
    }

    pub fn keyframe_required(&self) -> bool {
        self.keyframe_required
    }

    /// 取走“下一帧必须 KEY”标记。
    pub fn take_keyframe_required(&mut self) -> bool {
        std::mem::take(&mut self.keyframe_required)
    }

    /// 加入一个 queue_ms 样本；凑满 5 个时执行一次评估。
    /// 返回码率变化后的新值；未变化返回 `None`。
    pub fn observe(&mut self, queue_ms: u16) -> Option<u32> {
        if self.queue.len() == ABR_SAMPLES {
            self.queue.pop_front();
        }
        self.queue.push_back(queue_ms);
        if self.queue.len() < ABR_SAMPLES {
            return None;
        }

        let mut samples: Vec<u16> = self.queue.iter().copied().collect();
        samples.sort_unstable();
        let median = samples[ABR_SAMPLES / 2];
        self.queue.clear();

        let factor = if median > ABR_SEVERE_QUEUE_MS {
            self.keyframe_required = true;
            self.low_streak = 0;
            0.6
        } else if median > ABR_HIGH_QUEUE_MS {
            self.low_streak = 0;
            0.8
        } else if median < ABR_LOW_QUEUE_MS {
            self.low_streak = self.low_streak.saturating_add(1);
            if self.low_streak >= 5 {
                self.low_streak = 0;
                1.1
            } else {
                1.0
            }
        } else {
            self.low_streak = 0;
            1.0
        };

        let next = ((self.current_kbps as f64) * factor).round() as u32;
        let next = next.clamp(MIN_ABR_KBPS, self.max_kbps);
        if next == self.current_kbps {
            None
        } else {
            self.current_kbps = next;
            Some(next)
        }
    }
}

/// 静止画面精修调度：画面停止变化 200 ms 后，最多请求 8 次残差重编码。
#[derive(Debug, Clone)]
pub struct StaticRefiner {
    threshold_ms: u64,
    max_passes: u8,
    last_change_ms: u64,
    last_refine_ms: u64,
    passes: u8,
}

impl StaticRefiner {
    pub fn new(threshold_ms: u64, max_passes: u8) -> Self {
        Self {
            threshold_ms,
            max_passes,
            last_change_ms: 0,
            last_refine_ms: 0,
            passes: 0,
        }
    }

    pub fn passes(&self) -> u8 {
        self.passes
    }

    /// 每次采集调用。`changed=false` 且静止超过阈值时，返回本轮精修序号 1..=8。
    pub fn observe(&mut self, now_ms: u64, changed: bool) -> Option<u8> {
        if changed {
            self.last_change_ms = now_ms;
            self.last_refine_ms = now_ms;
            self.passes = 0;
            return None;
        }
        if self.passes >= self.max_passes
            || now_ms.saturating_sub(self.last_change_ms) < self.threshold_ms
            || now_ms.saturating_sub(self.last_refine_ms) < self.threshold_ms
        {
            return None;
        }
        self.passes += 1;
        self.last_refine_ms = now_ms;
        Some(self.passes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn severe_queue_drops_bitrate_and_requests_keyframe() {
        let mut abr = AdaptiveBitrate::new(8_000);
        for q in [300, 310, 290, 280, 305] {
            let _ = abr.observe(q);
        }
        assert_eq!(abr.current_kbps(), 4_800);
        assert!(abr.take_keyframe_required());
        assert!(!abr.take_keyframe_required());
    }

    #[test]
    fn high_queue_drops_and_low_queue_raises_after_five_evaluations() {
        let mut abr = AdaptiveBitrate::new(8_000);
        for _ in 0..5 {
            let _ = abr.observe(150);
        }
        assert_eq!(abr.current_kbps(), 6_400);

        // 连续第 5 次低队列评估只提升一次。
        for _ in 0..25 {
            let _ = abr.observe(10);
        }
        assert_eq!(abr.current_kbps(), 7_040);
    }

    #[test]
    fn median_ignores_single_outlier_and_mid_band_holds() {
        let mut abr = AdaptiveBitrate::new(4_000);
        for q in [500, 20, 30, 20, 25] {
            let _ = abr.observe(q);
        }
        assert_eq!(abr.current_kbps(), 4_000);
        assert!(!abr.keyframe_required());
    }

    #[test]
    fn bitrate_is_clamped_to_minimum() {
        let mut abr = AdaptiveBitrate::new(100);
        for _ in 0..5 {
            for _ in 0..5 {
                let _ = abr.observe(400);
            }
        }
        assert_eq!(abr.current_kbps(), MIN_ABR_KBPS);
    }

    #[test]
    fn static_refiner_runs_at_most_eight_passes() {
        let mut r = StaticRefiner::new(200, 8);
        assert_eq!(r.observe(0, true), None);
        assert_eq!(r.observe(150, false), None);
        assert_eq!(r.observe(200, false), Some(1));
        assert_eq!(r.observe(250, false), None);
        assert_eq!(r.observe(400, false), Some(2));
        assert_eq!(r.observe(1_000, true), None);
        for i in 1..=8 {
            assert_eq!(r.observe(1_000 + u64::from(i) * 200, false), Some(i));
        }
        assert_eq!(r.observe(3_000, false), None);
    }
}

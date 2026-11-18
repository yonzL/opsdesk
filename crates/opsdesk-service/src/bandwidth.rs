//! 跨会话共享的视频发送预算。
//!
//! T9 需要 4 条独立 QUIC 会话共享一个总带宽上限；预算放在会话外，
//! 由调用方用 `Arc` 注入每条 `HostSession`。预算只统计真正写入视频流的
//! 字节，不做编码器码控。

use std::sync::Mutex;

/// 令牌桶：总码率 + 突发容量，按微秒时间戳补充。
pub struct BandwidthBudget {
    inner: Mutex<Bucket>,
}

struct Bucket {
    bytes_per_us: f64,
    capacity: f64,
    tokens: f64,
    last_us: u64,
    taken_bytes: u64,
}

impl BandwidthBudget {
    /// `total_kbps` 为聚合目标码率，`burst_bytes` 为允许的瞬时突发。
    pub fn new(total_kbps: u64, burst_bytes: u64) -> Self {
        let bytes_per_us = (total_kbps as f64 * 1000.0 / 8.0) / 1_000_000.0;
        let capacity = burst_bytes.max(1) as f64;
        Self {
            inner: Mutex::new(Bucket {
                bytes_per_us,
                capacity,
                tokens: capacity,
                last_us: 0,
                taken_bytes: 0,
            }),
        }
    }

    /// 尝试为一个视频帧占用 `bytes` 字节；成功才允许发送。
    pub fn try_take(&self, bytes: u64, now_us: u64) -> bool {
        let mut b = self.inner.lock().expect("bandwidth budget poisoned");
        if now_us > b.last_us {
            let elapsed = (now_us - b.last_us) as f64;
            b.tokens = (b.tokens + elapsed * b.bytes_per_us).min(b.capacity);
            b.last_us = now_us;
        }
        let need = bytes as f64;
        if b.tokens + f64::EPSILON >= need {
            b.tokens -= need;
            b.taken_bytes = b.taken_bytes.saturating_add(bytes);
            true
        } else {
            false
        }
    }

    /// 当前可用字节数（按 `now_us` 补充后）。
    pub fn available_bytes(&self, now_us: u64) -> u64 {
        let mut b = self.inner.lock().expect("bandwidth budget poisoned");
        if now_us > b.last_us {
            let elapsed = (now_us - b.last_us) as f64;
            b.tokens = (b.tokens + elapsed * b.bytes_per_us).min(b.capacity);
            b.last_us = now_us;
        }
        b.tokens.max(0.0) as u64
    }

    /// 已真正发送的聚合字节数。
    pub fn taken_bytes(&self) -> u64 {
        self.inner
            .lock()
            .expect("bandwidth budget poisoned")
            .taken_bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caps_aggregate_bytes_and_refills() {
        // 8 Mbps = 1000 B/ms, 10 KB burst.
        let budget = BandwidthBudget::new(8_000, 10_000);
        assert!(budget.try_take(8_000, 0));
        assert!(!budget.try_take(3_000, 0));
        assert_eq!(budget.taken_bytes(), 8_000);
        assert!(budget.try_take(2_000, 3_000));
        assert_eq!(budget.taken_bytes(), 10_000);
        assert!(!budget.try_take(5_000, 3_000));
    }

    #[test]
    fn capacity_is_burst_ceiling() {
        let budget = BandwidthBudget::new(8_000, 4_096);
        assert_eq!(budget.available_bytes(0), 4_096);
        assert!(budget.try_take(4_096, 0));
        assert!(!budget.try_take(1, 0));
        assert_eq!(budget.available_bytes(10_000_000), 4_096);
    }
}

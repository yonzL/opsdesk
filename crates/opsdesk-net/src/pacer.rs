//! 端口自 Airhand `host/pace.rs`：按时间戳排时间线，不按“上一帧处理完”累积。
//!
//! - 可以提前 1/4 周期；
//! - 落后时从当前帧重排，不补发；
//! - 源比设定帧率快时，时间线每帧最多前移 1/64 周期。

use std::time::{Duration, Instant};

pub struct Pacer {
    period: Duration,
    next: Option<Instant>,
}

impl Pacer {
    pub fn new(fps: u32) -> Self {
        Self {
            period: Duration::from_secs(1) / fps.max(1),
            next: None,
        }
    }

    pub fn wait(&self, now: Instant) -> Duration {
        self.next
            .and_then(|next| next.checked_sub(self.period / 4))
            .map_or(Duration::ZERO, |earliest| {
                earliest.saturating_duration_since(now)
            })
    }

    pub fn done(&mut self, stamp: Instant) {
        let base = match self.next {
            Some(next) => stamp.max(next.checked_sub(self.period / 64).unwrap_or(next)),
            None => stamp,
        };
        self.next = Some(base + self.period);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_frame_immediate_then_period() {
        let t0 = Instant::now();
        let mut p = Pacer::new(60);
        assert_eq!(p.wait(t0), Duration::ZERO);
        p.done(t0);
        let w = p.wait(t0).as_secs_f64() * 1000.0;
        assert!(w > 12.0 && w < 17.0, "{w}");
    }

    #[test]
    fn lag_does_not_accumulate() {
        let t0 = Instant::now();
        let mut p = Pacer::new(60);
        p.done(t0);
        let late = t0 + Duration::from_millis(100);
        assert_eq!(p.wait(late), Duration::ZERO);
        p.done(late);
        let w = p.wait(late).as_secs_f64() * 1000.0;
        assert!(w > 12.0 && w < 17.0, "{w}");
    }
}

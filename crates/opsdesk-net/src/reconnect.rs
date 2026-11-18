//! 断线重连策略与重试执行器。
//!
//! 这里只提供与传输无关的重连骨架：真正的 QUIC 重建由调用方在 `op` 闭包里
//! 重新建 endpoint/连接并调用 `ClientSession::resume_or_connect`。会话层已有
//! `ResumeDenied -> 完整 Hello` 的同连接回退；本模块补的是“连接已经不可用”
//! 后的重建节奏与重试上限。

use std::fmt;
use std::io;
use std::thread;
use std::time::Duration;

/// 指数退避参数。第一次重试等待 `base_delay`，之后翻倍，封顶 `max_delay`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReconnectPolicy {
    pub max_attempts: u32,
    pub base_delay: Duration,
    pub max_delay: Duration,
}

impl Default for ReconnectPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 5,
            base_delay: Duration::from_millis(100),
            max_delay: Duration::from_secs(2),
        }
    }
}

impl ReconnectPolicy {
    pub fn new(max_attempts: u32, base_delay: Duration, max_delay: Duration) -> Self {
        Self {
            max_attempts,
            base_delay,
            max_delay: max_delay.max(base_delay),
        }
    }

    /// 第 `attempt` 次重试前的等待时间；`attempt` 从 1 开始。
    /// 超出 `max_attempts` 返回 `None`。
    pub fn delay(&self, attempt: u32) -> Option<Duration> {
        if attempt == 0 || attempt > self.max_attempts {
            return None;
        }
        let shift = attempt.saturating_sub(1).min(31);
        let factor = 1u32 << shift;
        Some(self.base_delay.saturating_mul(factor).min(self.max_delay))
    }
}

#[derive(Debug)]
pub struct ReconnectError {
    pub attempts: u32,
    pub last: io::Error,
}

impl fmt::Display for ReconnectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "reconnect failed after {} attempt(s): {}",
            self.attempts, self.last
        )
    }
}

impl std::error::Error for ReconnectError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.last)
    }
}

/// 允许调用方把“重建连接 + 恢复会话”整体交给重试器。
///
/// `op(attempt)` 每次都必须从零重建连接；不能复用已经关闭的 `QuicConnection`。
/// 所有 `io::Error` 都按可重试处理；调用方若遇到不可重试错误，应直接返回 `Ok`
/// 或用外层逻辑终止。
pub fn run_with_reconnect<T, F>(policy: ReconnectPolicy, mut op: F) -> Result<T, ReconnectError>
where
    F: FnMut(u32) -> io::Result<T>,
{
    let mut last = None;
    for attempt in 1..=policy.max_attempts {
        match op(attempt) {
            Ok(value) => return Ok(value),
            Err(err) => last = Some(err),
        }
        if attempt < policy.max_attempts {
            if let Some(delay) = policy.delay(attempt) {
                thread::sleep(delay);
            }
        }
    }
    Err(ReconnectError {
        attempts: policy.max_attempts,
        last: last.unwrap_or_else(|| io::Error::new(io::ErrorKind::Other, "no attempt made")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn delay_is_exponential_and_capped() {
        let policy = ReconnectPolicy::new(5, Duration::from_millis(10), Duration::from_millis(25));
        assert_eq!(policy.delay(0), None);
        assert_eq!(policy.delay(1), Some(Duration::from_millis(10)));
        assert_eq!(policy.delay(2), Some(Duration::from_millis(20)));
        assert_eq!(policy.delay(3), Some(Duration::from_millis(25)));
        assert_eq!(policy.delay(6), None);
    }

    #[test]
    fn retries_until_success() {
        let calls = Cell::new(0);
        let policy = ReconnectPolicy::new(4, Duration::ZERO, Duration::ZERO);
        let value = run_with_reconnect(policy, |attempt| {
            calls.set(calls.get() + 1);
            if attempt < 3 {
                Err(io::Error::new(io::ErrorKind::ConnectionReset, "down"))
            } else {
                Ok(attempt)
            }
        })
        .unwrap();
        assert_eq!(value, 3);
        assert_eq!(calls.get(), 3);
    }

    #[test]
    fn exhaustion_reports_attempts() {
        let policy = ReconnectPolicy::new(2, Duration::ZERO, Duration::ZERO);
        let err = run_with_reconnect::<(), _>(policy, |_| {
            Err(io::Error::new(io::ErrorKind::TimedOut, "still down"))
        })
        .unwrap_err();
        assert_eq!(err.attempts, 2);
        assert_eq!(err.last.kind(), io::ErrorKind::TimedOut);
    }
}

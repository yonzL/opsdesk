//! 客户端重连看门狗：在调用方检测到 IO/会话断开后，按指数退避重新执行
//! “连接 + Resume/完整 Hello”构造过程。
//!
//! `run_session_with_watchdog` 进一步把“收事件 → 检测断开 → 重建会话”做成常驻循环；
//! 连接器由宿主提供，库不绑定具体 QUIC endpoint。

use std::fmt;
use std::io;
use std::thread;
use std::time::Duration;

use opsdesk_net::DecodedPlaneEvent;
use opsdesk_net::Transport;

use crate::{ClientError, ClientResumeState, ClientSession};

/// 重连退避策略。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WatchdogPolicy {
    pub max_attempts: u32,
    pub base_delay: Duration,
    pub max_delay: Duration,
}

impl Default for WatchdogPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 5,
            base_delay: Duration::from_millis(100),
            max_delay: Duration::from_secs(2),
        }
    }
}

impl WatchdogPolicy {
    pub fn new(max_attempts: u32, base_delay: Duration, max_delay: Duration) -> Self {
        Self {
            max_attempts,
            base_delay,
            max_delay,
        }
    }

    /// attempt 从 1 开始；返回 None 表示不再重试。
    pub fn delay(&self, attempt: u32) -> Option<Duration> {
        if attempt == 0 || attempt > self.max_attempts {
            return None;
        }
        let factor = 1u32.checked_shl(attempt - 1).unwrap_or(u32::MAX);
        Some(
            self.base_delay
                .checked_mul(factor)
                .unwrap_or(self.max_delay)
                .min(self.max_delay),
        )
    }
}

/// 重连耗尽后的错误；保留最后一次 `ClientError` 的 Debug 文本。
#[derive(Debug)]
pub struct WatchdogError {
    pub attempts: u32,
    pub last: String,
}

impl fmt::Display for WatchdogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "watchdog failed after {} attempt(s): {}",
            self.attempts, self.last
        )
    }
}

impl std::error::Error for WatchdogError {}

/// 按策略重试一个可能失败的构造操作；最后一次失败后不再 sleep。
pub fn run_with_watchdog<T, F>(policy: WatchdogPolicy, mut op: F) -> Result<T, WatchdogError>
where
    F: FnMut(u32) -> Result<T, ClientError>,
{
    if policy.max_attempts == 0 {
        return Err(WatchdogError {
            attempts: 0,
            last: "no attempts configured".to_string(),
        });
    }

    let mut last = String::new();
    for attempt in 1..=policy.max_attempts {
        match op(attempt) {
            Ok(value) => return Ok(value),
            Err(err) => last = format!("{err:?}"),
        }
        if attempt < policy.max_attempts {
            if let Some(delay) = policy.delay(attempt) {
                thread::sleep(delay);
            }
        }
    }

    Err(WatchdogError {
        attempts: policy.max_attempts,
        last,
    })
}

/// 常驻循环需要的会话能力；真实实现是 `ClientSession<C>`，测试可注入假会话。
pub trait WatchdogSession {
    type Event;
    type State;

    fn recv_event(&mut self) -> Result<Self::Event, ClientError>;
    fn resume_state(&self) -> Self::State;
}

/// 常驻循环的错误：重试耗尽、连接器失败、事件处理失败、或达到重建次数上限。
#[derive(Debug)]
pub enum SessionRunError {
    Watchdog(WatchdogError),
    Handler(ClientError),
    ReconnectLimit { attempts: u32, last: String },
}

impl fmt::Display for SessionRunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Watchdog(err) => err.fmt(f),
            Self::Handler(err) => write!(f, "session handler failed: {err:?}"),
            Self::ReconnectLimit { attempts, last } => {
                write!(
                    f,
                    "session reconnect limit after {attempts} cycle(s): {last}"
                )
            }
        }
    }
}

impl std::error::Error for SessionRunError {}

/// 自动检测断开并重建的常驻循环。
///
/// - `session.recv_event()` 返回错误即视为断开；
/// - 取出 `resume_state()`，用 `connect(&state)` 重建（内部可用
///   `resume_or_connect_from_state` 优先 Resume）；
/// - 每次重建由 `policy` 做指数退避重试；
/// - 重建周期数上限等于 `policy.max_attempts`，防止无限循环。
pub fn run_session_with_watchdog<S, F, H>(
    policy: WatchdogPolicy,
    mut session: S,
    mut connect: F,
    mut on_event: H,
) -> Result<(), SessionRunError>
where
    S: WatchdogSession,
    F: FnMut(&S::State) -> Result<S, ClientError>,
    H: FnMut(&mut S, S::Event) -> Result<(), ClientError>,
{
    let cycle_limit = policy.max_attempts.max(1);
    let mut cycles = 0u32;

    loop {
        match session.recv_event() {
            Ok(event) => on_event(&mut session, event).map_err(SessionRunError::Handler)?,
            Err(err) => {
                if cycles >= cycle_limit {
                    return Err(SessionRunError::ReconnectLimit {
                        attempts: cycles,
                        last: format!("{err:?}"),
                    });
                }
                let state = session.resume_state();
                cycles += 1;
                session = run_with_watchdog(policy, |_| connect(&state))
                    .map_err(SessionRunError::Watchdog)?;
            }
        }
    }
}

impl<C: Transport> WatchdogSession for ClientSession<C> {
    type Event = DecodedPlaneEvent;
    type State = ClientResumeState;

    fn recv_event(&mut self) -> Result<Self::Event, ClientError> {
        self.recv_decoded()
    }

    fn resume_state(&self) -> Self::State {
        ClientSession::resume_state(self)
    }
}

impl<C: Transport> ClientSession<C> {
    /// 用已有恢复状态重建会话；`op` 内部走 `resume_or_connect_from_state`。
    pub fn reconnect_with_watchdog<F>(
        policy: WatchdogPolicy,
        state: &ClientResumeState,
        mut op: F,
    ) -> Result<Self, WatchdogError>
    where
        F: FnMut(&ClientResumeState) -> Result<Self, ClientError>,
    {
        run_with_watchdog(policy, |_| op(state))
    }
}

/// 给宿主循环用的小工具：把 `io::Error` 转成 `ClientError::Io`。
pub fn io_client_error(err: io::Error) -> ClientError {
    ClientError::Io(err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::collections::VecDeque;

    struct FakeSession {
        events: VecDeque<Result<u32, ClientError>>,
        state: u32,
    }

    impl FakeSession {
        fn new(state: u32, events: Vec<Result<u32, ClientError>>) -> Self {
            Self {
                events: events.into(),
                state,
            }
        }
    }

    impl WatchdogSession for FakeSession {
        type Event = u32;
        type State = u32;

        fn recv_event(&mut self) -> Result<u32, ClientError> {
            self.events
                .pop_front()
                .unwrap_or_else(|| Err(ClientError::Protocol("no events".into())))
        }

        fn resume_state(&self) -> u32 {
            self.state
        }
    }

    #[test]
    fn delay_is_exponential_and_capped() {
        let policy = WatchdogPolicy::new(6, Duration::from_millis(10), Duration::from_millis(35));
        assert_eq!(policy.delay(0), None);
        assert_eq!(policy.delay(1), Some(Duration::from_millis(10)));
        assert_eq!(policy.delay(2), Some(Duration::from_millis(20)));
        assert_eq!(policy.delay(3), Some(Duration::from_millis(35)));
        assert_eq!(policy.delay(7), None);
    }

    #[test]
    fn retries_until_success() {
        let calls = Cell::new(0);
        let value = run_with_watchdog(
            WatchdogPolicy::new(4, Duration::from_millis(1), Duration::from_millis(2)),
            |attempt| {
                calls.set(calls.get() + 1);
                if attempt < 3 {
                    Err(ClientError::Protocol(format!("fail {attempt}")))
                } else {
                    Ok(attempt)
                }
            },
        )
        .unwrap();
        assert_eq!(value, 3);
        assert_eq!(calls.get(), 3);
    }

    #[test]
    fn exhaustion_reports_attempts_and_last_error() {
        let err = run_with_watchdog(
            WatchdogPolicy::new(2, Duration::from_millis(1), Duration::from_millis(1)),
            |attempt| Err::<(), _>(ClientError::Protocol(format!("boom {attempt}"))),
        )
        .unwrap_err();
        assert_eq!(err.attempts, 2);
        assert!(err.last.contains("boom 2"));
    }

    #[test]
    fn zero_attempts_is_rejected() {
        let err = run_with_watchdog(
            WatchdogPolicy::new(0, Duration::from_millis(1), Duration::from_millis(1)),
            |_| Ok::<_, ClientError>(1u32),
        )
        .unwrap_err();
        assert_eq!(err.attempts, 0);
    }

    #[test]
    fn io_error_helper_keeps_io_variant() {
        let err = io_client_error(io::Error::new(io::ErrorKind::TimedOut, "timeout"));
        assert!(matches!(err, ClientError::Io(_)));
    }

    #[test]
    fn automatic_loop_reconnects_after_recv_error() {
        let policy = WatchdogPolicy::new(2, Duration::from_millis(1), Duration::from_millis(1));
        let first = FakeSession::new(1, vec![Ok(1), Err(ClientError::Protocol("drop 1".into()))]);
        let mut seen = Vec::new();
        let mut connects = 0u32;

        let err = run_session_with_watchdog(
            policy,
            first,
            |state| {
                connects += 1;
                Ok(FakeSession::new(
                    state + 1,
                    vec![
                        Ok(state + 1),
                        Err(ClientError::Protocol(format!("drop {state}"))),
                    ],
                ))
            },
            |_, event| {
                seen.push(event);
                Ok(())
            },
        )
        .unwrap_err();

        assert!(matches!(
            err,
            SessionRunError::ReconnectLimit { attempts: 2, .. }
        ));
        assert_eq!(seen, [1, 2, 3]);
        assert_eq!(connects, 2);
    }

    #[test]
    fn handler_error_stops_the_loop() {
        let policy = WatchdogPolicy::new(2, Duration::from_millis(1), Duration::from_millis(1));
        let session = FakeSession::new(1, vec![Ok(1), Ok(2)]);
        let err = run_session_with_watchdog(
            policy,
            session,
            |_| unreachable!("no reconnect expected"),
            |_, _| Err(ClientError::Protocol("handler stop".into())),
        )
        .unwrap_err();

        match err {
            SessionRunError::Handler(ClientError::Protocol(msg)) => {
                assert_eq!(msg, "handler stop");
            }
            other => panic!("unexpected error: {other}"),
        }
    }
}

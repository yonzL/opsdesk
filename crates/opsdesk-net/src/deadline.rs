//! 给"还没有读到任何数据的阻塞阶段"加一个截止时间。
//!
//! 传输层没有通用的读超时：wire 的 `MessageIo::recv` 一阻塞就没有钩子，建面（等 8 条
//! 流）与应用层握手（等 `Hello`/`Auth`）都可能永远等下去。这个守卫到点就**关掉 QUIC
//! 连接**，让阻塞中的 `recv` 以错误返回，调用方据此报"握手超时"并释放线程。
//!
//! 用法：
//!
//! ```ignore
//! let guard = DeadlineGuard::start(budget, move || conn.close(0u32.into(), b"handshake timeout"));
//! let plane = PlaneConnection::accept(conn, handle)?;   // 超时会被 guard 打断
//! let session = server_handshake(&mut plane, cfg, verifier)?;
//! guard.disarm();                                       // 握手成功，撤掉计时
//! ```
//!
//! 实现用 `recv_timeout` 而不是 sleep 轮询：`disarm` 会立刻唤醒线程并 join，不会拖慢
//! 握手完成后的正常路径。

use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::Duration;

/// 一个"到点做事"的守卫；`disarm` 或 drop 时取消。
pub struct DeadlineGuard {
    tx: Option<mpsc::Sender<()>>,
    handle: Option<JoinHandle<()>>,
}

impl DeadlineGuard {
    /// `budget` 内没被 `disarm` 就执行 `on_expire`（通常关连接）。
    pub fn start(budget: Duration, on_expire: impl FnOnce() + Send + 'static) -> Self {
        let (tx, rx) = mpsc::channel::<()>();
        let handle = std::thread::Builder::new()
            .name("handshake-deadline".into())
            .spawn(move || {
                if let Err(RecvTimeoutError::Timeout) = rx.recv_timeout(budget) {
                    on_expire();
                }
            })
            .ok();
        Self { tx: Some(tx), handle }
    }

    /// 阶段按期完成：取消守卫并等线程退出（立刻返回）。
    pub fn disarm(mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(());
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for DeadlineGuard {
    fn drop(&mut self) {
        // drop 也当 disarm：没有显式 disarm 的成功路径不该在预算到点时被关连接。
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(());
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    #[test]
    fn fires_after_the_budget_when_not_disarmed() {
        let fired = Arc::new(AtomicBool::new(false));
        let f = fired.clone();
        let guard = DeadlineGuard::start(Duration::from_millis(60), move || {
            f.store(true, Ordering::SeqCst)
        });
        // 等过预算，但不要 disarm：到点必须触发。
        std::thread::sleep(Duration::from_millis(200));
        assert!(fired.load(Ordering::SeqCst), "到点必须执行 on_expire");
        drop(guard);
    }

    #[test]
    fn disarmed_guard_never_fires() {
        let fired = Arc::new(AtomicBool::new(false));
        let f = fired.clone();
        let guard = DeadlineGuard::start(Duration::from_millis(80), move || {
            f.store(true, Ordering::SeqCst)
        });
        guard.disarm();
        std::thread::sleep(Duration::from_millis(200));
        assert!(!fired.load(Ordering::SeqCst), "disarm 之后不能再触发");
    }

    #[test]
    fn disarm_is_prompt() {
        // disarm 不能等满预算：握手成功后的正常路径不该多花几百毫秒。
        let t = std::time::Instant::now();
        let guard = DeadlineGuard::start(Duration::from_secs(30), || {});
        guard.disarm();
        assert!(
            t.elapsed() < Duration::from_millis(500),
            "disarm 花了 {:?}",
            t.elapsed()
        );
    }
}

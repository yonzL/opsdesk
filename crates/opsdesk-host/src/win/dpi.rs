//! 进程 DPI 感知级别。
//!
//! 为什么执行层要关心这个：进程如果没声明 per-monitor DPI aware，`EnumDisplayMonitors`
//! 返回的是**被系统缩放过的逻辑矩形**——在 150% 缩放的机器上，2560×1600 的屏会报成
//! 1707×1067，抓屏也只能抓到这个尺寸，画面等于被降采样了 1/2.25。声明之后拿到的是
//! 物理像素，`Display::scale` 也才有意义（96 dpi = 100%，144 dpi = 150%）。
//!
//! 调用时机的硬约束：必须在**创建任何窗口之前**调用，而且每个进程只能设定一次
//! （后来的调用返回失败）。所以这里不自动执行，由 exe 入口显式调用：
//!
//! ```no_run
//! # #[cfg(windows)] {
//! opsdesk_host::win::dpi::ensure_per_monitor_v2();
//! # }
//! ```

use std::sync::atomic::{AtomicU8, Ordering};

use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};

/// 0 = 还没试过，1 = 成功，2 = 失败（或早已被别处设定过）。
static STATE: AtomicU8 = AtomicU8::new(0);

/// 把进程设成 per-monitor v2；幂等，重复调用返回首次结果。
///
/// 返回 `true` 表示当前进程确实是 per-monitor v2（调用成功，或先前已成功）。
pub fn ensure_per_monitor_v2() -> bool {
    match STATE.load(Ordering::Relaxed) {
        1 => return true,
        2 => return false,
        _ => {}
    }
    let ok = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) }
        .is_ok();
    STATE.store(if ok { 1 } else { 2 }, Ordering::Relaxed);
    ok
}

/// 进程当前的 DPI 感知是否已经就绪（用于诊断输出，不做任何设置）。
pub fn is_per_monitor_ready() -> bool {
    STATE.load(Ordering::Relaxed) == 1
}

//! 显示器枚举（`EnumDisplayMonitors` + `GetMonitorInfoW` + `GetDpiForMonitor`）。
//!
//! `Display.id` 用 **1 起的序号**（协议里 `Screenshot.display` / `VideoStop.display`
//! 的约定是 `0 = 所有屏，n≥1 = 第 n 块`），主屏优先为 1，其余按虚拟桌面左上角
//! 从左到右、从上到下排序——这样"第 2 块屏"在用户眼里也是从左数第二个。

use windows::Win32::Foundation::{LPARAM, RECT, TRUE};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};

use crate::types::Display;

struct Collector {
    out: Vec<RawMonitor>,
}

struct RawMonitor {
    rect: (i32, i32, u32, u32),
    primary: bool,
    name: String,
    dpi: u32,
}

extern "system" fn collect(h: HMONITOR, _dc: HDC, _r: *mut RECT, data: LPARAM) -> windows::core::BOOL {
    unsafe {
        let sink = &mut *(data.0 as *mut Collector);
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if !GetMonitorInfoW(h, &mut info.monitorInfo).as_bool() {
            return TRUE;
        }
        let r = info.monitorInfo.rcMonitor;
        let mut dpi_x = 96u32;
        let mut dpi_y = 96u32;
        let _ = GetDpiForMonitor(h, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
        let name = String::from_utf16_lossy(
            &info
                .szDevice
                .iter()
                .take_while(|c| **c != 0)
                .copied()
                .collect::<Vec<u16>>(),
        );
        sink.out.push(RawMonitor {
            rect: (r.left, r.top, (r.right - r.left).max(0) as u32, (r.bottom - r.top).max(0) as u32),
            primary: info.monitorInfo.dwFlags & 1 != 0, // MONITORINFOF_PRIMARY
            name,
            dpi: dpi_x.max(1),
        });
    }
    TRUE
}

/// 枚举所有显示器。无桌面会话（Session 0）时返回空。
/// 显示器列表缓存。
///
/// `EnumDisplayMonitors` 本身是微秒级，但回调里逐个 `GetDpiForMonitor` 在
/// per-monitor DPI aware 的进程里会去问系统合成器，实测单次 400–500 ms。
/// 而 `capture()` 每帧都要知道"抓哪块屏"——每帧调一次等于把帧率钉死在 2 fps。
/// 显示器热插拔由 `watch_displays` 那条线程负责（它按秒轮询），这里给 2 秒缓存足够。
static MONITOR_CACHE: std::sync::Mutex<Option<(std::time::Instant, Vec<Display>)>> =
    std::sync::Mutex::new(None);

const MONITOR_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(2);

pub fn monitors() -> Vec<Display> {
    if let Ok(guard) = MONITOR_CACHE.lock() {
        if let Some((at, list)) = guard.as_ref() {
            if at.elapsed() < MONITOR_CACHE_TTL {
                return list.clone();
            }
        }
    }
    let fresh = monitors_uncached();
    if let Ok(mut guard) = MONITOR_CACHE.lock() {
        *guard = Some((std::time::Instant::now(), fresh.clone()));
    }
    fresh
}

/// 绕开缓存直接枚举。热插拔检测与测试用这个。
pub fn monitors_uncached() -> Vec<Display> {
    let mut sink = Collector { out: Vec::new() };
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(collect),
            LPARAM(&mut sink as *mut Collector as isize),
        );
    }
    let mut raws = sink.out;
    // 主屏最前，其余按 (top, left) 排序：虚拟桌面里副屏坐标可为负
    raws.sort_by_key(|m| (!m.primary, m.rect.1, m.rect.0));
    raws.into_iter()
        .enumerate()
        .map(|(i, m)| Display {
            id: (i + 1) as u8,
            x: m.rect.0,
            y: m.rect.1,
            w: m.rect.2,
            h: m.rect.3,
            // DPI 百分比：96 dpi = 100%
            scale: ((m.dpi as u64 * 100) / 96).clamp(100, 500) as u16,
            primary: m.primary,
            name: m.name,
        })
        .collect()
}

/// 主屏；没有主屏时取第一块。
pub fn primary(displays: &[Display]) -> Option<Display> {
    displays
        .iter()
        .find(|d| d.primary)
        .or_else(|| displays.first())
        .cloned()
}

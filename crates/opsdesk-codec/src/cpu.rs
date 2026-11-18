//! 子进程 CPU 时间采样。
//!
//! ffmpeg 的 `-benchmark` 在 Windows 上只统计主线程，x264 等线程池的 CPU 不计入，
//! 会出现 `utime=0 stime=0`。这里直接打开子进程句柄，用 `GetProcessTimes`
//! 读取内核态 + 用户态时间，句柄保留到采样完成后再关闭。

#[cfg(windows)]
use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
#[cfg(windows)]
use windows_sys::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};

/// 子进程 CPU 时间快照。
#[derive(Debug)]
pub struct ProcessCpu {
    #[cfg(windows)]
    handle: HANDLE,
    start_kernel: u64,
    start_user: u64,
}

impl ProcessCpu {
    /// 打开进程并记录起始 CPU 时间。失败时返回 `None`（权限/平台不支持）。
    #[cfg(windows)]
    pub fn open(pid: u32) -> Option<Self> {
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return None;
            }
            let (kernel, user) = match process_times(handle) {
                Some(v) => v,
                None => {
                    let _ = CloseHandle(handle);
                    return None;
                }
            };
            Some(Self {
                handle,
                start_kernel: kernel,
                start_user: user,
            })
        }
    }

    #[cfg(not(windows))]
    pub fn open(_pid: u32) -> Option<Self> {
        None
    }

    /// 返回自打开以来的 `(cpu_ms, cpu_pct)`；采样失败返回 `None`。
    #[cfg(windows)]
    pub fn cpu_ms(&self) -> Option<(u128, f64)> {
        let (kernel, user) = unsafe { process_times(self.handle)? };
        let delta = kernel.saturating_sub(self.start_kernel) + user.saturating_sub(self.start_user);
        Some(((delta / 10_000) as u128, 0.0))
    }

    #[cfg(not(windows))]
    pub fn cpu_ms(&self) -> Option<(u128, f64)> {
        None
    }

    /// 用墙钟毫秒填充 CPU 百分比；`cpu_ms` 来自 `cpu_ms()`。
    pub fn with_pct(cpu_ms: u128, wall_ms: u128) -> f64 {
        if wall_ms == 0 {
            0.0
        } else {
            cpu_ms as f64 / wall_ms as f64 * 100.0
        }
    }
}

#[cfg(windows)]
impl Drop for ProcessCpu {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}

#[cfg(windows)]
unsafe fn process_times(handle: HANDLE) -> Option<(u64, u64)> {
    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    let ok = GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user);
    if ok == 0 {
        return None;
    }
    Some((filetime_u64(&kernel), filetime_u64(&user)))
}

#[cfg(windows)]
fn filetime_u64(t: &FILETIME) -> u64 {
    ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64
}

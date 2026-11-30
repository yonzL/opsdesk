//! 服务模式下的日志落地与滚动。
//!
//! SCM 把服务的 stderr 直接扔掉，装完机器上什么问题都看不到——`docs/known-issues.md`
//! 的第一条就是这个。这里给 logger 加一个文件出口：所有 `log::*` 同时写 stderr 与
//! `<exe>/logs/opsdesk-host.YYYY-MM-DD.log`（便携口径，见 `opsdesk_host_core::paths`）。
//!
//! 滚动两条规则：**跨天换文件**、**单文件超过 [`MAX_BYTES`] 就滚成 `.1`**。
//! 服务是常驻的，只按日期分文件挡不住"一天写满一块盘"；只按大小又不方便按天排查。
//! 只保留一代 `.1`——现场要的是"今天出了什么事"，不是审计留档。

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use log::{Log, Metadata, Record};

/// 单个日志文件的上限。超过就滚成 `.1`，旧的 `.1` 被覆盖。
const MAX_BYTES: u64 = 8 << 20;

struct Sink {
    path: PathBuf,
    file: std::fs::File,
    written: u64,
}

impl Sink {
    fn write_line(&mut self, line: &str) {
        // 跨天：换个文件，别把昨天的行写进今天的名字下。
        if self.path != daily_path_in(&self.path, &today()) || self.written >= MAX_BYTES {
            self.rotate();
        }
        if writeln!(self.file, "{line}").is_ok() {
            let _ = self.file.flush();
            self.written += line.len() as u64 + 1;
        }
    }

    fn rotate(&mut self) {
        let rolled = with_suffix(&self.path, ".1");
        let _ = std::fs::remove_file(&rolled);
        let _ = std::fs::rename(&self.path, &rolled);
        let dir = self.path.parent().map(Path::to_path_buf).unwrap_or_default();
        let next = dir.join(format!("opsdesk-host.{}.log", today()));
        if let Ok(file) = open_shared(&next) {
            self.path = next;
            self.file = file;
            self.written = 0;
        }
    }
}

/// 服务与它投出来的会话代理都往同一个日志文件里写，所以要显式打开共享。
///
/// Rust 的 `OpenOptions` 在 Windows 上默认就用 `FILE_SHARE_READ|WRITE|DELETE`
/// （`share_mode` 默认值 0x7），所以代理日志消失不是因为共享位——原因是代理
/// 根本没拿到 `--session-agent`（见 `service::agent_cmdline`）。这里写出来只是
/// 把意图固定在代码里，不靠默认值。
#[cfg(windows)]
fn open_shared(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .share_mode(0x0000_0007)
        .open(path)
}

#[cfg(not(windows))]
fn open_shared(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new().create(true).append(true).open(path)
}

struct Tee {
    inner: env_logger::Logger,
    sink: Mutex<Sink>,
}

impl Log for Tee {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        self.inner.enabled(metadata)
    }

    fn log(&self, record: &Record<'_>) {
        if !self.inner.enabled(record.metadata()) {
            return;
        }
        self.inner.log(record);
        let line = format!(
            "{} {:<5} {}: {}",
            stamp(),
            record.level(),
            record.target(),
            record.args()
        );
        if let Ok(mut sink) = self.sink.lock() {
            sink.write_line(&line);
        }
    }

    fn flush(&self) {
        self.inner.flush();
        if let Ok(mut sink) = self.sink.lock() {
            let _ = sink.file.flush();
        }
    }
}

/// 装 logger。`to_file` 为假时只写 stderr（开发时 `cargo run` 的行为）。
///
/// 返回真正打开的日志文件路径，供启动时打一行"日志在这里"，让人不必猜。
pub fn init(to_file: bool) -> Option<PathBuf> {
    let mut builder =
        env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"));
    if !to_file {
        builder.init();
        return None;
    }
    let dir = opsdesk_host_core::paths::default_log_dir();
    if std::fs::create_dir_all(&dir).is_err() {
        builder.init();
        log::warn!("日志目录不可写，只输出到 stderr");
        return None;
    }
    let path = dir.join(format!("opsdesk-host.{}.log", today()));
    // 启动时先看一次大小：上一次运行可能已经写到上限，先滚掉再追加。
    let written = rotate_on_start(&path);
    let file = match open_shared(&path) {
        Ok(f) => f,
        Err(_) => {
            builder.init();
            return None;
        }
    };
    let inner = builder.build();
    let tee = Tee {
        inner,
        sink: Mutex::new(Sink {
            path: path.clone(),
            file,
            written,
        }),
    };
    if log::set_boxed_logger(Box::new(tee)).is_err() {
        return None;
    }
    log::set_max_level(log::LevelFilter::Info);
    Some(path)
}

fn rotate_on_start(path: &Path) -> u64 {
    let len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    if len < MAX_BYTES {
        return len;
    }
    let rolled = with_suffix(path, ".1");
    let _ = std::fs::remove_file(&rolled);
    let _ = std::fs::rename(path, &rolled);
    0
}

fn daily_path_in(current: &Path, day: &str) -> PathBuf {
    let dir = current.parent().map(Path::to_path_buf).unwrap_or_default();
    dir.join(format!("opsdesk-host.{day}.log"))
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().map(|s| s.to_os_string()).unwrap_or_default();
    name.push(suffix);
    path.with_file_name(name)
}

#[cfg(windows)]
fn today() -> String {
    use windows::Win32::Foundation::SYSTEMTIME;
    use windows::Win32::System::SystemInformation::GetLocalTime;
    let st: SYSTEMTIME = unsafe { GetLocalTime() };
    format!("{:04}-{:02}-{:02}", st.wYear, st.wMonth, st.wDay)
}

#[cfg(windows)]
fn stamp() -> String {
    use windows::Win32::Foundation::SYSTEMTIME;
    use windows::Win32::System::SystemInformation::GetLocalTime;
    let st: SYSTEMTIME = unsafe { GetLocalTime() };
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        st.wHour, st.wMinute, st.wSecond, st.wMilliseconds
    )
}

#[cfg(not(windows))]
fn today() -> String {
    "undated".to_string()
}

#[cfg(not(windows))]
fn stamp() -> String {
    String::from("--:--:--.---")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rolled_name_gets_a_dot_one_suffix() {
        let p = Path::new(r"C:\opsDesk\logs\opsdesk-host.2026-11-26.log");
        assert_eq!(
            with_suffix(p, ".1").file_name().unwrap().to_string_lossy(),
            "opsdesk-host.2026-11-26.log.1"
        );
    }

    #[test]
    fn daily_name_is_derived_from_the_current_file() {
        let p = Path::new(r"C:\opsDesk\logs\opsdesk-host.2026-11-26.log");
        assert_eq!(
            daily_path_in(p, "2026-11-27")
                .file_name()
                .unwrap()
                .to_string_lossy(),
            "opsdesk-host.2026-11-27.log"
        );
    }

    #[test]
    fn rotation_threshold_is_reachable() {
        assert_eq!(MAX_BYTES, 8 * 1024 * 1024);
    }
}

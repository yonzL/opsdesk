//! 服务模式下的日志落地与滚动。
//!
//! SCM 把服务的 stderr 直接扔掉，装完机器上什么问题都看不到——`docs/known-issues.md`
//! 的第一条就是这个。这里给 logger 加一个文件出口：所有 `log::*` 同时写 stderr 与
//! `<exe>/logs/` 下的文件（便携口径，见 `opsdesk_host_core::paths`）。
//!
//! **一个文件只有一个写者**：
//!
//! - 服务：`opsdesk-host.YYYY-MM-DD.log`，跨天换文件，超过 [`MAX_BYTES`] 滚成 `.1`。
//! - 会话代理：`opsdesk-host.agent.<pid>.log`，不按天切（进程活多久写多久），
//!   只按大小滚。代理重启就是新 pid、新文件，启动时顺手删掉七天前的旧代理日志。
//!
//! 为什么不共用一个文件：多写者下 `rename` 式滚动会让另一个句柄继续写进被改名的
//! `.1`，下一次滚动再把对方的历史删掉。每个写者自己一个文件，滚动就不会跨进程打架。

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use log::{Log, Metadata, Record};

/// 单个日志文件的上限。超过就滚成 `.1`，旧的 `.1` 被覆盖。
const MAX_BYTES: u64 = 8 << 20;

/// 代理日志保留天数（只按文件修改时间删，不读内容）。
const AGENT_LOG_KEEP_DAYS: u64 = 7;

/// 这个进程要把日志落到哪里。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// 开发/前台运行：只写 stderr。
    Console,
    /// SCM 拉起的服务：按天一个文件。
    Service,
    /// 服务投进控制台会话的代理：每个进程一个文件。
    Agent,
}

struct Sink {
    path: PathBuf,
    file: std::fs::File,
    written: u64,
    /// 是否按天换文件。代理日志不按天切，所以为假。
    daily: bool,
}

impl Sink {
    fn write_line(&mut self, line: &str) {
        // 跨天：换个文件，别把昨天的行写进今天的名字下。
        if (self.daily && self.path != daily_path_in(&self.path, &today()))
            || self.written >= MAX_BYTES
        {
            self.rotate();
        }
        // 一整行一次写出：日志里一行被拆成两次 `WriteFile` 时，按行 grep 会漏。
        let mut buf = line.to_string();
        buf.push('\n');
        if self.file.write_all(buf.as_bytes()).is_ok() {
            let _ = self.file.flush();
            self.written += buf.len() as u64;
        }
    }

    fn rotate(&mut self) {
        let rolled = with_suffix(&self.path, ".1");
        let _ = std::fs::remove_file(&rolled);
        let _ = std::fs::rename(&self.path, &rolled);
        let next = if self.daily {
            let dir = self.path.parent().map(Path::to_path_buf).unwrap_or_default();
            dir.join(format!("opsdesk-host.{}.log", today()))
        } else {
            self.path.clone()
        };
        if let Ok(file) = open_shared(&next) {
            self.path = next;
            self.file = file;
            self.written = 0;
        }
    }
}

/// 显式打开读写共享。
///
/// Rust 的 `OpenOptions` 在 Windows 上默认就用 `FILE_SHARE_READ|WRITE|DELETE`
/// （`share_mode` 默认值 0x7）。这里写出来是把意图固定在代码里，不靠默认值：
/// 滚动时另一个进程可能正打开着同一个路径。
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

/// 装 logger。返回真正打开的日志文件路径，供启动时打一行"日志在这里"。
pub fn init(target: Target) -> Option<PathBuf> {
    let mut builder =
        env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"));
    if target == Target::Console {
        builder.init();
        return None;
    }
    let dir = opsdesk_host_core::paths::default_log_dir();
    if std::fs::create_dir_all(&dir).is_err() {
        builder.init();
        log::warn!("日志目录不可写，只输出到 stderr");
        return None;
    }
    let daily = target == Target::Service;
    let path = match target {
        Target::Service => dir.join(format!("opsdesk-host.{}.log", today())),
        Target::Agent => {
            prune_agent_logs(&dir);
            agent_path(&dir, std::process::id())
        }
        Target::Console => unreachable!("Console 在上面已经返回"),
    };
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
            daily,
        }),
    };
    if log::set_boxed_logger(Box::new(tee)).is_err() {
        return None;
    }
    log::set_max_level(log::LevelFilter::Info);
    Some(path)
}

fn agent_path(dir: &Path, pid: u32) -> PathBuf {
    dir.join(format!("opsdesk-host.agent.{pid}.log"))
}

/// 删掉七天前的代理日志（`.log` 与滚出来的 `.log.1`）。
///
/// 代理每次重启都是新 pid、新文件，不清理会一年攒出几千个小文件。
fn prune_agent_logs(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let cutoff = std::time::SystemTime::now()
        .checked_sub(std::time::Duration::from_secs(
            AGENT_LOG_KEEP_DAYS * 24 * 3600,
        ))
        .unwrap_or(std::time::UNIX_EPOCH);
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with("opsdesk-host.agent.") || !name.contains(".log") {
            continue;
        }
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .map(|t| t < cutoff)
            .unwrap_or(false);
        if old {
            let _ = std::fs::remove_file(entry.path());
        }
    }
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

    #[test]
    fn agent_log_gets_its_own_pid_named_file() {
        let dir = Path::new(r"C:\opsDesk\logs");
        let p = agent_path(dir, 4321);
        assert_eq!(
            p.file_name().unwrap().to_string_lossy(),
            "opsdesk-host.agent.4321.log"
        );
        assert_ne!(agent_path(dir, 4321), agent_path(dir, 4322));
    }
}

//! `--apply-upgrade`：把收件目录里的新版本换成现役 exe，然后重启服务。
//!
//! 只用三样东西：`sc.exe`（启停服务，路径写死到 System32，不依赖 PATH）、
//! Toolhelp 快照（按**映像路径**判断服务与代理是否退出、清理残留进程）、
//! 标准文件操作（改名 + 复制）。
//!
//! 刻意不解析 `sc query` 的输出：它在中文 Windows 上打的是"已停止/正在运行"，
//! 上一版 PowerShell 脚本就因为 `find "STOPPED"` 而在中文系统上空等 60 秒。
//! 判活一律走"有没有一个映像路径等于现役 exe 的进程"，与语言无关。
//!
//! 为什么不让脚本干这件事（`docs/design/decisions.md` §7.5）：脚本路径要经过
//! `cmd → powershell → ps1` 三层别人的程序，任何一层被 PATH、执行策略或组策略
//! 挡住都是静默失败；而被控端上唯一确定能跑起来的程序就是它自己。

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, SYSTEMTIME};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, TerminateProcess, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
};

/// 成功时写进日志的标记。兜底用的 bat 只认这两行（纯 ASCII，不受代码页影响）。
pub const MARK_OK: &str = "UPGRADE OK";
pub const MARK_FAILED: &str = "UPGRADE FAILED";

pub struct Spec {
    /// 要被替换的现役 exe（服务与代理都跑它）。
    pub dest: PathBuf,
    pub log: PathBuf,
    pub service: String,
    /// 起服务之后等它变活的上限。
    pub wait_seconds: u64,
}

/// 跑完整个升级，返回进程退出码（0 成功，1 失败）。
pub fn run(spec: &Spec) -> i32 {
    let mut log = Log::open(&spec.log);
    let me = match std::env::current_exe() {
        Ok(p) => p,
        Err(err) => {
            log.line(&format!("取不到自己的路径：{err}"));
            log.line(MARK_FAILED);
            return 1;
        }
    };
    log.line("=== 开始升级 ===");
    log.line(&format!("新版本: {}", me.display()));
    log.line(&format!("目标  : {}", spec.dest.display()));

    if same_file(&me, &spec.dest) {
        log.line("新版本与现役是同一个文件，拒绝自我覆盖");
        log.line(MARK_FAILED);
        return 1;
    }
    if !me.is_file() || !spec.dest.is_file() {
        log.line("新版本或现役文件不存在，放弃");
        log.line(MARK_FAILED);
        return 1;
    }

    let target = match normalize(&spec.dest) {
        Some(p) => p,
        None => {
            log.line("现役 exe 的路径无法规范化，放弃");
            log.line(MARK_FAILED);
            return 1;
        }
    };

    // 1) 停服务并等它真的退出（服务与代理都跑现役 exe，所以都算）。
    log.line(&format!("停止服务 {}", spec.service));
    let _ = sc(&["stop", &spec.service]);
    if !wait_no_image(&target, Duration::from_secs(20)) {
        let killed = kill_image(&target);
        log.line(&format!("等了 20 秒还有进程，强杀 {killed} 个"));
        if !wait_no_image(&target, Duration::from_secs(10)) {
            log.line("进程杀不掉，放弃");
            log.line(MARK_FAILED);
            return 1;
        }
    }
    log.line("现役进程已全部退出");

    // 2) 换文件。现役先改名成 .old，再把新版本复制过去。
    let old = with_suffix(&spec.dest, ".old");
    let replace = replace_files(&me, &spec.dest, &old);
    if let Err(err) = replace {
        log.line(&format!("替换失败：{err}"));
        log.line(MARK_FAILED);
        return 1;
    }
    log.line("已覆盖新版本");

    // 3) 起服务并判活。
    log.line(&format!("启动服务 {}", spec.service));
    if start_and_wait(&spec.service, &target, spec.wait_seconds, &mut log) {
        log.line(MARK_OK);
        cleanup_entry(&mut log, &me);
        return 0;
    }

    // 4) 回滚：停掉可能半死的服务，把 .old 换回来，再起一次。
    log.line("新版本没起来，回滚");
    let _ = sc(&["stop", &spec.service]);
    let _ = wait_no_image(&target, Duration::from_secs(5));
    let _ = kill_image(&target);
    let mut restored = false;
    if old.is_file() {
        let _ = std::fs::remove_file(&spec.dest);
        if std::fs::rename(&old, &spec.dest).is_ok() {
            restored = true;
            log.line("已换回旧版本");
        }
    }
    if !restored {
        log.line("没有 .old 可回退");
    }

    // 坏包改名隔离，免得下一轮又试同一份。
    let rejected = me.with_file_name("rejected-opsdesk-host.exe");
    let _ = std::fs::remove_file(&rejected);
    let _ = std::fs::rename(&me, &rejected);

    // 服务刚失败过，SCM 有自己的退避；多试几次再认输。
    for _ in 0..3 {
        let _ = sc(&["start", &spec.service]);
        if wait_image(&target, Duration::from_secs(3)) {
            break;
        }
    }
    cleanup_entry(&mut log, &me);
    log.line(MARK_FAILED);
    1
}

/// 成功后把入口撤掉：否则 host 每次重启都会再发现一次，日志里刷一串空转。
fn cleanup_entry(log: &mut Log, me: &Path) {
    let dir = match me.parent() {
        Some(d) => d.to_path_buf(),
        None => return,
    };
    // 收件目录里的那份新版本已经装到 dest 了。留着它会让两秒一次的探测反复
    // 认领同一个包，把整台机器拖进"每半分钟自我升级一次"的循环。
    for name in [
        "upgrade.bat",
        "upgrade.ps1",
        "opsdesk-host.exe",
        "opsdesk-host.pending.exe",
        ".approved",
    ] {
        let p = dir.join(name);
        if p.is_file() && std::fs::remove_file(&p).is_ok() {
            log.line(&format!("已删除 {name}"));
        }
    }
}

fn replace_files(me: &Path, dest: &Path, old: &Path) -> std::io::Result<()> {
    let _ = std::fs::remove_file(old);
    std::fs::rename(dest, old)?;
    match std::fs::copy(me, dest) {
        Ok(_) => Ok(()),
        Err(err) => {
            // 复制失败要尽量把现役还回去，否则这台机器就再没有可执行的 host 了。
            let _ = std::fs::remove_file(dest);
            let _ = std::fs::rename(old, dest);
            Err(err)
        }
    }
}

fn start_and_wait(service: &str, target: &Path, wait_seconds: u64, log: &mut Log) -> bool {
    for attempt in 0..3 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_secs(3));
        }
        if sc(&["start", service]).is_err() {
            log.line("sc start 调用失败，重试");
            continue;
        }
        if wait_image(target, Duration::from_secs(wait_seconds)) {
            return true;
        }
        log.line(&format!("第 {} 次启动后 {wait_seconds} 秒内没看到现役进程", attempt + 1));
    }
    false
}

fn sc(args: &[&str]) -> std::io::Result<()> {
    // 写死路径：服务环境里的 PATH 可能被裁剪（这正是上一版脚本的失效点之一）。
    let exe = format!(
        "{}\\System32\\sc.exe",
        std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string())
    );
    let status = std::process::Command::new(exe)
        .args(args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!("sc {args:?} 退出码 {:?}", status.code())))
    }
}

fn wait_no_image(target: &Path, timeout: Duration) -> bool {
    wait_until(timeout, || pids_with_image(target).is_empty())
}

fn wait_image(target: &Path, timeout: Duration) -> bool {
    wait_until(timeout, || !pids_with_image(target).is_empty())
}

fn wait_until(timeout: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if done() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn kill_image(target: &Path) -> usize {
    let mut killed = 0;
    for pid in pids_with_image(target) {
        unsafe {
            if let Ok(handle) = OpenProcess(PROCESS_TERMINATE, false, pid) {
                if TerminateProcess(handle, 1).is_ok() {
                    killed += 1;
                }
                let _ = CloseHandle(handle);
            }
        }
    }
    killed
}

/// 返回所有"映像路径等于 target"的进程号。
///
/// 按路径而不是按进程名：新版本自己也叫 `opsdesk-host.exe`（在收件目录里），
/// 按名字杀会把这个正在干活的进程一起带走。
fn pids_with_image(target: &Path) -> Vec<u32> {
    let mut out = Vec::new();
    unsafe {
        let snap = match CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) {
            Ok(h) => h,
            Err(_) => return out,
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut ok = Process32FirstW(snap, &mut entry).is_ok();
        while ok {
            let pid = entry.th32ProcessID;
            if pid != 0 && pid != std::process::id() {
                if let Some(path) = image_path(pid) {
                    if let Some(normalized) = normalize(&path) {
                        if path_eq(&normalized, target) {
                            out.push(pid);
                        }
                    }
                }
            }
            ok = Process32NextW(snap, &mut entry).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    out
}

fn image_path(pid: u32) -> Option<PathBuf> {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let res = QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(handle);
        res.ok()?;
        Some(PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
    }
}

fn normalize(path: &Path) -> Option<PathBuf> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(path)
    };
    Some(abs)
}

fn path_eq(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy())
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => path_eq(&x, &y),
        _ => path_eq(a, b),
    }
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().map(|s| s.to_os_string()).unwrap_or_default();
    name.push(suffix);
    path.with_file_name(name)
}

/// 日志：同时写 stderr（手工跑时能看）与文件（服务模式下唯一留痕）。
struct Log {
    file: Option<std::fs::File>,
}

impl Log {
    fn open(path: &Path) -> Self {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .ok();
        Log { file }
    }

    fn line(&mut self, msg: &str) {
        let text = format!("{} {msg}", stamp());
        eprintln!("{text}");
        if let Some(file) = self.file.as_mut() {
            let _ = writeln!(file, "{text}");
            let _ = file.flush();
        }
    }
}

fn stamp() -> String {
    let st: SYSTEMTIME = unsafe { GetLocalTime() };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
    )
}

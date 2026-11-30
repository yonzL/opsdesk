//! Windows 服务外壳（Session 0）。
//!
//! 为什么需要它：被控端必须能在**没人登录**的工控机上工作，而且要在用户登录后
//! 仍能抓屏/注入。这两件事只有服务能做——
//!
//! - 服务由 SCM 拉起，跑在 Session 0，不随用户登录/注销起落；
//! - 但它自己没有桌面：`BitBlt`/`SendInput` 在 Session 0 会失败（实测
//!   `The handle is invalid`）。所以真正的抓屏/注入要在**活动控制台会话**里跑，
//!   由服务用 `WTSQueryUserToken` + `CreateProcessAsUser` 拉一个代理进程进去。
//!
//! 本文件只做外壳：注册服务、报告状态、把活交给传进来的闭包。代理投递
//! （`CreateProcessAsUser`）在 `spawn_session_agent`，由调用方按需调。

#![cfg(windows)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::core::{w, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::Services::*;

/// 服务停止请求。工作线程轮询它。
static STOP: AtomicBool = AtomicBool::new(false);
/// 工作线程把 panic/错误信息留在这里，`service_main` 退出前读。
static FAILURE: OnceLock<Mutex<Option<String>>> = OnceLock::new();

/// 工作体：服务启动后在一个独立线程里跑。返回即视为"服务该停了"。
pub type Body = Box<dyn FnOnce() + Send>;

static BODY: OnceLock<Mutex<Option<Body>>> = OnceLock::new();

fn failure_slot() -> &'static Mutex<Option<String>> {
    FAILURE.get_or_init(|| Mutex::new(None))
}

fn body_slot() -> &'static Mutex<Option<Body>> {
    BODY.get_or_init(|| Mutex::new(None))
}

/// 是否收到了停止请求。工作循环应周期性检查它。
pub fn stop_requested() -> bool {
    STOP.load(Ordering::SeqCst)
}

unsafe extern "system" fn ctl_handler(
    control: u32,
    _event_type: u32,
    _event_data: *mut c_void,
    _context: *mut c_void,
) -> u32 {
    // STOP / SHUTDOWN 都当成"尽快退出"。返回 0 表示已处理。
    if control == SERVICE_CONTROL_STOP || control == SERVICE_CONTROL_SHUTDOWN {
        STOP.store(true, Ordering::SeqCst);
    }
    0
}

unsafe extern "system" fn service_main(_argc: u32, _argv: *mut PWSTR) {
    let handle = RegisterServiceCtrlHandlerExW(w!("opsdesk-host"), Some(ctl_handler), None)
        .unwrap_or_default();
    if handle.is_invalid() {
        return;
    }

    let mut status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: SERVICE_START_PENDING,
        dwControlsAccepted: 0,
        dwWin32ExitCode: 0,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: 1,
        dwWaitHint: 10_000,
    };
    let _ = SetServiceStatus(handle, &status);

    let body = body_slot().lock().ok().and_then(|mut g| g.take());
    let Some(body) = body else {
        status.dwCurrentState = SERVICE_STOPPED;
        status.dwWin32ExitCode = 1064; // ERROR_EXCEPTION_IN_SERVICE
        let _ = SetServiceStatus(handle, &status);
        return;
    };

    status.dwCurrentState = SERVICE_RUNNING;
    status.dwControlsAccepted = SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN;
    status.dwCheckPoint = 0;
    status.dwWaitHint = 0;
    let _ = SetServiceStatus(handle, &status);

    // 工作体在独立线程里跑，`service_main` 自己只等停止信号。
    let worker = std::thread::Builder::new()
        .name("opsdesk-service".into())
        .spawn(body);
    let worker = match worker {
        Ok(w) => w,
        Err(e) => {
            *failure_slot().lock().unwrap() = Some(format!("起工作线程失败：{e}"));
            status.dwCurrentState = SERVICE_STOPPED;
            status.dwWin32ExitCode = 1064;
            let _ = SetServiceStatus(handle, &status);
            return;
        }
    };

    // 等停止请求，或者工作线程自己返回（比如绑端口失败）。
    loop {
        if STOP.load(Ordering::SeqCst) || worker.is_finished() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }

    STOP.store(true, Ordering::SeqCst);
    let _ = worker.join();

    status.dwCurrentState = SERVICE_STOPPED;
    status.dwControlsAccepted = 0;
    status.dwWin32ExitCode = 0;
    let _ = SetServiceStatus(handle, &status);
}

/// 交给 SCM 的服务入口。**必须在主线程调**，它会阻塞到服务停止。
///
/// `body` 在服务进入 RUNNING 后于独立线程执行；它应周期检查 [`stop_requested`]。
pub fn run(body: Body) -> anyhow::Result<()> {
    *body_slot().lock().unwrap() = Some(body);

    // SCM 传进来的名字由 SCM 自己给，这里只用它做 dispatcher 表的键。
    let mut name: Vec<u16> = "opsdesk-host\0".encode_utf16().collect();
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: PWSTR(name.as_mut_ptr()),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW {
            lpServiceName: PWSTR::null(),
            lpServiceProc: None,
        },
    ];

    let ok = unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) };
    if let Err(e) = ok {
        let hint = failure_slot()
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .unwrap_or_else(|| "（无更多信息）".into());
        return Err(anyhow::anyhow!(
            "StartServiceCtrlDispatcherW 失败：{e}（{hint}）。这个参数只能由 SCM 启动时用",
        ));
    }
    Ok(())
}

/// 打印安装/卸载需要的命令。
///
/// 不直接调 `CreateServiceW`：安装要走安装器（有提权上下文），而且运维需要
/// 看得见"到底装了什么路径、什么账号"。命令行给出来，复制就能用。
pub fn install_hint(exe_path: &str, state_dir: &str, extra_args: &str) -> String {
    format!(
        "sc.exe create opsdesk-host binPath= \"\\\"{exe_path}\\\" --service{extra_args}\" \
         start= auto obj= LocalSystem DisplayName= \"opsDesk 被控端\"\n\
         sc.exe description opsdesk-host \"opsDesk 被控端：接受控制端连接，抓屏/输入/文件\"\n\
         sc.exe failure opsdesk-host reset= 86400 actions= restart/5000/restart/10000/restart/30000\n\
         sc.exe start opsdesk-host\n\
         （状态目录 {state_dir} 由服务在 LocalSystem 下创建，卸载时保留）"
    )
}

pub fn uninstall_hint() -> String {
    "sc.exe stop opsdesk-host\nsc.exe delete opsdesk-host".to_string()
}

/// 把会话代理拉进活动控制台会话（Session 1），返回代理进程 PID。
///
/// 为什么需要这一步：服务跑在 Session 0，那里没有桌面，`BitBlt`/`SendInput`
/// 全部拿不到东西（`The handle is invalid`）。桌面只能由"该会话里的进程"访问，
/// 所以要拿会话用户的令牌 `CreateProcessAsUserW` 起一个代理。
///
/// 前提：本进程必须是 LocalSystem（或至少持有 `SeTcbPrivilege`），否则
/// `WTSQueryUserToken` 会报 `1314`（`ERROR_PRIVILEGE_NOT_HELD`）。普通用户下
/// 调用它必定失败——这正好可以当负向验证。
#[cfg(windows)]
pub fn spawn_session_agent(exe: &std::path::Path, extra_args: &[String]) -> Result<u32, String> {
    use windows::core::PWSTR;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{
        DuplicateTokenEx, SecurityImpersonation, SetTokenInformation, TokenPrimary,
        TokenSessionId, TOKEN_ALL_ACCESS, TOKEN_DUPLICATE, TOKEN_QUERY,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    use windows::Win32::System::Environment::CreateEnvironmentBlock;
    use windows::Win32::System::RemoteDesktop::{
        WTSGetActiveConsoleSessionId, WTSQueryUserToken,
    };
    use windows::Win32::System::Threading::{
        CreateProcessAsUserW, CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, PROCESS_INFORMATION,
        STARTUPINFOW,
    };

    let session = unsafe { WTSGetActiveConsoleSessionId() };
    if session == u32::MAX {
        return Err("没有活动的控制台会话（机器已注销？）".into());
    }

    // 1) 令牌。两条路：
    //
    //    a) 有人登录：拿会话用户的令牌（用户级权限，能看到该用户的桌面）；
    //    b) 没人登录（停在登录界面）：`WTSQueryUserToken` 会失败。这时复制**自己的
    //       SYSTEM 令牌**、把 `TokenSessionId` 改成活动控制台会话，同样能
    //       `CreateProcessAsUser` 进 Session 1 —— 代理以 SYSTEM 身份跑，才能挂到
    //       `Winlogon` 桌面抓登录界面、把键盘事件送进去。上游 RustDesk / TightVNC /
    //       UltraVNC 的服务模式都是这条路。
    //
    //    两种令牌拿到后都复制成主令牌才能 `CreateProcessAsUser`。
    let mut primary = HANDLE::default();
    let mut impersonation = HANDLE::default();
    // 优先用服务自身的 SYSTEM 令牌（会话号改成活动控制台会话）。代理必须以 SYSTEM
    // 跑在会话里，`OpenInputDesktop` 才打得开 `Winlogon` —— 锁屏、登录界面、UAC
    // 都在那个桌面上。用会话用户的令牌时看不到安全桌面：锁屏后会抓到被遮住的
    // `Default` 桌面（实测返回三屏拼接的 1920×480，而不是 1024×768 的锁屏界面），
    // 等于把锁屏后的桌面内容泄露给控制端。
    //
    // 只有拿不到 SYSTEM 令牌（服务不是 LocalSystem）时才退回会话用户令牌。
    let system_token = unsafe {
        let mut self_token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut self_token)
            .map_err(|e| format!("OpenProcessToken 失败：{e}（服务需以 LocalSystem 运行）"))?;
        let dup = DuplicateTokenEx(
            self_token,
            TOKEN_ALL_ACCESS,
            None,
            SecurityImpersonation,
            TokenPrimary,
            &mut primary,
        );
        let _ = CloseHandle(self_token);
        dup.map_err(|e| format!("DuplicateTokenEx(SYSTEM) 失败：{e}"))
    };
    let mut used_system = system_token.is_ok();
    if let Err(e) = &system_token {
        log::warn!("拿不到 SYSTEM 令牌（{e}），退回会话用户令牌：锁屏与登录界面将不可见");
        let queried = unsafe { WTSQueryUserToken(session, &mut impersonation) };
        queried.map_err(|err| format!("WTSQueryUserToken 也失败：{err:?}"))?;
        let dup = unsafe {
            DuplicateTokenEx(
                impersonation,
                TOKEN_ALL_ACCESS,
                None,
                SecurityImpersonation,
                TokenPrimary,
                &mut primary,
            )
        };
        unsafe {
            let _ = CloseHandle(impersonation);
        }
        dup.map_err(|e| format!("DuplicateTokenEx 失败：{e}"))?;
        used_system = false;
    }
    // 关键一步：把令牌的会话号改成活动控制台会话，否则进程仍落在 Session 0。
    {
        let mut info: u32 = session;
        unsafe {
            SetTokenInformation(
                primary,
                TokenSessionId,
                &mut info as *mut u32 as *mut core::ffi::c_void,
                core::mem::size_of::<u32>() as u32,
            )
            .map_err(|e| format!("SetTokenInformation(TokenSessionId={session}) 失败：{e}"))?;
        }
    }

    // 2) 环境块要按用户身份建，否则代理读不到 %USERPROFILE% 之类。
    let mut env: *mut core::ffi::c_void = core::ptr::null_mut();
    let env_ok = unsafe { CreateEnvironmentBlock(&mut env, Some(primary), false) }.is_ok();

    // 3) 命令行：exe + `--session-agent` + 调用方给的参数。
    let mut cmdline = agent_cmdline(exe, extra_args);

    // 4) 桌面必须是 `winsta0\default`，否则进程起来了但看不到那个屏幕。
    let mut desktop: Vec<u16> = "winsta0\\default\0".encode_utf16().collect();
    let mut si = STARTUPINFOW {
        cb: core::mem::size_of::<STARTUPINFOW>() as u32,
        lpDesktop: PWSTR(desktop.as_mut_ptr()),
        ..Default::default()
    };
    let mut pi = PROCESS_INFORMATION::default();

    let mut flags = CREATE_UNICODE_ENVIRONMENT | CREATE_NO_WINDOW;
    if !env_ok {
        flags = CREATE_NO_WINDOW;
    }

    let created = unsafe {
        CreateProcessAsUserW(
            Some(primary),
            None,
            Some(PWSTR(cmdline.as_mut_ptr())),
            None,
            None,
            false,
            flags,
            if env_ok { Some(env) } else { None },
            None,
            &si,
            &mut pi,
        )
    };
    unsafe {
        let _ = CloseHandle(primary);
        if env_ok && !env.is_null() {
            use windows::Win32::System::Environment::DestroyEnvironmentBlock;
            let _ = DestroyEnvironmentBlock(env);
        }
    }
    created.map_err(|e| format!("CreateProcessAsUserW 失败：{e}"))?;

    let pid = pi.dwProcessId;
    unsafe {
        let _ = CloseHandle(pi.hThread);
        let _ = CloseHandle(pi.hProcess);
    }
    let _ = TOKEN_DUPLICATE;
    let _ = TOKEN_QUERY;
    log::info!(
        "会话代理已投递到 session {session}，pid={pid}（令牌：{}）",
        if used_system { "SYSTEM" } else { "登录用户" }
    );
    Ok(pid)
}

/// 服务进程本身不监听端口。
///
/// 原因：服务跑在 Session 0，没有交互桌面，`BitBlt` / `SendInput` 在那里必然失败
/// （`crates/opsdesk-host/src/win/capture.rs` 会返回 `NoDesktop`）。所以服务只做两件事：
///
/// 1. 用 `spawn_session_agent` 把 host 拉进活动控制台会话（Session 1），让代理持有 QUIC 连接；
/// 2. 盯着代理，退出了就重启；收到 `sc stop` 就把代理带走。
/// 当前控制台会话号。守护循环每轮比一次，换会话就重投代理。
fn console_session_id() -> u32 {
    unsafe {
        let id = windows::Win32::System::RemoteDesktop::WTSGetActiveConsoleSessionId();
        if id == 0xFFFF_FFFF { 0 } else { id }
    }
}

pub fn run_agent_supervisor(
    exe: &std::path::Path,
    args: &[String],
    inbox: &std::path::Path,
) -> anyhow::Result<()> {
    let exe = exe.to_path_buf();
    let args: Vec<String> = args.to_vec();
    let inbox = inbox.to_path_buf();
    run(Box::new(move || {
        let mut current: Option<u32> = None;
        // 代理所在的会话，与"当前控制台会话"分开记：控制台一换（注销、tsdiscon、
        // 换人登录），旧代理就落在一个没人看的幽灵会话里，必须把它换掉。
        let mut current_session: Option<u32> = None;
        let mut next_upgrade_scan = std::time::Instant::now()
            + std::time::Duration::from_secs(2);
        loop {
            if stop_requested() {
                break;
            }
            // 升级包探测放在服务里，而不是只放在代理里：代理要有人登录桌面才起得
            // 来，而换版本不能等有人登录。服务发现新版本、拉起它、自己退出；新版本
            // 以 `--apply-upgrade` 停服务、换 exe、起服务、判活，失败自己回滚。
            if std::time::Instant::now() >= next_upgrade_scan {
                next_upgrade_scan = std::time::Instant::now()
                    + std::time::Duration::from_secs(2);
                if let Some(new_exe) = opsdesk_service::runtime::find_upgrade(&inbox) {
                    log::warn!("收件目录里有升级包，拉起 {} 并退出", new_exe.display());
                    crate::launch_apply_upgrade(&new_exe);
                    std::process::exit(0);
                }
            }
            // 控制台会话换了就把旧代理收掉，让它在新会话里重起。
            let console = console_session_id();
            if let Some(old) = current_session {
                if old != console && current.is_some() {
                    if let Some(pid) = current.take() {
                        log::warn!(
                            "控制台会话从 {old} 换到 {console}，停掉旧代理 pid={pid} 并重投"
                        );
                        terminate(pid);
                    }
                    current_session = None;
                }
            }
            // 代理挂了（或第一次进来）就拉一个。
            let alive = current.map(|pid| is_alive(pid)).unwrap_or(false);
            if !alive {
                if let Some(pid) = current.take() {
                    log::warn!("会话代理 pid={pid} 已退出，重新拉起");
                }
                match spawn_session_agent(&exe, &args) {
                    Ok(pid) => {
                        log::info!("会话代理已启动 pid={pid}");
                        current = Some(pid);
                        current_session = Some(console);
                    }
                    Err(e) => {
                        log::warn!("拉起会话代理失败：{e}（5 秒后重试）");
                    }
                }
            }
            // 5 秒巡检一次，同时给 `sc stop` 留出 ~100 ms 的响应窗口。
            for _ in 0..50 {
                if stop_requested() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
        if let Some(pid) = current {
            log::info!("服务停止，结束会话代理 pid={pid}");
            terminate(pid);
        }
    }))
}

/// 代理进程是否还活着（`WaitForSingleObject(0)` 返回 `WAIT_TIMEOUT` 即为活）。
pub fn is_alive(pid: u32) -> bool {
    use windows::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
    use windows::Win32::System::Threading::{
        OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE,
    };
    unsafe {
        match OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            Ok(handle) => {
                let r = WaitForSingleObject(handle, 0);
                let _ = CloseHandle(handle);
                r == WAIT_TIMEOUT
            }
            Err(_) => false,
        }
    }
}

/// 结束代理进程。
pub fn terminate(pid: u32) {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};
    unsafe {
        if let Ok(handle) = OpenProcess(PROCESS_TERMINATE, false, pid) {
            let _ = TerminateProcess(handle, 1);
            let _ = CloseHandle(handle);
        }
    }
}

/// 会话代理的命令行：`"exe" --session-agent <extra…>`，逐项加引号，以 NUL 结尾。
///
/// `--session-agent` 必须在这里补上：服务自己带的是 `--service`，而代理进程要靠
/// 这个开关才知道"我也要落文件日志"（`main.rs` 的 `logfile::init(service || session_agent)`）。
/// 少了它，代理的每一行 `log::*` 都进 SCM 丢掉的 stderr —— `known-issues` 第 7 条。
fn agent_cmdline(exe: &std::path::Path, extra_args: &[String]) -> Vec<u16> {
    let mut cmdline: Vec<u16> = Vec::new();
    cmdline.push(b'"' as u16);
    cmdline.extend(exe.to_string_lossy().encode_utf16());
    cmdline.push(b'"' as u16);
    cmdline.push(b' ' as u16);
    cmdline.extend("--session-agent".encode_utf16());
    for arg in extra_args {
        cmdline.push(b' ' as u16);
        cmdline.push(b'"' as u16);
        cmdline.extend(arg.encode_utf16());
        cmdline.push(b'"' as u16);
    }
    cmdline.push(0);
    cmdline
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_cmdline_carries_the_session_agent_flag() {
        let exe = std::path::Path::new(r"C:\opsDesk\opsdesk-host.exe");
        let extra = vec![
            "--bind".to_string(),
            "0.0.0.0".to_string(),
            "--inbox".to_string(),
            r"C:\opsDesk\inbox".to_string(),
        ];
        let wide = agent_cmdline(exe, &extra);
        assert_eq!(*wide.last().unwrap(), 0, "命令行必须以 NUL 结尾");
        let text = String::from_utf16_lossy(&wide[..wide.len() - 1]);
        assert_eq!(
            text,
            r#""C:\opsDesk\opsdesk-host.exe" --session-agent "--bind" "0.0.0.0" "--inbox" "C:\opsDesk\inbox""#,
            "代理命令行必须带 --session-agent，且调用方参数原样保留"
        );
    }

    #[test]
    fn agent_cmdline_without_extra_args_still_has_the_flag() {
        let wide = agent_cmdline(std::path::Path::new("host.exe"), &[]);
        let text = String::from_utf16_lossy(&wide[..wide.len() - 1]);
        assert_eq!(text, "\"host.exe\" --session-agent");
    }
}

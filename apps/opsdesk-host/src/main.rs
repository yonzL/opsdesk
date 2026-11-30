//! opsDesk 被控端（host）。
//!
//! 职责只有三件：**监听端口、裁决角色、把连接交给服务运行时**。
//! 会话里发生的一切（抓屏、注入、文件、剪贴板）都在 `opsdesk-service::runtime`，
//! 系统调用在 `opsdesk-host`，本程序不碰其中任何一件。

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;

use opsdesk_host_app::{bind_with_state, serve_conn, Roles, DEFAULT_PORT};
use opsdesk_identity::KeyPair;

#[cfg(windows)]
mod apply_upgrade;
mod logfile;
#[cfg(windows)]
mod service;

/// 默认收件目录（部署文档里写死的那一个）。
const DEFAULT_INBOX: &str = r"C:\opsDesk\inbox";

fn main() -> anyhow::Result<()> {
    let args = Args::parse(std::env::args().skip(1))?;

    // 服务与代理的 stderr 都被 SCM 丢掉，装完机器上什么都看不到。服务写
    // `logs\opsdesk-host.<日期>.log`，代理写 `logs\opsdesk-host.agent.<pid>.log`
    // （一个文件一个写者，滚动不会跨进程打架）；手工跑时仍只走 stderr。
    let log_target = if args.service {
        logfile::Target::Service
    } else if args.session_agent {
        logfile::Target::Agent
    } else {
        logfile::Target::Console
    };
    let logged = logfile::init(log_target);
    if let Some(path) = logged.as_ref() {
        log::info!("进程 {} 开始写入 {}", std::process::id(), path.display());
    }

    // DPI 必须在创建任何窗口/抓屏之前声明，否则系统按 96 DPI 报逻辑尺寸，
    // 抓到的位图也只有逻辑像素（本机 2560×1600 会变成 1707×1067）。
    #[cfg(windows)]
    {
        let ok = opsdesk_host_core::win::dpi::ensure_per_monitor_v2();
        log::info!("per-monitor v2 dpi: {ok}");
    }

    let state_dir = args.state_dir();

    // 诊断模式：把自己当客户端连一台被控端，打印握手与画面统计。
    // 跨机验证时用它——GUI 客户端要交互式桌面，命令行探针只要能连就行。
    if let Some(target) = args.probe.clone() {
        return probe_cli(
            &target,
            args.probe_seconds,
            args.key.as_deref(),
            &state_dir,
            args.probe_monitor,
        );
    }
    // 安装脚本用：把包里的默认公钥与主机身份公钥按指纹合并进授权文件。
    if let Some(file) = args.authorize.clone() {
        let (removed, added) =
            opsdesk_host_app::merge_authorized(&file, &args.authorize_add, &args.authorize_drop)
            .map_err(|e| anyhow::anyhow!("写授权文件失败: {e}"))?;
        println!(
            "{}：替换 {} 行、写入 {} 行",
            file.display(),
            removed,
            added
        );
        return Ok(());
    }

    // 安装脚本用：给控制端/监视端生成一把角色密钥，指纹直接拿去配 `--control` / `--monitor`。
    // 已经存在就原样读回，重复安装不会换掉控制端的身份。
    if let Some(path) = args.gen_role.clone() {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let (role, created) = KeyPair::load_or_create(&path).map_err(anyhow::Error::msg)?;
        // 顺手写一份公钥，装站点的人把它粘进被控端的授权文件就算完成授权：
        // `keys\control_authorized_keys` 或 `keys\monitor_authorized_keys`（按角色选一个）。
        let comment = args
            .role_comment
            .clone()
            .unwrap_or_else(|| "opsdesk-host@installer".to_string());
        let pub_path = role
            .save_pair(&path, &comment)
            .map_err(|e| anyhow::anyhow!("写公钥失败: {e}"))?;
        println!("{}", role.fingerprint());
        eprintln!(
            "role key {}: {}（公钥 {}）",
            if created { "已生成" } else { "已存在" },
            path.display(),
            pub_path.display()
        );
        return Ok(());
    }

    // 自升级：把自己让开，把收件目录里的新版本换上去。放在 bind 端口、读身份
    // 密钥之前——升级窗口里这台机器除了换文件什么都不该做。
    if args.apply_upgrade {
        #[cfg(windows)]
        {
            let dest = args
                .upgrade_dest
                .clone()
                .ok_or_else(|| anyhow::anyhow!("--apply-upgrade 需要 --dest <现役 exe>"))?;
            let log = args
                .upgrade_log
                .clone()
                .unwrap_or_else(|| dest.with_file_name("upgrade.log"));
            let spec = apply_upgrade::Spec {
                dest,
                log,
                service: args
                    .upgrade_service
                    .clone()
                    .unwrap_or_else(|| "opsdesk-host".to_string()),
                wait_seconds: args.upgrade_wait.max(5),
            };
            std::process::exit(apply_upgrade::run(&spec));
        }
        #[cfg(not(windows))]
        anyhow::bail!("--apply-upgrade 只在 Windows 上可用");
    }

    std::fs::create_dir_all(&state_dir)?;
    std::fs::create_dir_all(&args.inbox)?;

    // 被控端身份密钥：控制端按指纹把它绑成控制/监视角色，所以必须持久化。
    let key_path = state_dir.join("host.key");
    let (key, created) = KeyPair::load_or_create(&key_path).map_err(anyhow::Error::msg)?;
    if created {
        log::warn!("generated a new host key at {}", key_path.display());
    }

    let mut roles = Roles {
        control: args.control.clone(),
        monitor: args.monitor.clone(),
    };
    // 两个用户的授权：命令行（装机时写死的）加上 authorized_keys（运维之后加的）
    let keys_dir = opsdesk_host_core::paths::exe_dir().join("keys");
    let auth_control = opsdesk_host_app::read_authorized(&keys_dir, "control");
    let auth_monitor = opsdesk_host_app::read_authorized(&keys_dir, "monitor");
    if !auth_control.is_empty() || !auth_monitor.is_empty() {
        log::info!(
            "authorized_keys：control {} 把、monitor {} 把",
            auth_control.len(),
            auth_monitor.len()
        );
    }
    roles.absorb(auth_control, auth_monitor);
    if let Some(fp) = roles.overlaps() {
        anyhow::bail!("指纹 {fp} 同时被绑成控制与监视；两把公钥必须不同（K1）");
    }

    let addr = SocketAddr::new(args.bind, args.port);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;

    // quinn 的 `Endpoint::server` 要在 tokio 上下文里建。
    // 证书从 state 目录读，没有就生成一次并落盘——重启不能换证书，
    // 否则客户端 TOFU 会认成"另一台机器"。
    let bound = rt.block_on(async { bind_with_state(addr, &state_dir) })?;
    let display_fp = bound.host_fp.clone();

    println!("opsDesk host {}", env!("CARGO_PKG_VERSION"));
    println!("  listening : udp {addr}");
    println!("  host key  : {}", key.fingerprint());
    println!("  host cert : {display_fp}   (客户端首次连接时核对这一行)");
    // 给安装脚本用的一行机器可读输出：没有空格、没有括号、没有中文。
    println!("hostcert={display_fp}");
    println!("  inbox     : {}", args.inbox.display());
    println!("  state     : {}", state_dir.display());
    if !roles.control.is_empty() {
        println!("  control   : {}", roles.control.join(", "));
    }
    if !roles.monitor.is_empty() {
        println!("  monitor   : {}", roles.monitor.join(", "));
    }

    if args.install_hint {
        // canonicalize 会带 `\\?\` 扩展前缀，sc.exe 不认，剥掉。
        let exe = std::env::current_exe()?.canonicalize()?;
        let exe_path = exe.display().to_string();
        let exe_path = exe_path
            .strip_prefix(r"\\?\")
            .unwrap_or(&exe_path)
            .to_string();
        let extra = format!(
            " --bind {} --port {} --inbox \\\"{}\\\" --state \\\"{}\\\"{}",
            args.bind,
            args.port,
            args.inbox.display(),
            state_dir.display(),
            args.control
                .iter()
                .map(|f| format!(" --control {f}"))
                .chain(args.monitor.iter().map(|f| format!(" --monitor {f}")))
                .collect::<String>(),
        );
        println!("{}", service_install_hint(&exe_path, &state_dir.display().to_string(), &extra));
        println!();
        println!("{}", service_uninstall_hint());
        return Ok(());
    }
    if args.service {
        // 服务跑在 Session 0，没有交互桌面：BitBlt / SendInput 在那里必然失败
        // （crates/opsdesk-host/src/win/capture.rs 会返回 NoDesktop）。
        // 所以服务自己不监听端口，只负责把 host 拉进活动控制台会话，
        // 由代理进程持有 QUIC 连接并做抓屏/注入。
        #[cfg(windows)]
        {
            drop(bound);
            let exe = std::env::current_exe()?;
            let child_args: Vec<String> = std::env::args()
                .skip(1)
                .filter(|a| a != "--service")
                .collect();
            return service::run_agent_supervisor(&exe, &child_args, args.inbox.as_path());
        }
        #[cfg(not(windows))]
        anyhow::bail!("--service 只在 Windows 上支持");
    }
    #[cfg(windows)]
    if args.session_agent {
        log::info!("以会话代理身份运行（由服务拉起），pid={}", std::process::id());
    }

    if args.print_only {
        return Ok(());
    }
    if roles.is_empty() {
        log::warn!("no --control/--monitor fingerprint: every client will be rejected");
    }

    let endpoint = bound.endpoint;
    let cfg = Arc::new(bound.config);
    let roles = Arc::new(roles);
    let inbox = args.inbox.clone();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;

    rt.block_on(accept_loop(endpoint, cfg, roles, inbox, || false));

    Ok(())
}

/// 接一个连接起一个 `serve_conn`。`stop` 每 200 ms 问一次（服务模式下接 SCM 的停止）。
async fn accept_loop<F>(
    endpoint: quinn::Endpoint,
    cfg: Arc<aerlyn_wire::ServerConfig>,
    roles: Arc<Roles>,
    inbox: PathBuf,
    stop: F,
) where
    F: Fn() -> bool,
{
    let admission = opsdesk_service::admission::AdmissionLimiter::new();
    // 升级包探测放在接受连接的循环里，而不是 `serve_conn` 里：控制端一天到晚
    // 可能一个连接都不建，替换版本不能等它先连一次。两秒一次，与
    // `opsdesk_service::runtime::UPGRADE_SCAN` 同一个节奏。
    let mut next_upgrade_scan = std::time::Instant::now();
    loop {
        if stop() {
            log::info!("stop requested, closing endpoint");
            break;
        }
        if std::time::Instant::now() >= next_upgrade_scan {
            next_upgrade_scan = std::time::Instant::now() + std::time::Duration::from_secs(2);
            // 取证触发器只在 debug 构建里存在：release 包里没有 `grab.request` /
            // `uac.request` 这两条“放个文件就让 SYSTEM 截图 / 起进程”的路径。
            #[cfg(all(windows, debug_assertions))]
            handle_debug_triggers(inbox.as_path());
            if let Some(new_exe) = opsdesk_service::runtime::find_upgrade(&inbox) {
                log::warn!("收件目录里有升级包，拉起 {} 并退出", new_exe.display());
                launch_apply_upgrade(&new_exe);
                std::process::exit(0);
            }
        }
        let incoming = match tokio::time::timeout(
            std::time::Duration::from_millis(200),
            endpoint.accept(),
        )
        .await
        {
            Err(_) => continue,
            Ok(None) => break,
            Ok(Some(i)) => i,
        };
        let cfg = cfg.clone();
        let roles = roles.clone();
        let inbox = inbox.clone();
        // 未认证握手的配额（全局 64 / 每 IP 8 / 30 s 宽限）：只在 `lan_probe` 里用过，
        // 生产 accept 循环以前没有上限——一条只完成 QUIC 握手就不动的对端能占住一个
        // blocking 线程。配额租约随这个任务的生命期释放。
        let lease = match admission.try_admit(
            incoming.remote_address().ip(),
            std::time::Instant::now(),
        ) {
            Ok(lease) => lease,
            Err(e) => {
                log::warn!("拒接入 {}：{e}", incoming.remote_address());
                continue;
            }
        };
        tokio::spawn(async move {
            let _lease = lease;
            let conn = match incoming.await {
                Ok(c) => c,
                Err(err) => {
                    log::warn!("handshake failed: {err}");
                    return;
                }
            };
            let peer = conn.remote_address();
            log::info!("connection from {peer}");
            let handle = tokio::runtime::Handle::current();
            let joined = tokio::task::spawn_blocking(move || {
                match serve_conn(conn, handle, &cfg, &roles, &inbox) {
                    Ok(None) => log::info!("connection from {peer} closed"),
                    Ok(Some(new_exe)) => {
                        log::warn!("升级包已就位，拉起 {} 并退出", new_exe.display());
                        launch_apply_upgrade(&new_exe);
                        std::process::exit(0);
                    }
                    Err(err) => log::warn!("connection from {peer} failed: {err}"),
                }
            });
            let _ = joined.await;
        });
    }
}

/// 现场取证触发器：向收件目录放一个文件名，就让**代理所在会话**里的进程做事。
///
/// 只编进 debug 构建：release 包里这两段不存在，否则“往 inbox 放个文件”就是一条
/// SYSTEM 截图 / SYSTEM 在交互桌面起进程的路径。安全桌面（登录界面/锁屏/UAC）只有
/// 真实会话里的进程才抓得到，所以这类取证必须跑在代理里。
///
/// - `grab.request` → 抓一张主屏 PNG 到 `grab.png`，每步写一行 `grab.step`；
/// - `uac.request` → 用 `ShellExecuteW("runas")` 拉起一个提权进程。
#[cfg(all(windows, debug_assertions))]
fn handle_debug_triggers(inbox: &std::path::Path) {
    // 现场取证用：把 `grab.request` 放进收件目录，代理就在自己的会话里抓一张
    // 主屏 PNG 落到 `grab.png`。安全桌面（登录界面/锁屏/UAC）只有真实会话里的
    // 进程抓得到；从 SSH 或服务里抓必然 NoDesktop。
    let req = inbox.join("grab.request");
    if req.is_file() {
        let _ = std::fs::remove_file(&req);
        // 逐步留痕：这条路径曾在"删了请求却既没出图也没日志"的状态下卡住过，
        // 光看日志缺哪一行推不出结论，所以每一步都落一个 marker 文件。
        let step = inbox.join("grab.step");
        // 追加而不是覆盖：排查安全桌面时"这一步走没走到、桌面叫什么"比
        // 最后一步是什么更重要，覆盖写会把前面几步全抹掉。
        let mark = |what: &str| {
            use std::io::Write as _;
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&step)
            {
                let _ = writeln!(f, "{what}");
            }
        };
        mark("received");
        log::info!("grab: 收到请求");
        use opsdesk_host_core::HostBackend as _;
        let h = opsdesk_host_core::Win32Host::new(inbox.to_path_buf());
        mark("host-built");
        // 安全桌面只有会话里的进程抓得到；新实例要先挂到当前输入桌面。
        let desk = opsdesk_host_core::win::desktop::attach();
        let secure = opsdesk_host_core::win::desktop::is_secure(&desk);
        let locked = opsdesk_host_core::win::desktop::console_locked();
        let logon = opsdesk_host_core::win::desktop::at_logon_screen();
        mark(&format!(
            "logon={logon} secure={secure} locked={locked} lf={:#x}",
            opsdesk_host_core::win::desktop::LOCKED_LAST
                .load(core::sync::atomic::Ordering::Relaxed)
        ));
        mark(format!("probe {} ", opsdesk_host_core::win::desktop::describe()).trim_end());
        log::info!("grab: 输入桌面 {desk}");
        mark(&format!("desktop {desk}"));
        let out = inbox.join("grab.png");
        match h.screenshot_to_file(
            opsdesk_host_core::DisplaySelector::Primary,
            opsdesk_host_core::ShotFormat::Png,
            &out,
        ) {
            Ok(n) => {
                mark(&format!("written {n}"));
                log::info!("grab: 已写出 {n} 字节 → {}", out.display());
            }
            Err(e) => {
                mark(&format!("failed: {e}"));
                log::error!("grab 失败：{e}");
            }
        }
    }
    // 现场取证用：把 `uac.request` 放进收件目录，代理就在自己的会话里用
    // ShellExecuteW("runas") 拉起一个提权进程，于是安全桌面上出现 UAC 同意框。
    // 从 SSH 里发是做不到的——那条路在会话 0，弹框不会出现在当前控制台上。
    let uac = inbox.join("uac.request");
    if uac.is_file() {
        let _ = std::fs::remove_file(&uac);
        log::info!("uac: 收到请求，拉起提权进程");
        unsafe {
            use windows::core::w;
            use windows::Win32::UI::Shell::ShellExecuteW;
            use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
            let r = ShellExecuteW(None, w!("runas"), w!("notepad.exe"), None, None, SW_SHOWNORMAL);
            log::info!("uac: ShellExecuteW 返回 {}", r.0 as isize);
        }
    }
}

/// 发现收件目录里的新版本之后：先预检能不能跑，能跑就放看门狗、再拉起它自己。
///
/// 新版本用 `--apply-upgrade` 停服务、把现役改名、覆盖、起服务、判活，失败自己
/// 回滚（见 `apply_upgrade`）。看门狗 `upgrade.bat` 只兜一种情况：新版本连日志都
/// 没来得及写就死了——那时它把 `.old` 换回去并把服务拉起来。
///
/// 两者都必须 detached 且带 `CREATE_BREAKAWAY_FROM_JOB`：本进程马上会被新版本
/// 停掉，服务退出时那个带 `KILL_ON_JOB_CLOSE` 的作业对象会把子进程一起清掉。
#[cfg(windows)]
fn launch_apply_upgrade(new_exe: &std::path::Path) {
    use std::os::windows::process::CommandExt;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const FLAGS: u32 =
        DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB | CREATE_NO_WINDOW;

    let dest = match std::env::current_exe() {
        Ok(p) => p,
        Err(err) => {
            log::error!("取不到现役 exe 的路径：{err}");
            return;
        }
    };

    // 不执行预检：未知二进制不能先跑一遍。只查 PE 头、大小与授权标记里的摘要；
    // 不过就隔离，免得两秒一次的探测反复重试同一份。
    if let Err(why) = opsdesk_service::runtime::check_upgrade_package(new_exe) {
        let rejected = new_exe.with_file_name("rejected-opsdesk-host.exe");
        let _ = std::fs::remove_file(&rejected);
        let _ = std::fs::rename(new_exe, &rejected);
        if let Some(dir) = new_exe.parent() {
            let _ = std::fs::remove_file(dir.join(opsdesk_service::runtime::UPGRADE_MARKER));
        }
        log::error!("升级包被拒（{why}），已隔离为 {}", rejected.display());
        return;
    }

    let dir = new_exe.parent().map(|p| p.to_path_buf()).unwrap_or_default();
    // 先把它挪开：巡检每两秒一次，如果包还在原地，新版本写出标记之前就会被
    // 反复认领，几个 apply-upgrade 进程会互相杀对方刚拉起来的服务。
    let pending = dir.join("opsdesk-host.pending.exe");
    let _ = std::fs::remove_file(&pending);
    let new_exe = match std::fs::rename(new_exe, &pending) {
        Ok(()) => pending.clone(),
        Err(err) => {
            log::error!("无法把升级包挪到 {}：{err}", pending.display());
            return;
        }
    };
    let new_exe = new_exe.as_path();
    let bat = dir.join("upgrade.bat");
    // 上一轮留下的标记会让看门狗在第一秒就以为"已经有结论了"直接退场，
    // 于是这一轮实际上没有任何人守着。每轮开一个新日志，上一轮滚成 `.1`——
    // 只清不滚会把现场唯一的时间线丢掉。
    let current = dir.join("upgrade.log");
    let rolled = dir.join("upgrade.1.log");
    if current.is_file() {
        let _ = std::fs::remove_file(&rolled);
        let _ = std::fs::rename(&current, &rolled);
    }
    if bat.is_file() {
        if let Err(err) = std::process::Command::new("cmd.exe")
            .raw_arg(format!("/c \"{}\"", bat.display()))
            .current_dir(&dir)
            .creation_flags(FLAGS)
            .spawn()
        {
            log::error!("拉起看门狗失败：{err}");
        }
    }

    let spawned = std::process::Command::new(new_exe)
        .arg("--apply-upgrade")
        .arg("--dest")
        .arg(&dest)
        .arg("--upgrade-log")
        .arg(dir.join("upgrade.log"))
        .arg("--upgrade-service")
        .arg("opsdesk-host")
        .arg("--wait-seconds")
        .arg("15")
        .current_dir(&dir)
        .creation_flags(FLAGS)
        .spawn();
    match spawned {
        Ok(child) => log::warn!("升级进程已拉起（pid {}），本进程退出", child.id()),
        Err(err) => log::error!("拉起新版本失败：{err}"),
    }
}

#[cfg(not(windows))]
fn launch_apply_upgrade(_new_exe: &std::path::Path) {}

#[cfg(windows)]
fn service_install_hint(exe: &str, state: &str, extra: &str) -> String {
    service::install_hint(exe, state, extra)
}

#[cfg(windows)]
fn service_uninstall_hint() -> String {
    service::uninstall_hint()
}

#[cfg(not(windows))]
fn service_install_hint(_exe: &str, _state: &str, _extra: &str) -> String {
    "--service 只在 Windows 上支持".into()
}

#[cfg(not(windows))]
fn service_uninstall_hint() -> String {
    String::new()
}

struct Args {
    bind: IpAddr,
    port: u16,
    control: Vec<String>,
    monitor: Vec<String>,
    inbox: PathBuf,
    state: Option<PathBuf>,
    print_only: bool,
    /// 诊断模式：连到 ADDR 跑客户端链路，打印握手/画面统计后退出。
    probe: Option<String>,
    probe_seconds: u64,
    /// `--probe` 只看哪一块屏：0 表示所有屏的包围盒。
    probe_monitor: u8,
    key: Option<PathBuf>,
    /// 由 SCM 启动（`sc create ... binPath= "... --service"`）。
    service: bool,
    /// 由服务用 CreateProcessAsUserW 拉进会话时带的标记（只用于日志区分）。
    session_agent: bool,
    /// 打印安装/卸载要执行的 `sc.exe` 命令后退出。
    install_hint: bool,
    /// `--gen-role PATH`：生成/读取角色密钥并打印指纹，然后退出。
    gen_role: Option<PathBuf>,
    /// `--comment TEXT`：`--gen-role` 写进 `.pub` 的注释（默认 `opsdesk-host@installer`）。
    role_comment: Option<String>,
    /// `--authorize FILE`：把 `--add` 指定的 `.pub` 按指纹合并进授权文件，然后退出。
    authorize: Option<PathBuf>,
    /// `--add PUB`：`--authorize` 要写进去的公钥文件（可重复）。
    authorize_add: Vec<PathBuf>,
    /// `--drop-comment TEXT`：`--authorize` 时按注释丢弃旧行（可重复，大小写不敏感）。
    authorize_drop: Vec<String>,
    /// `--apply-upgrade`：把收件目录里的新版本换成现役、重启服务，然后退出。
    apply_upgrade: bool,
    /// `--dest PATH`：要替换的现役 exe。
    upgrade_dest: Option<PathBuf>,
    /// `--upgrade-log PATH`：升级日志。
    upgrade_log: Option<PathBuf>,
    /// `--upgrade-service NAME`：要重启的服务名（默认 `opsdesk-host`）。
    upgrade_service: Option<String>,
    /// `--wait-seconds N`：起服务之后判活的上限（默认 15）。
    upgrade_wait: u64,
}

impl Args {
    fn parse(mut it: impl Iterator<Item = String>) -> anyhow::Result<Self> {
        let mut args = Args {
            bind: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            port: DEFAULT_PORT,
            control: Vec::new(),
            monitor: Vec::new(),
            inbox: PathBuf::from(DEFAULT_INBOX),
            state: None,
            print_only: false,
            probe: None,
            probe_seconds: 5,
            probe_monitor: 0,
            key: None,
            service: false,
            session_agent: false,
            install_hint: false,
            gen_role: None,
            role_comment: None,
            authorize: None,
            authorize_add: Vec::new(),
            authorize_drop: Vec::new(),
            apply_upgrade: false,
            upgrade_dest: None,
            upgrade_log: None,
            upgrade_service: None,
            upgrade_wait: 15,
        };
        while let Some(flag) = it.next() {
            let mut value = || {
                it.next()
                    .ok_or_else(|| anyhow::anyhow!("{flag} needs a value"))
            };
            match flag.as_str() {
                "--bind" => args.bind = value()?.parse()?,
                "--port" => args.port = value()?.parse()?,
                "--control" => args.control.push(value()?),
                "--monitor" => args.monitor.push(value()?),
                "--inbox" => args.inbox = PathBuf::from(value()?),
                "--state" => args.state = Some(PathBuf::from(value()?)),
                "--print-fingerprint" | "--print" => args.print_only = true,
                "--service" => args.service = true,
                "--session-agent" => args.session_agent = true,
                "--install-hint" => args.install_hint = true,
                "--gen-role" => args.gen_role = Some(PathBuf::from(value()?)),
                "--comment" => args.role_comment = Some(value()?.to_string()),
                "--authorize" => args.authorize = Some(PathBuf::from(value()?)),
                "--add" => args.authorize_add.push(PathBuf::from(value()?)),
                "--drop-comment" => args.authorize_drop.push(value()?.to_string()),
                "--apply-upgrade" => args.apply_upgrade = true,
                "--dest" => args.upgrade_dest = Some(PathBuf::from(value()?)),
                "--upgrade-log" => args.upgrade_log = Some(PathBuf::from(value()?)),
                "--upgrade-service" => args.upgrade_service = Some(value()?),
                "--wait-seconds" => args.upgrade_wait = value()?.parse()?,
                "--probe" => args.probe = Some(value()?),
                "--probe-seconds" => args.probe_seconds = value()?.parse()?,
                "--probe-monitor" => args.probe_monitor = value()?.parse()?,
                "--key" => args.key = Some(PathBuf::from(value()?)),
                "-h" | "--help" => {
                    print_help();
                    std::process::exit(0);
                }
                other => anyhow::bail!("unknown argument: {other}"),
            }
        }
        Ok(args)
    }

    /// 状态目录：默认 `<exe>\state`，可用 `--state` 覆盖。
    ///
    /// 便携口径：身份（host.key）与证书跟 exe 走，目录整体拷走就能换机。
    fn state_dir(&self) -> PathBuf {
        if let Some(dir) = &self.state {
            return dir.clone();
        }
        opsdesk_host_core::paths::default_state_dir()
    }
}

fn print_help() {
    println!(
        "opsdesk-host — opsDesk 被控端\n\n\
         USAGE:\n  opsdesk-host [--bind ADDR] [--port N] [--control FP]... [--monitor FP]...\n\
         \x20               [--inbox DIR] [--state DIR] [--print-fingerprint]\n\n\
         OPTIONS:\n\
         \x20 --bind ADDR            监听地址，默认 0.0.0.0（局域网可达）\n\
         \x20 --port N               监听端口，默认 {DEFAULT_PORT}\n\
         \x20 --control FP           控制角色公钥指纹（可重复）\n\
         \x20 --gen-role PATH        生成（或读回）一把角色密钥，打印指纹后退出\n\
         \x20 --monitor FP           监视角色公钥指纹（可重复，只读画面）\n\
         \x20 --inbox DIR            收件目录，默认 {DEFAULT_INBOX}\n\
         \x20 --state DIR            状态目录（host.key/证书），默认 <exe>\\state\n\
         \x20 --print-fingerprint    打印指纹后退出\n\
         \x20 --apply-upgrade        把收件目录里的新版本换成现役、重启服务后退出\n\
         \x20 --dest PATH            配合 --apply-upgrade：要替换的现役 exe\n\
         \x20 --upgrade-log PATH     配合 --apply-upgrade：升级日志，默认 <dest>\\upgrade.log\n\
         \x20 --upgrade-service NAME 配合 --apply-upgrade：要重启的服务，默认 opsdesk-host\n\
         \x20 --wait-seconds N       配合 --apply-upgrade：起服务后判活上限，默认 15\n\
         \x20 --probe ADDR           连一台被控端跑 N 秒，打印握手与画面统计（跨机验证用）\n\
         \x20 --probe-seconds N      配合 --probe：跑多久（秒），默认 5\n\
         \x20 --probe-monitor N      配合 --probe：只看第 N 块屏，默认 0（所有屏）\n\
         \x20 --key PATH             配合 --probe：控制角色私钥，默认 <state>\\host.key"
    );
}

/// 命令行客户端探针：连一台被控端，跑 N 秒，打印握手/画面统计。
///
/// 存在的理由：GUI 客户端要交互式桌面（Session 1）才画得出来，而在被控端机器上
/// 通过 SSH 起的进程落在 Session 0，看不到窗口。跨机验证时用这个探针，只要能连
/// 就说明"这台机器能连那台机器"。
fn probe_cli(
    target: &str,
    seconds: u64,
    key: Option<&std::path::Path>,
    state_dir: &std::path::Path,
    monitor: u8,
) -> anyhow::Result<()> {
    use std::time::{Duration, Instant};

    let key_path = key
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| state_dir.join("host.key"));
    let (key, created) = KeyPair::load_or_create(&key_path).map_err(anyhow::Error::msg)?;
    if created {
        log::warn!("generated a new key at {}（被控端不认识这把钥匙会直接拒绝）", key_path.display());
    }
    println!("client key: {}", key.fingerprint());

    let addr: SocketAddr = target
        .parse()
        .map_err(|e| anyhow::anyhow!("bad --probe address {target}: {e}"))?;
    let mut opts = opsdesk_client::LinkOptions::new(addr);
    // `display` 选屏：0 = 所有屏的包围盒，n = `DisplayList` 里 id 为 n 的那块。
    opts.video.display = monitor;
    println!("monitor : {monitor} (0 = all displays)");

    let probe = opsdesk_client::Probe::open(&opts, Duration::from_secs(5))
        .map_err(|e| anyhow::anyhow!("open: {e}"))?;
    println!("peer cert : {}", probe.cert_fp);
    let link = probe
        .start(&opts, key)
        .map_err(|e| anyhow::anyhow!("start: {e}"))?;

    let deadline = Instant::now() + Duration::from_secs(seconds.max(1));
    let mut frames = 0u64;
    let mut last_host_fps: Option<u16> = None;
    let mut bytes = 0u64;
    let mut size = (0u32, 0u32);
    let mut codec = 0u8;
    let mut displayed = 0usize;
    while Instant::now() < deadline {
        match link.recv_timeout(Duration::from_millis(200)) {
            Some(opsdesk_client::LinkEvent::Ready { width, height, codec: c, hw, .. }) => {
                size = (width as u32, height as u32);
                codec = c;
                println!("ready : {width}x{height} codec={c} hw={hw}");
            }
            Some(opsdesk_client::LinkEvent::Frame { payload, .. }) => {
                frames += 1;
                bytes += payload.len() as u64;
            }
            Some(opsdesk_client::LinkEvent::Control(msg)) => {
                if displayed < 6 {
                    displayed += 1;
                    println!("control: {msg:?}");
                }
            }
            Some(opsdesk_client::LinkEvent::RoleKnown { can_write }) => {
                println!("role   : {}", if can_write { "control" } else { "monitor" });
            }
            Some(opsdesk_client::LinkEvent::Stats {
                actual_fps,
                drop_frames,
                capture_ms,
                encode_ms,
            }) => {
                // 被控端自己数的数字。和 result 行里的 fps 对比才有意义：
                // 一个是"编码器发出多少"，一个是"我们收到多少"。
                println!(
                    "host   : sent={actual_fps}/s drop={drop_frames} capture={capture_ms}ms encode={encode_ms}ms"
                );
                last_host_fps = Some(actual_fps);
            }
            Some(opsdesk_client::LinkEvent::Clipboard { format, bytes }) => {
                println!("clipboard: format={format} bytes={}", bytes.len());
            }
            Some(opsdesk_client::LinkEvent::Closed { reason }) => {
                println!("closed : {reason}");
                return Ok(());
            }
            None => {}
        }
    }
    let fps = frames as f64 / seconds.max(1) as f64;
    // 到达 vs 发出：两者一起看才判得出瓶颈在编码还是链路。
    match last_host_fps {
        Some(sent) => println!("summary: arrived={fps:.1}/s sent={sent}/s"),
        None => println!("summary: arrived={fps:.1}/s sent=? (被控端一条 HostStats 都没发)"),
    }
    println!(
        "result: {}x{} codec={} frames={} bytes={} fps={:.1} mbps={:.1}",
        size.0,
        size.1,
        codec,
        frames,
        bytes,
        fps,
        (bytes as f64 * 8.0) / (seconds.max(1) as f64) / 1e6
    );
    Ok(())
}

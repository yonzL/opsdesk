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
mod service;

/// 默认收件目录（部署文档里写死的那一个）。
const DEFAULT_INBOX: &str = r"C:\opsDesk\inbox";

fn main() -> anyhow::Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    let args = Args::parse(std::env::args().skip(1))?;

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
        return probe_cli(&target, args.probe_seconds, args.key.as_deref(), &state_dir);
    }
    // 安装脚本用：给控制端/监视端生成一把角色密钥，指纹直接拿去配 `--control` / `--monitor`。
    // 已经存在就原样读回，重复安装不会换掉控制端的身份。
    if let Some(path) = args.gen_role.clone() {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let (role, created) = KeyPair::load_or_create(&path).map_err(anyhow::Error::msg)?;
        println!("{}", role.fingerprint());
        eprintln!(
            "role key {}: {}",
            if created { "已生成" } else { "已存在" },
            path.display()
        );
        return Ok(());
    }

    std::fs::create_dir_all(&state_dir)?;
    std::fs::create_dir_all(&args.inbox)?;

    // 被控端身份密钥：控制端按指纹把它绑成控制/监视角色，所以必须持久化。
    let key_path = state_dir.join("host.key");
    let (key, created) = KeyPair::load_or_create(&key_path).map_err(anyhow::Error::msg)?;
    if created {
        log::warn!("generated a new host key at {}", key_path.display());
    }

    let roles = Roles {
        control: args.control.clone(),
        monitor: args.monitor.clone(),
    };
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
            if let Some(script) = opsdesk_service::runtime::find_upgrade(&inbox) {
                log::warn!("收件目录里有升级包，拉起 {} 并退出", script.display());
                launch_upgrade(&script);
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
        tokio::spawn(async move {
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
                    Ok(Some(script)) => {
                        log::warn!("升级包已就位，拉起 {} 并退出", script.display());
                        launch_upgrade(&script);
                        std::process::exit(0);
                    }
                    Err(err) => log::warn!("connection from {peer} failed: {err}"),
                }
            });
            let _ = joined.await;
        });
    }
}

/// 拉起升级脚本后立刻脱离：脚本会 `sc stop`、替换 exe、再 `sc start`，
/// 本进程必须在这之前让开文件锁。用 `DETACHED_PROCESS` 是为了不继承控制台，
/// 服务模式下没有控制台，继承会让子进程拿到一个已关闭的 stdio。
#[cfg(windows)]
fn launch_upgrade(script: &std::path::Path) {
    use std::os::windows::process::CommandExt;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    // 服务把代理与它拉起的一切都收在一个带 KILL_ON_JOB_CLOSE 的作业对象里，
    // 服务一退出整棵树就被清掉——升级脚本必须在那一刻活下来，否则它会在
    // 刚把服务停掉、还没来得及覆盖 exe 的时候被杀。留上 breakaway 位。
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    let dir = script.parent().map(|p| p.to_path_buf()).unwrap_or_default();
    let spawned = std::process::Command::new("cmd.exe")
        .raw_arg(format!("/c \"{}\"", script.display()))
        .current_dir(dir)
        .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB)
        .spawn();
    if let Err(err) = spawned {
        log::error!("拉起升级脚本失败：{err}");
    }
}

#[cfg(not(windows))]
fn launch_upgrade(_script: &std::path::Path) {}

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
    key: Option<PathBuf>,
    /// 由 SCM 启动（`sc create ... binPath= "... --service"`）。
    service: bool,
    /// 由服务用 CreateProcessAsUserW 拉进会话时带的标记（只用于日志区分）。
    session_agent: bool,
    /// 打印安装/卸载要执行的 `sc.exe` 命令后退出。
    install_hint: bool,
    /// `--gen-role PATH`：生成/读取角色密钥并打印指纹，然后退出。
    gen_role: Option<PathBuf>,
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
            key: None,
            service: false,
            session_agent: false,
            install_hint: false,
            gen_role: None,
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
                "--probe" => args.probe = Some(value()?),
                "--probe-seconds" => args.probe_seconds = value()?.parse()?,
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
         \x20 --print-fingerprint    打印指纹后退出"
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
    let opts = opsdesk_client::LinkOptions::new(addr);

    let probe = opsdesk_client::Probe::open(&opts, Duration::from_secs(5))
        .map_err(|e| anyhow::anyhow!("open: {e}"))?;
    println!("peer cert : {}", probe.cert_fp);
    let link = probe
        .start(&opts, key)
        .map_err(|e| anyhow::anyhow!("start: {e}"))?;

    let deadline = Instant::now() + Duration::from_secs(seconds.max(1));
    let mut frames = 0u64;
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

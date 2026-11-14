// 桌面应用：Windows 上不弹控制台窗口（日志写文件，见 init_logging）
#![cfg_attr(windows, windows_subsystem = "windows")]

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Result;
use tracing_subscriber::layer::SubscriberExt as _;
use tracing_subscriber::util::SubscriberInitExt as _;
use tracing_subscriber::EnvFilter;

fn main() -> ExitCode {
    let _log_guard = init_logging();
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            tracing::error!(error = %format!("{e:#}"), "启动失败");
            eprintln!("错误: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(|s| s.as_str()) {
        // 双击启动（无参数）：直接开界面
        None => open_ui(ThemeArg::parse(&args)),
        Some("--help" | "-h") => {
            print_help();
            Ok(())
        }
        Some("--version" | "-V") => {
            println!("{}", opsdesk_ui::version_line());
            Ok(())
        }
        Some("--ui") => open_ui(ThemeArg::parse(&args)),
        Some("--push") => push_cli(&args),
        Some("--perm-check") => perm_check_cli(&args),
        Some(other) => {
            print_help();
            anyhow::bail!("未知参数: {other}");
        }
    }
}

/// 无界面分发：跑**真实**链路（复制 + SHA256 + 并发 + 断点续传 + push 日志）。
///
/// 这条路径与推送窗口共用 `state::push_run` + `infra::local_copy`，
/// 用于在没有可靠截图的情况下验证分发核心（也便于脚本化回归）。
///
/// 用法：
/// `opsdesk-client --push --file X --base DIR --to a,b,c [--concurrency 2]`
fn push_cli(args: &[String]) -> Result<()> {
    let get = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let file = get("--file").ok_or_else(|| anyhow::anyhow!("缺少 --file"))?;
    let base = get("--base").unwrap_or_else(|| "push-targets".to_string());
    let targets = get("--to").ok_or_else(|| anyhow::anyhow!("缺少 --to"))?;
    let concurrency: usize = get("--concurrency")
        .and_then(|s| s.parse().ok())
        .unwrap_or(1);

    let src = std::path::PathBuf::from(&file);
    let bytes = std::fs::metadata(&src)?.len();
    let digest = opsdesk_ui::infra::hash::sha256_file(&src)?;
    let targets: Vec<String> = targets
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();

    let mut state = opsdesk_ui::state::push::PushState::new(targets.clone(), bytes);
    let conc = state.set_concurrency(concurrency);
    let mut transfer = opsdesk_ui::infra::local_copy::LocalCopyTransfer::new(&base, &src);
    let spec = opsdesk_ui::state::push_run::SendSpec {
        file_name: src
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "payload.bin".into()),
        bytes,
        sha256: digest.clone(),
        resume_from: 0,
    };
    let report = opsdesk_ui::state::push_run::run_to_completion(&mut state, &mut transfer, &spec);

    // 写 push 日志（按天一份）
    let log_dir = std::path::PathBuf::from(&base).join("logs");
    let today = today_string();
    for (i, row) in state.rows().iter().enumerate() {
        let rec = opsdesk_ui::infra::push_log::PushRecord {
            target: row.addr.clone(),
            file: src
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default(),
            dest: format!("{}/{}", base, opsdesk_ui::infra::local_copy::host_dir_name(&row.addr)),
            bytes,
            elapsed_ms: 0,
            ok: row.state == opsdesk_ui::state::push::RowState::Done,
            sha256: digest.clone(),
            sha256_match: Some(row.state == opsdesk_ui::state::push::RowState::Done),
            note: row.note.clone(),
        };
        let _ = i;
        if let Err(e) = opsdesk_ui::infra::push_log::append(&log_dir, &today, &rec) {
            eprintln!("写 push 日志失败: {e}");
        }
    }

    println!(
        "{{\"file\":\"{}\",\"bytes\":{},\"sha256\":\"{}\",\"concurrency\":{},\"done\":{},\"failed\":{},\"skipped\":{},\"cancelled\":{}}}",
        file, bytes, digest, conc, report.done, report.failed, report.skipped, report.cancelled
    );
    Ok(())
}

/// 权限表自查：读 `keys.json`，对每把钥匙 × 每种消息打印放行/拒绝与原因。
///
/// 用途：验证 S3 的权限模型（两把钥匙 + 逐消息校验 + TOFU）在真实配置文件上成立。
/// 用法：`opsdesk-client --perm-check --keys keys.json --target ip:port --host-fp FP`
fn perm_check_cli(args: &[String]) -> Result<()> {
    use opsdesk_ui::state::perm::{Authorizer, MsgKind};

    let get = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let keys_path = get("--keys").ok_or_else(|| anyhow::anyhow!("缺少 --keys"))?;
    let target = get("--target").ok_or_else(|| anyhow::anyhow!("缺少 --target"))?;
    let host_fp = get("--host-fp").unwrap_or_default();

    let file = opsdesk_ui::infra::perm_io::PermFile::load(std::path::Path::new(&keys_path))?;
    let auth: Authorizer = file.to_authorizer();

    println!(
        "{{\"keys\":{},\"grants\":{},\"known_hosts\":{}}}",
        auth.install_key_count(),
        auth.grants().len(),
        auth.known_hosts().count()
    );

    // 连接前预检
    let fps: Vec<String> = auth.installed_keys().map(|(fp, _)| fp.clone()).collect();
    for fp in &fps {
        match auth.preflight_connect(&target, fp, &host_fp) {
            Ok(()) => println!("connect {fp}: 允许"),
            Err(d) => println!("connect {fp}: 拒绝 — {}", d.message()),
        }
        for msg in [
            MsgKind::Frame,
            MsgKind::Input,
            MsgKind::Clipboard,
            MsgKind::FileUp,
            MsgKind::FileDown,
            MsgKind::Power,
            MsgKind::Screenshot,
            MsgKind::Push,
        ] {
            match auth.check(&target, fp, &host_fp, msg) {
                Ok(()) => println!("  {:<8} {fp}: 放行", msg.name()),
                Err(d) => println!("  {:<8} {fp}: 拒绝 — {}", msg.name(), d.message()),
            }
        }
    }
    Ok(())
}

/// `YYYY-MM-DD`（本地时区近似：用 UTC 日期，日志按天切分够用）。
fn today_string() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = secs / 86_400;
    // 从 1970-01-01 起算的民用日期
    let z = days as i64 + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}

#[derive(Clone, Copy)]
enum ThemeArg {
    System,
    Dark,
    Light,
}

impl ThemeArg {
    fn parse(args: &[String]) -> Self {
        match args
            .iter()
            .position(|a| a == "--theme")
            .and_then(|i| args.get(i + 1))
            .map(|s| s.as_str())
        {
            Some("dark") => ThemeArg::Dark,
            Some("light") => ThemeArg::Light,
            _ => ThemeArg::System,
        }
    }
}

#[cfg(feature = "ui")]
fn open_ui(theme: ThemeArg) -> Result<()> {
    use opsdesk_ui::app::ThemePreference;
    let pref = match theme {
        ThemeArg::Dark => ThemePreference::Dark,
        ThemeArg::Light => ThemePreference::Light,
        // 跟随系统：读 HKCU 的 AppsUseLightTheme（0=深色，1=浅色），读不到就按浅色
        ThemeArg::System => {
            if windows_apps_use_light() == Some(false) {
                ThemePreference::Dark
            } else {
                ThemePreference::Light
            }
        }
    };
    let book = exe_dir().join("book.json");
    tracing::info!(?pref, path = %book.display(), "打开通讯录");
    opsdesk_ui::window::book::run(book, pref)
}

#[cfg(not(feature = "ui"))]
fn open_ui(_theme: ThemeArg) -> Result<()> {
    anyhow::bail!("这个构建没有界面：用 `cargo build -p opsdesk-client --features ui`")
}

/// 读注册表 `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize\AppsUseLightTheme`。
///
/// 返回 `Some(true)` = 浅色，`Some(false)` = 深色，`None` = 读不到（走默认）。
/// 不引入额外依赖：直接问 `reg.exe`，一次启动只调一次，代价可忽略。
fn windows_apps_use_light() -> Option<bool> {
    if !cfg!(windows) {
        return None;
    }
    let out = std::process::Command::new("reg")
        .args([
            "query",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
            "/v",
            "AppsUseLightTheme",
        ])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    // reg query 输出的是 `AppsUseLightTheme    REG_DWORD    0x0` —— 十六进制，别直接 parse::<u32>
    let raw = text.split_whitespace().last()?;
    let digits = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")).unwrap_or(raw);
    let value = u32::from_str_radix(digits, 16).ok()?;
    Some(value != 0)
}

/// exe 所在目录（数据、配置、日志都放这里，用户看得见）。
pub fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(std::env::temp_dir)
}

/// 日志：`tracing` + `tracing-subscriber`，按天切分写 `<exe>/logs/opsdesk-client.YYYY-MM-DD.log`。
///
/// - `RUST_LOG` 覆盖默认级别（默认 `info`）；
/// - `gpui` 一类的 `log` crate 记录通过 `tracing-log` 桥接进来（GPUI 内部仍在用 `log`）；
/// - 返回的 guard 必须在 `main` 存续期间存活，否则后台写盘线程会被回收、末行日志丢失。
fn init_logging() -> tracing_appender::non_blocking::WorkerGuard {
    let dir = exe_dir().join("logs");
    let _ = std::fs::create_dir_all(&dir);

    // 按天切分：tracing-appender 会在跨天时换文件，文件名带日期前缀
    let appender = tracing_appender::rolling::daily(&dir, "opsdesk-client.log");
    let (writer, guard) = tracing_appender::non_blocking(appender);

    // `log` → `tracing` 桥：让 GPUI/winit 的 log::info! 也进同一个文件
    let _ = tracing_log::LogTracer::init();

    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,gpui=warn,gpui_windows=warn"));

    let file_layer = tracing_subscriber::fmt::layer()
        .with_writer(writer)
        .with_ansi(false)
        .with_target(true)
        .with_thread_ids(false);

    let _ = tracing_subscriber::registry()
        .with(filter)
        .with(file_layer)
        .try_init();

    guard
}

fn print_help() {
    println!("{}", opsdesk_ui::version_line());
    println!();
    println!("用法: opsdesk-client [选项]");
    println!();
    println!("  (无参数)         打开控制台界面（双击启动）");
    println!("  --ui             打开控制台界面");
    println!("  --theme <mode>   system | dark | light（默认 system）");
    println!("  -V, --version    版本");
    println!("  -h, --help       帮助");
    println!();
    println!("日志: <exe目录>/logs/opsdesk-client.<日期>.log（按天切分，RUST_LOG 可调级别）");
}

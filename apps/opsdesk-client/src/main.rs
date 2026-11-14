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
        Some(other) => {
            print_help();
            anyhow::bail!("未知参数: {other}");
        }
    }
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

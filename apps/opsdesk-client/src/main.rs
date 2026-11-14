// 桌面应用：Windows 上不弹控制台窗口（日志写文件，见 init_logging）
#![cfg_attr(windows, windows_subsystem = "windows")]

use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Result;

fn main() -> ExitCode {
    init_logging();
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            log::error!("失败: {e:#}");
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
    use opsdesk_ui::app::{self, ThemePreference};
    let pref = match theme {
        ThemeArg::Dark => ThemePreference::Dark,
        ThemeArg::Light => ThemePreference::Light,
        ThemeArg::System => ThemePreference::System,
    };
    log::info!("打开控制台（theme={pref:?}）");
    app::run(pref)
}

#[cfg(not(feature = "ui"))]
fn open_ui(_theme: ThemeArg) -> Result<()> {
    anyhow::bail!("这个构建没有界面：用 `cargo build -p opsdesk-client --features ui`")
}

/// exe 所在目录（数据、配置、日志都放这里，用户看得见）。
pub fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(std::env::temp_dir)
}

/// 日志写到 `<exe>/logs/opsdesk-client.log`（桌面应用没有控制台）。
fn init_logging() {
    let dir = exe_dir().join("logs");
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("opsdesk-client.log");

    let mut builder =
        env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"));
    if let Ok(file) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        builder.target(env_logger::Target::Pipe(Box::new(file)));
    }
    let _ = builder
        .format(|buf, rec| {
            writeln!(
                buf,
                "[{} {} {}] {}",
                rec.level(),
                rec.target(),
                rec.line().unwrap_or(0),
                rec.args()
            )
        })
        .try_init();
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
    println!("日志: <exe目录>/logs/opsdesk-client.log");
}

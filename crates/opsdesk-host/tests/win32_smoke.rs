//! 真机冒烟：抓一次主屏、落成 PNG，并把尺寸写进测试输出。
//!
//! 与 `shared_contract` 的区别：这里**要求成功**（在开发者桌面上它是能成功的），
//! 目的是让人能亲眼看到 `Win32Host` 抓的是真画面，而不是只看到断言过了。
//!
//! 产物固定落在 `<workspace>/target/host-smoke/`，方便直接打开看。

#![cfg(windows)]

use std::path::PathBuf;

use opsdesk_host::{DisplaySelector, HostBackend, ShotFormat, Win32Host};

fn out_dir() -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("target")
        .join("host-smoke");
    std::fs::create_dir_all(&dir).expect("create out dir");
    dir
}

#[test]
fn captures_real_screen_to_png() {
    // 必须在枚举之前：否则拿到的是被系统缩放过的逻辑尺寸
    let aware = opsdesk_host::win::dpi::ensure_per_monitor_v2();
    println!("per-monitor v2: {aware}");

    let dir = out_dir();
    let mut host = Win32Host::new(&dir);

    let displays = host.displays().expect("枚举显示器");
    println!("displays: {:?}", displays);
    assert!(!displays.is_empty());
    let primary = displays.iter().find(|d| d.primary).expect("必须有主屏");
    println!(
        "primary: id={} {}x{} at ({}, {}) scale={}%",
        primary.id, primary.w, primary.h, primary.x, primary.y, primary.scale
    );

    // 帧形状
    let frame = host.capture(DisplaySelector::Primary).expect("抓主屏");
    println!(
        "frame: {}x{} stride={} bytes={} capture_ms={}",
        frame.w,
        frame.h,
        frame.stride,
        frame.pixels.len(),
        frame.capture_ms
    );
    assert!(frame.is_consistent());
    // 一帧纯色画面也至少有几百种像素值；全 0 说明拿到的是一张黑图
    let non_zero = frame.pixels.iter().filter(|b| **b != 0).count();
    assert!(
        non_zero > frame.pixels.len() / 4,
        "抓到的画面几乎全是 0 字节，很可能是黑图（non_zero={non_zero}）"
    );

    // 落盘成 PNG，并检查 PNG 头与尺寸字段
    let shot = dir.join("primary.png");
    let n = host
        .screenshot_to_file(DisplaySelector::Primary, ShotFormat::Png, &shot)
        .expect("截图落盘");
    println!("png: {} ({} bytes)", shot.display(), n);
    let bytes = std::fs::read(&shot).expect("读回 PNG");
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n", "PNG 签名");
    // IHDR 宽高是紧跟在 8 字节签名 + 4 字节长度 + "IHDR" 之后的两个大端 u32
    let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    println!("png header: {}x{}", w, h);
    assert_eq!(w, primary.w);
    assert_eq!(h, primary.h);

    // 全部屏拼一起也要能抓
    let all = host.capture(DisplaySelector::All).expect("抓全部屏");
    println!("all: {}x{} ({} displays)", all.w, all.h, displays.len());
    assert!(all.w >= primary.w && all.h >= primary.h);
}

#[test]
fn reports_session_and_clipboard_without_side_effects() {
    let mut host = Win32Host::new(out_dir());
    let si = host.session_info().expect("会话信息");
    println!("session: {:?}", si);
    assert_eq!(si.session_id, opsdesk_host::win::session::current_session_id());

    // 只读；不写剪贴板
    let clip = host.clipboard_get();
    println!(
        "clipboard: {:?}",
        clip.as_ref().map(|c| c.as_ref().map(|p| p.bytes.len()))
    );
    assert!(clip.is_ok(), "读剪贴板不该报错（占用时返回 Busy）");
}

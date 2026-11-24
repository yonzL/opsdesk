//! `opsdesk-host` 的契约测试（对应 `docs/68-host-backend-contract.md` §7）。
//!
//! A-1 分层不被破坏 / A-4 路径穿越被拒 / A-5 上传校验生效 / A-7 无 panic
//! 都在这里用可执行断言固定住；A-3、A-6、A-8 需要 service 侧参与，放在
//! `opsdesk-service/tests/full_plane_with_fake.rs`。

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;

use opsdesk_host::path::{dir_path, file_path};
use opsdesk_host::{
    ClipFormat, ClipPayload, DesktopState, DisplaySelector, FakeHost, HostBackend, HostError,
    InputEvent, ShotFormat,
};
use sha2::{Digest, Sha256};

/// **A-1**：`opsdesk-host` 的 manifest 里不允许出现协议库。
#[test]
fn a1_no_protocol_dependency_in_manifest() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let text = std::fs::read_to_string(&manifest).expect("read Cargo.toml");
    let hits = text
        .lines()
        .enumerate()
        .filter(|(_, l)| l.to_ascii_lowercase().contains("aerlyn"))
        .map(|(i, l)| format!("{}:{}", i + 1, l.trim()))
        .collect::<Vec<_>>();
    assert!(
        hits.is_empty(),
        "opsdesk-host 不得依赖协议库，命中：{hits:?}"
    );
}

/// **A-4**：六种穿越/畸形输入，从 backend 入口进来也必须全拒。
#[test]
fn a4_path_traversal_rejected_at_backend_entry() {
    let host = FakeHost::new();
    let root = host.root();
    let bad = [
        "..\\..\\Windows\\System32",
        "C:\\",
        "\\\\?\\C:\\",
        "foo/../../bar",
        "con",
        "bad\0name",
    ];
    for dir in bad {
        let got = host.fs_list(root, dir, 0, 100, false);
        assert!(
            matches!(got, Err(HostError::PathInvalid(_))),
            "fs_list({dir:?}) → {got:?}"
        );
        let got = host.fs_stat(root, dir, "a.txt");
        assert!(
            matches!(got, Err(HostError::PathInvalid(_))),
            "fs_stat({dir:?}) → {got:?}"
        );
        let got = host.fs_mkdir(root, dir);
        assert!(
            matches!(got, Err(HostError::PathInvalid(_))),
            "fs_mkdir({dir:?}) → {got:?}"
        );
    }
    // root 之外不应出现任何新东西
    let parent = root.parent().expect("parent");
    let stray = std::fs::read_dir(parent)
        .expect("read parent")
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().contains("Windows"))
        .count();
    assert_eq!(stray, 0, "穿越输入不得在 root 之外产生文件");
}

/// **A-7**：任意输入都不许 panic（release 下 `panic = "abort"`）。
#[test]
fn a7_no_panic_on_hostile_input() {
    let host = FakeHost::new();
    let root = host.root();
    let long: &'static str = Box::leak("x".repeat(5000).into_boxed_str());
    let hostile: Vec<&'static str> = vec![
        "",
        ".",
        "..",
        "/",
        "\\",
        "//",
        "\\\\server\\share",
        "C:",
        "c:/x",
        "\0",
        "\u{1}\u{2}",
        long,
        "trail.",
        "trail ",
        "CON",
        "nul.txt",
        "a/b/c/d/e",
    ];
    for s in hostile {
        let r = catch_unwind(AssertUnwindSafe(|| {
            let _ = host.fs_list(root, s, 0, 10, false);
            let _ = host.fs_list(root, s, u32::MAX, u16::MAX, true);
            let _ = host.fs_stat(root, s, s);
            let _ = host.fs_read_block(root, s, s, u64::MAX, u32::MAX);
            let _ = host.fs_write_block(root, s, s, u64::MAX, &[]);
            let _ = host.fs_mkdir(root, s);
            let _ = host.fs_rename(root, s, s, s);
            let _ = host.fs_delete(root, s, s);
            let _ = host.fs_finish(root, s, s, Some([0u8; 32]));
        }));
        assert!(r.is_ok(), "输入 {s:?} 触发了 panic");
    }
}

/// **A-5**：`FileEnd.sha256` 对不上时必须报 `ShaMismatch`，且暂存被清掉。
#[test]
fn a5_upload_digest_mismatch_is_reported_and_cleaned() {
    let host = FakeHost::new();
    let root = host.root();
    host.fs_write_block(root, "", "bad.bin", 0, b"hello world")
        .expect("write block");
    let wrong = [0u8; 32];
    let got = host.fs_finish(root, "", "bad.bin", Some(wrong));
    assert!(
        matches!(got, Err(HostError::ShaMismatch { .. })),
        "→ {got:?}"
    );
    assert!(!root.join("bad.bin").exists(), "校验失败不得落盘");
    assert!(
        !root.join(".opsdesk-part").join("bad.bin.part").exists(),
        "校验失败要清掉暂存"
    );
}

/// FakeHost 的基本行为：屏、抓屏、注入、剪贴板、文件、截图、会话。
#[test]
fn fake_host_behaves_per_spec() {
    let mut host = FakeHost::new();
    let root = host.root().to_path_buf();

    // —— 显示 ——
    let ds = host.displays().expect("displays");
    assert_eq!(ds.len(), 2);
    assert_eq!(ds.iter().filter(|d| d.primary).count(), 1);
    assert_eq!(ds[0].w, 1024);
    assert_eq!(ds[1].scale, 150);

    // —— 抓屏：棋盘格 + 帧序 ——
    let f1 = host.capture(DisplaySelector::Primary).expect("frame 1");
    assert!(f1.is_consistent());
    assert_eq!(f1.pixels.len(), (f1.stride * f1.h) as usize);
    let f2 = host.capture(DisplaySelector::Primary).expect("frame 2");
    assert_ne!(f1.pixels[0], f2.pixels[0], "帧号必须写进左上角像素");
    assert_eq!(f1.pixels[3], 0xff, "alpha 必须是不透明的");
    let all = host.capture(DisplaySelector::All).expect("frame all");
    assert_eq!(all.w, 2304, "包围盒 = 1024 + 1280");
    assert_eq!(all.h, 1024);
    assert!(
        host.capture(DisplaySelector::Index(9)).is_err(),
        "不存在的屏要报错"
    );

    // —— 注入 ——
    let events = vec![
        InputEvent::Move { x: 10, y: 20 },
        InputEvent::Key { vk: 0x41, down: true },
        InputEvent::Text {
            utf16: vec![b'a' as u16],
        },
    ];
    let r = host.inject(&events).expect("inject");
    assert_eq!(r.applied, 3);
    assert_eq!(r.dropped, 0);
    assert!(r.all_applied());
    assert_eq!(host.injected_events().len(), 3);
    host.set_drop_every(2);
    let r = host.inject(&events).expect("inject with drops");
    assert_eq!(r.applied, 2);
    assert_eq!(r.dropped, 1);

    // —— 剪贴板 ——
    assert!(host.clipboard_get().expect("get empty").is_none());
    let payload = ClipPayload {
        format: ClipFormat::Text,
        bytes: "你好".as_bytes().to_vec(),
    };
    host.clipboard_set(&payload).expect("set");
    assert_eq!(host.clipboard_get().expect("get"), Some(payload));

    // —— 文件：预置 ——
    let (page, total) = host.fs_list(&root, "", 0, 100, false).expect("list root");
    assert_eq!(total, 3, "a.txt + b.bin + sub");
    let names: Vec<&str> = page.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, vec!["sub", "a.txt", "b.bin"], "目录排在前面");
    assert!(page[0].is_dir);

    let (empty_dir, n) = host.fs_list(&root, "sub", 0, 100, false).expect("list sub");
    assert!(empty_dir.is_empty());
    assert_eq!(n, 0);

    let st = host.fs_stat(&root, "", "b.bin").expect("stat");
    assert_eq!(st.size, 64 * 1024);
    assert!(!st.is_dir);

    // —— 文件：分页 ——
    let (p1, _) = host.fs_list(&root, "", 1, 1, false).expect("page 1");
    assert_eq!(p1.len(), 1);
    assert_eq!(p1[0].name, "a.txt");

    // —— 文件：下载（短读）——
    let head = host
        .fs_read_block(&root, "", "b.bin", 0, 16)
        .expect("read head");
    assert_eq!(head.len(), 16);
    assert!(head.iter().all(|b| *b == 0x5a));
    let tail = host
        .fs_read_block(&root, "", "b.bin", 64 * 1024, 16)
        .expect("read past eof");
    assert!(tail.is_empty(), "越过末尾是短读，不是错误");

    // —— 文件：上传（乱序块 + 正确摘要）——
    let content = b"0123456789abcdef".to_vec();
    let expect: [u8; 32] = Sha256::digest(&content).into();
    host.fs_write_block(&root, "sub", "up.txt", 8, &content[8..])
        .expect("block 2");
    host.fs_write_block(&root, "sub", "up.txt", 0, &content[..8])
        .expect("block 1");
    let size = host
        .fs_finish(&root, "sub", "up.txt", Some(expect))
        .expect("finish");
    assert_eq!(size, content.len() as u64);
    assert_eq!(
        std::fs::read(root.join("sub").join("up.txt")).expect("read back"),
        content
    );

    // —— 文件：重命名与删除 ——
    host.fs_rename(&root, "sub", "up.txt", "up2.txt").expect("rename");
    assert!(root.join("sub").join("up2.txt").exists());
    host.fs_delete(&root, "sub", "up2.txt").expect("delete");
    assert!(!root.join("sub").join("up2.txt").exists());
    host.fs_delete(&root, "sub", "up2.txt")
        .expect("删除不存在视为成功");

    // —— 文件：建目录 ——
    host.fs_mkdir(&root, "new/nested").expect("mkdir");
    assert!(root.join("new").join("nested").is_dir());
    host.fs_mkdir(&root, "new/nested").expect("重复建目录视为成功");

    // —— 截图 ——
    let shot = root.join("shot.png");
    let n = host
        .screenshot_to_file(DisplaySelector::Primary, ShotFormat::Png, &shot)
        .expect("screenshot");
    assert_eq!(n, 8);
    assert_eq!(std::fs::metadata(&shot).expect("meta").len(), 8);

    // —— SAS 与会话 ——
    let before = host.sas_count();
    host.send_sas().expect("sas");
    assert_eq!(host.sas_count(), before + 1);
    let si = host.session_info().expect("session");
    assert_eq!(si.session_id, 1);
    assert_eq!(si.desktop, DesktopState::Active);
}

/// `watch_displays` 至少在订阅时推一次初值，句柄可安全 drop。
#[test]
fn watch_displays_pushes_initial_snapshot() {
    let host = FakeHost::new();
    let (tx, rx) = std::sync::mpsc::channel();
    let handle = host.watch_displays(tx).expect("watch");
    let first = rx.recv_timeout(std::time::Duration::from_secs(1)).expect("snapshot");
    assert_eq!(first.len(), 2);
    drop(handle);
}

/// 路径工具的两个入口在正常输入下给出同一棵树。
#[test]
fn path_helpers_agree_on_normal_input() {
    let host = FakeHost::new();
    let root = host.root();
    let d = dir_path(root, "sub").expect("dir");
    let f = file_path(root, "sub", "x.txt").expect("file");
    assert_eq!(d.join("x.txt"), f);
}

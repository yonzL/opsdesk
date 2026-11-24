//! 两个后端共有的契约（同一份断言对 `FakeHost` 与 `Win32Host` 各跑一遍）。
//!
//! 与 `contract.rs` 的分工：
//! - `contract.rs` 断的是 **`FakeHost` 的确定性行为**（帧号像素、预置文件、drop_every…）；
//! - 本文件只断 **两种实现必须一致的那部分**——输入/输出形状、错误码、文件语义。
//!
//! 设计约束：需要真桌面的动作（抓屏、注入、剪贴板、截图）在 Session 0 天然失败，
//! 所以这里对它们只做"要么成功且形状正确，要么失败且错误码在我们的码表里"的断言，
//! 而不是要求成功。文件平面与 `session_info` 则必须成功。

use std::path::Path;

use opsdesk_host::{
    ClipFormat, ClipPayload, DesktopState, DisplaySelector, FakeHost, HostBackend, HostError,
    InputEvent, ShotFormat,
};
use sha2::{Digest, Sha256};

/// 失败必须是"已知错误"，不能是随意拼的字符串。
fn assert_known_error(err: &HostError) -> u16 {
    let code = err.code();
    let known = [
        0u16, 31, 32, 33, 34, 51, 60, 61, 62, 70, 71,
    ];
    assert!(
        known.contains(&code),
        "错误码 {code} 不在 HostError::code() 的码表里：{err}"
    );
    code
}

/// 所有 `HostBackend` 实现都必须满足的契约。
///
/// `side_effects` 控制是否执行**会改变本机状态**的动作（注入键鼠、写剪贴板）。
/// 真机后端在开发机上跑时必须传 `false`：否则测试会把用户的鼠标挪走、往剪贴板
/// 里塞字符串——那是产品行为，不是测试该做的事。
fn shared_contract<B: HostBackend>(host: &mut B, root: &Path, side_effects: bool) {
    // 1) 显示器：至少一块，主屏恰好一块
    let ds = host.displays().expect("displays 必须成功");
    assert!(!ds.is_empty(), "至少要有 1 块屏");
    assert_eq!(
        ds.iter().filter(|d| d.primary).count(),
        1,
        "主屏必须有且只有 1 块"
    );
    assert!(
        ds.iter().all(|d| d.w > 0 && d.h > 0),
        "屏幕尺寸必须为正"
    );

    // 2) 抓屏：成功则形状自洽（Session 0 下允许失败）
    match host.capture(DisplaySelector::Primary) {
        Ok(f) => {
            assert!(f.is_consistent(), "pixels.len() 必须等于 stride * h");
            assert_eq!(f.w * 4, f.stride, "32 位像素：stride = w * 4");
            assert_eq!(f.format.bytes_per_pixel(), 4);
        }
        Err(e) => {
            assert_known_error(&e);
        }
    }

    // 3) 注入：applied + dropped 必须等于事件条数（不可注入时允许整体失败）
    if side_effects {
        let events = vec![
            InputEvent::Move { x: 1, y: 1 },
            InputEvent::Key { vk: 0x41, down: true },
        ];
        match host.inject(&events) {
            Ok(r) => {
                assert_eq!(
                    r.applied + r.dropped,
                    events.len() as u32,
                    "必须为每条事件记账"
                );
            }
            Err(e) => {
                assert_known_error(&e);
            }
        }
    }

    // 4) 剪贴板：写进去读出来必须一致（被别的进程占用时允许失败）
    if side_effects {
        let payload = ClipPayload {
            format: ClipFormat::Text,
            bytes: "opsdesk-contract".as_bytes().to_vec(),
        };
        match host.clipboard_set(&payload) {
            Ok(()) => {
                let got = host.clipboard_get().expect("写入成功后必须能读");
                assert_eq!(got, Some(payload), "剪贴板必须原样往返");
            }
            Err(e) => {
                assert_known_error(&e);
            }
        }
    } else {
        // 只验证读路径不 panic：写路径会污染用户剪贴板
        match host.clipboard_get() {
            Ok(_) | Err(HostError::ClipboardBusy) => {}
            Err(e) => {
                assert_known_error(&e);
            }
        }
    }

    // 5) 文件平面：全链路必须成功，且两个后端给出逐字节相同的结果
    let content: Vec<u8> = (0..4096u32).map(|i| (i % 251) as u8).collect();
    let digest: [u8; 32] = Sha256::digest(&content).into();

    host.fs_mkdir(root, "contract/sub").expect("建目录");
    // 乱序写块：验证"允许乱序"这条契约
    let half = content.len() / 2;
    host.fs_write_block(root, "contract/sub", "blob.bin", half as u64, &content[half..])
        .expect("写后半块");
    host.fs_write_block(root, "contract/sub", "blob.bin", 0, &content[..half])
        .expect("写前半块");
    let size = host
        .fs_finish(root, "contract/sub", "blob.bin", Some(digest))
        .expect("收尾校验");
    assert_eq!(size, content.len() as u64);

    let st = host
        .fs_stat(root, "contract/sub", "blob.bin")
        .expect("stat 必须成功");
    assert_eq!(st.size, content.len() as u64);
    assert!(!st.is_dir);

    let read = host
        .fs_read_block(root, "contract/sub", "blob.bin", 0, content.len() as u32)
        .expect("读回全文");
    assert_eq!(read, content, "读回的字节必须与写入一致");

    let short = host
        .fs_read_block(root, "contract/sub", "blob.bin", content.len() as u64, 16)
        .expect("越过末尾不是错误");
    assert!(short.is_empty(), "越过末尾必须是短读");

    let (page, total) = host
        .fs_list(root, "contract/sub", 0, 100, false)
        .expect("列目录必须成功");
    assert_eq!(total, 1);
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].name, "blob.bin");

    // 目录本身排在文件前面：加一个子目录再列
    host.fs_mkdir(root, "contract/sub/deeper").expect("再建一层");
    let (page, total) = host
        .fs_list(root, "contract/sub", 0, 100, false)
        .expect("列目录");
    assert_eq!(total, 2);
    assert!(page[0].is_dir, "目录必须排在文件前面");

    host.fs_rename(root, "contract/sub", "blob.bin", "blob2.bin")
        .expect("重命名");
    assert!(root.join("contract/sub/blob2.bin").exists());
    host.fs_delete(root, "contract/sub", "blob2.bin").expect("删除");
    assert!(!root.join("contract/sub/blob2.bin").exists());
    host.fs_delete(root, "contract/sub", "blob2.bin")
        .expect("删除不存在视为成功");

    // 摘要不符必须报 ShaMismatch(34)，且不能留下半成品
    host.fs_write_block(root, "contract/sub", "bad.bin", 0, b"hello")
        .expect("写坏块");
    let wrong: [u8; 32] = Sha256::digest(b"not-what-we-wrote").into();
    match host.fs_finish(root, "contract/sub", "bad.bin", Some(wrong)) {
        Err(HostError::ShaMismatch { .. }) => {}
        other => panic!("摘要不符必须报 ShaMismatch，实际 {other:?}"),
    }
    assert!(
        !root.join("contract/sub/bad.bin").exists(),
        "校验失败不能落盘"
    );

    // 6) 截图：成功则文件非空
    let shot = root.join("contract/shot.png");
    match host.screenshot_to_file(DisplaySelector::Primary, ShotFormat::Png, &shot) {
        Ok(n) => {
            assert!(n > 0);
            assert_eq!(std::fs::metadata(&shot).expect("截图必须落盘").len(), n);
            // 真 PNG：前 8 字节是签名
            let head = std::fs::read(&shot).expect("读回截图");
            assert_eq!(&head[..8], b"\x89PNG\r\n\x1a\n", "必须是真的 PNG");
        }
        Err(e) => {
            assert_known_error(&e);
        }
    }

    // 7) 会话信息：必须能给出结论（哪怕结论是 NoUser）
    let si = host.session_info().expect("session_info 必须成功");
    assert!(
        matches!(
            si.desktop,
            DesktopState::Active | DesktopState::Locked | DesktopState::SecureDesktop | DesktopState::NoUser
        ),
        "桌面状态必须在四态之内"
    );
}

#[test]
fn fake_host_satisfies_shared_contract() {
    let mut host = FakeHost::new();
    let root = host.root().to_path_buf();
    // FakeHost 的注入与剪贴板都在内存里，没有副作用
    shared_contract(&mut host, &root, true);
}

#[cfg(windows)]
#[test]
fn win32_host_satisfies_shared_contract() {
    // 用临时目录而不是 %ProgramData%，避免测试写系统目录
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let mut host = opsdesk_host::Win32Host::new(tmp.path());
    assert_eq!(host.root(), tmp.path());
    // 真机后端：不真的挪鼠标、不真的写剪贴板
    shared_contract(&mut host, tmp.path(), false);
}

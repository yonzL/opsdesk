//! 升级包的发现与授权规则：目录（`inbox\upgrade`）、文件名、以及 `.approved` 标记。
//!
//! 这条规则是安全边界的一部分——被控端会执行那个程序，所以：
//!
//! - 只从 `inbox\upgrade\opsdesk-host.exe` 捡，不从别处捡；
//! - 必须有 `.approved`：那是**走完控制会话上传、`FILE_END` 验过摘要**之后才写的；
//! - 真要执行前再查 PE 头与摘要（`check_upgrade_package`），不执行未知二进制做预检。

use std::path::{Path, PathBuf};

use opsdesk_service::runtime::{
    check_upgrade_package, find_upgrade, UpgradeMark, MIN_UPGRADE_BYTES, UPGRADE_MARKER,
};

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("opsdesk-scan-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// 写一个“已经走完上传”的升级包：exe + 与它匹配的 `.approved`。
fn push(dir: &Path, bytes: &[u8]) -> PathBuf {
    let up = dir.join("upgrade");
    std::fs::create_dir_all(&up).unwrap();
    let exe = up.join("opsdesk-host.exe");
    std::fs::write(&exe, bytes).unwrap();
    let (size, digest) = opsdesk_host::fs::hash_file(&exe).unwrap();
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    let mark = UpgradeMark {
        sha256: hex,
        size,
        key_fp: "SHA256:test-key".into(),
        ts: "2026-11-30T00:00:00".into(),
    };
    std::fs::write(up.join(UPGRADE_MARKER), serde_json::to_vec(&mark).unwrap()).unwrap();
    exe
}

fn write_mark(dir: &Path, body: &str) {
    std::fs::write(dir.join("upgrade").join(UPGRADE_MARKER), body).unwrap();
}

#[test]
fn finds_nothing_when_the_inbox_is_empty() {
    let dir = scratch("empty");
    assert!(find_upgrade(&dir).is_none());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn ignores_a_binary_outside_the_upgrade_directory() {
    let dir = scratch("stray");
    std::fs::write(dir.join("opsdesk-host.exe"), b"MZ").unwrap();
    assert!(find_upgrade(&dir).is_none());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_watchdog_script_alone_is_not_a_trigger() {
    let dir = scratch("watchdog");
    std::fs::create_dir_all(dir.join("upgrade")).unwrap();
    std::fs::write(dir.join("upgrade").join("upgrade.bat"), b"@echo off\r\n").unwrap();
    assert!(find_upgrade(&dir).is_none());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// 只把 exe 拷进 `upgrade\`（本地手工、别的工具、或上传没走完）不算升级包：
/// 缺授权标记就不认。
#[test]
fn a_binary_without_the_authorization_marker_is_ignored() {
    let dir = scratch("nomark");
    std::fs::create_dir_all(dir.join("upgrade")).unwrap();
    std::fs::write(dir.join("upgrade").join("opsdesk-host.exe"), b"MZ").unwrap();
    assert!(find_upgrade(&dir).is_none());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn finds_the_binary_the_controller_pushed() {
    let dir = scratch("pushed");
    let exe = push(&dir, b"MZ");
    assert_eq!(find_upgrade(&dir), Some(exe));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_size_mismatch_disqualifies_the_package() {
    let dir = scratch("size");
    let exe = push(&dir, b"MZ");
    // 上传完之后又被别的进程改过：大小与标记对不上。
    std::fs::write(&exe, b"MZ plus more").unwrap();
    assert!(find_upgrade(&dir).is_none());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_garbage_marker_disqualifies_the_package() {
    let dir = scratch("garbage");
    push(&dir, b"MZ");
    write_mark(&dir, "not json");
    assert!(find_upgrade(&dir).is_none());
    std::fs::remove_dir_all(&dir).unwrap();
}

// ---------------------------------------------------------------- 执行前校验

fn big_pe() -> Vec<u8> {
    let mut bytes = vec![b'X'; MIN_UPGRADE_BYTES as usize + 1024];
    bytes[0] = b'M';
    bytes[1] = b'Z';
    bytes
}

#[test]
fn a_matching_package_passes_the_final_check() {
    let dir = scratch("check-ok");
    let exe = push(&dir, &big_pe());
    let mark = check_upgrade_package(&exe).expect("应当通过");
    assert_eq!(mark.key_fp, "SHA256:test-key");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_tiny_file_is_rejected_before_execution() {
    let dir = scratch("check-small");
    let exe = push(&dir, b"MZ");
    let err = check_upgrade_package(&exe).expect_err("太小必须拒");
    assert!(err.contains("不像 PE"), "{err}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_file_without_an_mz_header_is_rejected() {
    let dir = scratch("check-mz");
    let exe = push(&dir, &vec![b'X'; MIN_UPGRADE_BYTES as usize + 8]);
    let err = check_upgrade_package(&exe).expect_err("没有 MZ 必须拒");
    assert!(err.contains("MZ"), "{err}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_modified_package_fails_the_digest_check() {
    let dir = scratch("check-digest");
    let exe = push(&dir, &big_pe());
    // 保留大小与 MZ 头，改一个字节：摘要必须拦住。
    let mut bytes = big_pe();
    let last = bytes.len() - 1;
    bytes[last] = b'Y';
    std::fs::write(&exe, &bytes).unwrap();
    let err = check_upgrade_package(&exe).expect_err("摘要不符必须拒");
    assert!(err.contains("摘要"), "{err}");
    std::fs::remove_dir_all(&dir).unwrap();
}

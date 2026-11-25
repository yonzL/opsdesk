//! 升级包的发现规则：只认收件目录下的 `upgrade\upgrade.bat`。
//!
//! 这条规则是安全边界的一部分——被控端会执行那个脚本，所以它不能从
//! 收件目录以外的地方捡东西跑。

use std::path::PathBuf;

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("opsdesk-scan-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn finds_nothing_when_the_inbox_is_empty() {
    let dir = scratch("empty");
    assert!(opsdesk_service::runtime::find_upgrade(&dir).is_none());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn ignores_a_script_outside_the_upgrade_directory() {
    let dir = scratch("stray");
    std::fs::write(dir.join("upgrade.bat"), b"@echo off\r\n").unwrap();
    assert!(opsdesk_service::runtime::find_upgrade(&dir).is_none());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn finds_the_script_the_controller_pushed() {
    let dir = scratch("pushed");
    std::fs::create_dir_all(dir.join("upgrade")).unwrap();
    let bat = dir.join("upgrade").join("upgrade.bat");
    std::fs::write(&bat, b"@echo off\r\n").unwrap();
    assert_eq!(opsdesk_service::runtime::find_upgrade(&dir), Some(bat));
    std::fs::remove_dir_all(&dir).unwrap();
}

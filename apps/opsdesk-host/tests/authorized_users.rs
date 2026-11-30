//! 被控端的两个用户：`keys/<user>_authorized_keys` 是唯一的授权来源之一。
//!
//! 这些测试只碰临时目录，不起进程、不开端口。

use std::path::{Path, PathBuf};

use aerlyn_wire::session::Role;
use opsdesk_host_app::{read_authorized, Roles};

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "opsdesk-auth-{}-{}",
        std::process::id(),
        name
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_keys(keys_dir: &Path, user: &str, body: &str) {
    std::fs::create_dir_all(keys_dir).unwrap();
    std::fs::write(keys_dir.join(format!("{user}_authorized_keys")), body).unwrap();
}

#[test]
fn a_line_in_the_control_file_grants_control() {
    let root = scratch("control");
    let kp = opsdesk_identity::KeyPair::from_seed(&[3u8; 32]);
    let line = opsdesk_identity::openssh::public_line(&kp.public_bytes(), "controller@ws");
    write_keys(&root, "control", &format!("# 控制用户\n{line}\n"));

    let mut roles = Roles::default();
    roles.absorb(
        read_authorized(&root, "control"),
        read_authorized(&root, "monitor"),
    );

    assert_eq!(roles.control.len(), 1, "应当读到一把控制公钥");
    assert_eq!(roles.role_of(&kp.public_bytes()), Some(Role::Control));
    assert!(!roles.is_empty());
}

#[test]
fn the_same_key_in_the_monitor_file_is_monitor_only() {
    let root = scratch("monitor");
    let kp = opsdesk_identity::KeyPair::from_seed(&[9u8; 32]);
    let line = opsdesk_identity::openssh::public_line(&kp.public_bytes(), "watcher@ws");
    write_keys(&root, "monitor", &line);

    let mut roles = Roles::default();
    roles.absorb(
        read_authorized(&root, "control"),
        read_authorized(&root, "monitor"),
    );

    assert_eq!(roles.role_of(&kp.public_bytes()), Some(Role::Monitor));
    assert!(roles.control.is_empty(), "监视用户的钥匙不该拿到控制权");
}

#[test]
fn command_line_binding_and_file_binding_coexist_without_duplicates() {
    let root = scratch("merge");
    let from_file = opsdesk_identity::KeyPair::from_seed(&[5u8; 32]);
    let from_cli = opsdesk_identity::KeyPair::from_seed(&[6u8; 32]);
    write_keys(
        &root,
        "control",
        &opsdesk_identity::openssh::public_line(&from_file.public_bytes(), "file@ws"),
    );

    let mut roles = Roles {
        control: vec![from_cli.fingerprint()],
        monitor: Vec::new(),
    };
    roles.absorb(
        read_authorized(&root, "control"),
        read_authorized(&root, "monitor"),
    );
    // 再并一次，模拟重启：不该长出重复项
    roles.absorb(
        read_authorized(&root, "control"),
        read_authorized(&root, "monitor"),
    );

    assert_eq!(roles.control.len(), 2, "命令行一把 + 文件一把，去重后仍是两把");
    assert_eq!(roles.role_of(&from_cli.public_bytes()), Some(Role::Control));
    assert_eq!(roles.role_of(&from_file.public_bytes()), Some(Role::Control));
}

#[test]
fn an_unbound_key_is_rejected() {
    let root = scratch("unbound");
    write_keys(&root, "control", "# 空授权\n");
    let stranger = opsdesk_identity::KeyPair::from_seed(&[1u8; 32]).public_bytes();

    let mut roles = Roles::default();
    roles.absorb(
        read_authorized(&root, "control"),
        read_authorized(&root, "monitor"),
    );

    assert_eq!(roles.role_of(&stranger), None);
    assert!(roles.is_empty(), "没有授权时 Roles 应当是空的，启动会告警");
}

#[test]
fn a_missing_file_is_empty_not_an_error() {
    let root = scratch("missing");
    let mut roles = Roles::default();
    roles.absorb(
        read_authorized(&root, "control"),
        read_authorized(&root, "monitor"),
    );
    assert!(roles.is_empty());
}

#[test]
fn merge_replaces_the_row_of_a_regenerated_default_key() {
    // 场景：包里的默认公钥换了一版（重跑 0-gen-default-keys 或换发布包），旧默认公钥那一行必须消失，
    // 但第三方公钥与 # 注释要原样留着。
    let dir = scratch("merge-default");
    let keys = dir.join("keys");
    std::fs::create_dir_all(&keys).unwrap();

    let old_default = opsdesk_identity::KeyPair::from_seed(&[11u8; 32]);
    let new_default = opsdesk_identity::KeyPair::from_seed(&[12u8; 32]);
    let third = opsdesk_identity::KeyPair::from_seed(&[13u8; 32]);

    let file = keys.join("control_authorized_keys");
    let body = format!(
        "# 手工维护的注释\n{}\n{}\n",
        opsdesk_identity::openssh::public_line(&old_default.public_bytes(), "defaultControl"),
        opsdesk_identity::openssh::public_line(&third.public_bytes(), "someone@laptop"),
    );
    std::fs::write(&file, body).unwrap();

    let new_pub = keys.join("defaultControl.pub");
    std::fs::write(
        &new_pub,
        format!(
            "{}\n",
            opsdesk_identity::openssh::public_line(&new_default.public_bytes(), "defaultControl")
        ),
    )
    .unwrap();

    let (removed, added) = opsdesk_host_app::merge_authorized(
        &file,
        &[new_pub],
        &["defaultControl".to_string()],
    )
    .unwrap();
    assert_eq!(removed, 1, "旧默认公钥那一行应该被换掉");
    assert_eq!(added, 1);

    let got = std::fs::read_to_string(&file).unwrap();
    assert!(got.contains("# 手工维护的注释"), "注释要保留：{got}");
    assert!(got.contains("someone@laptop"), "第三方公钥要保留：{got}");
    assert!(
        got.contains("defaultControl") && got.lines().filter(|l| l.contains("defaultControl")).count() == 1,
        "只应剩一行默认公钥：{got}"
    );
    assert!(!got.contains("ssh-ed25519 ") || got.lines().filter(|l| l.starts_with("ssh-ed25519")).count() == 2);
}

/// `--add` 给错文件时必须报错，不能"删掉旧行、新行没写进去"还报成功。
///
/// 安装脚本会用这个返回值决定是否 `exit /b 9`；旧实现只 warn 一下就继续，
/// 现场结果是"安装完成"但谁也连不上（known-issues 第 8 条）。
#[test]
fn a_pub_file_that_is_not_a_public_key_is_an_error() {
    let keys = scratch("badpub");
    let file = keys.join("control_authorized_keys");
    let kp = opsdesk_identity::KeyPair::from_seed(&[5u8; 32]);
    let body = format!(
        "{}\n{}\n",
        opsdesk_identity::openssh::public_line(&kp.public_bytes(), "defaultControl"),
        opsdesk_identity::openssh::public_line(&kp.public_bytes(), "someone@laptop"),
    );
    std::fs::write(&file, &body).unwrap();

    let bad = keys.join("defaultControl.pub");
    // 典型的拿错文件：私钥（hex 种子）而不是 .pub。
    std::fs::write(&bad, kp.seed_hex()).unwrap();

    let err = opsdesk_host_app::merge_authorized(&file, &[bad], &["defaultControl".to_string()])
        .expect_err("非法公钥必须报错");
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        body,
        "报错时不能动原授权文件"
    );
}

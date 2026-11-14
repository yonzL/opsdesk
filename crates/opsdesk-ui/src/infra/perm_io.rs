//! 钥匙表落盘：`keys.json`（**只有两把钥匙 + 信任目标**）。
//!
//! 简化后没有 grant 矩阵了：角色写在钥匙上（控制/监视），
//! TOFU 的 known_hosts 单独一段。文件小到可以直接看/手改。

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::state::perm::{Authorizer, Role};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PermFile {
    #[serde(default)]
    pub keys: Vec<KeyEntry>,
    /// known_hosts：`[{"target":"ip:port","fp":"..."}]`
    #[serde(default)]
    pub known_hosts: Vec<KnownHost>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct KeyEntry {
    pub fp: String,
    #[serde(default)]
    pub label: String,
    /// `control` | `monitor`
    #[serde(default = "default_role")]
    pub role: String,
}

fn default_role() -> String {
    "monitor".to_string()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct KnownHost {
    pub target: String,
    pub fp: String,
}

/// 字符串 ↔ 角色。
pub fn role_to_str(role: Role) -> &'static str {
    match role {
        Role::Control => "control",
        Role::Monitor => "monitor",
    }
}

pub fn role_from_str(s: &str) -> Role {
    match s.trim().to_ascii_lowercase().as_str() {
        "control" => Role::Control,
        _ => Role::Monitor,
    }
}

impl PermFile {
    pub fn from_authorizer(a: &Authorizer) -> Self {
        PermFile {
            keys: a
                .keys()
                .iter()
                .map(|k| KeyEntry {
                    fp: k.fp.clone(),
                    label: k.label.clone(),
                    role: role_to_str(k.role).to_string(),
                })
                .collect(),
            known_hosts: a
                .hosts()
                .map(|(target, fp)| KnownHost {
                    target: target.clone(),
                    fp: fp.clone(),
                })
                .collect(),
        }
    }

    /// 同一指纹被写了**两个不同角色**的条目，返回这些指纹。
    ///
    /// 这是唯一的致命误配：同一把钥匙没法区分"控制"和"监视"。
    /// 现场表现可能是"控制不了"（被降级），更糟的是"值班室钥匙能操作"（被升级）。
    pub fn duplicate_keys(&self) -> Vec<String> {
        let mut seen: std::collections::BTreeMap<&str, &str> = Default::default();
        let mut dups: Vec<String> = Vec::new();
        for k in &self.keys {
            let role = role_to_str(role_from_str(&k.role));
            match seen.get(k.fp.as_str()) {
                Some(prev) if *prev != role => {
                    if !dups.iter().any(|d| d == &k.fp) {
                        dups.push(k.fp.clone());
                    }
                }
                Some(_) => {}
                None => {
                    seen.insert(k.fp.as_str(), role);
                }
            }
        }
        dups
    }

    /// 还原成内存模型。
    ///
    /// 重复指纹一律取**更严格的角色（监视）**：fail-safe，宁可少给权限。
    /// 之所以不直接报错，是因为现场最怕"程序起不来"——但要留下警告日志。
    pub fn to_authorizer(&self) -> Authorizer {
        let dups = self.duplicate_keys();
        let mut a = Authorizer::new();
        for k in &self.keys {
            let mut role = role_from_str(&k.role);
            if dups.contains(&k.fp) {
                role = Role::Monitor;
            }
            a.install_key(k.fp.clone(), k.label.clone(), role);
        }
        if !dups.is_empty() {
            tracing::warn!(
                keys = ?dups,
                "keys.json 里同一指纹出现多个角色，已按更严格的「监视」处理"
            );
        }
        for h in &self.known_hosts {
            a.bind_host(h.target.clone(), h.fp.clone());
        }
        a
    }

    pub fn load(path: &Path) -> anyhow::Result<Self> {
        Ok(serde_json::from_str(&std::fs::read_to_string(path)?)?)
    }

    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        std::fs::write(path, serde_json::to_string_pretty(self)?)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_keeps_roles_and_hosts() {
        let mut a = Authorizer::new();
        a.install_key("k1", "控制钥匙", Role::Control);
        a.install_key("k2", "监视钥匙", Role::Monitor);
        a.bind_host("10.0.0.1:21118", "h1");

        let back = PermFile::from_authorizer(&a).to_authorizer();
        assert_eq!(back.role_of("k1"), Some(Role::Control));
        assert_eq!(back.role_of("k2"), Some(Role::Monitor));
        assert_eq!(back.known_host("10.0.0.1:21118"), Some("h1"));
    }

    #[test]
    fn save_and_load_on_disk_with_readable_chinese() {
        let dir = std::env::temp_dir().join(format!("opsdesk-perm2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("keys.json");

        let mut a = Authorizer::new();
        a.install_key("k1", "控制钥匙（运维机）", Role::Control);
        PermFile::from_authorizer(&a).save(&path).expect("保存");

        let text = std::fs::read_to_string(&path).expect("读回");
        assert!(text.contains("控制钥匙"), "中文不转义");
        assert!(text.contains("\"control\""), "角色写成可读字符串");

        let back = PermFile::load(&path).expect("加载").to_authorizer();
        assert_eq!(back.role_of("k1"), Some(Role::Control));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_role_defaults_to_monitor() {
        // 手写文件漏了 role 时，默认给最小权限（监视），不给控制
        let f: PermFile =
            serde_json::from_str(r#"{"keys":[{"fp":"k9","label":"x"}]}"#).expect("可解析");
        assert_eq!(f.to_authorizer().role_of("k9"), Some(Role::Monitor));
    }

    #[test]
    fn same_key_in_two_roles_is_downgraded_to_monitor() {
        // 同一把钥匙既写控制又写监视：取更严格的监视（fail-safe）
        let json = r#"{"keys":[
            {"fp":"k-dup","label":"被误配两次","role":"control"},
            {"fp":"k-dup","label":"被误配两次","role":"monitor"}
        ]}"#;
        let f: PermFile = serde_json::from_str(json).expect("可解析");
        assert_eq!(f.duplicate_keys(), vec!["k-dup".to_string()]);
        assert_eq!(f.to_authorizer().role_of("k-dup"), Some(Role::Monitor));
    }

    #[test]
    fn unique_keys_keep_their_roles() {
        let json = r#"{"keys":[
            {"fp":"k1","role":"control"},
            {"fp":"k2","role":"monitor"}
        ]}"#;
        let f: PermFile = serde_json::from_str(json).expect("可解析");
        assert!(f.duplicate_keys().is_empty());
        let a = f.to_authorizer();
        assert_eq!(a.role_of("k1"), Some(Role::Control));
        assert_eq!(a.role_of("k2"), Some(Role::Monitor));
    }

    #[test]
    fn same_role_twice_is_not_a_duplicate() {
        let json = r#"{"keys":[
            {"fp":"k1","role":"control"},
            {"fp":"k1","role":"control"}
        ]}"#;
        let f: PermFile = serde_json::from_str(json).expect("可解析");
        assert!(f.duplicate_keys().is_empty(), "同角色重复不算误配");
        assert_eq!(f.to_authorizer().role_of("k1"), Some(Role::Control));
    }

    #[test]
    fn empty_file_is_tolerated() {
        let f: PermFile = serde_json::from_str("{}").expect("空对象可解析");
        assert_eq!(f.to_authorizer().key_count(), 0);
    }
}

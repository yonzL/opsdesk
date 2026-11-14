//! 密钥登记表落盘：`keys.json`。
//!
//! 简化后的结构（控制端视角）：
//! ```json
//! {
//!   "default": "运维密钥",
//!   "keys": [
//!     { "name": "运维密钥", "role": "control", "path": "keys/ops_ctrl.id" },
//!     { "name": "值班密钥", "role": "monitor", "path": "keys/duty_mon.id" }
//!   ],
//!   "known_hosts": [ { "target": "10.0.0.7:21118", "fp": "SHA256:..." } ]
//! }
//! ```
//!
//! 没有"目标 × 能力"矩阵：能力由被控端按公钥裁决，这里只登记用哪把钥匙。

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::state::perm::{KeyRegistry, KeySpec, Role};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PermFile {
    /// 默认密钥名称（通讯录里没填的主机用它）
    #[serde(default)]
    pub default: Option<String>,
    #[serde(default)]
    pub keys: Vec<KeyEntry>,
    #[serde(default)]
    pub known_hosts: Vec<KnownHost>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct KeyEntry {
    pub name: String,
    /// `control` | `monitor`
    #[serde(default = "default_role")]
    pub role: String,
    #[serde(default)]
    pub path: String,
}

fn default_role() -> String {
    "monitor".to_string()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct KnownHost {
    pub target: String,
    pub fp: String,
}

impl PermFile {
    pub fn from_registry(r: &KeyRegistry) -> Self {
        PermFile {
            default: r.default_key().map(|s| s.to_string()),
            keys: r
                .keys()
                .iter()
                .map(|k| KeyEntry {
                    name: k.name.clone(),
                    role: k.role.as_str().to_string(),
                    path: k.path.clone(),
                })
                .collect(),
            known_hosts: r
                .hosts()
                .map(|(target, fp)| KnownHost {
                    target: target.clone(),
                    fp: fp.clone(),
                })
                .collect(),
        }
    }

    pub fn to_registry(&self) -> KeyRegistry {
        let mut r = KeyRegistry::new();
        for k in &self.keys {
            r.upsert(KeySpec {
                name: k.name.clone(),
                role: Role::from_str(&k.role),
                path: k.path.clone(),
            });
        }
        if let Some(d) = &self.default {
            if r.set_default(Some(d.clone())) == false {
                tracing::warn!(name = %d, "keys.json 的默认密钥不存在，已忽略");
            }
        }
        for h in &self.known_hosts {
            r.bind_host(h.target.clone(), h.fp.clone());
        }
        r
    }

    /// 同一名称出现多次且角色不同的，返回这些名称（取更严格的监视）。
    pub fn conflicting_names(&self) -> Vec<String> {
        let mut seen: std::collections::BTreeMap<&str, &str> = Default::default();
        let mut dups = Vec::new();
        for k in &self.keys {
            let role = Role::from_str(&k.role).as_str();
            match seen.get(k.name.as_str()) {
                Some(prev) if *prev != role => {
                    if !dups.iter().any(|d| d == &k.name) {
                        dups.push(k.name.clone());
                    }
                }
                Some(_) => {}
                None => {
                    seen.insert(k.name.as_str(), role);
                }
            }
        }
        dups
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
    fn roundtrip_keeps_names_roles_default_and_hosts() {
        let mut r = KeyRegistry::new();
        r.upsert(KeySpec {
            name: "运维密钥".into(),
            role: Role::Control,
            path: "a.id".into(),
        });
        r.upsert(KeySpec {
            name: "值班密钥".into(),
            role: Role::Monitor,
            path: "b.id".into(),
        });
        r.set_default(Some("运维密钥".into()));
        r.bind_host("10.0.0.7:21118", "h7");

        let back = PermFile::from_registry(&r).to_registry();
        assert_eq!(back.default_key(), Some("运维密钥"));
        assert_eq!(back.get("值班密钥").unwrap().role, Role::Monitor);
        assert_eq!(back.known_host("10.0.0.7:21118"), Some("h7"));
    }

    #[test]
    fn save_and_load_with_readable_chinese() {
        let dir = std::env::temp_dir().join(format!("opsdesk-keys-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("keys.json");

        let mut r = KeyRegistry::new();
        r.upsert(KeySpec {
            name: "运维密钥".into(),
            role: Role::Control,
            path: "keys/ops.id".into(),
        });
        PermFile::from_registry(&r).save(&path).expect("保存");

        let text = std::fs::read_to_string(&path).expect("读回");
        assert!(text.contains("运维密钥"), "中文不转义");
        assert!(text.contains("\"control\""));

        let back = PermFile::load(&path).expect("加载").to_registry();
        assert_eq!(back.get("运维密钥").unwrap().role, Role::Control);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn default_pointing_to_missing_key_is_ignored() {
        let f: PermFile =
            serde_json::from_str(r#"{"default":"没有的","keys":[{"name":"k","role":"control"}]}"#)
                .expect("可解析");
        let r = f.to_registry();
        assert_eq!(r.default_key(), None);
        assert!(r.resolve("").is_err(), "默认密钥失效后应报错");
    }

    #[test]
    fn conflicting_roles_for_same_name_are_reported() {
        let f: PermFile = serde_json::from_str(
            r#"{"keys":[
                {"name":"同名","role":"control"},
                {"name":"同名","role":"monitor"}
            ]}"#,
        )
        .expect("可解析");
        assert_eq!(f.conflicting_names(), vec!["同名".to_string()]);
        // 后写覆盖前写，但界面会通过 conflicting_names 提示
        assert_eq!(f.to_registry().get("同名").unwrap().role, Role::Monitor);
    }

    #[test]
    fn missing_role_defaults_to_monitor() {
        let f: PermFile =
            serde_json::from_str(r#"{"keys":[{"name":"k9"}]}"#).expect("可解析");
        assert_eq!(f.to_registry().get("k9").unwrap().role, Role::Monitor);
    }
}

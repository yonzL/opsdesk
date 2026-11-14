//! 密钥表落盘：`keys.json`——**只有密钥（名字/路径/备注）+ 默认项 + 信任目标**。
//!
//! 没有角色、没有授权矩阵：权限由服务端按公钥绑定的角色决定。
//!
//! ```json
//! {
//!   "default": "运维密钥",
//!   "keys": [
//!     { "name": "运维密钥", "path": "keys/ops.id", "note": "控制用" },
//!     { "name": "值班密钥", "path": "keys/duty.id", "note": "值班室保管" }
//!   ],
//!   "known_hosts": [ { "target": "10.0.0.7:21118", "fp": "SHA256:..." } ]
//! }
//! ```

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::state::perm::{KeyRegistry, KeySpec};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PermFile {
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
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub note: String,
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
                    path: k.path.clone(),
                    note: k.note.clone(),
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
                path: k.path.clone(),
                note: k.note.clone(),
            });
        }
        if let Some(d) = &self.default {
            if !r.set_default(Some(d.clone())) {
                tracing::warn!(name = %d, "keys.json 的默认密钥不存在，已忽略");
            }
        }
        for h in &self.known_hosts {
            r.bind_host(h.target.clone(), h.fp.clone());
        }
        r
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
    fn roundtrip_keeps_names_paths_notes_default_hosts() {
        let mut r = KeyRegistry::new();
        r.upsert(KeySpec {
            name: "运维密钥".into(),
            path: "a.id".into(),
            note: "控制用".into(),
        });
        r.set_default(Some("运维密钥".into()));
        r.bind_host("10.0.0.7:21118", "h7");

        let back = PermFile::from_registry(&r).to_registry();
        assert_eq!(back.default_key(), Some("运维密钥"));
        assert_eq!(back.get("运维密钥").unwrap().note, "控制用");
        assert_eq!(back.known_host("10.0.0.7:21118"), Some("h7"));
    }

    #[test]
    fn file_has_no_role_field() {
        let mut r = KeyRegistry::new();
        r.upsert(KeySpec {
            name: "k".into(),
            path: "p".into(),
            note: String::new(),
        });
        let text = serde_json::to_string(&PermFile::from_registry(&r)).unwrap();
        assert!(!text.contains("role"), "客户端文件里不该有角色字段：{text}");
        assert!(!text.contains("caps"), "也不该有能力位：{text}");
    }

    #[test]
    fn save_and_load_with_readable_chinese() {
        let dir = std::env::temp_dir().join(format!("opsdesk-keys2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("keys.json");

        let mut r = KeyRegistry::new();
        r.upsert(KeySpec {
            name: "运维密钥".into(),
            path: "keys/ops.id".into(),
            note: "控制用".into(),
        });
        PermFile::from_registry(&r).save(&path).expect("保存");

        let text = std::fs::read_to_string(&path).expect("读回");
        assert!(text.contains("运维密钥") && text.contains("控制用"));

        let back = PermFile::load(&path).expect("加载").to_registry();
        assert_eq!(back.key_count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn default_pointing_to_missing_key_is_ignored() {
        let f: PermFile =
            serde_json::from_str(r#"{"default":"没有的","keys":[{"name":"k"}]}"#).expect("可解析");
        let r = f.to_registry();
        assert_eq!(r.default_key(), None);
        assert!(r.resolve("").is_err());
    }

    #[test]
    fn old_files_with_role_are_tolerated() {
        // 兼容上一版留下的 role 字段：忽略它即可
        let f: PermFile = serde_json::from_str(
            r#"{"keys":[{"name":"k","path":"p","role":"control","caps":12}]}"#,
        )
        .expect("多余字段应被忽略");
        assert_eq!(f.to_registry().key_count(), 1);
    }
}

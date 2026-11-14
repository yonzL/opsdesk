//! 权限表的落盘：`keys.json`（公钥 + 授权 + known_hosts）。
//!
//! 为什么单独一个文件：通讯录（`book.json`）是"有哪些机器"，
//! 权限是"谁能在哪台机器上做什么"，两者变更节奏不同（权限要审计、可回滚）。
//! 与审计日志分开（`docs/25-decisions.md` L3）。

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::state::perm::Authorizer;

/// 磁盘格式。故意字段名直白，方便人工检查/手改。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PermFile {
    /// 已安装的公钥：`[{"fp":"...","label":"控制钥匙"}]`
    #[serde(default)]
    pub keys: Vec<KeyEntry>,
    #[serde(default)]
    pub grants: Vec<GrantEntry>,
    /// known_hosts：`[{"target":"ip:port","fp":"..."}]`
    #[serde(default)]
    pub known_hosts: Vec<KnownHost>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct KeyEntry {
    pub fp: String,
    #[serde(default)]
    pub label: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GrantEntry {
    pub target: String,
    pub key_fp: String,
    /// 能力位图
    pub caps: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct KnownHost {
    pub target: String,
    pub fp: String,
}

impl PermFile {
    /// 从内存模型导出。
    pub fn from_authorizer(a: &Authorizer) -> Self {
        let mut f = PermFile::default();
        for (fp, label) in a.installed_keys() {
            f.keys.push(KeyEntry {
                fp: fp.clone(),
                label: label.clone(),
            });
        }
        for g in a.grants() {
            f.grants.push(GrantEntry {
                target: g.target.clone(),
                key_fp: g.key_fp.clone(),
                caps: g.caps,
            });
        }
        for (target, fp) in a.known_hosts() {
            f.known_hosts.push(KnownHost {
                target: target.clone(),
                fp: fp.clone(),
            });
        }
        f
    }

    /// 还原成内存模型。
    pub fn to_authorizer(&self) -> Authorizer {
        let mut a = Authorizer::new();
        for k in &self.keys {
            a.install_key(k.fp.clone(), k.label.clone());
        }
        for g in &self.grants {
            a.grant(g.target.clone(), g.key_fp.clone(), g.caps);
        }
        for h in &self.known_hosts {
            a.bind_host(h.target.clone(), h.fp.clone());
        }
        a
    }

    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path)?;
        Ok(serde_json::from_str(&text)?)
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
    use crate::state::perm::{CAP_CONTROL, CAP_VIEW, CONTROL_CAPS, MONITOR_CAPS};

    #[test]
    fn roundtrip_preserves_keys_grants_and_hosts() {
        let mut a = Authorizer::new();
        a.install_key("k-ctrl", "控制钥匙");
        a.install_key("k-mon", "监视钥匙");
        a.grant("10.0.0.1:21118", "k-ctrl", CONTROL_CAPS);
        a.grant("10.0.0.1:21118", "k-mon", MONITOR_CAPS);
        a.bind_host("10.0.0.1:21118", "hfp-1");

        let file = PermFile::from_authorizer(&a);
        let back = file.to_authorizer();

        assert_eq!(back.install_key_count(), 2);
        assert_eq!(back.caps_for("10.0.0.1:21118", "k-ctrl"), CONTROL_CAPS);
        assert_eq!(back.caps_for("10.0.0.1:21118", "k-mon"), MONITOR_CAPS);
        assert_eq!(back.known_host("10.0.0.1:21118"), Some("hfp-1"));
    }

    #[test]
    fn save_and_load_on_disk() {
        let dir = std::env::temp_dir().join(format!("opsdesk-perm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("keys.json");

        let mut a = Authorizer::new();
        a.install_key("k1", "控制钥匙");
        a.grant("t1", "k1", CAP_VIEW | CAP_CONTROL);
        a.bind_host("t1", "h1");
        PermFile::from_authorizer(&a).save(&path).expect("保存");

        let text = std::fs::read_to_string(&path).expect("读回");
        assert!(text.contains("控制钥匙"), "中文备注要可读（不转义成 \\u）");

        let loaded = PermFile::load(&path).expect("加载").to_authorizer();
        assert_eq!(loaded.caps_for("t1", "k1"), CAP_VIEW | CAP_CONTROL);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn empty_or_missing_fields_are_tolerated() {
        // 手写的残缺文件也要能读（默认值兜底）
        let f: PermFile = serde_json::from_str("{}").expect("空对象可解析");
        assert!(f.keys.is_empty());
        assert!(f.to_authorizer().install_key_count() == 0);
    }
}

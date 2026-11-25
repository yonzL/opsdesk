//! 升级账本：控制端记住自己给每台被控端推过哪个版本。
//!
//! 版本号刻意不进 `Hello`（`docs/design/decisions.md` 的 G6）：协议已固化，
//! 而且"我记得推了什么"是控制端本地的账，不该让被控端为它多背一个字段。
//! 健康判据因此是"推完之后还连得上"。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// 一次推送留下的记录。
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpgradeRecord {
    /// 版本号，从升级包文件名或 exe 的版本串里取
    pub version: String,
    /// 推过去的 `opsdesk-host.exe` 的 SHA256（小写十六进制）
    pub sha256: String,
    /// 推送时刻（Unix 毫秒）
    pub pushed_at_ms: u64,
}

impl UpgradeRecord {
    /// 一行的简短描述，直接拿去显示在主机行上。
    pub fn label(&self) -> String {
        if self.version.is_empty() {
            self.sha256.chars().take(8).collect()
        } else {
            self.version.clone()
        }
    }
}

/// 账本本体。键是 `ip:port`（与通讯录里的 `addr` 一致）。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct UpgradeLedger {
    #[serde(skip)]
    path: Option<PathBuf>,
    records: BTreeMap<String, UpgradeRecord>,
}

impl UpgradeLedger {
    /// 从磁盘读。文件不存在或读不懂都当空账本——这不是关键数据，
    /// 坏了就重推一次，没必要让整个控制端起不来。
    pub fn load(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let mut ledger = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice::<UpgradeLedger>(&bytes).unwrap_or_default(),
            Err(_) => UpgradeLedger::default(),
        };
        ledger.path = Some(path);
        ledger
    }

    /// 只读一份内容（给测试与导入用）。
    pub fn from_json(bytes: &[u8]) -> Self {
        serde_json::from_slice(bytes).unwrap_or_default()
    }

    /// 记一条并落盘。
    pub fn record(
        &mut self,
        addr: &str,
        record: UpgradeRecord,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.records.insert(addr.to_string(), record);
        self.flush()
    }

    /// 查一台机器上次推的是什么。
    pub fn get(&self, addr: &str) -> Option<&UpgradeRecord> {
        self.records.get(addr)
    }

    /// 全部记录（按地址排序，便于显示）。
    pub fn iter(&self) -> impl Iterator<Item = (&String, &UpgradeRecord)> {
        self.records.iter()
    }

    /// 写回磁盘。没有路径的账本（`from_json` 造的）写不出去，直接成功。
    pub fn flush(&self) -> Result<(), Box<dyn std::error::Error>> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let bytes = serde_json::to_vec_pretty(self)?;
        std::fs::write(path, bytes)?;
        Ok(())
    }

    /// 从升级包文件名里猜版本号：`opsDesk-1.1.0-upgrade.zip` → `1.1.0`。
    pub fn version_from_package_name(name: &str) -> Option<String> {
        let stem = name.strip_suffix(".zip").unwrap_or(name);
        let stem = stem.strip_suffix("-upgrade").unwrap_or(stem);
        let rest = stem.rsplit('-').next()?;
        if rest.is_empty() || rest == stem {
            return None;
        }
        Some(rest.to_string())
    }
}

/// 默认账本路径：exe 同目录（与通讯录、known_hosts 一个规矩）。
pub fn default_ledger_path(exe_dir: &Path) -> PathBuf {
    exe_dir.join("upgrade-ledger.json")
}

/// 推送成功后顺手记账——只认升级包的三个文件落在 `upgrade` 目录那一种。
///
/// 判断依据是"推到哪、推的是什么"，不是"用户点的是哪个按钮"：运维照着
/// 部署文档手工把文件推进 `inbox\upgrade\` 的场景同样要能记上。
pub fn note_push_if_upgrade(addr: &str, file_name: &str, dest: &str, sha256: &str) {
    let is_host_exe = file_name.eq_ignore_ascii_case("opsdesk-host.exe");
    let into_upgrade = dest.replace('\\', "/").to_ascii_lowercase().contains("/upgrade/");
    if !(is_host_exe && into_upgrade) {
        return;
    }
    let Some(dir) = crate::infra::book_io::exe_dir() else {
        return;
    };
    let mut ledger = UpgradeLedger::load(default_ledger_path(&dir));
    let version = ledger
        .get(addr)
        .map(|r| r.version.clone())
        .unwrap_or_default();
    let pushed_at_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let _ = ledger.record(
        addr,
        UpgradeRecord {
            version,
            sha256: sha256.to_ascii_lowercase(),
            pushed_at_ms,
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(v: &str, sha: &str) -> UpgradeRecord {
        UpgradeRecord {
            version: v.into(),
            sha256: sha.into(),
            pushed_at_ms: 1,
        }
    }

    #[test]
    fn record_then_read_back() {
        let dir = std::env::temp_dir().join(format!("opsdesk-ledger-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("upgrade-ledger.json");
        let mut ledger = UpgradeLedger::load(&path);
        ledger.record("10.0.0.1:21118", rec("1.1.0", "abc")).unwrap();

        let again = UpgradeLedger::load(&path);
        assert_eq!(
            again.get("10.0.0.1:21118"),
            Some(&rec("1.1.0", "abc")),
            "写进去的账没读回来"
        );
        assert!(again.get("10.0.0.2:21118").is_none(), "没推过的机器不该有记录");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn broken_file_is_an_empty_ledger() {
        let dir = std::env::temp_dir().join(format!("opsdesk-ledger-bad-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("upgrade-ledger.json");
        std::fs::write(&path, b"{ not json").unwrap();

        let ledger = UpgradeLedger::load(&path);
        assert_eq!(ledger.iter().count(), 0, "坏文件应该当空账本，而不是让控制端起不来");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn version_is_taken_from_the_package_name() {
        assert_eq!(
            UpgradeLedger::version_from_package_name("opsDesk-1.1.0-upgrade.zip"),
            Some("1.1.0".into())
        );
        assert_eq!(
            UpgradeLedger::version_from_package_name("opsDesk-1.2.0-upgrade"),
            Some("1.2.0".into())
        );
        assert_eq!(UpgradeLedger::version_from_package_name("random.zip"), None);
    }

    #[test]
    fn label_falls_back_to_the_hash() {
        assert_eq!(rec("1.1.0", "abcdef012345").label(), "1.1.0");
        assert_eq!(rec("", "abcdef012345").label(), "abcdef01");
    }
}

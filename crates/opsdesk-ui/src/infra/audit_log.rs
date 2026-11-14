//! 审计日志：`audit-YYYY-MM-DD.log`，一行一条 JSON。
//!
//! 与分发日志分开（决策 L3）：`audit-*` 记"谁在什么时候用哪把密钥连了哪台、结果如何"，
//! `push-*` 记"哪台收到了什么文件、多久、校验过没有"。
//!
//! 审计主体（决策）：控制台机器名 + IP + Windows 登录名，**加上本次会话用的密钥名称**——
//! 密钥相当于密码，出事要能追到是哪把泄露的。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::infra::logfile;

/// 一次会话的审计记录。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct AuditRecord {
    /// 时间（RFC3339 的简化版：`YYYY-MM-DDTHH:MM:SSZ`）
    pub ts: String,
    /// 控制台机器名
    pub actor_host: String,
    /// 控制台 IP（拿不到就写 unknown）
    pub actor_ip: String,
    /// Windows 登录名
    pub actor_user: String,
    /// 目标 `ip:port`
    pub target: String,
    /// **本次会话用的密钥名称**（空 = 用了默认密钥）
    pub key_name: String,
    /// 意图：`control` | `monitor`（界面选择，不代表权限）
    pub intent: String,
    /// 结果：`opened` | `denied` | `failed`
    pub result: String,
    /// 说明（拒绝原因等）
    pub note: String,
}

impl AuditRecord {
    pub fn to_line(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".into())
    }

    /// 组装本机身份部分（机器名 / IP / 登录名）。
    pub fn local_actor() -> (String, String, String) {
        let host = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "unknown".into());
        let user = std::env::var("USERNAME").unwrap_or_else(|_| "unknown".into());
        (host, "unknown".to_string(), user)
    }
}

/// 追加一条审计记录（按天切、超限再切）。
pub fn append(dir: &Path, record: &AuditRecord) -> std::io::Result<PathBuf> {
    logfile::append_line(
        dir,
        "audit",
        &logfile::today(),
        &record.to_line(),
        logfile::MAX_BYTES,
    )
}

/// 读某一天（或全部）的审计记录，供界面查看。
///
/// 只读最近 `limit` 行，且倒序（最新在前）；文件不存在就返回空。
pub fn tail(dir: &Path, limit: usize) -> Vec<AuditRecord> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|it| {
            it.filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .map(|n| n.starts_with("audit-") && n.ends_with(".log"))
                        .unwrap_or(false)
                })
                .collect()
        })
        .unwrap_or_default();
    files.sort();

    let mut out: Vec<AuditRecord> = Vec::new();
    for f in files.iter().rev() {
        let Ok(text) = std::fs::read_to_string(f) else {
            continue;
        };
        for line in text.lines().rev() {
            if out.len() >= limit {
                return out;
            }
            if let Ok(r) = serde_json::from_str::<AuditRecord>(line) {
                out.push(r);
            }
        }
    }
    out
}

/// 清理过期审计文件（保留 90 天）。
pub fn cleanup(dir: &Path) -> usize {
    let Ok(it) = std::fs::read_dir(dir) else {
        return 0;
    };
    let names: Vec<String> = it
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().to_str().map(|s| s.to_string()))
        .collect();
    let olds = logfile::expired(&names, "audit", &logfile::today(), logfile::KEEP_DAYS);
    let mut n = 0;
    for name in olds {
        if std::fs::remove_file(dir.join(name)).is_ok() {
            n += 1;
        }
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(key: &str, intent: &str) -> AuditRecord {
        AuditRecord {
            ts: "2026-11-15T10:00:00Z".into(),
            actor_host: "OPS-PC".into(),
            actor_ip: "192.168.99.1".into(),
            actor_user: "dev".into(),
            target: "10.0.0.7:21118".into(),
            key_name: key.into(),
            intent: intent.into(),
            result: "opened".into(),
            note: String::new(),
        }
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("opsdesk-audit-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn record_serializes_to_single_line_json_with_key_name() {
        let line = rec("值班密钥", "monitor").to_line();
        assert!(!line.contains('\n'));
        let back: AuditRecord = serde_json::from_str(&line).unwrap();
        assert_eq!(back.key_name, "值班密钥", "审计必须能追到用的哪把密钥");
        assert_eq!(back.intent, "monitor");
    }

    #[test]
    fn append_creates_audit_file() {
        let dir = tmp("append");
        let p = append(&dir, &rec("运维密钥", "control")).expect("写审计");
        assert!(p.to_string_lossy().contains("audit-"));
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(text.contains("运维密钥"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tail_returns_newest_first_and_respects_limit() {
        let dir = tmp("tail");
        append(&dir, &rec("k1", "control")).unwrap();
        append(&dir, &rec("k2", "monitor")).unwrap();
        append(&dir, &rec("k3", "control")).unwrap();

        let t = tail(&dir, 2);
        assert_eq!(t.len(), 2);
        assert_eq!(t[0].key_name, "k3", "最新的在前");
        assert_eq!(t[1].key_name, "k2");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tail_on_missing_dir_is_empty_not_panic() {
        assert!(tail(Path::new(":no-such-dir:/audit"), 10).is_empty());
    }

    #[test]
    fn cleanup_removes_only_old_audit_files() {
        let dir = tmp("cleanup");
        std::fs::create_dir_all(&dir).unwrap();
        let old = dir.join("audit-2026-01-01.log");
        let fresh = dir.join(format!("audit-{}.log", logfile::today()));
        std::fs::write(&old, "{}\n").unwrap();
        std::fs::write(&fresh, "{}\n").unwrap();

        let n = cleanup(&dir);
        assert_eq!(n, 1, "只删过期那个");
        assert!(!old.exists());
        assert!(fresh.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_actor_reads_env_or_falls_back() {
        let (host, ip, user) = AuditRecord::local_actor();
        assert!(!host.is_empty());
        assert!(!user.is_empty());
        assert_eq!(ip, "unknown", "IP 暂未实现探测，先占位");
    }
}

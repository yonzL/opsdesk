//! TOFU 信任库：记住每台机器第一次出示的 TLS 证书指纹。
//!
//! 这里管的是**"是不是上次那台机器"**，与 ed25519 身份（"你是谁、什么角色"）是两件事：
//! 证书可以换（重装、迁移），身份密钥不该换；两者都用 `SHA256:` 前缀的同一套指纹写法，
//! 但存在不同的文件里，核对的地方也不同（证书核对在这里，公钥核对在被控端的角色表）。
//!
//! 判定只有三态，没有第四种：
//!
//! * `Trusted` —— 指纹与记录一致，直接连。
//! * `FirstSeen` —— 没有记录。**默认不自动接受**，由上层弹 SSH 风格确认框。
//! * `Mismatch` —— 有记录但指纹变了。这是最需要人看的一态：要么对方重装了系统，
//!   要么中间有人。调用方拿到它应当**拒绝连接**，而不是"更新记录再连"。
//!
//! 换 IP 就是一台新机器（按 `ip:port` 索引），这是刻意的：工控机是静态 IP，
//! 允许"同 IP 换机器自动继承信任"比"多一次确认"危险得多。

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// 单台机器的信任记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostRecord {
    /// TLS 证书 DER 的 `SHA256:` 指纹（与 `opsdesk_identity::fingerprint_of_bytes` 同格式）。
    pub cert_fp: String,
    /// 第一次见到这台机器的时间（毫秒时间戳）。
    pub first_seen_ms: u64,
    /// 最近一次成功连接的时间。
    pub last_seen_ms: u64,
    /// 备注（给人看的，比如"3 号车间 A 线"）。
    #[serde(default)]
    pub note: String,
}

/// 一次核对的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trust {
    /// 指纹一致，可以直接连。
    Trusted,
    /// 库中没有这台机器。是否信任由上层决定（弹窗），本层不自动接受。
    FirstSeen,
    /// 有记录但指纹不同。调用方必须拒绝连接。
    Mismatch { known: String },
}

impl Trust {
    /// 能否直接继续连接。只有 `Trusted` 为真——`FirstSeen` 要人确认，
    /// `Mismatch` 永远不能继续。
    pub fn is_usable(&self) -> bool {
        matches!(self, Trust::Trusted)
    }

    /// 给人看的一句话。
    pub fn describe(&self) -> String {
        match self {
            Trust::Trusted => "证书指纹与记录一致".into(),
            Trust::FirstSeen => "第一次连接这台机器，需要确认指纹".into(),
            Trust::Mismatch { known } => {
                format!("证书指纹变了（记录里是 {known}）。可能是重装系统，也可能是别人在中间")
            }
        }
    }
}

/// `ip:port` → 记录。用 `BTreeMap` 让文件内容稳定，便于 diff 与人工核对。
#[derive(Debug, Default, Serialize, Deserialize)]
struct FileFormat {
    #[serde(default)]
    hosts: BTreeMap<String, HostRecord>,
}

/// 信任库。内存里改，`save()` 落盘。
#[derive(Debug)]
pub struct KnownHosts {
    path: PathBuf,
    hosts: BTreeMap<String, HostRecord>,
}

impl KnownHosts {
    /// 从文件加载。文件不存在视为空库（第一次用就是这样），不该报错。
    pub fn load(path: impl Into<PathBuf>) -> io::Result<Self> {
        let path = path.into();
        let hosts = match fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<FileFormat>(&bytes) {
                Ok(f) => f.hosts,
                Err(e) => {
                    // 解析失败不能当"空库"静默处理：那会让下一次连接变成 FirstSeen，
                    // 而用户的信任记录其实还在文件里。宁可报错让人看。
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("{} 不是有效的 known_hosts: {e}", path.display()),
                    ));
                }
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => BTreeMap::new(),
            Err(e) => return Err(e),
        };
        Ok(Self { path, hosts })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 已记录的机器数量。
    pub fn len(&self) -> usize {
        self.hosts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.hosts.is_empty()
    }

    /// 列出全部记录（按 `ip:port` 排序）。
    pub fn entries(&self) -> impl Iterator<Item = (&String, &HostRecord)> {
        self.hosts.iter()
    }

    pub fn get(&self, target: &str) -> Option<&HostRecord> {
        self.hosts.get(target)
    }

    /// 核对一台机器的证书指纹。
    pub fn check(&self, target: &str, cert_fp: &str) -> Trust {
        match self.hosts.get(target) {
            None => Trust::FirstSeen,
            Some(r) if r.cert_fp == cert_fp => Trust::Trusted,
            Some(r) => Trust::Mismatch {
                known: r.cert_fp.clone(),
            },
        }
    }

    /// 记住（或更新）一台机器并落盘。
    ///
    /// 只在两种情况下该调用：首次确认（`FirstSeen` 且人点了"接受并记住"），
    /// 或用户明确删掉记录后重连。**不要在 `Mismatch` 之后调它**——那等于把告警变成静默。
    pub fn remember(
        &mut self,
        target: &str,
        cert_fp: &str,
        now_ms: u64,
    ) -> io::Result<&HostRecord> {
        let rec = self.hosts.entry(target.to_string()).or_insert_with(|| HostRecord {
            cert_fp: cert_fp.to_string(),
            first_seen_ms: now_ms,
            last_seen_ms: now_ms,
            note: String::new(),
        });
        rec.cert_fp = cert_fp.to_string();
        rec.last_seen_ms = now_ms;
        self.save()?;
        Ok(self.hosts.get(target).expect("just inserted"))
    }

    /// 只更新 `last_seen_ms`（指纹已核对通过时用）。不落盘，避免每次连接都写文件。
    pub fn touch(&mut self, target: &str, now_ms: u64) {
        if let Some(r) = self.hosts.get_mut(target) {
            r.last_seen_ms = now_ms;
        }
    }

    /// 删除记录。返回是否真的删掉了。
    pub fn forget(&mut self, target: &str) -> io::Result<bool> {
        let removed = self.hosts.remove(target).is_some();
        if removed {
            self.save()?;
        }
        Ok(removed)
    }

    pub fn set_note(&mut self, target: &str, note: &str) -> io::Result<bool> {
        match self.hosts.get_mut(target) {
            Some(r) => {
                r.note = note.to_string();
                self.save()?;
                Ok(true)
            }
            None => Ok(false),
        }
    }

    /// 落盘。先写临时文件再 rename，避免写到一半断电留下半个 JSON。
    pub fn save(&self) -> io::Result<()> {
        if let Some(parent) = self.path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let body = serde_json::to_vec_pretty(&FileFormat {
            hosts: self.hosts.clone(),
        })
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let tmp = self.path.with_extension("json.tmp");
        fs::write(&tmp, &body)?;
        fs::rename(&tmp, &self.path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("known_hosts.json");
        (dir, path)
    }

    #[test]
    fn first_seen_then_trusted_then_mismatch() {
        let (_d, path) = temp();
        let mut kh = KnownHosts::load(&path).unwrap();
        let t = "192.168.1.5:21118";
        let fp = "SHA256:AAA";

        assert_eq!(kh.check(t, fp), Trust::FirstSeen);
        assert!(!kh.check(t, fp).is_usable(), "首次见到不能自动当可信");

        kh.remember(t, fp, 1_000).unwrap();
        assert_eq!(kh.check(t, fp), Trust::Trusted);
        assert!(kh.check(t, fp).is_usable());

        assert_eq!(
            kh.check(t, "SHA256:BBB"),
            Trust::Mismatch {
                known: "SHA256:AAA".into()
            }
        );
        assert!(!kh.check(t, "SHA256:BBB").is_usable());
    }

    #[test]
    fn records_survive_reload() {
        let (_d, path) = temp();
        {
            let mut kh = KnownHosts::load(&path).unwrap();
            kh.remember("a:1", "SHA256:A", 10).unwrap();
            kh.remember("b:2", "SHA256:B", 20).unwrap();
        }
        let kh = KnownHosts::load(&path).unwrap();
        assert_eq!(kh.len(), 2);
        assert_eq!(kh.check("a:1", "SHA256:A"), Trust::Trusted);
        assert_eq!(kh.check("b:2", "SHA256:B"), Trust::Trusted);
    }

    #[test]
    fn forget_removes_and_persists() {
        let (_d, path) = temp();
        let mut kh = KnownHosts::load(&path).unwrap();
        kh.remember("a:1", "SHA256:A", 10).unwrap();
        assert!(kh.forget("a:1").unwrap());
        assert!(!kh.forget("a:1").unwrap(), "删第二次要返回 false");
        assert_eq!(KnownHosts::load(&path).unwrap().len(), 0);
    }

    #[test]
    fn corrupt_file_is_an_error_not_an_empty_library() {
        let (_d, path) = temp();
        fs::write(&path, b"{ this is not json").unwrap();
        let err = KnownHosts::load(&path).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn missing_file_is_empty_library() {
        let (_d, path) = temp();
        let kh = KnownHosts::load(&path).unwrap();
        assert!(kh.is_empty());
    }

    #[test]
    fn touch_updates_last_seen_without_changing_fingerprint() {
        let (_d, path) = temp();
        let mut kh = KnownHosts::load(&path).unwrap();
        kh.remember("a:1", "SHA256:A", 10).unwrap();
        kh.touch("a:1", 99);
        let rec = kh.get("a:1").unwrap();
        assert_eq!(rec.cert_fp, "SHA256:A");
        assert_eq!(rec.first_seen_ms, 10);
        assert_eq!(rec.last_seen_ms, 99);
    }
}

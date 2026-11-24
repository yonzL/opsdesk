//! 走真协议的 `HostTransfer`：`FileOffer → FileAccept → 块 → FILE_ACK → FileEnd → FileDone`。
//!
//! 和 `LocalCopyTransfer` 同一个 trait，所以 `push_run::run_to_completion` 的
//! 并发调度、进度、摘要比对、日志全部复用——换的只是"怎么跟一台被控端打交道"。
//!
//! 首连策略：与 UI 一致，**默认不自动信任**。`KnownHosts` 里没有这台就报
//! `需要先确认指纹`，由调用方决定（命令行给 `--trust-new`，UI 弹面板）。

use crate::infra::preflight::TargetFacts;
use crate::state::push_run::{HostTransfer, SendOutcome, SendSpec};
use opsdesk_client::{KnownHosts, LinkOptions, Probe, Trust};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// 一次推送里对每个目标做的事。
pub struct NetTransfer {
    key_path: PathBuf,
    known_hosts: PathBuf,
    /// 要推的源文件（\`SendSpec\` 只带元信息，不带路径）。
    src: PathBuf,
    /// 被控端收件目录（空串 = host 的 inbox 根）。
    dir: String,
    block_size: u32,
    credit: u16,
    trust_new: bool,
    next_task_id: u32,
    /// 探活缓存：同一个目标一次运行里只探一次。
    online_cache: std::collections::HashMap<String, bool>,
}

impl NetTransfer {
    pub fn new(
        key_path: PathBuf,
        known_hosts: PathBuf,
        src: PathBuf,
        dir: impl Into<String>,
    ) -> Self {
        Self {
            key_path,
            known_hosts,
            src,
            dir: dir.into(),
            block_size: 1 << 20,
            credit: 8,
            trust_new: false,
            next_task_id: 100,
            online_cache: Default::default(),
        }
    }

    /// 命令行场景：`known_hosts` 里没有这台也接受（首连直接记住）。
    pub fn with_trust_new(mut self) -> Self {
        self.trust_new = true;
        self
    }

    pub fn with_block(mut self, block_size: u32, credit: u16) -> Self {
        self.block_size = block_size;
        self.credit = credit;
        self
    }

    fn task_id(&mut self) -> u32 {
        self.next_task_id += 1;
        self.next_task_id
    }

    /// 连上并做完 TOFU 核对，返回可直接上传的会话。
    fn connect(&mut self, target: &str) -> Result<opsdesk_client::DirectSession, String> {
        let key = opsdesk_identity::KeyPair::load(&self.key_path)
            .map_err(|e| format!("读密钥失败：{e}"))?;
        let addr: std::net::SocketAddr = normalize_target(target)
            .parse()
            .map_err(|e| format!("地址 {target} 不合法：{e}"))?;
        let opts = LinkOptions::new(addr);
        let probe = Probe::open(&opts, Duration::from_secs(5)).map_err(|e| e.to_string())?;
        let cert_fp = probe.cert_fp.clone();

        let mut hosts = KnownHosts::load(&self.known_hosts).map_err(|e| format!("信任库：{e}"))?;
        match hosts.check(target, &cert_fp) {
            Trust::Trusted => {
                let _ = hosts.touch(target, now_ms());
            }
            Trust::FirstSeen => {
                if !self.trust_new {
                    return Err(format!("首次连接 {target}，需先确认指纹 {cert_fp}"));
                }
                hosts
                    .remember(target, &cert_fp, now_ms())
                    .map_err(|e| format!("写信任库失败：{e}"))?;
            }
            Trust::Mismatch { known } => {
                return Err(format!(
                    "主机指纹已变化：记录的是 {known}，现在拿到 {cert_fp}，已拒绝"
                ));
            }
        }
        probe
            .into_session(&opts, &key)
            .map_err(|e| format!("{e}"))
    }
}

impl HostTransfer for NetTransfer {
    fn online(&mut self, target: &str) -> bool {
        if let Some(v) = self.online_cache.get(target) {
            return *v;
        }
        let ok = target
            .parse::<std::net::SocketAddr>()
            .ok()
            .map(|addr| {
                Probe::open(&LinkOptions::new(addr), Duration::from_millis(1500)).is_ok()
            })
            .unwrap_or(false);
        self.online_cache.insert(target.to_string(), ok);
        ok
    }

    /// 远端目录/剩余空间/占用状态都要问对端，代价是一次完整会话；
    /// 第一批先按"不知道"处理（`None` = 跳过预检），等 `FileList`+`FileMeta`
    /// 在 host 侧补齐后再打开。
    fn facts(&mut self, _target: &str, _file_name: &str) -> Option<TargetFacts> {
        None
    }

    fn send(
        &mut self,
        target: &str,
        spec: &SendSpec,
        progress: &mut dyn FnMut(u64, &str),
    ) -> SendOutcome {
        let started = Instant::now();
        let mut session = match self.connect(target) {
            Ok(s) => s,
            Err(e) => return SendOutcome::Failed(e),
        };
        progress(0, "已连接，开始发送");

        let task_id = self.task_id();
        match session.upload_file(
            &self.src,
            &self.dir,
            &spec.file_name,
            task_id,
            self.block_size,
            self.credit,
        ) {
            Ok(end) => {
                let digest = hex(&end.sha256);
                progress(spec.bytes, "已发送，等待被控端校验");
                SendOutcome::Sent {
                    digest,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                }
            }
            Err(e) => SendOutcome::Failed(e),
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 通讯录里的地址可能只有 IP（端口留空 = 默认端口），这里补齐。
pub const DEFAULT_PORT: u16 = 21118;

pub fn normalize_target(target: &str) -> String {
    let t = target.trim();
    if t.is_empty() {
        return String::new();
    }
    // IPv6 字面量带方括号时不补端口（本产品只支持 IPv4 直连，保留分支只为不误伤）
    if t.starts_with('[') || t.contains(':') {
        t.to_string()
    } else {
        format!("{t}:{DEFAULT_PORT}")
    }
}

#[cfg(test)]
mod target_tests {
    use super::normalize_target;

    #[test]
    fn adds_default_port_when_missing() {
        assert_eq!(normalize_target("192.168.78.134"), "192.168.78.134:21118");
        assert_eq!(normalize_target(" 10.0.0.5 "), "10.0.0.5:21118");
    }

    #[test]
    fn keeps_explicit_port() {
        assert_eq!(normalize_target("127.0.0.1:21118"), "127.0.0.1:21118");
        assert_eq!(normalize_target("127.0.0.1:9999"), "127.0.0.1:9999");
    }

    #[test]
    fn empty_stays_empty() {
        assert_eq!(normalize_target("   "), "");
    }
}

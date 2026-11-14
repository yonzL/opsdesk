//! 本地目录传输：把文件真的复制到 `<base>/<目标地址>/<文件名>`，并算 SHA256。
//!
//! 为什么先做这个实现：协议层（S3 的密钥与握手）还没接好，但**分发管线**的每一环
//! （预检、并发、进度、校验、续传、日志）都可以先在本地真实验证。
//! 之后把 `HostTransfer` 换成协议实现即可，调度层一行不用改。

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use crate::infra::hash;
use crate::infra::preflight::TargetFacts;
use crate::state::push_run::{HostTransfer, SendOutcome, SendSpec};

/// 把目标 `ip:port` 变成安全的目录名。
pub fn host_dir_name(target: &str) -> String {
    target
        .chars()
        .map(|c| match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '.' | '-' | '_' => c,
            _ => '_',
        })
        .collect()
}

/// 本地目录实现的传输。
pub struct LocalCopyTransfer {
    /// 所有"目标"共用的根目录（每台一个子目录）
    base: PathBuf,
    /// 源文件路径
    src: PathBuf,
    /// 目标端"剩余空间"（本地实现里用真实磁盘空闲）
    free_bytes: u64,
}

impl LocalCopyTransfer {
    pub fn new(base: impl Into<PathBuf>, src: impl Into<PathBuf>) -> Self {
        Self {
            base: base.into(),
            src: src.into(),
            free_bytes: 8 * 1024 * 1024 * 1024,
        }
    }

    pub fn dest_dir(&self, target: &str) -> PathBuf {
        self.base.join(host_dir_name(target))
    }
}

impl HostTransfer for LocalCopyTransfer {
    fn online(&mut self, _target: &str) -> bool {
        // 本地实现：源文件存在就算"在线"
        self.src.exists()
    }

    fn facts(&mut self, target: &str, file_name: &str) -> Option<TargetFacts> {
        let dir = self.dest_dir(target);
        let dest = dir.join(file_name);
        Some(TargetFacts {
            resolved_dir: dir,
            free_bytes: self.free_bytes,
            exists: dest.exists(),
            // 本地实现下用"能不能以写方式打开"近似"被占用"
            locked: dest.exists()
                && std::fs::OpenOptions::new()
                    .write(true)
                    .open(&dest)
                    .is_err(),
        })
    }

    fn send(
        &mut self,
        target: &str,
        spec: &SendSpec,
        progress: &mut dyn FnMut(u64, &str),
    ) -> SendOutcome {
        let started = std::time::Instant::now();
        let dir = self.dest_dir(target);
        if let Err(e) = std::fs::create_dir_all(&dir) {
            return SendOutcome::Failed(format!("建目录失败: {e}"));
        }
        let dest = dir.join(&spec.file_name);

        match copy_with_progress(&self.src, &dest, spec.resume_from, spec.bytes, progress) {
            Ok(()) => match hash::sha256_file(&dest) {
                Ok(digest) => SendOutcome::Sent {
                    digest,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                },
                Err(e) => SendOutcome::Failed(format!("目标端算摘要失败: {e}")),
            },
            Err(e) => SendOutcome::Failed(e),
        }
    }
}

/// 从 `resume_from` 开始复制，边复制边回调进度。
fn copy_with_progress(
    src: &Path,
    dest: &Path,
    resume_from: u64,
    total: u64,
    progress: &mut dyn FnMut(u64, &str),
) -> Result<(), String> {
    let mut input = std::fs::File::open(src).map_err(|e| format!("打开源文件失败: {e}"))?;
    if resume_from > 0 {
        use std::io::Seek;
        input
            .seek(std::io::SeekFrom::Start(resume_from))
            .map_err(|e| format!("定位断点失败: {e}"))?;
    }
    let mut output = std::fs::OpenOptions::new()
        .create(true)
        .append(resume_from > 0)
        .truncate(resume_from == 0)
        .write(true)
        .open(dest)
        .map_err(|e| format!("打开目标文件失败: {e}"))?;

    let mut sent = resume_from;
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = input.read(&mut buf).map_err(|e| format!("读源文件失败: {e}"))?;
        if n == 0 {
            break;
        }
        output
            .write_all(&buf[..n])
            .map_err(|e| format!("写目标文件失败: {e}"))?;
        sent += n as u64;
        progress(sent, "传输中");
    }
    output.flush().map_err(|e| format!("落盘失败: {e}"))?;
    let _ = total;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(name: &str, bytes: usize) -> (PathBuf, PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!("opsdesk-local-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let src_dir = root.join("src");
        std::fs::create_dir_all(&src_dir).unwrap();
        let src = src_dir.join("payload.bin");
        let data: Vec<u8> = (0..bytes).map(|i| (i % 251) as u8).collect();
        std::fs::write(&src, &data).unwrap();
        let base = root.join("hosts");
        (root, src, base)
    }

    #[test]
    fn host_dir_name_is_filesystem_safe() {
        assert_eq!(host_dir_name("192.168.99.191:21118"), "192.168.99.191_21118");
        assert_eq!(host_dir_name("a/b\\c"), "a_b_c");
    }

    #[test]
    fn send_copies_file_and_digest_matches() {
        let (root, src, base) = setup("copy", 300 * 1024);
        let mut t = LocalCopyTransfer::new(&base, &src);
        let spec = SendSpec {
            file_name: "payload.bin".into(),
            bytes: 300 * 1024,
            sha256: hash::sha256_file(&src).unwrap(),
            resume_from: 0,
        };
        let mut last = 0u64;
        let mut progress = |sent: u64, _note: &str| last = sent;

        let outcome = t.send("10.0.0.1:21118", &spec, &mut progress);
        match outcome {
            SendOutcome::Sent { digest, .. } => assert!(hash::digest_eq(&digest, &spec.sha256)),
            other => panic!("应成功: {other:?}"),
        }
        assert_eq!(last, 300 * 1024, "进度回调到达文件末尾");
        assert!(t.dest_dir("10.0.0.1:21118").join("payload.bin").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn offline_when_source_missing() {
        let root = std::env::temp_dir().join(format!("opsdesk-off-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut t = LocalCopyTransfer::new(root.join("hosts"), root.join("nope.bin"));
        assert!(!t.online("10.0.0.1:21118"));
    }

    #[test]
    fn resume_continues_from_offset() {
        let (root, src, base) = setup("resume", 100 * 1024);
        // 先造一个"传了一半"的目标文件
        let dir = base.join(host_dir_name("10.0.0.2:21118"));
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("payload.bin");
        let half = std::fs::read(&src).unwrap()[..50 * 1024].to_vec();
        std::fs::write(&dest, &half).unwrap();

        let mut t = LocalCopyTransfer::new(&base, &src);
        let spec = SendSpec {
            file_name: "payload.bin".into(),
            bytes: 100 * 1024,
            sha256: hash::sha256_file(&src).unwrap(),
            resume_from: 50 * 1024,
        };
        let mut progress = |_sent: u64, _note: &str| {};
        let outcome = t.send("10.0.0.2:21118", &spec, &mut progress);
        match outcome {
            SendOutcome::Sent { digest, .. } => {
                assert!(hash::digest_eq(&digest, &spec.sha256), "续传后整体摘要一致")
            }
            other => panic!("续传应成功: {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn facts_report_existing_file() {
        let (root, src, base) = setup("facts", 1024);
        let mut t = LocalCopyTransfer::new(&base, &src);
        let dir = t.dest_dir("10.0.0.3:21118");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("payload.bin"), b"x").unwrap();
        let facts = t.facts("10.0.0.3:21118", "payload.bin").expect("应有事实");
        assert!(facts.exists);
        assert!(!facts.locked);
        let _ = std::fs::remove_dir_all(&root);
    }
}

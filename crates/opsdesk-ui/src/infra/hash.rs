//! 文件摘要（SHA256）：分块流式计算，不把 500 MB 读进内存。
//!
//! 用途（`docs/25-decisions.md` D3）：分发完成后比对目标文件与源文件，
//! **不一致直接判失败并标红**——坏包比失败更糟（现场会装出问题）。

use std::io::Read;
use std::path::Path;

use sha2::{Digest, Sha256};

/// 读文件算 SHA256，返回小写十六进制。
pub fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024]; // 1 MiB 一块
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// 对字节切片算 SHA256（单测 / 小文件用）。
pub fn sha256_bytes(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hex::encode(hasher.finalize())
}

/// 两个摘要是否一致（大小写不敏感，容忍带空格的粘贴）。
pub fn digest_eq(a: &str, b: &str) -> bool {
    let norm = |s: &str| s.trim().to_ascii_lowercase();
    norm(a) == norm(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 已知向量：SHA256("abc") —— 这是 NIST 标准测试向量
    #[test]
    fn known_vector_for_abc() {
        assert_eq!(
            sha256_bytes(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn empty_input_vector() {
        assert_eq!(
            sha256_bytes(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn file_and_bytes_agree_across_chunk_boundary() {
        let dir = std::env::temp_dir().join(format!("opsdesk-hash-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("blob.bin");
        // 故意跨过 1 MiB 分块边界，验证分块计算不丢字节
        let data: Vec<u8> = (0..(1024 * 1024 + 1234)).map(|i| (i % 251) as u8).collect();
        std::fs::write(&path, &data).expect("写入测试文件");
        assert_eq!(sha256_file(&path).expect("计算摘要"), sha256_bytes(&data));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_file_is_an_error_not_a_panic() {
        let err = sha256_file(Path::new(":no-such-file:/x.bin"));
        assert!(err.is_err());
    }

    #[test]
    fn digest_compare_is_case_insensitive_and_trimmed() {
        let a = "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD";
        let b = "  ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad ";
        assert!(digest_eq(a, b));
        assert!(!digest_eq(a, "deadbeef"));
    }
}

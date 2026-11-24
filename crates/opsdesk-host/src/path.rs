//! 路径安全：**不信任客户端**。
//!
//! `FileOffer.dir` / `FileGet.dir` / `FileList.dir` / 各种 `name` 都是客户端给的字符串。
//! 这里按 `docs/68-host-backend-contract.md` §6 的六步处理，任何一步失败都返回
//! [`HostError::PathInvalid`]，且不产生任何副作用。
//!
//! 一条与文档的显式偏差：`dir` 为空串或 `"."` 时**解析为 `root` 本身**（代表根目录），
//! 不按 §6 第 1 条当错误。理由是 `FileList` 用空 `dir` 表示根是协议里既成的约定；
//! 其余五步照做，A-4 的六种恶意输入仍全部被拒。

use std::path::{Component, Path, PathBuf};

use crate::error::HostError;

/// 客户端给的相对路径长度上限。
pub const MAX_REL_PATH_LEN: usize = 4096;

/// Windows 保留设备名。带扩展名也算（`CON.txt` 打开的是设备）。
const RESERVED_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// 文件属性里的 reparse point 位（`FILE_ATTRIBUTE_REPARSE_POINT`）。
#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

fn invalid(why: &str) -> HostError {
    HostError::PathInvalid(why.to_string())
}

/// 保留设备名判断，大小写不敏感，忽略扩展名。
fn is_reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name);
    let upper = stem.trim_end().to_ascii_uppercase();
    RESERVED_NAMES.iter().any(|r| *r == upper)
}

/// 把客户端的相对目录拆成安全的分段。空 `dir` / `"."` → 空 vec（即 root）。
fn segments(dir: &str) -> Result<Vec<String>, HostError> {
    if dir.len() > MAX_REL_PATH_LEN {
        return Err(invalid("path too long"));
    }
    if dir.contains('\0') {
        return Err(invalid("nul byte in path"));
    }
    // 统一分隔符
    let unified = dir.replace('\\', "/");
    if unified.starts_with("//") {
        return Err(invalid("unc path"));
    }
    let mut out = Vec::new();
    for raw in unified.split('/') {
        if raw.is_empty() || raw == "." {
            continue;
        }
        if raw == ".." {
            return Err(invalid("parent segment"));
        }
        if raw.contains(':') {
            return Err(invalid("drive or stream separator"));
        }
        if raw.chars().any(|c| (c as u32) < 0x20) {
            return Err(invalid("control character"));
        }
        // Windows 会静默裁掉段尾的空格与点，这是常见绕过手法
        if raw.trim_end_matches([' ', '.']).len() != raw.len() {
            return Err(invalid("trailing space or dot"));
        }
        if is_reserved(raw) {
            return Err(invalid("reserved device name"));
        }
        out.push(raw.to_string());
    }
    Ok(out)
}

/// 校验单个条目名。不含分隔符、不是 `.`/`..`、不是保留设备名。
fn check_name(name: &str) -> Result<(), HostError> {
    if name.is_empty() {
        return Err(invalid("empty name"));
    }
    if name.len() > MAX_REL_PATH_LEN {
        return Err(invalid("name too long"));
    }
    if name.contains('\0') {
        return Err(invalid("nul byte in name"));
    }
    if name.contains('/') || name.contains('\\') {
        return Err(invalid("separator in name"));
    }
    if name == "." || name == ".." {
        return Err(invalid("dot segment as name"));
    }
    if name.contains(':') {
        return Err(invalid("stream separator in name"));
    }
    if name.chars().any(|c| (c as u32) < 0x20) {
        return Err(invalid("control character in name"));
    }
    if name.trim_end_matches([' ', '.']).len() != name.len() {
        return Err(invalid("trailing space or dot in name"));
    }
    if is_reserved(name) {
        return Err(invalid("reserved device name"));
    }
    Ok(())
}

/// 该路径（若存在）是否是符号链接 / junction。
fn is_link(p: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(p) else {
        return false;
    };
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

/// 断言 `candidate` 落在 `root` 之内，并返回规范化路径。
///
/// 允许 `candidate` 尚不存在（上传/新建目录）：以最深的已存在祖先做规范化，
/// 再把剩余分段拼回去。
fn ensure_within(root: &Path, candidate: PathBuf) -> Result<PathBuf, HostError> {
    let root_canon = root
        .canonicalize()
        .map_err(|e| HostError::Io(format!("root unavailable: {e}")))?;

    // 逐段拒绝链接：一旦某一段是 reparse point，后续 canonicalize 会把我们带到别处。
    // 只有能从 root 剥出相对路径时才逐段走（否则说明调用方给的路径形状不对，
    // 交给下面的 canonicalize + 前缀断言兜底）。
    if let Ok(rel) = candidate.strip_prefix(root) {
        let mut walked = root_canon.clone();
        for comp in rel.components() {
            if let Component::Normal(seg) = comp {
                walked.push(seg);
                if is_link(&walked) {
                    return Err(invalid("symbolic link or junction"));
                }
            }
        }
    }

    let mut probe = candidate.as_path();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    loop {
        match probe.canonicalize() {
            Ok(base) => {
                let mut joined = base;
                for seg in tail.iter().rev() {
                    joined.push(seg);
                }
                if !joined.starts_with(&root_canon) {
                    return Err(invalid("escapes root"));
                }
                return Ok(joined);
            }
            Err(_) => {
                let Some(name) = probe.file_name().map(|s| s.to_os_string()) else {
                    return Err(invalid("cannot resolve path"));
                };
                tail.push(name);
                match probe.parent() {
                    Some(parent) => probe = parent,
                    None => return Err(invalid("cannot resolve path")),
                }
            }
        }
    }
}

/// 解析目录路径（可以尚不存在，供 `fs_mkdir` 用）。
pub fn dir_path(root: &Path, dir: &str) -> Result<PathBuf, HostError> {
    let segs = segments(dir)?;
    let mut p = root.to_path_buf();
    for s in &segs {
        p.push(s);
    }
    ensure_within(root, p)
}

/// 解析「目录 + 条目名」。
pub fn file_path(root: &Path, dir: &str, name: &str) -> Result<PathBuf, HostError> {
    check_name(name)?;
    let base = dir_path(root, dir)?;
    ensure_within(root, base.join(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> tempfile::TempDir {
        let t = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(t.path().join("sub")).expect("sub");
        t
    }

    #[test]
    fn empty_and_dot_mean_root() {
        let t = root();
        let canon = t.path().canonicalize().expect("canon");
        assert_eq!(dir_path(t.path(), "").expect("empty"), canon);
        assert_eq!(dir_path(t.path(), ".").expect("dot"), canon);
        assert_eq!(dir_path(t.path(), "sub").expect("sub"), canon.join("sub"));
        assert_eq!(dir_path(t.path(), "sub/").expect("slash"), canon.join("sub"));
        assert_eq!(
            dir_path(t.path(), "sub\\").expect("backslash"),
            canon.join("sub")
        );
    }

    #[test]
    fn six_malicious_inputs_are_rejected() {
        let t = root();
        let cases = [
            "..\\..\\Windows\\System32",
            "C:\\",
            "\\\\?\\C:\\",
            "foo/../../bar",
            "con",
            "bad\0name",
        ];
        for c in cases {
            let got = dir_path(t.path(), c);
            assert!(matches!(got, Err(HostError::PathInvalid(_))), "{c:?} → {got:?}");
        }
    }

    #[test]
    fn other_escape_attempts_are_rejected() {
        let t = root();
        for c in [
            "sub/..",
            "./sub/../../",
            "//server/share",
            "a:b",
            "trail.",
            "trail ",
            "CON.txt",
            "lpt9",
            "sub/\u{7}bell",
            &"x".repeat(MAX_REL_PATH_LEN + 1),
        ] {
            assert!(
                matches!(dir_path(t.path(), c), Err(HostError::PathInvalid(_))),
                "{c:?} should be rejected"
            );
        }
    }

    #[test]
    fn names_with_separators_are_rejected() {
        let t = root();
        for n in ["", ".", "..", "a/b", "a\\b", "x\0y", "aux", "COM1.txt", "colon:1"] {
            assert!(
                matches!(file_path(t.path(), "", n), Err(HostError::PathInvalid(_))),
                "name {n:?} should be rejected"
            );
        }
        let ok = file_path(t.path(), "sub", "a.txt").expect("ok");
        assert_eq!(ok.file_name().and_then(|s| s.to_str()), Some("a.txt"));
    }

    #[test]
    fn nonexistent_tail_is_allowed_but_stays_under_root() {
        let t = root();
        let p = dir_path(t.path(), "sub/deep/deeper").expect("may not exist yet");
        assert!(p.ends_with("deeper"));
        assert!(p.starts_with(t.path().canonicalize().expect("canon")));
    }

    #[test]
    fn deep_relative_path_stays_inside_root() {
        let t = root();
        let deep = "d/".repeat(64);
        let p = dir_path(t.path(), &deep).expect("deep path under root");
        assert!(p.starts_with(t.path().canonicalize().expect("canon")));
    }
}

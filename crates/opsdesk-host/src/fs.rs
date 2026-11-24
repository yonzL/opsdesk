//! 文件平面后端：不依赖任何 Win32 专有调用的那份实现。
//!
//! `FakeHost`（测试替身）与 `Win32Host`（真机）共用这一份代码，所以"文件语义"
//! 只可能有一种。两者唯一的差别是 `root` 指向哪里——测试里是 `TempDir`，真机是
//! 安装时配的收件目录。
//!
//! 上传走暂存文件（[`PART_DIR`]），`finish` 校验整文件摘要后才原子改名到位，
//! 所以"半截文件"永远不会出现在目标目录里。

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::path::{dir_path, file_path};
use crate::types::{FileEntry, FileStat};
use crate::HostError;

/// 上传暂存目录名（与目标目录同级，放在 root 下）。
pub const PART_DIR: &str = ".opsdesk-part";

/// 分页上限，与协议 §12 的 `FileList.limit` 一致。
const LIMIT_MAX: u32 = 2000;

/// 上传暂存文件路径。
pub fn part_path(root: &Path, name: &str) -> PathBuf {
    root.join(PART_DIR).join(format!("{name}.part"))
}

/// 列出目录，目录在前、按小写名排序。
pub fn list(
    root: &Path,
    dir: &str,
    offset: u32,
    limit: u16,
    show_hidden: bool,
) -> Result<(Vec<FileEntry>, u32), HostError> {
    let base = dir_path(root, dir)?;
    let rd = std::fs::read_dir(&base)?;
    let mut all: Vec<FileEntry> = Vec::new();
    for item in rd {
        let item = item?;
        let name = item.file_name().to_string_lossy().to_string();
        let meta = item.metadata()?;
        let attrs = attrs_of(&meta);
        // 隐藏判定：点开头，或 FILE_ATTRIBUTE_HIDDEN(0x2)
        if !show_hidden && (name.starts_with('.') || attrs & 0x2 != 0) {
            continue;
        }
        all.push(FileEntry {
            name,
            is_dir: meta.is_dir(),
            size: if meta.is_dir() { 0 } else { meta.len() },
            mtime_ms: mtime_ms(&meta),
            attrs,
        });
    }
    all.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    let total = all.len() as u32;
    let limit = (limit as u32).clamp(1, LIMIT_MAX) as usize;
    let page = all.into_iter().skip(offset as usize).take(limit).collect();
    Ok((page, total))
}

pub fn stat(root: &Path, dir: &str, name: &str) -> Result<FileStat, HostError> {
    let p = file_path(root, dir, name)?;
    let meta = std::fs::metadata(&p)?;
    Ok(FileStat {
        size: if meta.is_dir() { 0 } else { meta.len() },
        mtime_ms: mtime_ms(&meta),
        is_dir: meta.is_dir(),
        attrs: attrs_of(&meta),
    })
}

pub fn read_block(
    root: &Path,
    dir: &str,
    name: &str,
    offset: u64,
    len: u32,
) -> Result<Vec<u8>, HostError> {
    let p = file_path(root, dir, name)?;
    let mut f = std::fs::File::open(&p)?;
    f.seek(SeekFrom::Start(offset))?;
    let mut buf = vec![0u8; len as usize];
    let mut filled = 0usize;
    while filled < buf.len() {
        let n = f.read(&mut buf[filled..])?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    buf.truncate(filled);
    Ok(buf)
}

pub fn write_block(
    root: &Path,
    dir: &str,
    name: &str,
    offset: u64,
    data: &[u8],
) -> Result<(), HostError> {
    // 先校验目标路径合法（拒绝穿越），再写暂存文件
    let _ = file_path(root, dir, name)?;
    let part = part_path(root, name);
    if let Some(parent) = part.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&part)?;
    f.seek(SeekFrom::Start(offset))?;
    f.write_all(data)?;
    Ok(())
}

/// 收尾：校验整文件摘要 → 删旧目标 → 原子改名。
pub fn finish(
    root: &Path,
    dir: &str,
    name: &str,
    expect_sha256: Option<[u8; 32]>,
) -> Result<u64, HostError> {
    let target = file_path(root, dir, name)?;
    let part = part_path(root, name);
    if !part.exists() {
        return Err(HostError::FileLocked("nothing uploaded".into()));
    }
    let (size, got) = hash_file(&part)?;
    if let Some(expect) = expect_sha256 {
        if expect != got {
            let _ = std::fs::remove_file(&part);
            return Err(HostError::ShaMismatch {
                expected: hex32(&expect),
                actual: hex32(&got),
            });
        }
    }
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if target.exists() {
        std::fs::remove_file(&target)?;
    }
    std::fs::rename(&part, &target)?;
    Ok(size)
}

pub fn mkdir(root: &Path, dir: &str) -> Result<(), HostError> {
    std::fs::create_dir_all(dir_path(root, dir)?)?;
    Ok(())
}

pub fn rename(root: &Path, dir: &str, from: &str, to: &str) -> Result<(), HostError> {
    let a = file_path(root, dir, from)?;
    let b = file_path(root, dir, to)?;
    if b.exists() {
        std::fs::remove_file(&b)?;
    }
    std::fs::rename(&a, &b)?;
    Ok(())
}

pub fn delete(root: &Path, dir: &str, name: &str) -> Result<(), HostError> {
    let p = file_path(root, dir, name)?;
    if p.is_dir() {
        std::fs::remove_dir(&p)?;
    } else if p.exists() {
        std::fs::remove_file(&p)?;
    }
    Ok(())
}

/// 整文件 SHA-256 与长度。
pub fn hash_file(path: &Path) -> Result<(u64, [u8; 32]), HostError> {
    let mut f = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    Ok((total, out))
}

pub fn hex32(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

fn mtime_ms(meta: &std::fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(windows)]
fn attrs_of(meta: &std::fs::Metadata) -> u32 {
    use std::os::windows::fs::MetadataExt;
    meta.file_attributes()
}

#[cfg(not(windows))]
fn attrs_of(meta: &std::fs::Metadata) -> u32 {
    if meta.is_dir() { 0x10 } else { 0x80 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn roundtrip_upload_and_finish() {
        let root = tmp();
        let data = vec![7u8; 4096];
        write_block(root.path(), "", "x.bin", 0, &data[..2048]).unwrap();
        write_block(root.path(), "", "x.bin", 2048, &data[2048..]).unwrap();
        let expect: [u8; 32] = Sha256::digest(&data).into();
        assert_eq!(finish(root.path(), "", "x.bin", Some(expect)).unwrap(), 4096);
        assert_eq!(read_block(root.path(), "", "x.bin", 0, 4096).unwrap(), data);
    }

    #[test]
    fn list_puts_dirs_first_and_pages() {
        let root = tmp();
        std::fs::create_dir(root.path().join("sub")).unwrap();
        std::fs::write(root.path().join("b.txt"), b"b").unwrap();
        std::fs::write(root.path().join("a.txt"), b"a").unwrap();
        let (page, total) = list(root.path(), "", 0, 1, false).unwrap();
        assert_eq!(total, 3);
        assert_eq!(page.len(), 1);
        assert_eq!(page[0].name, "sub");
        let (page2, _) = list(root.path(), "", 1, 5, false).unwrap();
        assert_eq!(page2[0].name, "a.txt");
    }
}

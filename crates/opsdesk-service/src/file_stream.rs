//! 文件平面的真实读写：顺序读源、按块发、顺序落盘、SHA-256 校验。
//!
//! 窗口/credit 仍由 `aerlyn_wire::FileSendWindow`/`FileRecvWindow` 决定；本模块只负责
//! 把窗口给出的 `(offset,len)` 变成真实文件 I/O，并在 `FileEnd` 处校验整文件摘要。
//! 支持原始块、zstd 块，以及从已校验的连续前缀断点续传；乱序落盘由后续会话层补齐。

use std::collections::hash_map::DefaultHasher;
use std::fs::{self, File, OpenOptions};
use std::hash::{Hash, Hasher};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use aerlyn_wire::payload::MAX_FILE_CHUNK;
use aerlyn_wire::{
    validate_file_accept, FileAccept, FileAck, FileBitmap, FileChunk, FileChunkZstd,
    FileChunkZstdPayload, FileEnd, FileRecvWindow, FileSendWindow, FileSparseRecvWindow,
    FileSparseSendWindow, FileWindowConfig, TransferError,
};
use sha2::{Digest, Sha256};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

/// zstd 压缩收益阈值：压缩后体积必须小于原块的 90% 才发压缩块。
pub const ZSTD_MIN_RATIO_PERCENT: u32 = 90;

/// 自适应发送器选出的块：压缩收益不足时回退原始块。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileChunkPayload {
    Raw(FileChunk),
    Zstd(FileChunkZstdPayload),
}

#[derive(Debug)]
pub enum FileStreamError {
    Io(io::Error),
    Transfer(TransferError),
    Incomplete,
    DigestMismatch { expected: [u8; 32], got: [u8; 32] },
    BadZstdLevel(i32),
    CompressedTooLarge { len: usize },
    ZstdLengthMismatch { expected: usize, got: usize },
    BadTempSize { expected: u64, got: u64 },
}

impl std::fmt::Display for FileStreamError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "file io: {e}"),
            Self::Transfer(e) => write!(f, "file transfer: {e}"),
            Self::Incomplete => write!(f, "file transfer is not complete"),
            Self::DigestMismatch { expected, got } => {
                write!(
                    f,
                    "sha256 mismatch: expected {expected:02x?}, got {got:02x?}"
                )
            }
            Self::BadZstdLevel(level) => write!(f, "zstd level {level} is outside 1..=22"),
            Self::CompressedTooLarge { len } => {
                write!(f, "zstd compressed block is too large: {len} bytes")
            }
            Self::ZstdLengthMismatch { expected, got } => {
                write!(f, "zstd length mismatch: expected {expected}, got {got}")
            }
            Self::BadTempSize { expected, got } => {
                write!(
                    f,
                    "temporary file size mismatch: expected {expected}, got {got}"
                )
            }
        }
    }
}

impl std::error::Error for FileStreamError {}

impl From<io::Error> for FileStreamError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<TransferError> for FileStreamError {
    fn from(e: TransferError) -> Self {
        Self::Transfer(e)
    }
}

fn unique_temp_path(final_path: &Path, tag: &str) -> PathBuf {
    let name = final_path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_string());
    let n = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut h = DefaultHasher::new();
    std::process::id().hash(&mut h);
    n.hash(&mut h);
    final_path.with_file_name(format!(".{name}.{tag}-{:x}", h.finish()))
}

/// 文件块摘要索引：整文件 SHA-256 之外的块级 SHA-256 列表与根摘要。
///
/// `root = sha256(concat(block_sha256[i]))`；空文件的块列表为空，根摘要为空输入的
/// SHA-256。`resume_accept` 用接收方已有字节生成本地 `FileAccept` 的位图。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileDigestIndex {
    pub size: u64,
    pub block_size: u32,
    pub block_sha256: Vec<[u8; 32]>,
    pub root: [u8; 32],
}

impl FileDigestIndex {
    pub fn from_bytes(data: &[u8], block_size: u32) -> Result<Self, FileStreamError> {
        let mut cursor = io::Cursor::new(data);
        Self::from_reader(&mut cursor, data.len() as u64, block_size)
    }

    pub fn from_file(path: impl AsRef<Path>, block_size: u32) -> Result<Self, FileStreamError> {
        let mut file = File::open(path)?;
        let size = file.metadata()?.len();
        Self::from_reader(&mut file, size, block_size)
    }

    pub fn from_reader<R: Read>(
        reader: &mut R,
        size: u64,
        block_size: u32,
    ) -> Result<Self, FileStreamError> {
        // 只借它校验块大小、算块数；credit 用协议下限 2，和这条路径的流控无关。
        let config = FileWindowConfig::with_block(size, block_size, 2)?;
        let mut block_sha256 = Vec::with_capacity(config.block_count() as usize);
        let mut offset = 0u64;
        while offset < size {
            let len = (size - offset).min(u64::from(block_size)) as usize;
            let mut buf = vec![0u8; len];
            reader.read_exact(&mut buf)?;
            block_sha256.push(Sha256::digest(&buf).into());
            offset += len as u64;
        }
        let root = Self::root(&block_sha256);
        Ok(Self {
            size,
            block_size,
            block_sha256,
            root,
        })
    }

    pub fn root(block_sha256: &[[u8; 32]]) -> [u8; 32] {
        let mut hasher = Sha256::new();
        for hash in block_sha256 {
            hasher.update(hash);
        }
        hasher.finalize().into()
    }

    pub fn block_count(&self) -> u32 {
        self.block_sha256.len() as u32
    }

    /// 用接收方已有的前 `existing.len()` 字节生成本地 `FileAccept`。
    ///
    /// 只有完整块且哈希一致才置位；末尾不足一块的内容不置位，发送方会重发该块。
    pub fn resume_accept(
        &self,
        task_id: u32,
        existing: &[u8],
    ) -> Result<FileAccept, FileStreamError> {
        let mut bitmap = FileBitmap::new(self.block_count())?;
        for (index, expected) in self.block_sha256.iter().enumerate() {
            let offset = index as u64 * u64::from(self.block_size);
            let len = (self.size - offset).min(u64::from(self.block_size)) as usize;
            if offset + len as u64 > existing.len() as u64 {
                continue;
            }
            let got = Sha256::digest(&existing[offset as usize..offset as usize + len]);
            if got.as_slice() == expected {
                bitmap.set(index as u32)?;
            }
        }
        let resume_offset = bitmap
            .first_missing()
            .map(|i| i as u64 * u64::from(self.block_size))
            .unwrap_or(self.size);
        Ok(FileAccept {
            task_id,
            resume_offset,
            received_bitmap: bitmap.into_bytes(),
            block_sha256: self.block_sha256.iter().map(|hash| hash.to_vec()).collect(),
            final_name: None,
            error: None,
            extensions: Vec::new(),
        })
    }
}

fn hash_prefix(file: &mut File, offset: u64) -> Result<Sha256, FileStreamError> {
    let mut hasher = Sha256::new();
    file.seek(SeekFrom::Start(0))?;
    let mut remaining = offset;
    let mut buf = [0u8; 64 << 10];
    while remaining > 0 {
        let take = remaining.min(buf.len() as u64) as usize;
        file.read_exact(&mut buf[..take])?;
        hasher.update(&buf[..take]);
        remaining -= take as u64;
    }
    Ok(hasher)
}

/// 顺序读一个文件，按窗口取块；读出的块只哈希一次。
pub struct FileSendStream {
    file: File,
    window: FileSendWindow,
    hasher: Sha256,
}

impl FileSendStream {
    pub fn open(
        path: impl AsRef<Path>,
        block_size: u32,
        credit: u16,
    ) -> Result<Self, FileStreamError> {
        let file = File::open(path)?;
        let size = file.metadata()?.len();
        let config = FileWindowConfig::with_block(size, block_size, credit)?;
        Ok(Self {
            file,
            window: FileSendWindow::new(config),
            hasher: Sha256::new(),
        })
    }

    /// 按 RTT/可用带宽估算块大小与 credit；只在新传输开始时调用。
    pub fn open_adaptive(
        path: impl AsRef<Path>,
        rtt_ms: u32,
        available_kbps: u32,
    ) -> Result<Self, FileStreamError> {
        let file = File::open(path)?;
        let size = file.metadata()?.len();
        let config = FileWindowConfig::adaptive(size, rtt_ms, available_kbps)?;
        Ok(Self {
            file,
            window: FileSendWindow::new(config),
            hasher: Sha256::new(),
        })
    }

    /// 从已经确认的前缀偏移继续读源。前缀仍会被哈希，保证 `FileEnd` 覆盖整文件。
    pub fn open_at(
        path: impl AsRef<Path>,
        block_size: u32,
        credit: u16,
        offset: u64,
    ) -> Result<Self, FileStreamError> {
        let mut file = File::open(path)?;
        let size = file.metadata()?.len();
        let config = FileWindowConfig::with_block(size, block_size, credit)?;
        if offset > size || (offset != size && offset % u64::from(block_size) != 0) {
            return Err(TransferError::BadResumeOffset { offset }.into());
        }
        let hasher = hash_prefix(&mut file, offset)?;
        let mut window = FileSendWindow::new(config);
        window.resume_at(offset)?;
        Ok(Self {
            file,
            window,
            hasher,
        })
    }

    /// 用接收方的 `FileAccept` 位图计算第一个缺失块，并从该块继续发送。
    /// 位于缺失块之后的已确认块会被保守重发，接收方的顺序窗口会按重复块回 ack。
    pub fn open_from_accept(
        path: impl AsRef<Path>,
        block_size: u32,
        credit: u16,
        accept: &FileAccept,
    ) -> Result<Self, FileStreamError> {
        let file = File::open(path.as_ref())?;
        let size = file.metadata()?.len();
        let config = FileWindowConfig::with_block(size, block_size, credit)?;
        let bitmap = validate_file_accept(accept, &config)?;
        let offset = bitmap
            .first_missing()
            .map(|index| u64::from(index) * u64::from(block_size))
            .unwrap_or(size);
        drop(file);
        Self::open_at(path, block_size, credit, offset)
    }

    pub fn size(&self) -> u64 {
        self.window.config().size
    }

    pub fn window(&self) -> &FileSendWindow {
        &self.window
    }

    fn read_next_block(&mut self) -> Result<Option<(u64, Vec<u8>)>, FileStreamError> {
        let Some((offset, len)) = self.window.next_chunk() else {
            return Ok(None);
        };
        let mut data = vec![0u8; len as usize];
        self.file.seek(SeekFrom::Start(offset))?;
        self.file.read_exact(&mut data)?;
        self.hasher.update(&data);
        Ok(Some((offset, data)))
    }

    /// 取下一块原始块并读文件。窗口满或已发完时返回 `Ok(None)`。
    pub fn next_chunk(&mut self) -> Result<Option<FileChunk>, FileStreamError> {
        Ok(self
            .read_next_block()?
            .map(|(offset, data)| FileChunk { offset, data }))
    }

    /// 取下一块并做 zstd 压缩。块本身仍按 `FileSendWindow` 前进，哈希按未压缩数据计算。
    pub fn next_chunk_zstd(
        &mut self,
        level: i32,
    ) -> Result<Option<FileChunkZstdPayload>, FileStreamError> {
        if !(1..=22).contains(&level) {
            return Err(FileStreamError::BadZstdLevel(level));
        }
        let Some((offset, data)) = self.read_next_block()? else {
            return Ok(None);
        };
        let uncompressed_len = data.len();
        let compressed = zstd::bulk::compress(&data, level)?;
        if compressed.len() > MAX_FILE_CHUNK {
            return Err(FileStreamError::CompressedTooLarge {
                len: compressed.len(),
            });
        }
        Ok(Some(FileChunkZstdPayload {
            header: FileChunkZstd {
                offset,
                uncompressed_len: uncompressed_len as u32,
            },
            data: compressed,
        }))
    }

    /// 取下一块，按 `ZSTD_MIN_RATIO_PERCENT` 判定压缩是否有收益：
    /// 压缩后 `< 90%` 才返回 `Zstd`，否则返回原始 `Raw`。
    pub fn next_chunk_adaptive(
        &mut self,
        level: i32,
    ) -> Result<Option<FileChunkPayload>, FileStreamError> {
        if !(1..=22).contains(&level) {
            return Err(FileStreamError::BadZstdLevel(level));
        }
        let Some((offset, data)) = self.read_next_block()? else {
            return Ok(None);
        };
        let uncompressed_len = data.len();
        let compressed = zstd::bulk::compress(&data, level)?;
        if compressed.len() > MAX_FILE_CHUNK {
            return Err(FileStreamError::CompressedTooLarge {
                len: compressed.len(),
            });
        }
        let compressed_len = compressed.len();
        if compressed_len * 100 < uncompressed_len * ZSTD_MIN_RATIO_PERCENT as usize {
            Ok(Some(FileChunkPayload::Zstd(FileChunkZstdPayload {
                header: FileChunkZstd {
                    offset,
                    uncompressed_len: uncompressed_len as u32,
                },
                data: compressed,
            })))
        } else {
            Ok(Some(FileChunkPayload::Raw(FileChunk { offset, data })))
        }
    }

    pub fn on_ack(&mut self, ack: FileAck) -> Result<(), FileStreamError> {
        self.window.on_ack(ack)?;
        Ok(())
    }

    pub fn is_complete(&self) -> bool {
        self.window.is_complete()
    }

    /// 所有块都已 ack 后返回整文件摘要。未完成时返回 `Incomplete`。
    pub fn finish(&self) -> Result<FileEnd, FileStreamError> {
        if !self.window.is_complete() {
            return Err(FileStreamError::Incomplete);
        }
        let sha256: [u8; 32] = self.hasher.clone().finalize().into();
        Ok(FileEnd { sha256 })
    }
}

/// 顺序写一个临时文件，只有 `FileEnd` 摘要匹配才原子改名为最终路径。
pub struct FileRecvSink {
    final_path: PathBuf,
    temp_path: PathBuf,
    file: File,
    window: FileRecvWindow,
    hasher: Sha256,
    committed: bool,
}

impl FileRecvSink {
    pub fn create(
        final_path: impl AsRef<Path>,
        size: u64,
        block_size: u32,
        credit: u16,
    ) -> Result<Self, FileStreamError> {
        let final_path = final_path.as_ref().to_path_buf();
        let config = FileWindowConfig::with_block(size, block_size, credit)?;
        let temp_path = unique_temp_path(&final_path, "part");
        let file = OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .open(&temp_path)?;
        file.set_len(size)?;
        Ok(Self {
            final_path,
            temp_path,
            file,
            window: FileRecvWindow::new(config),
            hasher: Sha256::new(),
            committed: false,
        })
    }

    /// 从已有临时文件继续接收。临时文件必须已按 `size` 预分配，前缀会被重新哈希。
    pub fn resume(
        final_path: impl AsRef<Path>,
        part_path: impl AsRef<Path>,
        size: u64,
        block_size: u32,
        credit: u16,
        offset: u64,
    ) -> Result<Self, FileStreamError> {
        let final_path = final_path.as_ref().to_path_buf();
        let part_path = part_path.as_ref().to_path_buf();
        let config = FileWindowConfig::with_block(size, block_size, credit)?;
        if offset > size || (offset != size && offset % u64::from(block_size) != 0) {
            return Err(TransferError::BadResumeOffset { offset }.into());
        }
        let mut file = OpenOptions::new().read(true).write(true).open(&part_path)?;
        let actual = file.metadata()?.len();
        if actual != size {
            return Err(FileStreamError::BadTempSize {
                expected: size,
                got: actual,
            });
        }
        let hasher = hash_prefix(&mut file, offset)?;
        file.seek(SeekFrom::Start(offset))?;
        let mut window = FileRecvWindow::new(config);
        window.resume_at(offset)?;
        Ok(Self {
            final_path,
            temp_path: part_path,
            file,
            window,
            hasher,
            committed: false,
        })
    }

    pub fn path(&self) -> &Path {
        &self.final_path
    }

    pub fn temp_path(&self) -> &Path {
        &self.temp_path
    }

    /// 放弃本次接收但保留临时文件，供后续 `resume` 使用。
    pub fn detach(mut self) -> PathBuf {
        self.committed = true;
        self.temp_path.clone()
    }

    pub fn expected_offset(&self) -> u64 {
        self.window.expected_offset()
    }

    pub fn is_complete(&self) -> bool {
        self.window.is_complete()
    }

    /// 顺序接收一块并落盘，返回应回给发送方的 ack。
    ///
    /// 重复块只回 ack，不重复写/哈希；迟到或越界块由 `FileRecvWindow` 拒绝。
    pub fn accept(&mut self, chunk: &FileChunk) -> Result<FileAck, FileStreamError> {
        if chunk.offset < self.window.expected_offset() {
            return self
                .window
                .accept(chunk.offset, chunk.data.len() as u32)
                .map_err(Into::into);
        }
        if chunk.offset != self.window.expected_offset() {
            return Err(TransferError::OutOfOrder {
                expected: self.window.expected_offset(),
                got: chunk.offset,
            }
            .into());
        }
        self.file.seek(SeekFrom::Start(chunk.offset))?;
        self.file.write_all(&chunk.data)?;
        self.hasher.update(&chunk.data);
        self.window
            .accept(chunk.offset, chunk.data.len() as u32)
            .map_err(Into::into)
    }

    /// 解压一块 zstd 后按普通文件块落盘；窗口仍按未压缩长度前进。
    pub fn accept_zstd(
        &mut self,
        payload: &FileChunkZstdPayload,
    ) -> Result<FileAck, FileStreamError> {
        let expected = payload.header.uncompressed_len as usize;
        if expected == 0 || expected > MAX_FILE_CHUNK {
            return Err(FileStreamError::CompressedTooLarge { len: expected });
        }
        if payload.data.is_empty() || payload.data.len() > MAX_FILE_CHUNK {
            return Err(FileStreamError::CompressedTooLarge {
                len: payload.data.len(),
            });
        }
        let data = zstd::bulk::decompress(&payload.data, expected)?;
        if data.len() != expected {
            return Err(FileStreamError::ZstdLengthMismatch {
                expected,
                got: data.len(),
            });
        }
        self.accept(&FileChunk {
            offset: payload.header.offset,
            data,
        })
    }

    /// 校验摘要并把临时文件改名为最终文件。失败时临时文件由 `Drop` 删除。
    pub fn finish(mut self, end: FileEnd) -> Result<PathBuf, FileStreamError> {
        if !self.window.is_complete() {
            return Err(FileStreamError::Incomplete);
        }
        let got: [u8; 32] = self.hasher.clone().finalize().into();
        if got != end.sha256 {
            return Err(FileStreamError::DigestMismatch {
                expected: end.sha256,
                got,
            });
        }
        self.file.sync_all()?;
        // 直接 rename 覆盖目标；先删后改名会留下目标缺失窗口，崩溃时丢旧文件。
        fs::rename(&self.temp_path, &self.final_path)?;
        self.committed = true;
        Ok(self.final_path.clone())
    }
}

impl Drop for FileRecvSink {
    fn drop(&mut self) {
        if !self.committed {
            let _ = fs::remove_file(&self.temp_path);
        }
    }
}

/// 按位图稀疏读源：跳过已确认块，允许在途块乱序完成。
pub struct FileSparseSendStream {
    file: File,
    window: FileSparseSendWindow,
    size: u64,
}

impl FileSparseSendStream {
    pub fn new(
        path: impl AsRef<Path>,
        block_size: u32,
        credit: u16,
        acked: FileBitmap,
    ) -> Result<Self, FileStreamError> {
        let file = File::open(path)?;
        let size = file.metadata()?.len();
        let config = FileWindowConfig::with_block(size, block_size, credit)?;
        let window = FileSparseSendWindow::new(config, acked)?;
        Ok(Self { file, window, size })
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn next_chunk(&mut self) -> Result<Option<FileChunk>, FileStreamError> {
        let Some((offset, len)) = self.window.next_chunk() else {
            return Ok(None);
        };
        self.file.seek(SeekFrom::Start(offset))?;
        let mut data = vec![0u8; len as usize];
        self.file.read_exact(&mut data)?;
        Ok(Some(FileChunk { offset, data }))
    }

    pub fn on_ack(&mut self, ack: FileAck) -> Result<(), FileStreamError> {
        self.window.on_ack(ack)?;
        Ok(())
    }

    pub fn is_complete(&self) -> bool {
        self.window.is_complete()
    }

    /// 所有块确认后重新读一遍整文件算摘要；稀疏模式不保留增量 hasher。
    pub fn finish(&mut self) -> Result<FileEnd, FileStreamError> {
        if !self.window.is_complete() {
            return Err(FileStreamError::Incomplete);
        }
        let mut hasher = Sha256::new();
        self.file.seek(SeekFrom::Start(0))?;
        let mut remaining = self.size;
        let mut buf = [0u8; 64 << 10];
        while remaining > 0 {
            let take = remaining.min(buf.len() as u64) as usize;
            self.file.read_exact(&mut buf[..take])?;
            hasher.update(&buf[..take]);
            remaining -= take as u64;
        }
        Ok(FileEnd {
            sha256: hasher.finalize().into(),
        })
    }
}

/// 按位图乱序落盘；`accept` 可接收任意顺序块，`ack` 只累计连续前缀。
pub struct FileSparseRecvSink {
    final_path: PathBuf,
    temp_path: PathBuf,
    file: File,
    window: FileSparseRecvWindow,
    committed: bool,
}

impl FileSparseRecvSink {
    pub fn create(
        final_path: impl AsRef<Path>,
        size: u64,
        block_size: u32,
        credit: u16,
        received: FileBitmap,
    ) -> Result<Self, FileStreamError> {
        let final_path = final_path.as_ref().to_path_buf();
        let config = FileWindowConfig::with_block(size, block_size, credit)?;
        let temp_path = unique_temp_path(&final_path, "sparse");
        let file = OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .open(&temp_path)?;
        file.set_len(size)?;
        let window = FileSparseRecvWindow::new(config, received)?;
        Ok(Self {
            final_path,
            temp_path,
            file,
            window,
            committed: false,
        })
    }

    pub fn resume(
        final_path: impl AsRef<Path>,
        part_path: impl AsRef<Path>,
        size: u64,
        block_size: u32,
        credit: u16,
        received: FileBitmap,
    ) -> Result<Self, FileStreamError> {
        let final_path = final_path.as_ref().to_path_buf();
        let part_path = part_path.as_ref().to_path_buf();
        let config = FileWindowConfig::with_block(size, block_size, credit)?;
        let file = OpenOptions::new().read(true).write(true).open(&part_path)?;
        let actual = file.metadata()?.len();
        if actual != size {
            return Err(FileStreamError::BadTempSize {
                expected: size,
                got: actual,
            });
        }
        let window = FileSparseRecvWindow::new(config, received)?;
        Ok(Self {
            final_path,
            temp_path: part_path,
            file,
            window,
            committed: false,
        })
    }

    pub fn temp_path(&self) -> &Path {
        &self.temp_path
    }

    pub fn is_complete(&self) -> bool {
        self.window.is_complete()
    }

    pub fn accept(&mut self, chunk: &FileChunk) -> Result<FileAck, FileStreamError> {
        let ack = self.window.accept(chunk.offset, chunk.data.len() as u32)?;
        self.file.seek(SeekFrom::Start(chunk.offset))?;
        self.file.write_all(&chunk.data)?;
        Ok(ack)
    }

    pub fn detach(mut self) -> PathBuf {
        self.committed = true;
        self.temp_path.clone()
    }

    pub fn finish(mut self, end: FileEnd) -> Result<PathBuf, FileStreamError> {
        if !self.window.is_complete() {
            return Err(FileStreamError::Incomplete);
        }
        let mut hasher = Sha256::new();
        self.file.seek(SeekFrom::Start(0))?;
        let mut buf = [0u8; 64 << 10];
        loop {
            let n = self.file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        let got: [u8; 32] = hasher.finalize().into();
        if got != end.sha256 {
            return Err(FileStreamError::DigestMismatch {
                expected: end.sha256,
                got,
            });
        }
        self.file.sync_all()?;
        // 直接 rename 覆盖目标；先删后改名会留下目标缺失窗口，崩溃时丢旧文件。
        fs::rename(&self.temp_path, &self.final_path)?;
        self.committed = true;
        Ok(self.final_path.clone())
    }
}

impl Drop for FileSparseRecvSink {
    fn drop(&mut self) {
        if !self.committed {
            let _ = fs::remove_file(&self.temp_path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_path(tag: &str) -> PathBuf {
        let n = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("aerlyn-{tag}-{}-{n}.bin", std::process::id()))
    }

    fn pattern(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i * 31 + 7) as u8).collect()
    }

    #[test]
    fn resume_send_and_recv_from_existing_part() {
        let src = temp_path("resume-src");
        let dst = temp_path("resume-dst");
        let block = 64 << 10;
        let data = pattern(5 * block as usize + 123);
        fs::write(&src, &data).unwrap();

        let mut first_send = FileSendStream::open(&src, block, 4).unwrap();
        let mut first_recv = FileRecvSink::create(&dst, data.len() as u64, block, 4).unwrap();
        for _ in 0..2 {
            let chunk = first_send.next_chunk().unwrap().unwrap();
            let ack = first_recv.accept(&chunk).unwrap();
            first_send.on_ack(ack).unwrap();
        }
        let part = first_recv.detach();
        let offset = 2 * u64::from(block);
        assert_eq!(fs::metadata(&part).unwrap().len(), data.len() as u64);

        let index = FileDigestIndex::from_bytes(&data, block).unwrap();
        let accept = index.resume_accept(1, &data[..offset as usize]).unwrap();
        assert_eq!(accept.resume_offset, offset);
        let mut send = FileSendStream::open_from_accept(&src, block, 4, &accept).unwrap();
        let mut recv =
            FileRecvSink::resume(&dst, &part, data.len() as u64, block, 4, offset).unwrap();
        while let Some(chunk) = send.next_chunk().unwrap() {
            let ack = recv.accept(&chunk).unwrap();
            send.on_ack(ack).unwrap();
        }
        let end = send.finish().unwrap();
        let path = recv.finish(end).unwrap();

        assert_eq!(path, dst);
        assert_eq!(fs::read(&dst).unwrap(), data);
        let _ = fs::remove_file(src);
        let _ = fs::remove_file(dst);
    }

    #[test]
    fn empty_file_roundtrip_uses_empty_digest() {
        let src = temp_path("empty-src");
        let dst = temp_path("empty-dst");
        fs::write(&src, []).unwrap();

        let mut send = FileSendStream::open(&src, 64 << 10, 2).unwrap();
        let recv = FileRecvSink::create(&dst, 0, 64 << 10, 2).unwrap();
        assert!(send.next_chunk().unwrap().is_none());
        let end = send.finish().unwrap();
        recv.finish(end).unwrap();

        assert_eq!(fs::read(&dst).unwrap(), Vec::<u8>::new());
        let _ = fs::remove_file(src);
        let _ = fs::remove_file(dst);
    }

    #[test]
    fn file_stream_roundtrip_and_digest() {
        let src = temp_path("src");
        let dst = temp_path("dst");
        let data = pattern(3 * 1024 * 1024 + 123);
        fs::write(&src, &data).unwrap();

        let mut send = FileSendStream::open(&src, 64 << 10, 4).unwrap();
        let mut recv = FileRecvSink::create(&dst, data.len() as u64, 64 << 10, 4).unwrap();
        while let Some(chunk) = send.next_chunk().unwrap() {
            let ack = recv.accept(&chunk).unwrap();
            send.on_ack(ack).unwrap();
        }
        let end = send.finish().unwrap();
        let path = recv.finish(end).unwrap();

        assert_eq!(path, dst);
        assert_eq!(fs::read(&dst).unwrap(), data);
        let _ = fs::remove_file(src);
        let _ = fs::remove_file(dst);
    }

    #[test]
    fn finish_replaces_existing_destination() {
        let src = temp_path("replace-src");
        let dst = temp_path("replace-dst");
        let data = pattern(256 * 1024 + 7);
        fs::write(&src, &data).unwrap();
        fs::write(&dst, b"old-content").unwrap();

        let mut send = FileSendStream::open(&src, 64 << 10, 4).unwrap();
        let mut recv = FileRecvSink::create(&dst, data.len() as u64, 64 << 10, 4).unwrap();
        while let Some(chunk) = send.next_chunk().unwrap() {
            let ack = recv.accept(&chunk).unwrap();
            send.on_ack(ack).unwrap();
        }
        let end = send.finish().unwrap();
        let path = recv.finish(end).unwrap();

        assert_eq!(path, dst);
        assert_eq!(fs::read(&dst).unwrap(), data);
        let _ = fs::remove_file(src);
        let _ = fs::remove_file(dst);
    }

    #[test]
    fn adaptive_chunk_uses_zstd_when_compression_clears_ratio() {
        let src = temp_path("adaptive-zstd");
        let data = vec![b'A'; 256 * 1024];
        fs::write(&src, &data).unwrap();

        let mut send = FileSendStream::open(&src, 64 << 10, 4).unwrap();
        let payload = send.next_chunk_adaptive(3).unwrap().unwrap();
        match payload {
            FileChunkPayload::Zstd(chunk) => {
                assert_eq!(chunk.header.uncompressed_len, 64 << 10);
                assert!(chunk.data.len() * 100 < (64 << 10) * ZSTD_MIN_RATIO_PERCENT as usize);
            }
            FileChunkPayload::Raw(_) => panic!("compressible block should use zstd"),
        }
        let _ = fs::remove_file(src);
    }

    #[test]
    fn adaptive_chunk_falls_back_to_raw_when_compression_is_poor() {
        let src = temp_path("adaptive-raw");
        let mut data = vec![0u8; 256 * 1024];
        let mut x = 0x1234_5678u32;
        for byte in &mut data {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            *byte = x as u8;
        }
        fs::write(&src, &data).unwrap();

        let mut send = FileSendStream::open(&src, 64 << 10, 4).unwrap();
        let payload = send.next_chunk_adaptive(3).unwrap().unwrap();
        match payload {
            FileChunkPayload::Raw(chunk) => assert_eq!(chunk.data, data[..64 << 10]),
            FileChunkPayload::Zstd(_) => panic!("incompressible block should stay raw"),
        }
        let _ = fs::remove_file(src);
    }

    #[test]
    fn zstd_file_chunk_roundtrip() {
        let src = temp_path("zstd-src");
        let dst = temp_path("zstd-dst");
        let data = vec![b'A'; 512 * 1024];
        fs::write(&src, &data).unwrap();

        let mut send = FileSendStream::open(&src, 64 << 10, 4).unwrap();
        let mut recv = FileRecvSink::create(&dst, data.len() as u64, 64 << 10, 4).unwrap();
        let mut chunks = 0;
        while let Some(payload) = send.next_chunk_zstd(3).unwrap() {
            assert!(payload.data.len() < payload.header.uncompressed_len as usize);
            let ack = recv.accept_zstd(&payload).unwrap();
            send.on_ack(ack).unwrap();
            chunks += 1;
        }
        assert!(chunks > 1);
        recv.finish(send.finish().unwrap()).unwrap();
        assert_eq!(fs::read(&dst).unwrap(), data);
        let _ = fs::remove_file(src);
        let _ = fs::remove_file(dst);
    }

    #[test]
    fn file_sink_rejects_wrong_digest_and_removes_partial() {
        let src = temp_path("src2");
        let dst = temp_path("dst2");
        let data = pattern(256 * 1024 + 17);
        fs::write(&src, &data).unwrap();

        let mut send = FileSendStream::open(&src, 64 << 10, 2).unwrap();
        let mut recv = FileRecvSink::create(&dst, data.len() as u64, 64 << 10, 2).unwrap();
        while let Some(chunk) = send.next_chunk().unwrap() {
            let ack = recv.accept(&chunk).unwrap();
            send.on_ack(ack).unwrap();
        }
        let err = recv.finish(FileEnd { sha256: [0u8; 32] }).unwrap_err();
        assert!(matches!(err, FileStreamError::DigestMismatch { .. }));
        assert!(!dst.exists());
        let _ = fs::remove_file(src);
    }

    #[test]
    fn sparse_send_and_recv_keep_out_of_order_blocks() {
        let src = temp_path("sparse-src");
        let part = temp_path("sparse-part");
        let dst = temp_path("sparse-dst");
        let block = 64 << 10;
        let data = pattern(6 * block as usize);
        fs::write(&src, &data).unwrap();
        fs::write(&part, &data).unwrap();

        let mut known = FileBitmap::new(6).unwrap();
        known.set(1).unwrap();
        known.set(3).unwrap();

        let mut send = FileSparseSendStream::new(&src, block, 4, known.clone()).unwrap();
        let mut recv =
            FileSparseRecvSink::resume(&dst, &part, data.len() as u64, block, 4, known).unwrap();

        let mut chunks = Vec::new();
        while let Some(chunk) = send.next_chunk().unwrap() {
            chunks.push(chunk);
        }
        assert_eq!(chunks.len(), 4);
        for index in [3usize, 1, 0, 2] {
            let ack = recv.accept(&chunks[index]).unwrap();
            send.on_ack(ack).unwrap();
        }
        assert!(recv.is_complete());
        assert!(send.is_complete());
        let end = send.finish().unwrap();
        recv.finish(end).unwrap();
        assert_eq!(fs::read(&dst).unwrap(), data);

        let _ = fs::remove_file(src);
        let _ = fs::remove_file(dst);
    }

    #[test]
    fn digest_index_and_resume_bitmap() {
        let data = pattern(200_000);
        let index = FileDigestIndex::from_bytes(&data, 64 << 10).unwrap();
        assert_eq!(index.block_count(), 4);
        assert_eq!(index.root, FileDigestIndex::root(&index.block_sha256));
        let expected: [u8; 32] = Sha256::digest(&data[..64 << 10]).into();
        assert_eq!(index.block_sha256[0], expected);

        let mut existing = data[..130_000].to_vec();
        existing[70_000] ^= 0xFF;
        let accept = index.resume_accept(7, &existing).unwrap();
        assert_eq!(accept.task_id, 7);
        assert_eq!(accept.resume_offset, 64 << 10);
        assert_eq!(accept.received_bitmap, vec![0b0000_0001]);
        assert_eq!(accept.block_sha256.len(), 4);
        assert!(accept.block_sha256.iter().all(|hash| hash.len() == 32));

        let config = FileWindowConfig::with_block(index.size, index.block_size, 8).unwrap();
        let bitmap = aerlyn_wire::validate_file_accept(&accept, &config).unwrap();
        assert_eq!(bitmap.count(), 1);
        assert_eq!(bitmap.first_missing(), Some(1));

        let empty = FileDigestIndex::from_bytes(&[], 64 << 10).unwrap();
        assert!(empty.block_sha256.is_empty());
        assert_eq!(empty.root, <[u8; 32]>::from(Sha256::digest([])));
        let accept = empty.resume_accept(1, &[]).unwrap();
        assert_eq!(accept.resume_offset, 0);
        assert!(accept.received_bitmap.is_empty());
    }
}

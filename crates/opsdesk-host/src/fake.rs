//! `FakeHost`：确定性、无桌面依赖的 [`HostBackend`] 实现，供 CI 与契约测试使用。
//!
//! 规格见 `docs/68-host-backend-contract.md` §8：
//! 2 块屏（1024×768@100 主屏 + 1280×1024@150）、棋盘格抓屏并按帧号改左上角像素、
//! 内存剪贴板、`TempDir` 上的真实文件读写（预置 `a.txt` 1 KiB、`b.bin` 64 KiB、`sub/`）。

use std::collections::HashMap;
use std::path::Path;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

use crate::backend::HostBackend;
use crate::error::HostError;
use crate::types::{
    ClipFormat, ClipPayload, DesktopState, Display, DisplaySelector, FileEntry, FileStat, Frame, Injected,
    InputEvent, PixelFormat, SessionInfo, ShotFormat, WatchHandle,
};

struct State {
    displays: Vec<Display>,
    frame_no: u32,
    clip: Option<ClipPayload>,
    /// 本机剪贴板"刚变过"。真实后端由系统通知驱动，这里由测试手动置位。
    clip_changed: bool,
    injected: Vec<InputEvent>,
    sas_count: u32,
    /// 注入时模拟丢弃的条数（默认 0）
    drop_every: u32,
}

/// 假后端。
pub struct FakeHost {
    root: tempfile::TempDir,
    state: Arc<Mutex<State>>,
}

/// 注入事件的旁路句柄。
///
/// [`HostRuntime`] 拿走后端的所有权之后，测试仍然要能问"到底注入了什么"，
/// 所以把内部状态放到 `Arc` 上，句柄只是同一个锁的另一个入口。
pub struct InputSink {
    state: Arc<Mutex<State>>,
}

impl InputSink {
    /// 到目前为止注入过的事件，按先后顺序。
    pub fn events(&self) -> Vec<InputEvent> {
        self.state.lock().expect("fake host lock").injected.clone()
    }

    /// 清空记录，方便分段断言。
    pub fn clear(&self) {
        self.state.lock().expect("fake host lock").injected.clear();
    }
}

/// 剪贴板的旁路句柄：后端被拿走之后，测试仍然要能问"被控端的剪贴板里现在是什么"。
pub struct ClipboardSink {
    state: Arc<Mutex<State>>,
}

impl ClipboardSink {
    /// 被控端剪贴板当前内容（无人设置过就是 `None`）。
    pub fn get(&self) -> Option<ClipPayload> {
        self.state.lock().expect("fake host lock").clip.clone()
    }

    /// 模拟"被控端有人复制了一段文本"：内容换掉，并让本机剪贴板标记为刚变过。
    pub fn set_text(&self, text: &str) {
        let mut st = self.state.lock().expect("fake host lock");
        st.clip = Some(ClipPayload {
            format: ClipFormat::Text,
            bytes: text.as_bytes().to_vec(),
        });
        st.clip_changed = true;
    }
}

impl Default for FakeHost {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeHost {
    /// 建一个带预置文件的后端。
    pub fn new() -> Self {
        let root = tempfile::tempdir().expect("tempdir for FakeHost");
        let p = root.path();
        std::fs::write(p.join("a.txt"), vec![b'a'; 1024]).expect("a.txt");
        std::fs::write(p.join("b.bin"), vec![0x5au8; 64 * 1024]).expect("b.bin");
        std::fs::create_dir_all(p.join("sub")).expect("sub");
        Self {
            root,
            state: Arc::new(Mutex::new(State {
                displays: vec![
                    Display {
                        id: 1,
                        x: 0,
                        y: 0,
                        w: 1024,
                        h: 768,
                        scale: 100,
                        primary: true,
                        name: "\\\\.\\DISPLAY1".into(),
                        key: 0,
                    },
                    Display {
                        id: 2,
                        x: 1024,
                        y: 0,
                        w: 1280,
                        h: 1024,
                        scale: 150,
                        primary: false,
                        name: "\\\\.\\DISPLAY2".into(),
                        key: 0,
                    },
                ],
                frame_no: 0,
                clip: None,
            clip_changed: false,
                injected: Vec::new(),
                sas_count: 0,
                drop_every: 0,
            })),
        }
    }

    /// 文件系统的根（`TempDir` 路径）。
    pub fn root(&self) -> &Path {
        self.root.path()
    }

    /// 注入事件的旁路句柄（backend 被 `serve_session` 拿走之后仍可用）。
    pub fn input_sink(&self) -> InputSink {
        InputSink {
            state: Arc::clone(&self.state),
        }
    }

    /// 剪贴板的旁路句柄。
    pub fn clipboard_sink(&self) -> ClipboardSink {
        ClipboardSink {
            state: Arc::clone(&self.state),
        }
    }

    /// 已经注入的事件（测试断言用）。
    pub fn injected_events(&self) -> Vec<InputEvent> {
        self.lock().injected.clone()
    }

    /// `send_sas` 被调用了几次。
    pub fn sas_count(&self) -> u32 {
        self.lock().sas_count
    }

    /// 让每第 n 条注入事件被丢弃（模拟 UIPI 局部失败）。`0` 表示不丢。
    pub fn set_drop_every(&self, n: u32) {
        self.lock().drop_every = n;
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        // 锁中毒不该把调用方一起带下去（release 里 panic = abort）
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 按 selector 选出实际要抓的区域。
    fn target_rect(&self, sel: DisplaySelector) -> Result<(i32, i32, u32, u32, u8), HostError> {
        let st = self.lock();
        let ds = &st.displays;
        let primary = ds.iter().find(|d| d.primary).ok_or(HostError::NoDesktop)?;
        match sel {
            DisplaySelector::Primary => Ok((primary.x, primary.y, primary.w, primary.h, primary.id)),
            DisplaySelector::Index(n) => {
                let d = ds
                    .iter()
                    .find(|d| d.id == n)
                    .ok_or_else(|| HostError::PathInvalid(format!("no display {n}")))?;
                Ok((d.x, d.y, d.w, d.h, d.id))
            }
            DisplaySelector::All => {
                let left = ds.iter().map(|d| d.x).min().unwrap_or(primary.x);
                let top = ds.iter().map(|d| d.y).min().unwrap_or(primary.y);
                let right = ds.iter().map(|d| d.right()).max().unwrap_or(primary.right());
                let bottom = ds.iter().map(|d| d.bottom()).max().unwrap_or(primary.bottom());
                let w = (right - left).max(0) as u32;
                let h = (bottom - top).max(0) as u32;
                Ok((left, top, w.max(1), h.max(1), 0))
            }
        }
    }
}

impl HostBackend for FakeHost {
    fn displays(&self) -> Result<Vec<Display>, HostError> {
        Ok(self.lock().displays.clone())
    }

    fn watch_displays(&self, tx: Sender<Vec<Display>>) -> Result<WatchHandle, HostError> {
        // 假后端不产生热插拔事件；立即推一次当前列表，方便调用方拿到初值。
        let snapshot = self.displays()?;
        let _ = tx.send(snapshot);
        Ok(WatchHandle::noop())
    }

    fn capture(&mut self, sel: DisplaySelector) -> Result<Frame, HostError> {
        let (_, _, w, h, display_id) = self.target_rect(sel)?;
        let stride = w.saturating_mul(4);
        let total = (stride as usize).saturating_mul(h as usize);
        let mut pixels = vec![0u8; total];
        // 棋盘格：32×32 的块，深灰 / 浅灰交替，方便肉眼确认没有错位
        for y in 0..h as usize {
            for x in 0..w as usize {
                let block = ((x / 32) + (y / 32)) % 2;
                let v = if block == 0 { 0x20 } else { 0xd0 };
                let i = y * stride as usize + x * 4;
                pixels[i] = v;
                pixels[i + 1] = v;
                pixels[i + 2] = v;
                pixels[i + 3] = 0xff;
            }
        }
        let n = {
            let mut st = self.lock();
            st.frame_no = st.frame_no.wrapping_add(1);
            st.frame_no
        };
        // 第 n 帧把左上角像素改成 n，供帧序断言
        if total >= 4 {
            pixels[0] = n as u8;
            pixels[1] = 0;
            pixels[2] = 0;
            pixels[3] = 0xff;
        }
        Ok(Frame {
            w,
            h,
            stride,
            format: PixelFormat::Bgra8,
            pixels,
            capture_ms: 1,
            display_id,
        })
    }

    fn inject(&mut self, events: &[InputEvent]) -> Result<Injected, HostError> {
        let drop_every = self.lock().drop_every;
        let mut st = self.lock();
        let mut applied = 0u32;
        let mut dropped = 0u32;
        for (i, ev) in events.iter().enumerate() {
            if drop_every > 0 && (i as u32 + 1) % drop_every == 0 {
                dropped += 1;
                continue;
            }
            st.injected.push(ev.clone());
            applied += 1;
        }
        Ok(Injected { applied, dropped })
    }

    fn clipboard_changed(&mut self) -> bool {
        let mut st = self.state.lock().expect("fake host lock");
        let changed = st.clip_changed;
        st.clip_changed = false;
        changed
    }

    fn clipboard_get(&mut self) -> Result<Option<ClipPayload>, HostError> {
        Ok(self.lock().clip.clone())
    }

    fn clipboard_set(&mut self, payload: &ClipPayload) -> Result<(), HostError> {
        const MAX: usize = 16 * 1024 * 1024;
        if payload.bytes.len() > MAX {
            return Err(HostError::ClipboardTooLarge);
        }
        self.lock().clip = Some(payload.clone());
        Ok(())
    }

    fn fs_list(
        &self,
        root: &Path,
        dir: &str,
        offset: u32,
        limit: u16,
        show_hidden: bool,
    ) -> Result<(Vec<FileEntry>, u32), HostError> {
        // 文件语义只有一份实现，见 `crate::fs`；FakeHost 不再自带副本
        crate::fs::list(root, dir, offset, limit, show_hidden)
    }

    fn fs_stat(&self, root: &Path, dir: &str, name: &str) -> Result<FileStat, HostError> {
        crate::fs::stat(root, dir, name)
    }

    fn fs_read_block(
        &self,
        root: &Path,
        dir: &str,
        name: &str,
        offset: u64,
        len: u32,
    ) -> Result<Vec<u8>, HostError> {
        crate::fs::read_block(root, dir, name, offset, len)
    }

    fn fs_write_block(
        &self,
        root: &Path,
        dir: &str,
        name: &str,
        offset: u64,
        data: &[u8],
    ) -> Result<(), HostError> {
        crate::fs::write_block(root, dir, name, offset, data)
    }

    fn fs_finish(
        &self,
        root: &Path,
        dir: &str,
        name: &str,
        expect_sha256: Option<[u8; 32]>,
    ) -> Result<u64, HostError> {
        crate::fs::finish(root, dir, name, expect_sha256)
    }

    fn fs_mkdir(&self, root: &Path, dir: &str) -> Result<(), HostError> {
        crate::fs::mkdir(root, dir)
    }

    fn fs_rename(&self, root: &Path, dir: &str, from: &str, to: &str) -> Result<(), HostError> {
        crate::fs::rename(root, dir, from, to)
    }

    fn fs_delete(&self, root: &Path, dir: &str, name: &str) -> Result<(), HostError> {
        crate::fs::delete(root, dir, name)
    }

    fn screenshot_to_file(
        &self,
        sel: DisplaySelector,
        _format: ShotFormat,
        path: &Path,
    ) -> Result<u64, HostError> {
        // 仍然要过一遍 selector，保证「屏不存在」能报出来
        let _ = self.target_rect(sel)?;
        // 8 字节 PNG 签名，够测试断言长度与内容
        const PNG: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, PNG)?;
        Ok(PNG.len() as u64)
    }

    fn send_sas(&self) -> Result<(), HostError> {
        let mut st = self.lock();
        st.sas_count = st.sas_count.saturating_add(1);
        Ok(())
    }

    fn session_info(&self) -> Result<SessionInfo, HostError> {
        Ok(SessionInfo {
            session_id: 1,
            user: "fake".into(),
            desktop: DesktopState::Active,
        })
    }
}

/// 便于测试：把一组事件按 `(applied, dropped)` 汇总。
pub fn count_injected(events: &[InputEvent]) -> HashMap<&'static str, usize> {
    let mut m = HashMap::new();
    for e in events {
        let k = match e {
            InputEvent::Move { .. } => "move",
            InputEvent::MoveRel { .. } => "moverel",
            InputEvent::Button { .. } => "button",
            InputEvent::Wheel { .. } => "wheel",
            InputEvent::Key { .. } => "key",
            InputEvent::Text { .. } => "text",
            InputEvent::Touch { .. } => "touch",
        };
        *m.entry(k).or_insert(0) += 1;
    }
    m
}

//! 真机后端：`Win32Host`。
//!
//! 与 [`crate::FakeHost`] 实现同一个 [`HostBackend`]，所以契约测试能对两者各跑一遍
//! （`tests/contract.rs` 里的 `backend_behaves_per_spec` 用泛型吃两种实现）。
//!
//! 文件平面直接复用 [`crate::fs`]：那是纯 `std::fs`，没有 Win32 专有语义，
//! 复制一份只会让两边慢慢漂移。
//!
//! 两处明确的"本版不做"，都报确定的错误码而不是静默失败：
//! - `send_sas`：`SendSAS` 要求进程以 LocalSystem 运行在 `winsta0\Winlogon`，
//!   普通进程调必然失败 → 报 [`HostError::UipiBlocked`]。
//! - `screenshot_to_file` 的 JPEG：要 DCT 编码器 → 报 `Io("jpeg ...")`。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::backend::HostBackend;
use crate::fs;
use crate::png;
use crate::types::*;
use crate::win::{capture, clipboard, displays, input, session};
use crate::HostError;

/// 真机执行层。
pub struct Win32Host {
    root: PathBuf,
    /// DXGI 复制器缓存：`DuplicateOutput` 只允许一个进程持有一个输出，
    /// 而且创建开销不小（要建 D3D11 device），所以按屏幕缓存、复用。
    dup: std::sync::Mutex<Option<(u8, crate::win::dxgi::Duplicator)>>,
    /// 强制走 DXGI（测试用；正常路径看 `OPSDESK_DXGI` 环境变量）。
    force_dxgi: bool,
    /// 上一帧归还的像素缓冲，下次抓屏直接复用（省一次 7.5 MB 分配 + 克隆）。
    spare: Option<Vec<u8>>,
    /// 剪贴板变化监听（懒启动，见 `clipboard_changed`）。
    /// 包在 `Mutex` 里是因为 `mpsc::Receiver` 不是 `Sync`，而 `HostBackend` 要求
    /// 后端整体 `Sync`（会话线程之外还会被别的线程借用）。
    clip_watch: Option<std::sync::Mutex<crate::win::clipwatch::Watcher>>,
}

impl Win32Host {
    /// `root` 是被控端的文件根：所有相对路径都相对它解析。
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            dup: std::sync::Mutex::new(None),
            spare: None,
            clip_watch: None,
            force_dxgi: false,
        }
    }

    /// 强制走 DXGI（给基准测试用，绕开环境变量）。
    pub fn with_dxgi(mut self) -> Self {
        self.force_dxgi = true;
        self
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn default_root() -> PathBuf {
        // 便携口径：`<exe>/inbox`，与 host.key 的身份目录同级（见 src/paths.rs）。
        crate::paths::default_inbox_dir()
    }

    /// 用默认收件目录构造（`<exe>\\inbox`）。
    pub fn with_default_root() -> Result<Self, HostError> {
        let root = Self::default_root();
        std::fs::create_dir_all(&root)?;
        Ok(Self::new(root))
    }

    /// 把选择器解析成一块矩形；`Index(n)` 按 `Display.id`（1 基）查。
    fn target(&self, sel: DisplaySelector) -> Result<Display, HostError> {
        let all = displays::monitors();
        if all.is_empty() {
            return Err(HostError::NoDesktop);
        }
        match sel {
            DisplaySelector::Primary => displays::primary(&all).ok_or(HostError::NoDesktop),
            DisplaySelector::Index(n) => all
                .into_iter()
                .find(|d| d.id == n)
                .ok_or_else(|| HostError::PathInvalid(format!("no display {n}"))),
            DisplaySelector::All => {
                let left = all.iter().map(|d| d.x).min().unwrap_or(0);
                let top = all.iter().map(|d| d.y).min().unwrap_or(0);
                let right = all.iter().map(|d| d.x + d.w as i32).max().unwrap_or(0);
                let bottom = all.iter().map(|d| d.y + d.h as i32).max().unwrap_or(0);
                Ok(Display {
                    id: 0,
                    x: left,
                    y: top,
                    w: (right - left).max(0) as u32,
                    h: (bottom - top).max(0) as u32,
                    scale: 100,
                    primary: false,
                    name: "all".into(),
                    key: 0,
                })
            }
        }
    }

    /// DXGI 抓一帧；任何失败都返回 `None` 让调用方回退 GDI。
    ///
    /// 回退不是兜底洁癖：锁屏、UAC 安全桌面、远程会话切换这几处 `DuplicateOutput`
    /// 或 `AcquireNextFrame` 会直接失败，而那些场景恰恰最需要画面。
    fn capture_dxgi(&mut self, d: &Display) -> Option<Frame> {
        let mut guard = match self.dup.lock() {
            Ok(g) => g,
            Err(_) => return None,
        };
        if guard.as_ref().map(|(id, _)| *id) != Some(d.id) {
            // 换屏或首次：重建复制器
            *guard = crate::win::dxgi::Duplicator::new_for(d.x, d.y, d.w, d.h, d.id)
                .ok()
                .map(|dup| (d.id, dup));
        }
        let (_, dup) = guard.as_mut()?;
        match dup.capture(self.spare.take()) {
            Ok(frame) if frame.w == d.w && frame.h == d.h => Some(frame),
            Ok(_) => {
                // 尺寸对不上（比如显示器分辨率刚变）：丢掉复制器，让下次重建
                *guard = None;
                None
            }
            Err(e) => {
                log::debug!("DXGI 抓屏失败，回退 GDI：{e}");
                // `VideoStalled` 只表示"这一帧没有新画面"（静止桌面下
                // `AcquireNextFrame` 必然超时），复制器本身是好的。
                // 早先这里无条件丢掉复制器，下一帧就要重建 D3D11 设备 +
                // DuplicateOutput —— 实测 400+ ms，等于把帧率钉死在 2 fps。
                if !matches!(e, crate::error::HostError::VideoStalled) {
                    *guard = None;
                }
                None
            }
        }
    }
}

impl HostBackend for Win32Host {
    fn displays(&self) -> Result<Vec<Display>, HostError> {
        let v = displays::monitors();
        if v.is_empty() {
            return Err(HostError::NoDesktop);
        }
        Ok(v)
    }

    fn watch_displays(&self, tx: std::sync::mpsc::Sender<Vec<Display>>) -> Result<WatchHandle, HostError> {
        let stop = Arc::new(AtomicBool::new(false));
        let worker_flag = stop.clone();
        // 轮询而不是挂 WM_DISPLAYCHANGE：执行层没有消息循环，
        // 而 2 s 一次的枚举代价可以忽略（EnumDisplayMonitors 是纯查询）。
        std::thread::Builder::new()
            .name("opsdesk-watch-displays".into())
            .spawn(move || {
                let mut last = displays::monitors();
                while !worker_flag.load(Ordering::Relaxed) {
                    std::thread::sleep(std::time::Duration::from_secs(2));
                    if worker_flag.load(Ordering::Relaxed) {
                        break;
                    }
                    let now = displays::monitors();
                    if now != last {
                        last = now.clone();
                        if tx.send(now).is_err() {
                            break;
                        }
                    }
                }
            })
            .map_err(|e| HostError::Io(e.to_string()))?;
        let flag = stop.clone();
        Ok(WatchHandle::new(move || flag.store(true, Ordering::Relaxed)))
    }

    fn clipboard_changed(&mut self) -> bool {
        // 第一次问的时候才起监听线程：不碰剪贴板的会话（比如纯文件传输）不必背这个线程。
        if self.clip_watch.is_none() {
            self.clip_watch = super::clipwatch::Watcher::start().map(std::sync::Mutex::new);
        }
        self.clip_watch
            .as_ref()
            .and_then(|w| w.lock().ok().map(|w| w.changed()))
            .unwrap_or(false)
    }

    fn arrival_implies_change(&self, sel: DisplaySelector) -> bool {
        // 与 `capture` 里的 `want_dxgi` 是同一套条件：`All` 的 id 是 0、不对应任何
        // DXGI 输出，只能回退 GDI，而 GDI 拿不到"这一格没变"的信号。
        if matches!(sel, DisplaySelector::All) {
            return false;
        }
        self.force_dxgi || std::env::var_os("OPSDESK_GDI").is_none()
    }

    fn recycle_frame(&mut self, frame: Frame) {
        // 只留 BGRA 的全帧像素；尺寸变了自然对不上长度，下一次会重新分配。
        self.spare = Some(frame.pixels);
    }

    fn input_desktop_secure(&mut self) -> bool {
        let desk = super::desktop::attach();
        super::desktop::is_secure(&desk)
    }

    fn capture(&mut self, sel: DisplaySelector) -> Result<Frame, HostError> {
        let t_target = std::time::Instant::now();
        // 挂在**当前输入桌面**上：登录界面/锁屏是 `Winlogon`，不挂上去只能抓到黑屏。
        let desk = super::desktop::attach();
        let secure = super::desktop::is_secure(&desk);
        if secure {
            log::debug!("输入桌面是 {desk}，这一帧只能走 GDI");
        }
        // 安全桌面（登录界面 / 锁屏 / UAC）只有一块屏在工作：Winlogon 桌面是
        // 1024×768 之类的主屏尺寸，而多屏机器上 `All` 的包围盒是 1920×480 甚至
        // 3072×768。按包围盒 BitBlt 会越界，实测一次 124–139 ms、掉 5–6 帧，
        // 客户端表现为"连上了但抓屏不可用"。安全桌面下强制改成主屏。
        // 不再在这里改写选择器：会话几何由 `start_video` 一次性定下，
        // 中途换尺寸会让控制端的解码器对不上号（见 HostBackend::input_desktop_secure）。
        let d = self.target(sel)?;
        let target_ms = t_target.elapsed().as_secs_f32() * 1000.0;
        // DXGI 默认开启，`OPSDESK_GDI=1` 退回 GDI 做对照。
        //
        // 它比 GDI 快：把 `GetDesc()` 的矩形存进 `Duplicator` 之后不再每帧重建
        // duplication，实测 `dxgi=6.1–8.0ms`，静止帧还直接复用上一帧。
        // 早先它有一个"首帧全 0"的毛病——`AcquireNextFrame` 第一次不一定拿到可用的
        // 纹理，显示合成器可能还没往这个输出提交过内容。上游 Chromium 的
        // `DxgiDuplicatorController` 因此固定跳过前几帧，`Duplicator::new` 现在同样
        // 跳到出现一次 `LastPresentTime != 0` 为止。
        // 不再预先判断"是不是 All"：多屏时 `d` 是跨屏包围盒，DXGI 复制器按矩形
        // 匹配不到输出会失败，自然回退 GDI。之前为了排除 All 还多调了一次
        // `displays::monitors()`，那一次调用在 150% DPI 下要 400–500 ms，
        // 全被算进 capture 的墙钟里（见 docs/68 §39）。
        // `All` 的 id 是 0（`target()` 里拼出来的包围盒，`name = "all"`）：它不对应任何
        // DXGI 输出，`Duplicator::new_for` 每帧都会失败、每帧重建一次 D3D11 设备，
        // 实测在 3 屏 3072×768 的机器上 4 秒一帧都出不来。这里直接把 All 交给 GDI。
        // 安全桌面（登录界面/锁屏/UAC）上 `AcquireNextFrame` 拿不到帧，直接 GDI。
        let want_dxgi = !secure
            && (self.force_dxgi
                || (std::env::var_os("OPSDESK_GDI").is_none() && d.id != 0));
        if want_dxgi {
            let t_dxgi = std::time::Instant::now();
            let got = self.capture_dxgi(&d);
            let dxgi_ms = t_dxgi.elapsed().as_secs_f32() * 1000.0;
            match got {
                Some(frame) => {
                    log::debug!("capture parts: target={target_ms:.1}ms dxgi={dxgi_ms:.1}ms");
                    return Ok(frame);
                }
                None => log::debug!("capture parts: target={target_ms:.1}ms dxgi={dxgi_ms:.1}ms fallback"),
            }
        }
        capture::capture_region(d.x, d.y, d.w as i32, d.h as i32, d.id)
    }


    fn inject(&mut self, events: &[InputEvent]) -> Result<Injected, HostError> {
        let (applied, dropped) = input::inject(events);
        if applied == 0 && dropped > 0 {
            // 一条都没进去：几乎总是"当前桌面不可注入"
            return Err(HostError::NoDesktop);
        }
        Ok(Injected { applied, dropped })
    }

    fn clipboard_get(&mut self) -> Result<Option<ClipPayload>, HostError> {
        clipboard::get_text()
    }

    fn clipboard_set(&mut self, payload: &ClipPayload) -> Result<(), HostError> {
        match payload.format {
            ClipFormat::Text => {
                let text = String::from_utf8(payload.bytes.clone())
                    .map_err(|_| HostError::ClipboardBusy)?;
                clipboard::set_text(&text)
            }
            // 其余格式没有承载：明确报错，不假装写成功
            _ => Err(HostError::ClipboardBusy),
        }
    }

    fn fs_list(
        &self,
        root: &Path,
        dir: &str,
        offset: u32,
        limit: u16,
        show_hidden: bool,
    ) -> Result<(Vec<FileEntry>, u32), HostError> {
        fs::list(root, dir, offset, limit, show_hidden)
    }

    fn fs_stat(&self, root: &Path, dir: &str, name: &str) -> Result<FileStat, HostError> {
        fs::stat(root, dir, name)
    }

    fn fs_read_block(
        &self,
        root: &Path,
        dir: &str,
        name: &str,
        offset: u64,
        len: u32,
    ) -> Result<Vec<u8>, HostError> {
        fs::read_block(root, dir, name, offset, len)
    }

    fn fs_write_block(
        &self,
        root: &Path,
        dir: &str,
        name: &str,
        offset: u64,
        data: &[u8],
    ) -> Result<(), HostError> {
        fs::write_block(root, dir, name, offset, data)
    }

    fn fs_finish(
        &self,
        root: &Path,
        dir: &str,
        name: &str,
        expect_sha256: Option<[u8; 32]>,
    ) -> Result<u64, HostError> {
        fs::finish(root, dir, name, expect_sha256)
    }

    fn fs_mkdir(&self, root: &Path, dir: &str) -> Result<(), HostError> {
        fs::mkdir(root, dir)
    }

    fn fs_rename(&self, root: &Path, dir: &str, from: &str, to: &str) -> Result<(), HostError> {
        fs::rename(root, dir, from, to)
    }

    fn fs_delete(&self, root: &Path, dir: &str, name: &str) -> Result<(), HostError> {
        fs::delete(root, dir, name)
    }

    fn screenshot_to_file(
        &self,
        sel: DisplaySelector,
        format: ShotFormat,
        path: &Path,
    ) -> Result<u64, HostError> {
        let d = self.target(sel)?;
        let frame = capture::capture_region(d.x, d.y, d.w as i32, d.h as i32, d.id)?;
        let bytes = match format {
            ShotFormat::Png => png::encode_png_bgra(frame.w, frame.h, &frame.pixels),
            ShotFormat::Jpeg => {
                return Err(HostError::Io("jpeg screenshot not implemented".into()))
            }
        };
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        std::fs::write(path, &bytes)?;
        Ok(bytes.len() as u64)
    }

    fn send_sas(&self) -> Result<(), HostError> {
        // 需要 LocalSystem + SeTcbPrivilege 在 winsta0\Winlogon 上调 SendSAS
        Err(HostError::UipiBlocked)
    }

    fn session_info(&self) -> Result<SessionInfo, HostError> {
        session::info(None)
    }
}

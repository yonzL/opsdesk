//! 后端自有数据类型。
//!
//! 字段与协议同构，但**不复用协议类型**：`opsdesk-host` 不认识任何 wire 消息，
//! `opsdesk-service` 负责在两者之间搬运。这条边界由 `Cargo.toml` 里没有协议依赖守住
//! （见 `docs/68-host-backend-contract.md` §2 与 §7 A-1）。

/// 像素格式。只保留两种：抓屏出来是什么就说什么，编码器在上一层。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixelFormat {
    Bgra8,
    Rgba8,
}

impl PixelFormat {
    /// 每个像素的字节数。
    pub fn bytes_per_pixel(self) -> u32 {
        match self {
            Self::Bgra8 | Self::Rgba8 => 4,
        }
    }
}

/// 一块显示器。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Display {
    /// 1 起的序号，与 [`DisplaySelector::Index`] 对齐
    pub id: u8,
    /// 虚拟桌面坐标；主屏左侧的屏 `x` 为负
    pub x: i32,
    pub y: i32,
    /// 物理像素宽高
    pub w: u32,
    pub h: u32,
    /// DPI 百分比：100 / 125 / 150 / 200
    pub scale: u16,
    pub primary: bool,
    /// 设备名，例如 `\\.\DISPLAY1`
    ///
    /// 这个名字是**序号分配**的：插拔一块屏之后同一块物理屏可能变成
    /// `\\.\DISPLAY2`。要认"上次那块屏"得看 [`Display::key`]。
    pub name: String,
    /// 跨序号、跨几何变化稳定的身份；`0` 表示不知道。
    ///
    /// 取显示器设备路径（`DISPLAYCONFIG_TARGET_DEVICE_NAME.monitorDevicePath`，
    /// 形如 `\\?\DISPLAY#DEL41B3#5&2b1f...`）的哈希。GDI 名字会随插拔重排，
    /// 设备路径不会。取不到就报 0——协议里 0 就是"未知"，编个假键比说实话更坏。
    pub key: u64,
}

impl Display {
    /// 右边界（不含）。
    pub fn right(&self) -> i32 {
        self.x.saturating_add(self.w as i32)
    }

    /// 下边界（不含）。
    pub fn bottom(&self) -> i32 {
        self.y.saturating_add(self.h as i32)
    }

    /// 虚拟桌面坐标是否落在这块屏上。
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }

    /// 缩放百分比 → 逻辑尺寸（向上取整）。
    pub fn logical_size(&self) -> (u32, u32) {
        let scale = if self.scale == 0 { 100 } else { self.scale as u64 };
        let lw = ((self.w as u64 * 100) + scale - 1) / scale;
        let lh = ((self.h as u64 * 100) + scale - 1) / scale;
        (lw as u32, lh as u32)
    }
}

/// 选屏。`Index` 从 1 起，与产品文档里「第 n 块屏」一致。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplaySelector {
    /// 所有屏的包围盒
    All,
    Primary,
    Index(u8),
}

impl Default for DisplaySelector {
    fn default() -> Self {
        Self::Primary
    }
}

/// 抓屏结果，未编码。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub w: u32,
    pub h: u32,
    /// 行字节数；BGRA 时通常等于 `w * 4`，但抓屏 API 可能带 padding
    pub stride: u32,
    pub format: PixelFormat,
    /// 长度必须等于 `stride * h`
    pub pixels: Vec<u8>,
    /// 本次抓屏耗时（毫秒）
    pub capture_ms: u32,
    /// 画面来自哪块屏；`All` 时为 0
    pub display_id: u8,
}

impl Frame {
    /// 缓冲区长度是否与 `stride * h` 自洽。
    pub fn is_consistent(&self) -> bool {
        let expect = (self.stride as u64).saturating_mul(self.h as u64);
        expect == self.pixels.len() as u64
    }
}

/// 目录项。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub mtime_ms: u64,
    /// 原始属性位（Windows 的 `FILE_ATTRIBUTE_*`）
    pub attrs: u32,
}

/// 单条目信息。目录也可以 stat。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileStat {
    pub size: u64,
    pub mtime_ms: u64,
    pub is_dir: bool,
    pub attrs: u32,
}

/// 剪贴板格式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipFormat {
    Text,
    Rtf,
    Html,
    Png,
    Dib,
    /// 文件列表；`bytes` 是 UTF-16LE 的展开结果
    Files,
}

impl ClipFormat {
    /// 单条内容的格式号（与协议 §9 的 0–4 一致，`Files` 是本层扩展）。
    pub fn code(self) -> u16 {
        match self {
            Self::Text => 0,
            Self::Rtf => 1,
            Self::Html => 2,
            Self::Png => 3,
            Self::Dib => 4,
            Self::Files => 5,
        }
    }
}

/// 一条剪贴板内容。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipPayload {
    pub format: ClipFormat,
    pub bytes: Vec<u8>,
}

/// 注入结果统计。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Injected {
    pub applied: u32,
    pub dropped: u32,
}

impl Injected {
    /// 一批事件是否全部落地。
    pub fn all_applied(&self) -> bool {
        self.dropped == 0
    }
}

/// 桌面状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DesktopState {
    /// 用户已登录且桌面可见
    Active,
    /// 已锁屏
    Locked,
    /// 安全桌面（UAC / Ctrl+Alt+Del 界面）
    SecureDesktop,
    /// 无人登录
    NoUser,
}

/// 会话信息。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionInfo {
    pub session_id: u32,
    pub user: String,
    pub desktop: DesktopState,
}

/// 鼠标键位。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Left,
    Right,
    Middle,
    X1,
    X2,
}

/// 触摸阶段。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TouchPhase {
    Down,
    Move,
    Up,
    Cancel,
}

/// 一条注入事件。
///
/// 坐标是**被选屏内的像素坐标**（左上角为原点）；换算是 backend 的责任，
/// 上层只按逻辑顺序投递。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputEvent {
    /// 绝对移动
    Move { x: i32, y: i32 },
    /// 相对移动（游戏/远程桌面常用）
    MoveRel { dx: i32, dy: i32 },
    Button {
        button: Button,
        down: bool,
        x: i32,
        y: i32,
    },
    Wheel {
        delta: i32,
        x: i32,
        y: i32,
    },
    /// 键盘：Windows 虚拟键码
    Key {
        vk: u16,
        down: bool,
    },
    /// 直接输入文本（走 `SendInput` 的 `KEYEVENTF_UNICODE`）
    Text { utf16: Vec<u16> },
    Touch {
        id: u8,
        phase: TouchPhase,
        x: i32,
        y: i32,
    },
}

/// 落盘格式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShotFormat {
    Png,
    Jpeg,
}

impl ShotFormat {
    /// 扩展名（不含点）。
    pub fn ext(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
        }
    }

    /// 协议里的格式号：0 = PNG，1 = JPEG。
    pub fn code(self) -> u8 {
        match self {
            Self::Png => 0,
            Self::Jpeg => 1,
        }
    }
}

/// [`HostBackend::watch_displays`] 的返回值：停掉监听就 drop 它。
pub struct WatchHandle {
    stop: Option<Box<dyn FnOnce() + Send + 'static>>,
}

impl WatchHandle {
    /// 用一个停止回调构造。
    pub fn new(stop: impl FnOnce() + Send + 'static) -> Self {
        Self {
            stop: Some(Box::new(stop)),
        }
    }

    /// 什么都不做的句柄（FakeHost 与不支持热插拔的平台用）。
    pub fn noop() -> Self {
        Self { stop: None }
    }

    /// 主动停止监听。重复调用无副作用。
    pub fn stop(mut self) {
        if let Some(f) = self.stop.take() {
            f();
        }
    }
}

impl Drop for WatchHandle {
    fn drop(&mut self) {
        if let Some(f) = self.stop.take() {
            f();
        }
    }
}

impl std::fmt::Debug for WatchHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WatchHandle")
            .field("active", &self.stop.is_some())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor() -> Display {
        Display {
            id: 1,
            x: -1920,
            y: 0,
            w: 1920,
            h: 1080,
            scale: 100,
            primary: false,
            name: "\\\\.\\DISPLAY2".into(),
            key: 0,
        }
    }

    #[test]
    fn display_bounds_handle_negative_origin() {
        let d = monitor();
        assert_eq!(d.right(), 0);
        assert_eq!(d.bottom(), 1080);
        assert!(d.contains(-1920, 0));
        assert!(d.contains(-1, 1079));
        assert!(!d.contains(0, 0));
        assert!(!d.contains(-1, 1080));
    }

    #[test]
    fn logical_size_applies_dpi() {
        let d = Display {
            w: 1280,
            h: 1024,
            scale: 150,
            ..monitor()
        };
        assert_eq!(d.logical_size(), (854, 683));
        let odd = Display {
            w: 100,
            h: 100,
            scale: 0,
            ..monitor()
        };
        assert_eq!(odd.logical_size(), (100, 100));
    }

    #[test]
    fn frame_consistency_counts_stride_times_height() {
        let f = Frame {
            w: 2,
            h: 2,
            stride: 8,
            format: PixelFormat::Bgra8,
            pixels: vec![0; 16],
            capture_ms: 1,
            display_id: 1,
        };
        assert!(f.is_consistent());
        let short = Frame {
            pixels: vec![0; 15],
            ..f
        };
        assert!(!short.is_consistent());
    }

    #[test]
    fn codes_are_stable() {
        assert_eq!(PixelFormat::Bgra8.bytes_per_pixel(), 4);
        assert_eq!(ClipFormat::Text.code(), 0);
        assert_eq!(ClipFormat::Rtf.code(), 1);
        assert_eq!(ClipFormat::Html.code(), 2);
        assert_eq!(ClipFormat::Png.code(), 3);
        assert_eq!(ClipFormat::Dib.code(), 4);
        assert_eq!(ClipFormat::Files.code(), 5);
        assert_eq!(ShotFormat::Png.code(), 0);
        assert_eq!(ShotFormat::Jpeg.code(), 1);
        assert_eq!(ShotFormat::Png.ext(), "png");
        assert_eq!(ShotFormat::Jpeg.ext(), "jpg");
    }

    #[test]
    fn injected_all_applied_only_when_nothing_dropped() {
        assert!(Injected { applied: 3, dropped: 0 }.all_applied());
        assert!(!Injected { applied: 2, dropped: 1 }.all_applied());
    }

    #[test]
    fn watch_handle_runs_stop_once() {
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let f2 = flag.clone();
        let h = WatchHandle::new(move || {
            f2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        });
        drop(h);
        assert_eq!(flag.load(std::sync::atomic::Ordering::SeqCst), 1);

        let g = flag.clone();
        let h = WatchHandle::new(move || {
            g.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        });
        h.stop();
        assert_eq!(flag.load(std::sync::atomic::Ordering::SeqCst), 2);
    }
}

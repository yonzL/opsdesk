//! 远程会话窗口（S4 骨架）：工具条 + 画面区 + HUD + 单例/≤4 限制。
//!
//! 本轮范围（协议未接，先把交互与策略立住）：
//! - 工具条：单屏/所有屏、适应窗口/实际大小、文本剪贴板、Ctrl+Alt+Del、截图、断开；
//! - HUD：分辨率 / 帧率 / 码率 / RTT（未连接时显示 `—`，接上后由协议填真值）；
//! - **单例 + ≤4**：同一台主机再点「远程控制」只把已有窗口提到前台，不重复开；
//!   最多 4 个会话窗口（决策：单机运维不需要更多）。
//!
//! 权限提醒：能不能操作由**服务端**按公钥绑定的角色决定；
//! 监视公钥的会话里，控制类按钮会置灰并给出说明，但真正的拦截在服务端。

use std::sync::Mutex;

use gpui_component::ActiveTheme as _;
use gpui_component::button::ButtonVariants as _;
use gpui_kit::{
    AnyWindowHandle, App, Context, IntoElement, Render, Window, WindowHandle, WindowOptions, div,
    prelude::*,
};

use crate::state::perm::Intent;

/// 最多同时开几个会话窗口。
pub const MAX_SESSIONS: usize = 4;

/// 全局登记：目标 → 窗口句柄（用于单例与数量限制）。
static SESSIONS: Mutex<Vec<(String, AnyWindowHandle)>> = Mutex::new(Vec::new());

/// 屏幕显示方式：只显示一块屏 / 所有屏拼在一起。
///
/// 默认是**单屏**：多显示器机器上 `All` 是按各屏包围盒抓的，而包围盒只能走 GDI
/// （`d.id == 0` 没有对应的 DXGI 输出），实测 3072×768 的包围盒一次 88–101 ms，
/// 三屏时整链掉到 1–10 fps，画面基本不可用。单屏走 DXGI，2–4 ms。
/// 需要同时看多屏时在工具条上切「所有屏」，那是 V2 的事（多路流）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Monitors {
    Single,
    All,
}

impl Monitors {
    pub fn label(self) -> &'static str {
        match self {
            Monitors::Single => "单屏",
            Monitors::All => "所有屏",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Monitors::Single => Monitors::All,
            Monitors::All => Monitors::Single,
        }
    }
}

/// 首连/指纹变化时用户的选择。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrustDecision {
    /// 先只建链读指纹，交给用户决定（面板里的三按钮）
    Ask,
    /// 接受并写进 known_hosts
    Accept,
    /// 只连这一次，不写信任库
    Once,
}

/// `Probe` 两段式的产出。
pub enum ProbeOutcome {
    Connected(opsdesk_client::Link, String),
    /// 首次见过这台机器，等用户确认（带对端证书指纹）
    NeedTrust(String),
    Mismatch { known: String, now: String },
}

/// 缩放方式：适应窗口 / 实际大小。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scale {
    Fit,
    Actual,
}

impl Scale {
    pub fn label(self) -> &'static str {
        match self {
            Scale::Fit => "适应窗口",
            Scale::Actual => "实际大小",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Scale::Fit => Scale::Actual,
            Scale::Actual => Scale::Fit,
        }
    }
}

/// 送进后台线程的一件活。
///
/// 三种来源：`Init` 是 `CodecConfig`（带 SPS/PPS，H.264 解码器要用），
/// `Raw` 是 RAW 帧（BGRA 裸像素），`H264` 是一个 Annex B 访问单元。
enum FrameWork {
    Init {
        width: u32,
        height: u32,
        extradata: Vec<u8>,
    },
    Raw(u32, u32, Vec<u8>, usize),
    H264(Vec<u8>),
}

/// 编码线程交回的结果：文件路径、宽、高、网络字节数。
type EncodedFrame = (std::path::PathBuf, u32, u32, usize);

pub struct SessionWindow {
    /// 目标 `ip:port`
    target: String,
    /// 本次用的密钥名称（空 = 默认密钥）
    key_name: String,
    /// 被控端判定的角色：`Some(true)` 控制、`Some(false)` 监视、`None` 还不知道。
    server_role: Option<bool>,
    /// 被控端自报的发送帧率与编码耗时（`HostStats`）。`None` 表示还没收到。
    host_fps: Option<u16>,
    host_encode_ms: Option<u16>,
    /// 界面意图：控制 / 监视
    intent: Intent,
    /// 默认所有屏（决策 S4：默认所有屏）
    monitors: Monitors,
    /// 本机剪贴板变化监听。上游都不让用户按按钮：系统在内容变化时通知一次，
    /// 这里收到就把本机内容推给被控端。
    clip_watch: Option<crate::infra::clipboard::Watcher>,
    /// 上一次"同步过"的剪贴板内容哈希（推出去的或写进来的）。写进来那一次也会
    /// 触发本机通知，必须靠它认出来并忽略，否则两端来回弹。
    last_clip_hash: Option<u64>,
    /// 默认适应窗口
    scale: Scale,
    /// 已连接？（协议未接时恒为 false）
    connected: bool,
    /// 服务端判定的角色（None = 还没连上）
    control: Option<bool>,
    /// 握手 RTT（毫秒）
    rtt_ms: Option<u128>,
    /// 首次连接等待人工确认时的对端证书指纹（`Some` = 画面区显示确认面板）
    pending_trust: Option<String>,
    /// 指纹已变化：`(记录的, 现在的)`，`Some` = 画面区显示红色告警且不给继续按钮
    cert_mismatch: Option<(String, String)>,
    /// Ping 序号（自增，用来配对 Pong）
    ping_seq: u32,
    /// 上一次发 Ping 的时刻（毫秒）
    ping_sent_ms: u64,
    /// 上一次发 Ping 的 Instant（算 RTT 用）
    ping_at: Option<std::time::Instant>,
    /// 已取到的远端画面（JPEG 落盘路径，交给 img() 渲染）
    frame_path: Option<std::path::PathBuf>,
    /// 上一次真正换 `frame_path` 的时刻（毫秒），用于渲染节流
    last_render_ms: u64,
    /// 远端画面分辨率
    frame_size: Option<(u32, u32)>,
    /// 被控端的编码器是不是硬件实现（`VideoReady.hw`，未知时为 `None`）
    encoder_hw: Option<bool>,
    /// 常开连接（画面、输入、控制消息都走这一条 QUIC 连接）
    conn: std::sync::Arc<std::sync::Mutex<Option<opsdesk_client::Link>>>,
    /// 换算数字只打印一次，避免刷屏。
    mapped_once: bool,
    /// 画面区实际矩形（由 canvas 在绘制时写入，用于把鼠标位置映射到远端像素）
    image_bounds: std::rc::Rc<std::cell::Cell<Option<gpui_kit::Bounds<gpui_kit::Pixels>>>>,
    /// 实测帧率（连取 3 帧估算）
    fps: Option<f64>,
    /// 实测码率 MB/s
    mbps: Option<f64>,
    /// 统计窗口起点（fps/码率按 1 秒窗口滑动）
    stats_at: Option<std::time::Instant>,
    /// 统计窗口内收到的帧数与字节数
    stats_frames: u32,
    stats_bytes: usize,
    /// 后台编码线程入口（有界 1：只保留最新帧，落后的直接丢）
    frame_tx: Option<std::sync::mpsc::SyncSender<FrameWork>>,
    /// 编码线程发现 H.264 参考链断了就往这里塞一个 ()，UI 线程据此发 `RequestKeyframe`。
    kf_tx: Option<std::sync::mpsc::SyncSender<()>>,
    /// 编码完成回传（路径 + 尺寸 + 网络字节数）
    frame_rx: Option<std::sync::mpsc::Receiver<EncodedFrame>>,
    kf_rx: Option<std::sync::mpsc::Receiver<()>>,
    /// 连续推流任务（每 250ms 取一帧）
    stream_tick: Option<gpui_kit::Task<()>>,
    /// 已发送的输入事件数（只用于前几次记日志，验证界面接线是否生效）
    sent_events: u32,
    /// 低层钩子是否已启动
    hook_started: bool,
    /// 画面区屏幕矩形的同步节奏（见 `refresh_frame` 里的说明）
    frame_sync_tick: u32,
    /// 这个会话在输入路由里的 id（钩子只把键盘转给当前活动会话）。
    hook_id: u64,
    /// 钩子事件通道：窗口变活跃时登记给路由，失活时注销。
    hook_tx: Option<std::sync::mpsc::Sender<crate::infra::input_hook::HookEvent>>,
    /// 窗口当前是不是前台（上一帧的值，只在翻转时提交）。
    active: bool,
    /// 上次同步的画面区屏幕矩形 (x, y, w, h)
    frame_rect_seen: (i32, i32, i32, i32),
    /// 窗口 DPI 缩放（逻辑像素 → 物理像素）
    scale_factor: f32,
    /// 布局自检日志只打一次
    logged_layout: bool,
    /// 输入专用连接已取消：`Link` 内部按平面分路，输入走 input 平面，
    /// 与画面互不阻塞（旧的第二条 TCP 连接是为绕开串帧才存在的）。
    /// 目标地址与私钥（重连用）
    addr: String,
    key_path: std::path::PathBuf,
    status: String,
}

/// 本进程最大的可见顶层窗口的屏幕矩形（窗口移动/缩放后要重算）。
///
/// 为什么需要：钩子要给"屏幕坐标 → 画面区坐标"定位，而画面区在窗口内的位置
/// 只有 canvas 知道（窗口内坐标），窗口在屏幕上的原点得由 Win32 提供。
/// 注意：这里在**普通线程**调用，不在低层钩子回调里（回调里做 EnumWindows 会让钩子线程退出）。
#[cfg(windows)]
fn our_window_rect_on_screen() -> Option<(i32, i32, i32, i32)> {
    use windows::Win32::Foundation::{HWND, LPARAM, RECT, TRUE};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClientRect, GetWindowThreadProcessId, IsWindowVisible,
    };

    unsafe extern "system" fn pick(h: HWND, data: LPARAM) -> windows::core::BOOL {
        unsafe {
            let out = &mut *(data.0 as *mut Option<(HWND, i32)>);
            if !IsWindowVisible(h).as_bool() {
                return TRUE;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, Some(&mut pid));
            if pid != std::process::id() {
                return TRUE;
            }
            let mut r = RECT::default();
            if GetClientRect(h, &mut r).is_err() {
                return TRUE;
            }
            let area = (r.right - r.left) * (r.bottom - r.top);
            if area > 100 * 100 && out.map(|(_, a)| area > a).unwrap_or(true) {
                *out = Some((h, area));
            }
        }
        TRUE
    }

    let mut best: Option<(HWND, i32)> = None;
    unsafe {
        let _ = EnumWindows(Some(pick), LPARAM(&mut best as *mut _ as isize));
    }
    let (hwnd, _) = best?;
    let mut r = RECT::default();
    let mut origin = windows::Win32::Foundation::POINT { x: 0, y: 0 };
    unsafe {
        GetClientRect(hwnd, &mut r).ok()?;
        let _ = windows::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut origin);
    }
    Some((origin.x, origin.y, r.right - r.left, r.bottom - r.top))
}

#[cfg(not(windows))]
fn our_window_rect_on_screen() -> Option<(i32, i32, i32, i32)> {
    None
}

/// 当前时间（Unix 毫秒）。TOFU 记录用。
/// 画面刷新节流（毫秒）。
///
/// `img()` 每换一次路径都要重新解码一张整屏 JPEG；远端 20 fps 时如果每帧都换，
/// UI 线程会把时间全花在解码上，实测结果是画面区一直是黑的（帧在流、就是不上屏）。
/// 12 fps 左右对人眼已经连续，先按这个节流。
const FRAME_RENDER_INTERVAL_MS: u64 = 40;

fn now_ms() -> u64 {    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 当前时间（Unix 微秒）。输入批次的 `ts_us` 用。
fn now_us() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0)
}

/// 内容哈希：只用于"这份剪贴板我同步过没有"，不需要抗碰撞。
fn hash64(bytes: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

/// 会话的输入路由 id：只在进程内区分“键盘该转给哪个会话窗”。
fn next_hook_id() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl Drop for SessionWindow {
    fn drop(&mut self) {
        // 关窗后不能再把这个会话当成“活动”：否则键盘会继续往已关闭的通道里发。
        crate::infra::input_hook::clear_active(self.hook_id);
    }
}

impl SessionWindow {
    /// 新建会话窗的初始状态（不需要 `Window`/`Cx`，默认值可以单测）。
    ///
    /// 默认抓“所有屏拼接”（决策 S4）。代价：多屏机上这个包围盒对不上任何 DXGI
    /// 输出，只能走 GDI（三屏实测 88–101 ms/帧，整条链 1–10 fps）；要多屏流畅就在
    /// 工具条切“单屏”。单屏主机上两者等价。
    fn initial(
        target: String,
        key_name: String,
        key_path: std::path::PathBuf,
        intent: Intent,
    ) -> Self {
        Self {
            target: target.clone(),
            key_name,
            intent,
            monitors: Monitors::All,
            scale: Scale::Fit,
            connected: false,
            control: None,
            rtt_ms: None,
            pending_trust: None,
            cert_mismatch: None,
            ping_seq: 0,
            ping_sent_ms: 0,
            ping_at: None,
            frame_path: None,
            last_render_ms: 0,
            frame_size: None,
            encoder_hw: None,
            server_role: None,
            host_fps: None,
            host_encode_ms: None,
            clip_watch: None,
            last_clip_hash: None,
            conn: std::sync::Arc::new(std::sync::Mutex::new(None)),
            image_bounds: std::rc::Rc::new(std::cell::Cell::new(None)),
            mapped_once: false,
            fps: None,
            stats_at: None,
            stats_frames: 0,
            stats_bytes: 0,
            frame_tx: None,
            kf_tx: None,
            frame_rx: None,
            kf_rx: None,
            mbps: None,
            stream_tick: None,
            sent_events: 0,
            hook_started: false,
            frame_sync_tick: 0,
            hook_id: next_hook_id(),
            hook_tx: None,
            active: false,
            frame_rect_seen: (0, 0, 0, 0),
            scale_factor: 1.0,
            logged_layout: false,
            addr: target,
            key_path,
            status: "正在连接…".into(),
        }
    }

    pub fn new(
        target: String,
        key_name: String,
        key_path: std::path::PathBuf,
        intent: Intent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut me = Self::initial(target, key_name, key_path, intent);
        let target_deferred = me.addr.clone();
        let key_deferred = me.key_path.clone();
        // 不能在 `new()` 里直接 spawn：此刻 entity 还没挂到窗口上，
        // 后台任务回来时 `update_in` 找不到 entity，整个 probe 会被静默丢掉
        // （现象就是会话窗停在"等待被控端画面"且日志里一条 probe 记录都没有）。
        // 用 defer_in 等第一次窗口上下文就绪之后再发起。
        cx.defer_in(window, move |me: &mut Self, w, cx| {
            let sel = me.monitor_selector();
            me.start_probe(target_deferred, key_deferred, sel, TrustDecision::Ask, w, cx);
        });
        me
    }

    /// 后台连一次：Probe 探证书指纹 → TOFU 核对 → 开会话。
    ///
    /// 两段式的原因：证书指纹要在**握手之前**拿到，而"要不要信任这台机器"
    /// 这个决定必须由用户（UI 线程）做。现在先自动信任首次见到的机器并落盘，
    /// 确认框随后补（判据 M5-5 的"首次连接确认"）。
    /// 首连面板里的按钮：拿窗口里记着的 target/key/指纹重开一次 probe。
    fn apply_pending_trust(
        &mut self,
        decision: TrustDecision,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = self.addr.clone();
        let key_path = self.key_path.clone();
        let sel = self.monitor_selector();
        let fp = self.pending_trust.clone().unwrap_or_default();
        if decision == TrustDecision::Accept {
            let tofu = crate::infra::book_io::book_json_path().with_file_name("known_hosts.json");
            match opsdesk_client::KnownHosts::load(&tofu) {
                Ok(mut hosts) => {
                    if let Err(e) = hosts.remember(&target, &fp, now_ms()) {
                        self.status = format!("写入信任库失败：{e}");
                        cx.notify();
                        return;
                    }
                }
                Err(e) => {
                    self.status = format!("信任库读取失败：{e}");
                    cx.notify();
                    return;
                }
            }
        }
        self.connect_with_trust(target, key_path, sel, decision, window, cx);
    }


    /// 带着用户的选择重开一次 probe。首连面板与"连接一次"共用。
    fn connect_with_trust(
        &mut self,
        target: String,
        key_path: std::path::PathBuf,
        sel: u8,
        decision: TrustDecision,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pending_trust = None;
        self.cert_mismatch = None;
        self.status = "正在连接…".into();
        cx.notify();
        self.start_probe(target, key_path, sel, decision, window, cx);
    }

    fn start_probe(
        &mut self,
        target: String,
        key_path: std::path::PathBuf,
        monitor_sel: u8,
        decision: TrustDecision,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let conn_slot = self.conn.clone();
        let tofu = crate::infra::book_io::book_json_path().with_file_name("known_hosts.json");
        cx.spawn_in(window, async move |this, cx| {
            let outcome: Result<ProbeOutcome, String> = cx
                .background_spawn(async move {
                    let addr: std::net::SocketAddr =
                        target.parse().map_err(|e| format!("地址无效（{target}）：{e}"))?;
                    let key = opsdesk_identity::KeyPair::load(&key_path)
                        .map_err(|e| format!("读私钥失败（{}）：{e}", key_path.display()))?;
                    let mut opts = opsdesk_client::LinkOptions::new(addr);
                    opts.video.display = monitor_sel;

                    // 第一步只建 QUIC、读出对端证书指纹，不开始会话——
                    // 连接线程里问不了"要不要信任"，UI 线程里等不了握手，
                    // 所以必须分成"先看一眼"和"真连"两段。
                    let probe = opsdesk_client::Probe::open(
                        &opts,
                        std::time::Duration::from_secs(5),
                    )
                    .map_err(|e| format!("{e}"))?;
                    let cert_fp = probe.cert_fp.clone();

                    let mut hosts = opsdesk_client::KnownHosts::load(&tofu)
                        .map_err(|e| format!("信任库读取失败：{e}"))?;
                    match hosts.check(&target, &cert_fp) {
                        opsdesk_client::Trust::Mismatch { known } => {
                            // 不给"继续"按钮：指纹变了只有人工删记录一条路。
                            return Ok(ProbeOutcome::Mismatch { known, now: cert_fp });
                        }
                        opsdesk_client::Trust::FirstSeen => match decision {
                            TrustDecision::Ask => {
                                // 丢掉这次 probe，等用户在三按钮里选。
                                return Ok(ProbeOutcome::NeedTrust(cert_fp));
                            }
                            TrustDecision::Accept => {
                                hosts.remember(&target, &cert_fp, now_ms()).map_err(|e| {
                                    format!("写入信任库失败：{e}")
                                })?;
                                tracing::info!(%target, %cert_fp, "首次连接，已记住指纹");
                            }
                            TrustDecision::Once => {
                                tracing::info!(%target, %cert_fp, "首次连接，仅此一次");
                            }
                        },
                        opsdesk_client::Trust::Trusted => {
                            hosts.touch(&target, now_ms());
                        }
                    }

                    let link = probe.start(&opts, key).map_err(|e| format!("{e}"))?;
                    Ok(ProbeOutcome::Connected(link, cert_fp))
                })
                .await;
            let r = this.update_in(cx, |v: &mut Self, _w, cx| {
                match outcome {
                    Ok(ProbeOutcome::Connected(link, cert_fp)) => {
                        tracing::info!(%cert_fp, "会话链路已建立");
                        if let Ok(mut slot) = conn_slot.lock() {
                            *slot = Some(link);
                        }
                        v.pending_trust = None;
                        v.cert_mismatch = None;
                        v.connected = true;
                        v.status = "已连接".to_string();
                        v.start_streaming(cx);
                        v.ensure_input_conn();
                    }
                    Ok(ProbeOutcome::NeedTrust(cert_fp)) => {
                        tracing::info!(%cert_fp, "首次连接：等待人工确认指纹");
                        v.pending_trust = Some(cert_fp);
                        v.connected = false;
                        v.status = "首次连接：请确认主机指纹".to_string();
                    }
                    Ok(ProbeOutcome::Mismatch { known, now }) => {
                        tracing::warn!(%known, %now, "主机指纹已变化，拒绝连接");
                        v.cert_mismatch = Some((known, now));
                        v.pending_trust = None;
                        v.connected = false;
                        v.status = "主机指纹已变化，已拒绝连接".to_string();
                    }
                    Err(e) => {
                        v.connected = false;
                        v.status = format!("连接失败：{e}");
                    }
                }
                cx.notify();
            });
            if r.is_err() {
                tracing::warn!("会话窗已关闭，连接结果被丢弃");
            }
        })
        .detach();
    }

    /// 把本机剪贴板文本写到被控端（监视会话不发送）。
    ///
    /// 剪贴板要走 `ClipOffer → ClipAccept → 分块` 三步，等 host 侧补齐后接；
    /// 现在先明确告诉用户没接，而不是假装成功。
    /// 向被控端要一份剪贴板（协议 §9 的 `ClipPull`）。
    ///
    /// 拉回来之后由 `Link` 在后台线程里走完 `ClipOffer`/`ClipAccept`/`ClipData`，
    /// UI 只在 `LinkEvent::Clipboard` 到达时把字节写进本机剪贴板。
    /// 连上之后起剪贴板监听。只起一次；已经在跑就不重复起。
    fn start_clip_watch(&mut self) {
        if self.clip_watch.is_none() {
            let watch = crate::infra::clipboard::Watcher::start();
            // watcher 起点是"不活跃"；创建时窗口可能已经在前台（会话窗通常是
            // 前台建起来的），那就直接登记，不然要等一次失焦→回焦才会开始推送。
            if let Some(watch) = &watch {
                watch.set_active(self.active);
            }
            self.clip_watch = watch;
        }
    }

    /// 本机剪贴板变了就推给被控端。上行只支持文本（图片/文件的格式编号两端还没对齐）。
    ///
    /// 只有**前台**的会话窗才推：多个会话同时开着时，失焦的那个不该把本机
    /// 剪贴板继续往它的被控端灌（密码管理器里的内容就是这么无提示过线的）。
    fn sync_local_clipboard(&mut self) -> bool {
        if !self.active {
            return false;
        }
        let Some(w) = self.clip_watch.as_ref() else {
            return false;
        };
        if !w.changed() {
            return false;
        }
        if !self.can_control() {
            return false;
        }
        let Ok(text) = crate::infra::clipboard::get_text() else {
            return false;
        };
        if text.is_empty() {
            return false;
        }
        let h = hash64(text.as_bytes());
        if self.last_clip_hash == Some(h) {
            return false;
        }
        self.last_clip_hash = Some(h);
        self.push_clipboard();
        true
    }

    /// 把本机剪贴板里的文本推给被控端（上行）。
    ///
    /// 只推文本：图片/文件的格式编号在两端还没有对齐的约定，先不碰。
    fn push_clipboard(&mut self) {
        if !self.can_control() {
            self.status = "监视会话不允许写被控端剪贴板".into();
            return;
        }
        let text = match crate::infra::clipboard::get_text() {
            Ok(t) if !t.is_empty() => t,
            Ok(_) => {
                self.status = "本机剪贴板没有文本内容".into();
                return;
            }
            Err(e) => {
                self.status = format!("读不到本机剪贴板：{e}");
                return;
            }
        };
        let bytes = text.into_bytes();
        let len = bytes.len();
        let sent = self.send_command(opsdesk_client::LinkCommand::Clipboard {
            format: 0,
            bytes,
        });
        self.status = if sent {
            format!("正在推送本机剪贴板（{len} 字节）")
        } else {
            "推送失败：链路已断".into()
        };
    }

    fn send_cad_remote(&mut self) {
        if !self.can_control() {
            self.status = "监视会话不允许发送组合键".into();
            return;
        }
        let display = self.monitor_selector();
        let msg = opsdesk_client::ControlMessage::SendCad(opsdesk_client::SendCad { display });
        self.status = match self.send_control(msg) {
            true => "已请求 Ctrl+Alt+Del".into(),
            false => "发送失败：未连接".into(),
        };
    }

    /// 让被控端截图（存到它自己的 inbox）。
    fn screenshot_remote(&mut self) {
        let display = self.monitor_selector();
        let msg = opsdesk_client::ControlMessage::Screenshot(opsdesk_client::Screenshot {
            display,
            format: 1, // 1 = JPEG（协议 §12）
        });
        self.status = match self.send_control(msg) {
            true => "已请求被控端截图".into(),
            false => "发送失败：未连接".into(),
        };
    }

    /// 往链路塞一条任意命令；返回是否投递成功。
    fn send_command(&self, cmd: opsdesk_client::LinkCommand) -> bool {
        let Ok(guard) = self.conn.lock() else {
            return false;
        };
        let Some(link) = guard.as_ref() else {
            return false;
        };
        link.send(cmd)
    }
    /// 往链路塞一条控制消息；返回是否投递成功。
    fn send_control(&self, msg: opsdesk_client::ControlMessage) -> bool {
        let Ok(guard) = self.conn.lock() else {
            return false;
        };
        let Some(link) = guard.as_ref() else {
            return false;
        };
        link.send(opsdesk_client::LinkCommand::Control(msg))
    }
    /// 启动低层钩子（只装一次）。gpui 的鼠标事件在画面区不触发，
    /// 所以走 WH_MOUSE_LL / WH_KEYBOARD_LL —— 见 infra/input_hook.rs 顶部说明。
    ///
    /// 输入不再另开连接：`Link` 内部按平面分路，input 平面与画面互不阻塞。
    fn ensure_input_conn(&mut self) {
        if self.hook_started {
            return;
        }
        self.hook_started = true;

        // 装低层钩子（OnceLock + 无界 channel + 回调内换算），
        // 再用一个 drain 线程把 HookEvent 转成协议的 InputBatch 发走。
        let (tx, rx) = std::sync::mpsc::channel();
        match crate::infra::input_hook::install() {
            Ok(()) => {
                // 鼠标只走 gpui 事件（窗口内坐标，一层换算）；钩子只留键盘。
                crate::infra::input_hook::disable_mouse();
                tracing::info!("会话：输入钩子已安装（鼠标走窗口事件）");
                // 正在前台就把自己登记为活动会话；否则等 render 里翻转时再登记。
                // 会话窗通常一建就在前台：`sync_active_session` 的翻转早于
                // `hook_tx` 建成，所以这里必须补一次登记，否则键盘事件无人接收。
                if self.active {
                    crate::infra::input_hook::set_active(self.hook_id, tx.clone());
                }
                self.hook_tx = Some(tx);
            }
            Err(e) => tracing::warn!(error = %e, "输入钩子安装失败"),
        }
        let slot = self.conn.clone();
        std::thread::Builder::new()
            .name("opsdesk-input-drain".into())
            .spawn(move || {
                let mut seq: u32 = 0;
                while let Ok(ev) = rx.recv() {
                    let event = match ev {
                        crate::infra::input_hook::HookEvent::Move { x, y } => {
                            opsdesk_client::InputEvent::Move { x, y }
                        }
                        crate::infra::input_hook::HookEvent::Button { x, y, button, down } => {
                            opsdesk_client::InputEvent::Button {
                                // 钩子给 1=左 2=右；协议是 0=左 1=右
                                button: button.saturating_sub(1) as u8,
                                down,
                                x,
                                y,
                            }
                        }
                        crate::infra::input_hook::HookEvent::Key { vk, down } => {
                            opsdesk_client::InputEvent::Key {
                                vk: vk as u16,
                                scan: 0,
                                chr: 0,
                                mods: 0,
                                down,
                            }
                        }
                    };
                    let batch = opsdesk_client::InputBatch {
                        seq,
                        ts_us: now_us(),
                        monitor: 0,
                        events: vec![event],
                    };
                    seq = seq.wrapping_add(1);
                    if let Ok(g) = slot.lock() {
                        if let Some(link) = g.as_ref() {
                            let _ = link.send(opsdesk_client::LinkCommand::Input(batch));
                        }
                    }
                }
            })
            .ok();
    }
    /// 窗口激活状态变了就更新输入与剪贴板路由。
    ///
    /// 只在翻转时动：`is_window_active()` 每帧都读，但锁与登记只做一次。
    fn sync_active_session(&mut self, window: &Window) {
        let active = window.is_window_active();
        if active == self.active {
            return;
        }
        self.active = active;
        if let Some(tx) = &self.hook_tx {
            if active {
                crate::infra::input_hook::set_active(self.hook_id, tx.clone());
            } else {
                crate::infra::input_hook::clear_active(self.hook_id);
            }
        }
        if let Some(watch) = &self.clip_watch {
            watch.set_active(active);
        }
    }

    /// 把窗口内坐标映射成远端像素（等价于 LDesk 的 `CanvasCoords` 换算）。
    ///
    /// 依据：画面按 `ObjectFit::Contain` 绘制在画面区矩形里，
    /// 所以先等比缩放、再在矩形内居中，扣掉 letterbox。
    /// `rect` = 画面区在窗口内的矩形（由 canvas 在绘制时记录），
    /// `remote` = 远端分辨率。
    fn map_to_remote(
        pos: gpui_kit::Point<gpui_kit::Pixels>,
        rect: gpui_kit::Bounds<gpui_kit::Pixels>,
        remote: (u32, u32),
    ) -> Option<(i32, i32)> {
        let (rw, rh) = remote;
        if rw == 0 || rh == 0 {
            return None;
        }
        let pw = rect.size.width.as_f32();
        let ph = rect.size.height.as_f32();
        if pw <= 4.0 || ph <= 4.0 {
            return None;
        }
        let scale = (pw / rw as f32).min(ph / rh as f32);
        if scale <= 0.0 {
            return None;
        }
        let draw_w = rw as f32 * scale;
        let draw_h = rh as f32 * scale;
        let off_x = rect.origin.x.as_f32() + (pw - draw_w) / 2.0;
        let off_y = rect.origin.y.as_f32() + (ph - draw_h) / 2.0;
        let lx = pos.x.as_f32() - off_x;
        let ly = pos.y.as_f32() - off_y;
        if lx < 0.0 || ly < 0.0 || lx > draw_w || ly > draw_h {
            return None; // letterbox 或画面区外
        }
        let rx = (lx / scale).clamp(0.0, rw as f32 - 1.0) as i32;
        let ry = (ly / scale).clamp(0.0, rh as f32 - 1.0) as i32;
        Some((rx, ry))
    }
    /// 切屏：把当前选中的屏用一条新的 `VideoConfig` 发给被控端。
    ///
    /// 被控端收到第二条 `VideoConfig` 会替换推流会话（`start_video`），所以这是
    /// 热切换，不用断开重连。发不出去（还没连上）就只记状态，重连时按选择建会话。
    fn request_display(&mut self) {
        let cfg = opsdesk_client::VideoConfig {
            active: true,
            display: self.monitor_selector(),
            codec_pref: vec![0, 5],
            max_fps: 60,
            max_kbps: 8000,
            ..Default::default()
        };
        if self.send_control(opsdesk_client::ControlMessage::VideoConfig(cfg)) {
            self.status = format!("已切到{}", self.monitors.label());
        } else {
            self.status = format!("切到{}（重连后生效）", self.monitors.label());
        }
    }

    /// 协议里的显示器选择：0 = 所有屏拼接，1 = 单屏（第一台）。
    fn monitor_selector(&self) -> u8 {
        match self.monitors {
            Monitors::All => 0,
            Monitors::Single => 1,
        }
    }

    /// 事件泵：链路把帧和控制消息推进队列，这里每 16 ms 取干一次。
    ///
    /// 编码（BGRA→JPEG）不在 UI 线程做：1080p 一帧 7.4 MB，拷一次加编码要
    /// 30–60 ms，放在这里会把界面拖到个位数帧率。改成有界 1 的队列：
    /// 编码跟不上就丢帧，永远只处理最新一帧。
    fn start_streaming(&mut self, cx: &mut Context<Self>) {
        if self.stream_tick.is_some() {
            return;
        }
        let (raw_tx, raw_rx) = std::sync::mpsc::sync_channel::<FrameWork>(1);
        let (done_tx, done_rx) = std::sync::mpsc::channel::<EncodedFrame>();
        // 参考链断裂信号：编码线程 -> UI 线程 -> `RequestKeyframe`
        let (kf_tx, kf_rx) = std::sync::mpsc::sync_channel::<()>(1);
        let kf_tx_thread = kf_tx.clone();
        std::thread::Builder::new()
            .name("opsdesk-encoder".into())
            .spawn(move || {
                let mut decoder: Option<opsdesk_media::ffmpeg_decode::FfmpegDecoder> = None;
                // 重建解码器要用：`find_ffmpeg()` 只在 Init 里查一次，别每帧查。
                let mut ffmpeg_exe: Option<std::path::PathBuf> = None;
                // 解码器失效时要知道输出多大，重建时用（Init 里的期望尺寸）。
                let mut out_size: Option<(u32, u32)> = None;
                // 连续解不出图的帧数：到 3 就请被控端补 IDR。
                let mut fail_streak: u32 = 0;
                while let Ok(work) = raw_rx.recv() {
                    let (w, h, rgba, net_bytes) = match work {
                        FrameWork::Init {
                            width,
                            height,
                            extradata,
                        } => {
                            // 解码走 ffmpeg 子进程（见 crates/opsdesk-media/src/ffmpeg_decode.rs）。
                            // 不用 MFT：本机那个 decoder 不 DRAIN 就不出帧、DRAIN 后又只吐首帧。
                            let _ = &extradata;
                            let exe = opsdesk_media::ffmpeg_decode::find_ffmpeg();
                            ffmpeg_exe = exe.clone();
                            out_size = Some((width, height));
                            match exe {
                                Some(exe) => match opsdesk_media::ffmpeg_decode::FfmpegDecoder::new(
                                    &exe, width, height,
                                ) {
                                    Ok(d) => {
                                        tracing::info!(
                                            "H.264 解码走 ffmpeg：{} 输出 {}x{}",
                                            exe.display(),
                                            width,
                                            height
                                        );
                                        decoder = Some(d);
                                    }
                                    Err(e) => tracing::warn!("ffmpeg 解码器建立失败：{e}"),
                                },
                                None => tracing::warn!(
                                    "找不到 ffmpeg.exe：H.264 画面不可用（设 OPSDESK_FFMPEG，或把 ffmpeg.exe 放到 exe 同级）"
                                ),
                            }
                            continue;
                        }
                        FrameWork::Raw(w, h, rgba, nb) => (w, h, rgba, nb),
                        FrameWork::H264(au) => {
                            static N: std::sync::atomic::AtomicU64 =
                                std::sync::atomic::AtomicU64::new(0);
                            let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            let Some(dec) = decoder.as_mut() else {
                                if n % 30 == 0 {
                                    tracing::warn!("收到 H.264 帧但解码器未建立（len={}）", au.len());
                                }
                                continue;
                            };
                            // 先取尺寸，再 decode（decode 借 &mut self，返回借用）。
                            let (w, h) = dec.dimensions();
                            let outcome = dec.decode(&au);
                            // 借用到此结束，下面可能要重建解码器。
                            let bgra = match outcome {
                                Ok(Some(f)) => Some(f),
                                Ok(None) => None,
                                Err(e) => {
                                    // 写失败 / 短写 / ffmpeg 退出：这个解码器已废。
                                    // 旧实现把它归到“没新帧”，于是画面永久冻结；
                                    // 现在重建一个，并请一个 IDR 把参考链接上。
                                    tracing::warn!("H.264 解码器失效，重建：{e}");
                                    decoder = None;
                                    if let (Some(exe), Some((iw, ih))) = (&ffmpeg_exe, out_size) {
                                        match opsdesk_media::ffmpeg_decode::FfmpegDecoder::new(
                                            exe, iw, ih,
                                        ) {
                                            Ok(d) => {
                                                tracing::info!("ffmpeg 解码器已重建 {iw}x{ih}");
                                                decoder = Some(d);
                                            }
                                            Err(e2) => {
                                                tracing::warn!("ffmpeg 解码器重建失败：{e2}")
                                            }
                                        }
                                    }
                                    let _ = kf_tx_thread.try_send(());
                                    fail_streak = 0;
                                    None
                                }
                            };
                            let Some(bgra) = bgra else {
                                if n % 30 == 0 {
                                    tracing::debug!("H.264 解码无输出 n={}", n);
                                }
                                // 参考链可能断了：连续 3 帧解不出图就请被控端补一个 IDR。
                                // 只在跨过阈值的那一帧发一次，避免每帧刷请求。
                                fail_streak += 1;
                                if fail_streak == 3 {
                                    let _ = kf_tx_thread.try_send(());
                                }
                                continue;
                            };
                            if fail_streak >= 3 {
                                tracing::info!("H.264 参考链恢复（之前连续 {} 帧无输出）", fail_streak);
                            }
                            fail_streak = 0;
                            if n % 30 == 0 {
                                tracing::info!("H.264 解码 ok n={} au={} out={}x{}", n, au.len(), w, h);
                            }
                            let mut rgba = bgra;
                            // BGRA → RGBA：`image` 只认 RGBA 顺序，偷懒用 swap 而不是再分配一份。
                            for px in rgba.chunks_exact_mut(4) {
                                px.swap(0, 2);
                            }
                            let nb = au.len();
                            (w, h, rgba, nb)
                        }
                    };
                    let Some(img) = image::RgbaImage::from_raw(w, h, rgba) else {
                        continue;
                    };
                    let mut jpg = Vec::with_capacity(512 * 1024);
                    let ok = image::DynamicImage::ImageRgba8(img)
                        .write_to(
                            &mut std::io::Cursor::new(&mut jpg),
                            image::ImageFormat::Jpeg,
                        )
                        .is_ok();
                    if !ok || jpg.is_empty() {
                        continue;
                    }
                    // 文件名带长度：同路径会命中 img() 的解码缓存
                    let path =
                        std::env::temp_dir().join(format!("opsdesk-frame-{}.jpg", jpg.len()));
                    if std::fs::write(&path, &jpg).is_err() {
                        continue;
                    }
                    if done_tx.send((path, w, h, net_bytes)).is_err() {
                        break;
                    }
                }
            })
            .ok();
        self.frame_tx = Some(raw_tx);
        self.frame_rx = Some(done_rx);
        self.kf_tx = Some(kf_tx);
        self.kf_rx = Some(kf_rx);
        let this = cx.entity().downgrade();
        self.stream_tick = Some(cx.spawn(async move |_weak, cx| loop {
            // 16 ms 一拍：帧是链路主动推来的，这里只是把队列取干。
            cx.background_executor()
                .timer(std::time::Duration::from_millis(16))
                .await;
            let Ok(()) = this.update(cx, |this: &mut Self, cx| {
                if this.drain_link_events() {
                    cx.notify();
                }
            }) else {
                break;
            };
        }));
    }

    /// 把链路事件取干（单次最多 8 条，避免长帧把 UI 线程占住）。返回画面是否更新。
    fn drain_link_events(&mut self) -> bool {
        // 剪贴板是"事件驱动"的：本机一变就推，不靠按钮。放在这里是因为
        // 会话窗已经有一条 16 ms 的循环在调这个函数，不必再起一条。
        let clip_pushed = self.sync_local_clipboard();

        // 编码线程发现 H.264 参考链断了：请被控端立刻补一个 IDR。
        // 恢复时间从"等下一个 IDR（IDR_INTERVAL=150 ≈ 5 秒）"降到一帧。
        let mut want_keyframe = false;
        if let Some(rx) = &self.kf_rx {
            while rx.try_recv().is_ok() {
                want_keyframe = true;
            }
        }
        if want_keyframe {
            // display 必须与建立会话时的 VideoConfig 一致，
            // 否则被控端回 `RequestKeyframe for inactive display` 并直接断链。
            let msg = opsdesk_client::ControlMessage::RequestKeyframe(
                opsdesk_client::RequestKeyframe { display: self.monitor_selector(), reason: 1 },
            );
            if self.send_control(msg) {
                tracing::info!("参考链断裂，已向被控端请求关键帧");
            }
        }
        let mut changed = false;
        // HUD 要真值：每 2 秒一条 Ping。RTT 以本端 elapsed 为准——`Pong.rtt_ms`
        // 是被控端填的，它只知道"收到 Ping 的时刻"，算不出往返。
        let now = now_ms();
        if self.connected && self.ping_at.is_none() && now.saturating_sub(self.ping_sent_ms) >= 2_000
        {
            self.ping_sent_ms = now;
            self.ping_seq = self.ping_seq.wrapping_add(1);
            let seq = self.ping_seq;
            self.ping_at = Some(std::time::Instant::now());
            self.send_control(opsdesk_client::ControlMessage::Ping(opsdesk_client::Ping {
                seq,
                ts_ms: now,
            }));
        }
        // 先收编码线程的成果：路径换了才需要重绘
        let encoded: Vec<EncodedFrame> = match &self.frame_rx {
            Some(rx) => {
                let mut out = Vec::new();
                while let Ok(item) = rx.try_recv() {
                    out.push(item);
                    if out.len() >= 4 {
                        break;
                    }
                }
                out
            }
            None => Vec::new(),
        };
        for (path, _w, _h, net_bytes) in encoded {
            // 统计按真实帧算，渲染按节流走：
            // `img()` 每次换路径都要重新解码一张 1728×1080 JPEG，20 fps 全换
            // 会把 UI 线程喂满、反而一帧都上不了屏（实测画面全黑）。
            self.account_frame(net_bytes);
            let now = now_ms();
            if now.saturating_sub(self.last_render_ms) >= FRAME_RENDER_INTERVAL_MS {
                self.last_render_ms = now;
                self.frame_path = Some(path);
                self.sync_frame_rect();
                changed = true;
            }
        }
        let events: Vec<opsdesk_client::LinkEvent> = {
            let Ok(guard) = self.conn.lock() else {
                return false;
            };
            let Some(link) = guard.as_ref() else {
                return false;
            };
            let mut out = Vec::new();
            while let Some(ev) = link.try_recv() {
                out.push(ev);
                if out.len() >= 8 {
                    break;
                }
            }
            out
        };
        for ev in events {
            match ev {
                opsdesk_client::LinkEvent::RoleKnown { can_write } => {
                    // 被控端说了算：本地意图是"控制"但它只授权了监视，就得按监视走。
                    self.server_role = Some(can_write);
                    self.status = if can_write {
                        "被控端判定：控制（可操作）".into()
                    } else {
                        "被控端判定：监视（只读，控制类操作已禁用）".into()
                    };
                    changed = true;
                }
                opsdesk_client::LinkEvent::Stats {
                    actual_fps,
                    drop_frames,
                    capture_ms,
                    encode_ms,
                } => {
                    // 被控端自报：它在一秒里发出了多少帧、丢了几个、抓屏与编码各花多久。
                    // HUD 的「帧率」是我们收到的，这两个数不同就说明差在链路或解码。
                    self.host_fps = Some(actual_fps);
                    self.host_encode_ms = Some(encode_ms);
                    let _ = (drop_frames, capture_ms);
                    changed = true;
                }
                opsdesk_client::LinkEvent::Ready {
                    width,
                    height,
                    codec,
                    hw,
                    extradata,
                    ..
                } => {
                    let (w, h) = (width as u32, height as u32);
                    self.encoder_hw = Some(hw);
                    tracing::info!(w, h, codec, extra = extradata.len(), "会话：画面就绪");
                    self.frame_size = Some((w, h));
                    crate::infra::input_hook::set_remote_size(w, h);
                    self.status = format!("已连接 {w}×{h}");
                    // 连上就同步一次：被控端此刻的剪贴板内容，用户不必先点按钮。
                            // H.264 解码器要在后台线程里建：`connect` 已经把 CodecConfig
                    // 吃掉了，extradata 只能从这里带下来。
                    if let Some(tx) = &self.frame_tx {
                        let _ = tx.try_send(FrameWork::Init {
                            width: w,
                            height: h,
                            extradata,
                        });
                    }
                    changed = true;
                }
                opsdesk_client::LinkEvent::Frame { header, payload } => {
                    if self.submit_frame(header.codec_id, &payload) {
                        changed = true;
                    }
                }
                opsdesk_client::LinkEvent::Clipboard { format, bytes } => {
                    // 下行收齐了：把被控端的文本写进本机剪贴板，用户直接 Ctrl+V。
                    // format 0 = UTF-8 文本（协议 §9）；其它格式本期不处理。
                    if format == 0 {
                        match String::from_utf8(bytes) {
                            Ok(text) => {
                                let n = text.chars().count();
                                match crate::infra::clipboard::set_text(&text) {
                                    Ok(()) => {
                                        self.last_clip_hash = Some(hash64(text.as_bytes()));
                                        self.start_clip_watch();
                                        tracing::info!(chars = n, "剪贴板下行：已写入本机剪贴板");
                                        self.status = format!("已同步被控端剪贴板（{n} 字符）");
                                    }
                                    Err(e) => {
                                        tracing::warn!(%e, "剪贴板下行：写本机失败");
                                        self.status = format!("写本机剪贴板失败：{e}");
                                    }
                                }
                            }
                            Err(e) => {
                                tracing::warn!(%e, "剪贴板下行：内容不是 UTF-8 文本");
                                self.status = "被控端剪贴板不是文本，已忽略".to_string();
                            }
                        }
                        changed = true;
                    }
                }
                opsdesk_client::LinkEvent::Control(msg) => {
                    use opsdesk_client::ControlMessage as M;
                    match msg {
                        // 协议里没有"告诉我你是什么角色"的消息（1.0.0 已冻结），
                        // 所以角色靠**越权被拒**反向得知：裁决只在被控端，
                        // 客户端据 PolicyDenied 把自己降成监视态。
                        M::Error(ref e) if e.code == 4 => {
                            tracing::warn!(code = e.code, "会话：被控端判定为监视权限");
                            self.control = Some(false);
                            self.status = "被控端判定：监视（只读）".to_string();
                            changed = true;
                        }
                        M::Error(ref e) => {
                            tracing::warn!(code = e.code, "会话：被控端返回错误");
                            self.status = format!("被控端返回错误（code {}）", e.code);
                            changed = true;
                        }
                        M::DisplayList(ref list) => {
                            tracing::info!(n = list.displays.len(), "会话：显示器列表");
                        }
                        M::CodecConfig(ref cfg) => {
                            // SPS/PPS 只在建会话时来一次；交给后台线程起解码器。
                            tracing::info!(
                                codec = cfg.codec,
                                extra = cfg.extradata.len(),
                                "会话：编解码配置"
                            );
                            if let (Some(tx), Some((w, h))) = (&self.frame_tx, self.frame_size) {
                                let _ = tx.try_send(FrameWork::Init {
                                    width: w,
                                    height: h,
                                    extradata: cfg.extradata.clone(),
                                });
                            }
                            changed = true;
                        }
                        M::DisplayChanged(ref list) => {
                            tracing::info!(n = list.displays.len(), "会话：显示器列表变化");
                        }
                        M::Pong(_) => {
                            if let Some(at) = self.ping_at.take() {
                                self.rtt_ms = Some(at.elapsed().as_millis());
                                changed = true;
                            }
                        }
                        other => tracing::debug!(?other, "会话：控制消息"),
                    }
                }
                opsdesk_client::LinkEvent::Closed { reason } => {
                    tracing::warn!(%reason, "会话：链路关闭");
                    self.connected = false;
                    self.status = format!("已断开：{reason}");
                    if let Ok(mut g) = self.conn.lock() {
                        *g = None;
                    }
                    changed = true;
                }
            }
        }
        if clip_pushed {
            self.status = "已把本机剪贴板推给被控端".into();
            return true;
        }
        changed
    }

    /// 把一帧远端画面落成 JPEG（`img()` 只认文件路径），并返回分辨率。
    ///
    /// 现在只有 RAW（codec 5，BGRA）一条路径：`frame_size` 由 `Ready` 给出，
    /// payload 是裸像素。换成 H.264 后这里改成解码。
    /// 把一帧远端画面交给后台编码线程（`img()` 只认文件路径）。
    ///
    /// 现在只有 RAW（codec 5，BGRA）一条路径：`frame_size` 由 `Ready` 给出，
    /// payload 是裸像素。换成 H.264 后这里改成"投解码任务"。
    /// 队列有界 1：编码跟不上就丢这一帧，不排队。
    fn submit_frame(&mut self, codec: u8, payload: &[u8]) -> bool {
        const CODEC_RAW: u8 = 5;
        const CODEC_H264: u8 = 0;
        let Some(tx) = &self.frame_tx else {
            return false;
        };
        if codec == CODEC_H264 {
            // H.264 不在这里解：解码器要跨帧保持状态，只能活在后台线程里。
            return tx.try_send(FrameWork::H264(payload.to_vec())).is_ok();
        }
        if codec != CODEC_RAW {
            return false;
        }
        let Some((w, h)) = self.frame_size else {
            return false;
        };
        let Some(expect) = (w as usize)
            .checked_mul(h as usize)
            .and_then(|n| n.checked_mul(4))
        else {
            return false;
        };
        if payload.len() < expect {
            return false;
        }
        // BGRA → RGBA（原地两两交换）
        let mut rgba = payload[..expect].to_vec();
        for px in rgba.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
        // 满 = 上一帧还在处理，这一帧直接丢（try_send 返回 Full）
        tx.try_send(FrameWork::Raw(w, h, rgba, payload.len()))
            .is_ok()
    }

    /// 把「画面区在屏幕上的矩形」同步给输入钩子（钩子据此把屏幕坐标换算成远端像素）。
    ///
    /// ⚠️ 不能每帧调 `our_window_rect_on_screen`（内部 EnumWindows，昂贵且会在渲染
    /// 线程嵌套 Win32；实测每帧调用会让窗口几秒内退出）。策略：画面区矩形变化时
    /// 立刻同步，否则每 40 帧补一次，跟上窗口移动。
    fn sync_frame_rect(&mut self) {
        self.frame_sync_tick = self.frame_sync_tick.wrapping_add(1);
        let rect_now = self.image_bounds.get();
        let origin_changed = rect_now
            .map(|r| {
                (r.origin.x.as_f32() as i32, r.origin.y.as_f32() as i32)
                    != (self.frame_rect_seen.0, self.frame_rect_seen.1)
            })
            .unwrap_or(false);
        if self.frame_sync_tick % 40 == 0 {
            let st = crate::infra::input_hook::take_stats();
            if st.calls > 0 || st.sent > 0 {
                tracing::info!(
                    calls = st.calls,
                    sent = st.sent,
                    no_remote = st.no_remote,
                    no_frame = st.no_frame,
                    fg_rejected = st.fg_rejected,
                    geom_rejected = st.geom_rejected,
                    pt_x = st.last_pt_x,
                    pt_y = st.last_pt_y,
                    frame_x = st.last_frame_x,
                    frame_w = st.last_frame_w,
                    rx = st.last_rx,
                    ry = st.last_ry,
                    "钩子统计（40 帧窗口，末次映射的输入/基准/输出）"
                );
            }
        }
        if origin_changed || self.frame_sync_tick % 40 == 0 {
            if let (Some((ox, oy, _cw, _ch)), Some(rect)) = (our_window_rect_on_screen(), rect_now) {
                let fx = ox + rect.origin.x.as_f32() as i32;
                let fy = oy + rect.origin.y.as_f32() as i32;
                let fw = rect.size.width.as_f32() as i32;
                let fh = rect.size.height.as_f32() as i32;
                crate::infra::input_hook::set_frame_rect(fx, fy, fw, fh);
                self.frame_rect_seen = (fx, fy, fw, fh);
            }
        }
    }

    /// 1 秒滑动窗口算帧率与码率。
    fn account_frame(&mut self, bytes: usize) {
        self.stats_frames += 1;
        self.stats_bytes += bytes;
        let now = std::time::Instant::now();
        match self.stats_at {
            None => self.stats_at = Some(now),
            Some(t) => {
                let dt = now.duration_since(t).as_secs_f64();
                if dt >= 1.0 {
                    self.fps = Some(self.stats_frames as f64 / dt);
                    self.mbps = Some((self.stats_bytes as f64 / (1024.0 * 1024.0)) / dt);
                    self.stats_at = Some(now);
                    self.stats_frames = 0;
                    self.stats_bytes = 0;
                }
            }
        }
    }
    fn send_pointer(
        &mut self,
        button: u8,
        down: bool,
        pos: gpui_kit::Point<gpui_kit::Pixels>,
        window: &mut Window,
    ) {
        if !self.can_control() {
            return;
        }
        let Some((rw, rh)) = self.frame_size else {
            return;
        };
        if rw == 0 || rh == 0 {
            return;
        }
        // 按**画面区**的矩形换算，不能用窗口尺寸：窗口上方有工具条与 HUD，
        // 用窗口高度会把每一次点击整体下移几十像素，落点全错（表现为
        // "点了没反应、密码框拿不到焦点"）。矩形由 canvas 在绘制时写进
        // `image_bounds`，拿不到时才退回窗口尺寸。
        let (x, y) = match self.image_bounds.get() {
            Some(b) => {
                let ox = b.origin.x.as_f32();
                let oy = b.origin.y.as_f32();
                let bw = b.size.width.as_f32().max(1.0);
                let bh = b.size.height.as_f32().max(1.0);
                let fx = (pos.x.as_f32() - ox) / bw;
                let fy = (pos.y.as_f32() - oy) / bh;
                // 夹到画面里，不要丢：宁可点偏一点，也别让用户觉得“没反应”。
                // 首次把原始数字打出来，现场就能判断是“没点到画面上”还是“换算错了”。
                if !self.mapped_once {
                    self.mapped_once = true;
                    tracing::info!(
                        px = pos.x.as_f32(),
                        py = pos.y.as_f32(),
                        ox = ox,
                        oy = oy,
                        bw = bw,
                        bh = bh,
                        fx = fx,
                        fy = fy,
                        rw,
                        rh,
                        "会话：鼠标映射（窗口到画面）"
                    );
                }
                (
                    (fx.clamp(0.0, 1.0) * rw as f32).clamp(0.0, rw as f32 - 1.0) as i32,
                    (fy.clamp(0.0, 1.0) * rh as f32).clamp(0.0, rh as f32 - 1.0) as i32,
                )
            }
            None => {
                let win = window.viewport_size();
                let ww = win.width.as_f32().max(1.0);
                let wh = win.height.as_f32().max(1.0);
                (
                    (pos.x.as_f32() * rw as f32 / ww).clamp(0.0, rw as f32 - 1.0) as i32,
                    (pos.y.as_f32() * rh as f32 / wh).clamp(0.0, rh as f32 - 1.0) as i32,
                )
            }
        };

        let event = if button == 255 {
            opsdesk_client::InputEvent::Move { x, y }
        } else {
            opsdesk_client::InputEvent::Button { button, down, x, y }
        };
        let batch = opsdesk_client::InputBatch {
            seq: self.sent_events,
            ts_us: now_us(),
            monitor: self.monitor_selector(),
            events: vec![event],
        };
        if let Ok(guard) = self.conn.lock() {
            if let Some(link) = guard.as_ref() {
                if link.send(opsdesk_client::LinkCommand::Input(batch)) {
                    if self.sent_events < 3 {
                        self.sent_events += 1;
                        tracing::info!(x, y, button, "会话：已发送鼠标事件到被控端");
                    }
                } else {
                    tracing::warn!("发送鼠标事件失败：链路已关闭");
                }
            }
        }
    }
    /// 监视意图下控制类动作不可用（真正的拦截仍在服务端）。
    fn can_control(&self) -> bool {
        // 本地意图说"控制"还不够：被控端可能只授权了监视，它说了才算。
        self.intent == Intent::Control && self.server_role != Some(false)
    }
}

impl Render for SessionWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_active_session(window);
        // gpui 的坐标是**逻辑像素**，低层钩子拿到的是**物理像素**，换算必须带这个比例
        self.scale_factor = window.scale_factor();
        // 布局自检（只打一次）：viewport 与 canvas 记录的矩形放一起，用于核对坐标系
        if !self.logged_layout {
            self.logged_layout = true;
            let vp = window.viewport_size();
            let b = self.image_bounds.get();
            tracing::info!(
                vw = vp.width.as_f32(),
                vh = vp.height.as_f32(),
                scale = self.scale_factor,
                bounds_x = b.map(|r| r.origin.x.as_f32()),
                bounds_y = b.map(|r| r.origin.y.as_f32()),
                bounds_w = b.map(|r| r.size.width.as_f32()),
                bounds_h = b.map(|r| r.size.height.as_f32()),
                "会话：布局自检（viewport 逻辑像素 vs canvas bounds）"
            );
        }
        let faint = cx.theme().muted_foreground;
        let key_label = if self.key_name.is_empty() {
            "（默认密钥）".to_string()
        } else {
            self.key_name.clone()
        };
        let can_ctrl = self.can_control();

        // ── 工具条
        let toolbar = gpui_component::h_flex()
            .w_full()
            .gap_2()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                gpui_component::button::Button::new("monitors")
                    .label(self.monitors.label())
                    .tooltip("切换被控端的屏：所有屏拼接 / 单屏。切完立刻重发 VideoConfig，被控端换流源")
                    .on_click(cx.listener(|this: &mut Self, _e, _w, cx| {
                        this.monitors = this.monitors.next();
                        this.request_display();
                        cx.notify();
                    })),
            )
            .child(
                gpui_component::button::Button::new("scale")
                    .label(self.scale.label())
                    .on_click(cx.listener(|this: &mut Self, _e, _w, cx| {
                        this.scale = this.scale.next();
                        cx.notify();
                    })),
            )
            .child(
                gpui_component::button::Button::new("cad")
                    .label("Ctrl+Alt+Del")
                    .ghost()
                    .tooltip(if can_ctrl {
                        "向被控端发送 Ctrl+Alt+Del"
                    } else {
                        "监视会话不允许发送组合键"
                    })
                    .when(can_ctrl, |b| {
                        b.on_click(cx.listener(|this: &mut Self, _e, _w, cx| {
                            this.send_cad_remote();
                            cx.notify();
                        }))
                    }),
            )
            .child(
                gpui_component::button::Button::new("shot")
                    .label("截图")
                    .ghost()
                    .on_click(cx.listener(|this: &mut Self, _e, _w, cx| {
                        this.screenshot_remote();
                        cx.notify();
                    })),
            )
            .child(div().flex_1())
            .child(
                gpui_component::button::Button::new("close")
                    .label("断开")
                    .ghost()
                    .on_click(cx.listener(|_this: &mut Self, _e, w, _cx| {
                        w.remove_window();
                    })),
            );

        // ── HUD
        let hud = gpui_component::h_flex()
            .w_full()
            .gap_3()
            .px_3()
            .py_1()
            .bg(cx.theme().title_bar)
            .child(div().text_xs().text_color(faint).child(format!("目标 {}", self.target)))
            .child(div().text_xs().text_color(faint).child(format!("密钥 {key_label}")))
            .child(
                div()
                    .text_xs()
                    .text_color(faint)
                    .child(format!("意图 {}", self.intent.label())),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(faint)
                    .child(match self.server_role {
                        // 被控端自己的判定，与本地意图并列显示：两者不一致时
                        // 以被控端为准，用户一眼能看出"我选了控制但只拿到只读"。
                        Some(true) => "服务端判定 控制".to_string(),
                        Some(false) => "服务端判定 监视".to_string(),
                        None => "服务端判定 —".to_string(),
                    }),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(faint)
                    .child(match self.encoder_hw {
                        Some(true) => "编码 硬件".to_string(),
                        Some(false) => "编码 软件".to_string(),
                        None => "编码 —".to_string(),
                    }),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(faint)
                    .child(match self.frame_size {
                        Some((w, h)) => format!("分辨率 {w}x{h}"),
                        None => "分辨率 —".to_string(),
                    }),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(faint)
                    .child(match (self.fps, self.host_fps) {
                        // 收到多少 / 被控端发出多少，一起显示才看得出差在哪。
                        (Some(f), Some(h)) => format!("帧率 {f:.1}/{h} fps"),
                        (Some(f), None) => format!("帧率 {f:.1} fps"),
                        (None, Some(h)) => format!("帧率 —{h} fps"),
                        (None, None) => "帧率 —".to_string(),
                    }),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(faint)
                    .child(match self.mbps {
                        Some(m) => format!("码率 {m:.1} MB/s"),
                        None => "码率 —".to_string(),
                    }),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(faint)
                    .child(match self.rtt_ms {
                        Some(ms) => format!("RTT {ms} ms"),
                        None => "RTT —".to_string(),
                    }),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(if self.connected {
                        cx.theme().success
                    } else {
                        cx.theme().danger
                    })
                    .child(match self.control {
                        Some(true) => "服务端判定：控制",
                        Some(false) => "服务端判定：监视",
                        // 链路已通但还没拿到角色时，别显示"未连接"——那会让
                        // 正在出画面却写着"未连接"的界面自相矛盾。
                        None if self.connected => "已连接",
                        None => "未连接",
                    }),
            );

        gpui_component::v_flex()
            .size_full()
            .min_w_0()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(
                gpui_component::TitleBar::new()
                    .bg(cx.theme().title_bar)
                    .child(format!("远程会话 · {}", self.target)),
            )
            .child(toolbar)
            .child(hud)
            .child(
                // 画面区：未连接时给出明确说明，而不是一块黑
                // 键鼠事件挂在这个容器上（`id` 是 gpui 交互元素的前提）
                div()
                    .id("session-frame")
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .m_3()
                    .rounded_md()
                    .border_1()
                    .border_color(cx.theme().border)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(match self.frame_path.clone() {
                        // 首连确认优先于画面：还没决定要不要信任这台机器时不拉流。
                        _ if self.pending_trust.is_some() => {
                            let fp = self.pending_trust.clone().unwrap_or_default();
                            let target = self.addr.clone();
                            div()
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap_3()
                                .p_6()
                                .child(
                                    div()
                                        .text_color(cx.theme().foreground)
                                        .child("首次连接这台机器，请核对证书指纹"),
                                )
                                .child(
                                    div()
                                        .text_color(faint)
                                        .text_sm()
                                        .child(format!("{target}  {fp}")),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .gap_2()
                                        .child(
                                            gpui_component::button::Button::new("accept-trust")
                                                .label("接受并记住")
                                                .on_click(cx.listener(
                                                    |this: &mut Self, _e, w, cx| {
                                                        this.apply_pending_trust(
                                                            TrustDecision::Accept,
                                                            w,
                                                            cx,
                                                        );
                                                    },
                                                )),
                                        )
                                        .child(
                                            gpui_component::button::Button::new("once-trust")
                                                .label("连接一次")
                                                .on_click(cx.listener(
                                                    |this: &mut Self, _e, w, cx| {
                                                        this.apply_pending_trust(
                                                            TrustDecision::Once,
                                                            w,
                                                            cx,
                                                        );
                                                    },
                                                )),
                                        )
                                        .child(
                                            gpui_component::button::Button::new("cancel-trust")
                                                .label("取消")
                                                .on_click(cx.listener(
                                                    |this: &mut Self, _e, w, _cx| {
                                                        this.pending_trust = None;
                                                        this.status =
                                                            "已取消：未信任这台机器".into();
                                                        w.remove_window();
                                                    },
                                                )),
                                        ),
                                )
                                .into_any_element()
                        }
                        // 指纹变化：红色告警，不给"继续"按钮（只能人工删 known_hosts 记录）
                        _ if self.cert_mismatch.is_some() => {
                            let (known, now) = self
                                .cert_mismatch
                                .clone()
                                .unwrap_or((String::new(), String::new()));
                            div()
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap_2()
                                .p_6()
                                .child(
                                    div()
                                        .text_color(cx.theme().foreground)
                                        .font_weight(gpui_kit::FontWeight::BOLD)
                                        .child("主机指纹已变化，连接被拒绝"),
                                )
                                .child(
                                    div()
                                        .text_color(faint)
                                        .text_sm()
                                        .child(format!("记录的是 {known}")),
                                )
                                .child(
                                    div()
                                        .text_color(faint)
                                        .text_sm()
                                        .child(format!("现在拿到的是 {now}")),
                                )
                                .child(
                                    div().text_color(faint).text_sm().child(
                                        "确认是重装或换机，点「更新记录」；只想连这一次，点「连接一次」",
                                    ),
                                )
                                .into_any_element()
                        }
                        // 指纹变化：红色告警，不给"继续"按钮（只能人工删 known_hosts 记录）
                        _ if self.cert_mismatch.is_some() => {
                            let (known, now) = self
                                .cert_mismatch
                                .clone()
                                .unwrap_or((String::new(), String::new()));
                            div()
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap_3()
                                .p_6()
                                .child(
                                    div()
                                        .text_color(gpui_kit::red(), )
                                        .child("主机指纹已变化，连接被拒绝"),
                                )
                                .child(
                                    div()
                                        .text_color(faint)
                                        .text_sm()
                                        .child(format!("记录的是 {known}")),
                                )
                                .child(
                                    div()
                                        .text_color(faint)
                                        .text_sm()
                                        .child(format!("现在拿到的是 {now}")),
                                )
                                .child(
                                    div()
                                        .text_color(faint)
                                        .text_sm()
                                        .child("确认是重装或换机，点「更新记录」；只想连这一次，点「连接一次」"),
                                )
                                .into_any_element()
                        }
                        Some(path) => match self.scale {
                            // 实际大小：按远端原始像素铺开，超出部分由容器裁切
                            Scale::Actual => {
                                let (rw, rh) = self.frame_size.unwrap_or((1024, 768));
                                div()
                                    .flex_none()
                                    .w(gpui_kit::px(rw as f32))
                                    .h(gpui_kit::px(rh as f32))
                                    .child(
                                        gpui_kit::img(path)
                                            .object_fit(gpui_kit::ObjectFit::Fill)
                                            .w_full()
                                            .h_full(),
                                    )
                                    .into_any_element()
                            }
                            // 适应窗口：等比缩放到容器内
                            Scale::Fit => gpui_kit::img(path)
                                .object_fit(gpui_kit::ObjectFit::Contain)
                                .w_full()
                                .h_full()
                                .into_any_element(),
                        },
                        None => div()
                            .text_color(faint)
                            .child(if self.connected {
                                "已连接，但抓屏不可用（服务端无桌面会话？）"
                            } else {
                                "等待被控端画面"
                            })
                            .into_any_element(),
                    })
                    .child({
                        // 只记录画面区矩形（给坐标换算用）。
                        // 不再在 prepaint 里注册 window.on_mouse_event：
                        // 那个 API 要求 paint 阶段，debug 构建会 debug_assert_paint 直接崩，
                        // 实测表现为"会话窗口打开后进程退出"。输入统一走低层钩子（与 LDesk 一致）。
                        let slot = self.image_bounds.clone();
                        // 必须显式铺满容器：canvas 元素自身没有尺寸时 bounds 就是 0x0，
                        // 喂给钩子的画面区矩形会是 w=0 h=0，坐标全被拒（实测踩过）。
                        // absolute 相对上面的 relative 容器 → bounds 正好是画面区的窗口内矩形。
                        gpui_kit::canvas(
                            move |bounds, _w, _cx| slot.set(Some(bounds)),
                            |_i, _b, _w, _cx| {},
                        )
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                    })
                    .on_mouse_down(
                        gpui_kit::MouseButton::Left,
                        cx.listener(|this: &mut Self, e: &gpui_kit::MouseDownEvent, w, cx| {
                            this.send_pointer(0, true, e.position, w);
                            cx.notify();
                        }),
                    )
                    .on_mouse_up(
                        gpui_kit::MouseButton::Left,
                        cx.listener(|this: &mut Self, e: &gpui_kit::MouseUpEvent, w, cx| {
                            this.send_pointer(0, false, e.position, w);
                            cx.notify();
                        }),
                    )
                    .on_mouse_move(cx.listener(
                        |this: &mut Self, e: &gpui_kit::MouseMoveEvent, w, _cx| {
                            this.send_pointer(255, true, e.position, w);
                        },
                    )),
            )
            .child(
                div()
                    .px_3()
                    .py_1()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(self.status.clone()),
            )
    }
}

/// 打开（或激活）会话窗口。
///
/// - 同一目标已开过 → 只把已有窗口提到前台，不重复开（单例）；
/// - 已开满 `MAX_SESSIONS` → 拒绝并说明。
pub fn open(
    cx: &mut App,
    target: String,
    key_name: String,
    key_path: std::path::PathBuf,
    intent: Intent,
) -> Result<(), String> {
    {
        let mut list = SESSIONS.lock().map_err(|_| "会话表被污染".to_string())?;
        // 顺手清掉已经关闭的窗口
        let alive = cx.windows();
        list.retain(|(_, h)| alive.iter().any(|w| w.window_id() == h.window_id()));

        if let Some((_, handle)) = list.iter().find(|(t, _)| t == &target) {
            if let Some(h) = handle.downcast::<SessionWindow>() {
                let _ = h.update(cx, |_, window, _| window.activate_window());
                return Ok(());
            }
        }
        if list.len() >= MAX_SESSIONS {
            return Err(format!("最多同时开 {MAX_SESSIONS} 个会话窗口，请先关掉一个"));
        }
    }

    let bounds = gpui_kit::WindowBounds::Windowed(gpui_kit::Bounds::centered(
        None,
        gpui_kit::size(gpui_kit::px(1100.0), gpui_kit::px(740.0)),
        cx,
    ));
    let opts = WindowOptions {
        window_bounds: Some(bounds),
        window_min_size: Some(gpui_kit::size(gpui_kit::px(820.0), gpui_kit::px(560.0))),
        ..gpui_component::TitleBar::window_options()
    };
    let t = target.clone();
    let kp = key_path.clone();
    let opened = gpui_kit::open_window(opts, cx, move |w, cx| {
        cx.new(|cx| SessionWindow::new(t.clone(), key_name.clone(), kp.clone(), intent, w, cx))
    });
    match opened {
        Ok((any, _view)) => {
            if let Ok(mut list) = SESSIONS.lock() {
                list.push((target, any));
            }
            tracing::info!("会话窗口已打开");
            Ok(())
        }
        Err(e) => {
            tracing::error!(error = %format!("{e:#}"), "会话窗口打开失败");
            Err(format!("打开会话窗口失败: {e}"))
        }
    }
}

/// 当前开着的会话窗口数（测试/界面用）。
pub fn session_count(cx: &App) -> usize {
    let alive = cx.windows();
    let Ok(mut list) = SESSIONS.lock() else {
        return 0;
    };
    list.retain(|(_, h)| alive.iter().any(|w| w.window_id() == h.window_id()));
    list.len()
}

/// 供测试清空登记表。
pub fn reset_registry() {
    if let Ok(mut list) = SESSIONS.lock() {
        list.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monitors_and_scale_cycle() {
        assert_eq!(Monitors::All.next(), Monitors::Single);
        assert_eq!(Monitors::Single.next(), Monitors::All);
        assert_eq!(Scale::Fit.next(), Scale::Actual);
        assert_eq!(Scale::Actual.next(), Scale::Fit);
    }

    #[test]
    fn defaults_are_all_monitors_and_fit() {
        // 决策 S4：默认所有屏；缩放默认适应窗口
        let w = SessionWindow::initial(
            "10.0.0.7:21118".into(),
            String::new(),
            std::path::PathBuf::new(),
            Intent::Control,
        );
        assert_eq!(w.monitors, Monitors::All);
        assert_eq!(w.scale, Scale::Fit);
        assert!(w.can_control());
    }

    #[test]
    fn monitor_intent_disables_control_actions() {
        let w = SessionWindow::initial(
            "t".into(),
            "值班密钥".into(),
            std::path::PathBuf::new(),
            Intent::Monitor,
        );
        assert!(!w.can_control(), "监视会话里控制类按钮要置灰");
    }

    #[test]
    fn max_sessions_is_four() {
        assert_eq!(MAX_SESSIONS, 4);
    }
}

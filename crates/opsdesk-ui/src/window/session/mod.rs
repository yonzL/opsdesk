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

pub struct SessionWindow {
    /// 目标 `ip:port`
    target: String,
    /// 本次用的密钥名称（空 = 默认密钥）
    key_name: String,
    /// 界面意图：控制 / 监视
    intent: Intent,
    /// 默认所有屏（决策 S4：默认所有屏）
    monitors: Monitors,
    /// 默认适应窗口
    scale: Scale,
    /// 已连接？（协议未接时恒为 false）
    connected: bool,
    /// 服务端判定的角色（None = 还没连上）
    control: Option<bool>,
    /// 握手 RTT（毫秒）
    rtt_ms: Option<u128>,
    /// 已取到的远端画面（BMP 落盘路径，交给 img() 渲染）
    frame_path: Option<std::path::PathBuf>,
    /// 远端画面分辨率
    frame_size: Option<(u32, u32)>,
    /// 常开连接（输入事件要用；None = 未连上）
    conn: std::sync::Arc<std::sync::Mutex<Option<crate::infra::client::WireClient>>>,
    /// 画面区实际矩形（由 canvas 在绘制时写入，用于把鼠标位置映射到远端像素）
    image_bounds: std::rc::Rc<std::cell::Cell<Option<gpui_kit::Bounds<gpui_kit::Pixels>>>>,
    /// 实测帧率（连取 3 帧估算）
    fps: Option<f64>,
    /// 实测码率 MB/s
    mbps: Option<f64>,
    /// 连续推流任务（每 250ms 取一帧）
    stream_tick: Option<gpui_kit::Task<()>>,
    /// 已发送的输入事件数（只用于前几次记日志，验证界面接线是否生效）
    sent_events: u32,
    /// 低层钩子是否已启动
    hook_started: bool,
    /// 输入专用连接：与取帧走**不同 socket**。
    /// 共用一个 socket 时，UI 每 250ms 的阻塞取帧会和输入事件串帧。
    input_conn: std::sync::Arc<std::sync::Mutex<Option<crate::infra::client::WireClient>>>,
    /// 目标地址与私钥（给输入连接用）
    addr: String,
    key_path: std::path::PathBuf,
    status: String,
}

impl SessionWindow {
    pub fn new(
        target: String,
        key_name: String,
        key_path: std::path::PathBuf,
        intent: Intent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let conn_slot: std::sync::Arc<std::sync::Mutex<Option<crate::infra::client::WireClient>>> =
            std::sync::Arc::new(std::sync::Mutex::new(None));
        let mut me = Self {
            target: target.clone(),
            key_name,
            intent,
            monitors: Monitors::All,
            scale: Scale::Fit,
            connected: false,
            control: None,
            rtt_ms: None,
            frame_path: None,
            frame_size: None,
            conn: std::sync::Arc::new(std::sync::Mutex::new(None)),
            image_bounds: std::rc::Rc::new(std::cell::Cell::new(None)),
            fps: None,
            mbps: None,
            stream_tick: None,
            sent_events: 0,
            hook_started: false,
            input_conn: std::sync::Arc::new(std::sync::Mutex::new(None)),
            addr: target.clone(),
            key_path: key_path.clone(),
            status: "正在连接…".into(),
        };
        let sel = me.monitor_selector();
        me.start_probe(target, key_path, sel, window, cx);
        me
    }

    /// 后台连一次：签名握手 → 记录服务端判定的角色与 RTT → 再 Ping 一次。
    fn start_probe(
        &mut self,
        target: String,
        key_path: std::path::PathBuf,
        monitor_sel: u8,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let conn_slot = self.conn.clone();
        cx.spawn_in(window, async move |this, cx| {
            let outcome = cx
                .background_spawn(async move {
                    match crate::infra::client::WireClient::connect(&target, &key_path) {
                        Ok(mut c) => {
                            let control = c.control();
                            let rtt = c.rtt();
                            let ping = c.ping().ok();
                            // 连取 3 帧：既取画面，也算帧率/码率
                            let t0 = std::time::Instant::now();
                            let mut frames = 0u32;
                            let mut bytes = 0usize;
                            let mut last: Option<(u32, u32, Vec<u8>)> = None;
                            for _ in 0..3 {
                                if let Ok((w, h, bgra)) = c.frame(monitor_sel) {
                                    frames += 1;
                                    bytes += bgra.len();
                                    last = Some((w, h, bgra));
                                }
                            }
                            let elapsed = t0.elapsed().as_secs_f64().max(0.001);
                            let fps = frames as f64 / elapsed;
                            let mbps = (bytes as f64 / (1024.0 * 1024.0)) / elapsed;
                            let frame = last.and_then(|(w, h, jpg)| {
                                // JPEG 字节直接落盘，img() 能读；不再转 BMP
                                let path = std::env::temp_dir()
                                    .join(format!("opsdesk-frame-{}.jpg", std::process::id()));
                                std::fs::write(&path, &jpg).ok().map(|_| (path, (w, h)))
                            });
                            Ok((c, control, rtt, ping, frame, fps, mbps))
                        }
                        Err(e) => Err(e),
                    }
                })
                .await;
            let _ = this.update_in(cx, |v: &mut Self, _w, cx| {
                match outcome {
                    Ok((client, control, rtt, ping, frame, fps, mbps)) => {
                        if let Ok(mut slot) = conn_slot.lock() {
                            *slot = Some(client);
                        }
                        v.connected = true;
                        v.control = Some(control);
                        v.rtt_ms = Some(ping.unwrap_or(rtt).as_millis());
                        v.fps = Some(fps);
                        v.mbps = Some(mbps);
                        if let Some((path, size)) = frame {
                            v.frame_path = Some(path);
                            v.frame_size = Some(size);
                        }
                        v.start_streaming(cx);
                        v.ensure_input_conn();
                        v.status = if control {
                            "已连接（服务端判定：控制）— 画面协议待接入".to_string()
                        } else {
                            "已连接（服务端判定：监视，只送画面）".to_string()
                        };
                    }
                    Err(e) => {
                        v.connected = false;
                        v.status = format!("连接失败：{e}");
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 把本机剪贴板文本写到被控端（监视会话不发送）。
    fn set_clipboard_remote(&mut self) {
        if !self.can_control() {
            self.status = "监视会话不允许写剪贴板".into();
            return;
        }
        let text = crate::infra::clipboard::get_text().unwrap_or_default();
        if text.is_empty() {
            self.status = "本机剪贴板没有文本".into();
            return;
        }
        let Ok(mut guard) = self.conn.lock() else {
            return;
        };
        let Some(c) = guard.as_mut() else {
            self.status = "未连接".into();
            return;
        };
        self.status = match c.set_clipboard(&text) {
            Ok(()) => format!("已同步剪贴板（{} 字符）", text.chars().count()),
            Err(e) => format!("同步剪贴板失败：{e}"),
        };
    }

    /// 向被控端发 Ctrl+Alt+Del。
    fn send_cad_remote(&mut self) {
        if !self.can_control() {
            self.status = "监视会话不允许发送组合键".into();
            return;
        }
        let Ok(mut guard) = self.conn.lock() else {
            return;
        };
        let Some(c) = guard.as_mut() else {
            self.status = "未连接".into();
            return;
        };
        self.status = match c.send_cad() {
            Ok(()) => "已发送 Ctrl+Alt+Del".into(),
            Err(e) => format!("发送失败：{e}"),
        };
    }

    /// 让被控端截图（存到它自己的 inbox）。
    fn screenshot_remote(&mut self) {
        let Ok(mut guard) = self.conn.lock() else {
            return;
        };
        let Some(c) = guard.as_mut() else {
            self.status = "未连接".into();
            return;
        };
        self.status = match c.screenshot() {
            Ok(path) => format!("已保存到被控端：{path}"),
            Err(e) => format!("截图失败：{e}"),
        };
    }
    /// 启动低层钩子（只装一次）。gpui 的鼠标事件在画面区不触发，
    /// 所以走 WH_MOUSE_LL / WH_KEYBOARD_LL —— 见 infra/input_hook.rs 顶部说明。
    fn ensure_input_conn(&mut self) {
        if self.hook_started {
            return;
        }
        self.hook_started = true;
        // 输入走单独一条连接：和取帧共用 socket 会让请求/响应串帧。
        // 服务端现在按连接并发处理，第二条连接不会被画面会话挡住。
        let slot = self.input_conn.clone();
        let addr = self.addr.clone();
        let key_path = self.key_path.clone();
        std::thread::Builder::new()
            .name("opsdesk-input-conn".into())
            .spawn(move || {
                tracing::info!(%addr, "会话：正在建立输入连接");
                match crate::infra::client::WireClient::connect(&addr, &key_path) {
                    Ok(c) => {
                        tracing::info!("会话：输入连接已建立（独立 socket）");
                        if let Ok(mut g) = slot.lock() {
                            *g = Some(c);
                        }
                    }
                    Err(e) => tracing::error!(error = %e, "输入连接建立失败"),
                }
            })
            .ok();

        // 装低层钩子（照搬 LDesk 的结构：OnceLock + 无界 channel + 回调内换算），
        // 再用一个 drain 线程把 HookEvent 转成我们的 InputFire 发走。
        let (tx, rx) = std::sync::mpsc::channel();
        match crate::infra::input_hook::install(tx) {
            Ok(()) => tracing::info!("会话：输入钩子已安装"),
            Err(e) => tracing::warn!(error = %e, "输入钩子安装失败"),
        }
        let slot = self.input_conn.clone();
        std::thread::Builder::new()
            .name("opsdesk-input-drain".into())
            .spawn(move || {
                while let Ok(ev) = rx.recv() {
                    let input = match ev {
                        crate::infra::input_hook::HookEvent::Move { x, y } => {
                            crate::infra::wire::InputEvent::MouseMove { x, y }
                        }
                        crate::infra::input_hook::HookEvent::Button { x, y, button, down } => {
                            crate::infra::wire::InputEvent::MouseButton {
                                // LDesk 用 1=左 2=右；我们的协议是 0=左 1=右
                                button: button.saturating_sub(1) as u8,
                                down,
                                x,
                                y,
                            }
                        }
                        crate::infra::input_hook::HookEvent::Key { vk, down } => {
                            crate::infra::wire::InputEvent::Key { vk: vk as u16, down }
                        }
                    };
                    if let Ok(mut g) = slot.lock() {
                        if let Some(c) = g.as_mut() {
                            let _ = c.send_input_fire(&input);
                        }
                    }
                }
            })
            .ok();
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
    /// 协议里的显示器选择：0 = 所有屏拼接，1 = 单屏（第一台）。
    fn monitor_selector(&self) -> u8 {
        match self.monitors {
            Monitors::All => 0,
            Monitors::Single => 1,
        }
    }

    /// 连续推流：每 250ms 取一帧（约 4 fps），HUD 顺便更新帧率与码率。
    ///
    /// 说明：取帧是**阻塞**调用（内部是同步 socket）。250ms 一轮、单帧几十毫秒，
    /// 换成异步要把 WireClient 拆成读写两个任务，属于后续优化；
    /// 现在这样能把"像远程桌面"先跑起来。
    fn start_streaming(&mut self, cx: &mut Context<Self>) {
        if self.stream_tick.is_some() {
            return;
        }
        let conn = self.conn.clone();
        let this = cx.entity().downgrade();
        self.stream_tick = Some(cx.spawn(async move |_weak, cx| loop {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(250))
                .await;
            let Ok(alive) = this.update(cx, |this: &mut Self, cx| {
                this.refresh_frame();
                cx.notify();
            }) else {
                break;
            };
            let _ = (alive);
        }));
        let _ = conn;
    }

    /// 取一帧并更新画面与统计。
    fn refresh_frame(&mut self) {
        let Ok(mut guard) = self.conn.lock() else {
            return;
        };
        let Some(client) = guard.as_mut() else {
            return;
        };
        let t0 = std::time::Instant::now();
        let Ok((w, h, jpg)) = client.frame(self.monitor_selector()) else {
            return;
        };
        let dt = t0.elapsed().as_secs_f64().max(0.001);
        let path = std::env::temp_dir().join("opsdesk-frame-live.jpg");
        if std::fs::write(&path, &jpg).is_ok() {
            // 换文件名强制 img() 重新解码（同路径可能命中缓存）
            let stamped = std::env::temp_dir()
                .join(format!("opsdesk-frame-live-{}.jpg", jpg.len()));
            let _ = std::fs::rename(&path, &stamped);
            self.frame_path = Some(stamped);
            self.frame_size = Some((w, h));
            // 告诉钩子"远端画面多大"，它据此把屏幕坐标换算成远端像素
            crate::infra::input_hook::set_remote_size(w, h);
            self.fps = Some(1.0 / dt);
            self.mbps = Some((jpg.len() as f64 / (1024.0 * 1024.0)) / dt);
        }
    }
    /// 把窗口内鼠标位置映射成远端像素并发送。
    ///
    /// `button = 255` 表示只移动不按键。监视意图下直接不发
    /// （服务端也会拒，但少一次往返更好）。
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
        // 用窗口尺寸近似画面区（画面区占窗口绝大部分，误差可接受；
        // 精确映射需要 canvas 记录矩形，留待后续）
        let win = window.viewport_size();
        let ww = win.width.as_f32().max(1.0);
        let wh = win.height.as_f32().max(1.0);
        let x = (pos.x.as_f32() * rw as f32 / ww).clamp(0.0, rw as f32 - 1.0) as i32;
        let y = (pos.y.as_f32() * rh as f32 / wh).clamp(0.0, rh as f32 - 1.0) as i32;

        let ev = if button == 255 {
            crate::infra::wire::InputEvent::MouseMove { x, y }
        } else {
            crate::infra::wire::InputEvent::MouseButton {
                button,
                down,
                x,
                y,
            }
        };
        if let Ok(mut guard) = self.conn.lock() {
            if let Some(c) = guard.as_mut() {
                match c.send_input(&ev) {
                    Ok(()) => {
                        if self.sent_events < 3 {
                            self.sent_events += 1;
                            tracing::info!(x, y, button, "会话：已发送鼠标事件到被控端");
                        }
                    }
                    Err(e) => tracing::warn!(error = %e, "发送鼠标事件失败"),
                }
            }
        }
    }
    /// 监视意图下控制类动作不可用（真正的拦截仍在服务端）。
    fn can_control(&self) -> bool {
        self.intent == Intent::Control
    }
}

impl Render for SessionWindow {
    fn render(&mut self, _w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
                    .on_click(cx.listener(|this: &mut Self, _e, _w, cx| {
                        this.monitors = this.monitors.next();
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
                gpui_component::button::Button::new("clipboard")
                    .label("文本剪贴板")
                    .ghost()
                    .tooltip(if can_ctrl {
                        "把本机文本同步到被控端"
                    } else {
                        "监视会话不允许操作剪贴板"
                    })
                    .when(can_ctrl, |b| {
                        b.on_click(cx.listener(|this: &mut Self, _e, _w, cx| {
                            this.status = "剪贴板同步待协议接入".into();
                            cx.notify();
                        }))
                    }),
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
                            this.status =
                                "Ctrl+Alt+Del 待协议接入（服务端还会再校验一次权限）".into();
                            cx.notify();
                        }))
                    }),
            )
            .child(
                gpui_component::button::Button::new("shot")
                    .label("截图")
                    .ghost()
                    .on_click(cx.listener(|this: &mut Self, _e, _w, cx| {
                        this.status = "截图待协议接入".into();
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
                    .child(match self.frame_size {
                        Some((w, h)) => format!("分辨率 {w}x{h}"),
                        None => "分辨率 —".to_string(),
                    }),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(faint)
                    .child(match self.fps {
                        Some(f) => format!("帧率 {f:.1} fps"),
                        None => "帧率 —".to_string(),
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
                        // 绘制时记录自身矩形（等价于 LDesk 的 CanvasCoords），
                        // 并在 paint 阶段注册**窗口级**鼠标监听：元素命中测试不可靠，
                        // 但 `Window::on_mouse_event` 是窗口级的，不依赖命中。
                        let slot = self.image_bounds.clone();
                        let conn = self.input_conn.clone();
                        let remote = self.frame_size;
                        let can_ctrl = self.can_control();
                        gpui_kit::canvas(
                            move |bounds, window, _cx| {
                                slot.set(Some(bounds));
                                if !can_ctrl {
                                    return; // 监视会话不转发输入
                                }
                                let Some(remote) = remote else {
                                    return;
                                };
                                let conn_m = conn.clone();
                                let slot_m = slot.clone();
                                window.on_mouse_event(
                                    move |ev: &gpui_kit::MouseMoveEvent,
                                          _phase,
                                          _w,
                                          _cx| {
                                        let Some(r) = slot_m.get() else { return };
                                        let Some((x, y)) =
                                            SessionWindow::map_to_remote(ev.position, r, remote)
                                        else {
                                            return;
                                        };
                                        if let Ok(mut g) = conn_m.lock() {
                                            if let Some(c) = g.as_mut() {
                                                let _ = c.send_input_fire(
                                                    &crate::infra::wire::InputEvent::MouseMove {
                                                        x,
                                                        y,
                                                    },
                                                );
                                            }
                                        }
                                    },
                                );
                                let conn_d = conn.clone();
                                let slot_d = slot.clone();
                                window.on_mouse_event(
                                    move |ev: &gpui_kit::MouseDownEvent, _phase, _w, _cx| {
                                        let Some(r) = slot_d.get() else { return };
                                        let Some((x, y)) =
                                            SessionWindow::map_to_remote(ev.position, r, remote)
                                        else {
                                            return;
                                        };
                                        if let Ok(mut g) = conn_d.lock() {
                                            if let Some(c) = g.as_mut() {
                                                let _ = c.send_input_fire(
                                                    &crate::infra::wire::InputEvent::MouseButton {
                                                        button: 0,
                                                        down: true,
                                                        x,
                                                        y,
                                                    },
                                                );
                                            }
                                        }
                                    },
                                );
                                let conn_u = conn.clone();
                                let slot_u = slot.clone();
                                window.on_mouse_event(
                                    move |ev: &gpui_kit::MouseUpEvent, _phase, _w, _cx| {
                                        let Some(r) = slot_u.get() else { return };
                                        let Some((x, y)) =
                                            SessionWindow::map_to_remote(ev.position, r, remote)
                                        else {
                                            return;
                                        };
                                        if let Ok(mut g) = conn_u.lock() {
                                            if let Some(c) = g.as_mut() {
                                                let _ = c.send_input_fire(
                                                    &crate::infra::wire::InputEvent::MouseButton {
                                                        button: 0,
                                                        down: false,
                                                        x,
                                                        y,
                                                    },
                                                );
                                            }
                                        }
                                    },
                                );
                            },
                            |_i, _b, _w, _cx| {},
                        )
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
        let w = SessionWindow {
            target: "10.0.0.7:21118".into(),
            key_name: String::new(),
            intent: Intent::Control,
            monitors: Monitors::All,
            scale: Scale::Fit,
            connected: false,
            control: None,
            rtt_ms: None,
            frame_path: None,
            frame_size: None,
            conn: std::sync::Arc::new(std::sync::Mutex::new(None)),
            image_bounds: std::rc::Rc::new(std::cell::Cell::new(None)),
            fps: None,
            mbps: None,
            stream_tick: None,
            sent_events: 0,
            hook_started: false,
            input_conn: std::sync::Arc::new(std::sync::Mutex::new(None)),
            addr: String::new(),
            key_path: std::path::PathBuf::new(),
            status: String::new(),
        };
        assert_eq!(w.monitors, Monitors::All);
        assert_eq!(w.scale, Scale::Fit);
        assert!(w.can_control());
    }

    #[test]
    fn monitor_intent_disables_control_actions() {
        let w = SessionWindow {
            target: "t".into(),
            key_name: "值班密钥".into(),
            intent: Intent::Monitor,
            monitors: Monitors::All,
            scale: Scale::Fit,
            connected: false,
            control: None,
            rtt_ms: None,
            frame_path: None,
            frame_size: None,
            conn: std::sync::Arc::new(std::sync::Mutex::new(None)),
            image_bounds: std::rc::Rc::new(std::cell::Cell::new(None)),
            fps: None,
            mbps: None,
            stream_tick: None,
            sent_events: 0,
            hook_started: false,
            input_conn: std::sync::Arc::new(std::sync::Mutex::new(None)),
            addr: String::new(),
            key_path: std::path::PathBuf::new(),
            status: String::new(),
        };
        assert!(!w.can_control(), "监视会话里控制类按钮要置灰");
    }

    #[test]
    fn max_sessions_is_four() {
        assert_eq!(MAX_SESSIONS, 4);
    }
}

//! 推送窗口：选文件/选主机/并发/优先级/暂停/取消 + 每台一行的进度表。
//!
//! 决策依据（`docs/25-decisions.md` §6）：
//! - 每台一行显示进度（D1）；
//! - 并发 1–4 可调（D2）；
//! - 失败标红 + 只重发失败（D5）；
//! - 冲突三档（D6）；
//! - 主界面不允许多选，主机选择在这里做（U6）。
//!
//! 本轮的传输实现是 `LocalCopyTransfer`（真复制 + 真 SHA + 真续传），
//! 等 S3 协议接好后换成协议实现，调度与界面不用改。

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use gpui_component::ActiveTheme as _;
use gpui_kit::{
    App, Context, IntoElement, Render, Window, WindowOptions, div, prelude::*,
};

use crate::infra::net_transfer::NetTransfer;
use crate::infra::preflight;
use crate::state::push::{PushState, RowState};
use crate::state::push_run::{self, HostTransfer as _, SendOutcome, SendSpec};

/// 一台可选主机（复用通讯录信息：名字用于显示，地址用于连接）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PushHost {
    pub group: String,
    pub name: String,
    pub addr: String,
    pub note: String,
}

/// 勾选的主机，按**通讯录顺序**（分组内原顺序）排列。
///
/// 表格行的顺序不能跟着点选的先后走，否则同一批机器的行序每次都不一样；
/// 不在通讯录里的地址也不会被带出来。
fn ordered_targets(
    groups: &[(String, Vec<String>)],
    picked: &std::collections::HashSet<String>,
) -> Vec<String> {
    groups
        .iter()
        .flat_map(|(_, hosts)| hosts.iter())
        .filter(|h| picked.contains(*h))
        .cloned()
        .collect()
}

/// 冲突策略（D6）。
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Conflict {
    Overwrite,
    Skip,
    Rename,
}

impl Conflict {
    fn label(self) -> &'static str {
        match self {
            Conflict::Overwrite => "覆盖旧文件",
            Conflict::Skip => "跳过同名文件",
            Conflict::Rename => "自动改名",
        }
    }
    /// 按钮上的短标签（工具行横向空间紧张）
    fn short(self) -> &'static str {
        match self {
            Conflict::Overwrite => "覆盖",
            Conflict::Skip => "跳过",
            Conflict::Rename => "改名",
        }
    }

    fn next(self) -> Self {
        match self {
            Conflict::Overwrite => Conflict::Skip,
            Conflict::Skip => Conflict::Rename,
            Conflict::Rename => Conflict::Overwrite,
        }
    }
}

/// 界面共享状态（后台任务与界面线程共用）。
struct Shared {
    /// 排队/进度
    push: PushState,
    /// 源文件
    src: Option<PathBuf>,
    /// 目标根目录（本地实现用）
    base: PathBuf,
    conflict: Conflict,
    /// 是否在跑
    running: bool,
    /// 结束后的报告
    report: Option<push_run::RunReport>,
    /// 推送日志（最近若干条）
    logs: Vec<String>,
}

pub struct PushWindow {
    shared: Arc<Mutex<Shared>>,
    /// 可选主机（来自通讯录）
    groups: Vec<(String, Vec<String>)>,
    /// 地址 → 通讯录信息（单行显示名字，悬浮看详情）
    meta: std::collections::HashMap<String, PushHost>,
    /// 勾选状态
    picked: std::collections::HashSet<String>,
    status: String,
    _tick: Option<gpui_kit::Task<()>>,
}

impl PushWindow {
    pub fn new(
        groups: Vec<(String, Vec<String>)>,
        meta: std::collections::HashMap<String, PushHost>,
        base: PathBuf,
        preselect: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut picked = std::collections::HashSet::new();
        if let Some(h) = preselect {
            picked.insert(h);
        }
        let shared = Arc::new(Mutex::new(Shared {
            push: PushState::new(Vec::new(), 0),
            src: None,
            base,
            conflict: Conflict::Overwrite,
            running: false,
            report: None,
            logs: Vec::new(),
        }));

        // 2 秒 ticker：让界面追上后台进度（不在渲染里做 I/O）
        let this = cx.entity().downgrade();
        let task = cx.spawn_in(window, async move |_w, cx| loop {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(500))
                .await;
            let Ok(_) = this.update(cx, |_this: &mut Self, cx| cx.notify()) else {
                break;
            };
        });

        Self {
            shared,
            groups,
            meta,
            picked,
            status: "选择文件与主机后点「开始分发」".into(),
            _tick: Some(task),
        }
    }

    /// 勾选变化时同步队列：未开始分发时，表格行就等于勾选的主机。
    fn sync_rows_from_picks(&mut self) {
        let targets = ordered_targets(&self.groups, &self.picked);
        if let Ok(mut s) = self.shared.lock() {
            if s.running {
                return;
            }
            let total = s.push.total_bytes();
            let conc = s.push.concurrency();
            s.push = PushState::new(targets, total);
            s.push.set_concurrency(conc);
        }
    }

    fn pick_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shared = self.shared.clone();
        cx.spawn_in(window, async move |this, cx| {
            let path = cx
                .background_spawn(async move {
                    crate::infra::file_dialog::pick_file("选择要分发的文件")
                })
                .await;
            if let Some(p) = path {
                let bytes = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
                if let Ok(mut s) = shared.lock() {
                    s.src = Some(p.clone());
                }
                if this
                    .update_in(cx, |v: &mut Self, _w, cx| {
                        v.status =
                            format!("已选 {}（{} MB）", p.display(), bytes / (1024 * 1024));
                        cx.notify();
                    })
                    .is_err()
                {
                    tracing::warn!("选文件回写界面失败：推送窗已关闭");
                }
            }
        })
        .detach();
    }

    fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (src, base, _conflict) = {
            let s = self.shared.lock().unwrap();
            (s.src.clone(), s.base.clone(), s.conflict)
        };
        let Some(src) = src else {
            self.status = "先选一个文件".into();
            return;
        };
        if self.picked.is_empty() {
            self.status = "至少勾选一台主机".into();
            return;
        }
        let file_name = src
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "payload.bin".into());
        let bytes = std::fs::metadata(&src).map(|m| m.len()).unwrap_or(0);
        let digest = match crate::infra::hash::sha256_file(&src) {
            Ok(d) => d,
            Err(e) => {
                self.status = format!("算源文件摘要失败: {e}");
                return;
            }
        };

        // 组队列（按通告录顺序，保证可复现）
        let targets: Vec<String> = self
            .groups
            .iter()
            .flat_map(|(_, hosts)| hosts.iter())
            .filter(|h| self.picked.contains(*h))
            .cloned()
            .collect();
        {
            let mut s = self.shared.lock().unwrap();
            s.push = PushState::new(targets.clone(), bytes);
            s.running = true;
            s.report = None;
            let conc = s.push.concurrency();
            s.push.set_concurrency(conc);
        }

        let shared_bg = self.shared.clone();
        let shared_ui = self.shared.clone();
        let base_for_job = base.clone();
        let src_for_job = src.clone();
        let key_for_job = match default_key_path() {
            Ok(p) => p,
            Err(e) => {
                self.status = e;
                return;
            }
        };
        let kh_for_job = crate::infra::book_io::book_json_path().with_file_name("known_hosts.json");
        cx.spawn_in(window, async move |this, cx| {
            let results = cx
                .background_spawn(async move {
                    // 后台：走真协议（QUIC 直连 + FileOffer/Chunk/End），不再是本地复制。
                    let mut transfer = crate::infra::net_transfer::NetTransfer::new(
                        key_for_job,
                        kh_for_job,
                        src_for_job,
                        "",
                    )
                    .with_trust_new();
                    let spec = SendSpec {
                        file_name,
                        bytes,
                        sha256: digest.clone(),
                        resume_from: 0,
                    };
                    // 先取一份待办清单，避免长时间持锁
                    let work: Vec<(usize, String)> = {
                        let g = shared_bg.lock().unwrap();
                        g.push
                            .rows()
                            .iter()
                            .enumerate()
                            .filter(|(_, r)| r.state == RowState::Queued)
                            .map(|(i, r)| (i, r.addr.clone()))
                            .collect()
                    };
                    let mut results: Vec<(usize, SendOutcome)> = Vec::new();
                    for (i, addr) in work {
                        if !transfer.online(&addr) {
                            continue;
                        }
                        if let Some(f) = transfer.facts(&addr, &spec.file_name) {
                            if let preflight::Preflight::Reject(reason) =
                                preflight::preflight(&f, &spec.file_name, spec.bytes)
                            {
                                results.push((i, SendOutcome::Failed(reason)));
                                continue;
                            }
                        }
                        if let Ok(mut g) = shared_bg.lock() {
                            g.push.mark_running(i);
                        }
                        let mut progress = |sent: u64, note: &str| {
                            if let Ok(mut g) = shared_bg.lock() {
                                g.push.report_progress(i, sent, note);
                            }
                        };
                        let out = transfer.send(&addr, &spec, &mut progress);
                        results.push((i, out));
                    }
                    results
                })
                .await;
            let r = this.update_in(cx, |v: &mut Self, _w, cx| {
                if let Ok(mut s) = shared_ui.lock() {
                    for (i, out) in results {
                        match out {
                            SendOutcome::Sent { .. } => s.push.finish(i, true, "完成"),
                            SendOutcome::Failed(reason) => s.push.fail(i, &reason),
                        }
                    }
                    s.running = false;
                    let (done, failed, _, skipped, cancelled, _) = s.push.summary();
                    v.status = format!(
                        "结束：成功 {done}，失败 {failed}，离线 {skipped}，取消 {cancelled}"
                    );
                }
                cx.notify();
            });
            if r.is_err() {
                tracing::warn!("推送窗已关闭，界面回写被丢弃");
            }
        })
        .detach();
    }
}

impl Render for PushWindow {
    fn render(&mut self, _w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (rows, conflict, src_label, running, concurrency, logs) = {
            let s = self.shared.lock().unwrap();
            (
                s.push
                    .rows()
                    .iter()
                    .map(|r| (r.addr.clone(), r.state, r.percent, r.note.clone()))
                    .collect::<Vec<_>>(),
                s.conflict,
                s.src
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "（未选择文件）".into()),
                s.running,
                s.push.concurrency(),
                s.logs.clone(),
            )
        };
        let faint = cx.theme().muted_foreground;

        // ── 第一行：文件 + 路径
        let file_row = gpui_component::h_flex()
            .w_full()
            .gap_2()
            .child(
                gpui_component::button::Button::new("pick")
                    .label("文件")
                    .on_click(cx.listener(|this: &mut Self, _e, w, cx| this.pick_file(w, cx))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h(gpui_kit::px(28.0))
                    .px_2()
                    .rounded_md()
                    .border_1()
                    .border_color(cx.theme().border)
                    .flex()
                    .items_center()
                    .child(div().w_full().min_w_0().truncate().text_sm().child(src_label)),
            );

        // ── 第二行：选择主机 / 全局操作
        let tool_row = gpui_component::h_flex()
            .w_full()
            .gap_2()
            .child(
                gpui_component::button::Button::new("pickhosts")
                    .label(format!("选择主机（已选 {}）", self.picked.len()))
                    .on_click(cx.listener(|this: &mut Self, _e, _w, cx| {
                        // 在真实 UI 回调里开独立窗口；面板不再在原地展开
                        // （`ui.md` 禁止用浮层做表单，选择主机也是表单）。
                        this.open_picker(cx);
                    })),
            )
            .child(
                gpui_component::button::Button::new("conc")
                    .label(format!("并发 {concurrency}"))
                    .on_click(cx.listener(|this: &mut Self, _e, _w, cx| {
                        if let Ok(mut s) = this.shared.lock() {
                            let next = if s.push.concurrency() >= 4 {
                                1
                            } else {
                                s.push.concurrency() + 1
                            };
                            s.push.set_concurrency(next);
                        }
                        cx.notify();
                    })),
            )
            .child(
                gpui_component::button::Button::new("conflict")
                    .label(conflict.short())
                    .on_click(cx.listener(|this: &mut Self, _e, _w, cx| {
                        if let Ok(mut s) = this.shared.lock() {
                            s.conflict = s.conflict.next();
                        }
                        cx.notify();
                    })),
            )
            ;
        let action_row = gpui_component::h_flex()
            .w_full()
            .gap_2()
            .flex_wrap()
            .child(
                gpui_component::button::Button::new("pauseall")
                    .label("全暂停")
                    .on_click(cx.listener(|this: &mut Self, _e, _w, cx| {
                        if let Ok(mut s) = this.shared.lock() {
                            for i in 0..s.push.rows().len() {
                                s.push.toggle_pause(i);
                            }
                        }
                        cx.notify();
                    })),
            )
            .child(
                gpui_component::button::Button::new("cancelall")
                    .label("全取消")
                    .on_click(cx.listener(|this: &mut Self, _e, _w, cx| {
                        if let Ok(mut s) = this.shared.lock() {
                            s.push.cancel_pending();
                        }
                        cx.notify();
                    })),
            )
            .child(
                gpui_component::button::Button::new("start")
                    .label(if running { "分发中" } else { "开始" })
                    .on_click(cx.listener(|this: &mut Self, _e, w, cx| {
                        if !this.shared.lock().unwrap().running {
                            this.start(w, cx);
                        }
                    })),
            );

        // ── 主机选择：独立对话框（草图：三态勾选树 + 取消/确认）

        // ── 表头 + 行（主机 / 进度 / 操作）
        let header = gpui_component::h_flex()
            .w_full()
            .gap_2()
            .h(gpui_kit::px(24.0))
            .border_b_1()
            .border_color(cx.theme().border)
            .child(div().w(gpui_kit::px(110.0)).flex_shrink_0().text_xs().child("主机"))
            .child(div().flex_1().min_w_0().text_xs().child("进度"))
            .child(div().flex_shrink_0().text_xs().child("操作"));

        let mut table = gpui_component::v_flex().w_full().min_w_0().child(header);
        if rows.is_empty() {
            table = table.child(div().p_2().text_xs().text_color(faint).child("还没有主机：点「选择主机」勾选"));
        }
        for (i, (addr, state, percent, note)) in rows.iter().enumerate() {
            let color = match state {
                RowState::Done => cx.theme().success,
                RowState::Failed => cx.theme().danger,
                RowState::Skipped | RowState::Paused | RowState::Cancelled => faint,
                _ => cx.theme().foreground,
            };
            let a_pri = addr.clone();
            let a_pause = addr.clone();
            let a_retry = addr.clone();
            let a_cancel = addr.clone();
            table = table.child(
                gpui_component::h_flex()
                    .w_full()
                    .min_w_0()
                    .gap_2()
                    .h(gpui_kit::px(30.0))
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        div()
                            .w(gpui_kit::px(110.0))
                            .flex_shrink_0()
                            .truncate()
                            .text_sm()
                            .child(addr.clone()),
                    )
                    .child(
                        gpui_component::v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .justify_center()
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .h(gpui_kit::px(6.0))
                                    .rounded_full()
                                    .bg(cx.theme().border)
                                    .child(
                                        div()
                                            .h(gpui_kit::px(6.0))
                                            .rounded_full()
                                            .bg(color)
                                            .w(gpui_kit::relative(*percent as f32 / 100.0)),
                                    ),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .text_color(color)
                                    .child(format!("{}  {}  {}", state.label(), percent, note)),
                            ),
                    )
                    .child(
                        gpui_component::h_flex()
                            .w(gpui_kit::px(190.0))
                            .flex_shrink_0()
                            .gap_1()
                            .child(
                                gpui_component::button::Button::new(gpui_kit::SharedString::from(
                                    format!("pri-{i}"),
                                ))
                                .label("优先")
                                .on_click(cx.listener(move |this: &mut Self, _e, _w, cx| {
                                    this.row_call(&a_pri, |st, idx| {
                                        st.priority(idx);
                                    });
                                    cx.notify();
                                })),
                            )
                            .child(
                                gpui_component::button::Button::new(gpui_kit::SharedString::from(
                                    format!("pau-{i}"),
                                ))
                                .label("暂停")
                                .on_click(cx.listener(move |this: &mut Self, _e, _w, cx| {
                                    this.row_call(&a_pause, |st, idx| {
                                        st.toggle_pause(idx);
                                    });
                                    cx.notify();
                                })),
                            )
                            .child(
                                gpui_component::button::Button::new(gpui_kit::SharedString::from(
                                    format!("retry-{i}"),
                                ))
                                .label("重试")
                                .on_click(cx.listener(move |this: &mut Self, _e, _w, cx| {
                                    if let Ok(mut s) = this.shared.lock() {
                                        if let Some(idx) =
                                            s.push.rows().iter().position(|r| r.addr == a_retry)
                                        {
                                            s.push.retry_row(idx);
                                        }
                                    }
                                    cx.notify();
                                })),
                            )
                            .child(
                                gpui_component::button::Button::new(gpui_kit::SharedString::from(
                                    format!("can-{i}"),
                                ))
                                .label("取消")
                                .on_click(cx.listener(move |this: &mut Self, _e, _w, cx| {
                                    this.row_call(&a_cancel, |st, idx| {
                                        st.cancel(idx);
                                    });
                                    cx.notify();
                                })),
                            ),
                    ),
            );
        }

        // ── 推送日志
        let mut log_box = gpui_component::v_flex().w_full().min_w_0().gap_1();
        for line in logs.iter().rev().take(6) {
            log_box = log_box.child(div().text_xs().text_color(faint).child(line.clone()));
        }

        gpui_component::v_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(
                gpui_component::TitleBar::new()
                    .bg(cx.theme().title_bar)
                    .text_color(cx.theme().foreground)
                    .child("分发文件"),
            )
            .child(
                gpui_component::v_flex()
                    .flex_1()
                    .min_w_0()
                    .p_3()
                    .gap_2()
                    .child(file_row)
                    .child(tool_row)
                    .child(action_row)

                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .child(table),
                    )
                    .child(
                        gpui_component::v_flex()
                            .w_full()
                            .min_w_0()
                            .h(gpui_kit::px(110.0))
                            .p_2()
                            .gap_1()
                            .rounded_md()
                            .border_1()
                            .border_color(cx.theme().border)
                            .child(div().text_xs().child("推送日志"))
                            .child(log_box),
                    ),
            )
    }
}

impl PushWindow {
    /// 按地址找到行再执行操作（避免各处重复写 position 查找）。
    fn row_call(&mut self, addr: &str, f: impl FnOnce(&mut PushState, usize)) {
        if let Ok(mut s) = self.shared.lock() {
            if let Some(idx) = s.push.rows().iter().position(|r| r.addr == addr) {
                f(&mut s.push, idx);
            }
        }
    }
}
/// 在**同一个 App** 里开推送窗口（不能起第二个 `application()`）。
pub fn open(
    cx: &mut App,
    hosts: Vec<PushHost>,
    preselect: Option<String>,
    data_dir: PathBuf,
) {
    // 拆成「分组 → 地址」（勾选树）与「地址 → 通讯录信息」（单行显示名、悬浮看详情）
    let mut groups: Vec<(String, Vec<String>)> = Vec::new();
    let mut meta: std::collections::HashMap<String, PushHost> = std::collections::HashMap::new();
    for h in hosts {
        match groups.iter_mut().find(|(g, _)| *g == h.group) {
            Some((_, list)) => list.push(h.addr.clone()),
            None => groups.push((h.group.clone(), vec![h.addr.clone()])),
        }
        meta.insert(h.addr.clone(), h);
    }
    let bounds = gpui_kit::WindowBounds::Windowed(gpui_kit::Bounds::centered(
        None,
        gpui_kit::size(gpui_kit::px(1080.0), gpui_kit::px(700.0)),
        cx,
    ));
    let opts = WindowOptions {
        window_bounds: Some(bounds),
        // 三列布局（主机/进度/操作）在窄窗口下会把右侧挤出可视区，
        // 给一个最小尺寸，避免用户拖窄后看不到「操作」列。
        window_min_size: Some(gpui_kit::size(gpui_kit::px(960.0), gpui_kit::px(560.0))),
        ..gpui_component::TitleBar::window_options()
    };
    let base = data_dir.join("push-targets");
    tracing::info!(groups = groups.len(), hosts = meta.len(), ?preselect, base = %base.display(), "push::open");
    let opened = gpui_kit::open_window(opts, cx, move |w, cx| {
        tracing::info!("open_window 调用中…");
        tracing::info!("push 窗口构建中…");
        let v = cx.new(|cx| PushWindow::new(groups.clone(), meta.clone(), base.clone(), preselect.clone(), w, cx));
        tracing::info!("push 视图已建");
        v
    });
    match opened {
        Ok(_) => tracing::info!("推送窗口已打开"),
        Err(e) => tracing::error!(error = %format!("{e:#}"), "推送窗口打开失败"),
    }
}

/// 主机选择对话框（草图：分组三态勾选 + 滚动 + 取消/确认）。
pub struct HostPicker {
    groups: Vec<(String, Vec<String>)>,
    meta: std::collections::HashMap<String, PushHost>,
    picked: std::collections::HashSet<String>,
    /// 确认时回写到推送窗口
    target: gpui_kit::WeakEntity<PushWindow>,
}

impl HostPicker {
    pub fn new(
        groups: Vec<(String, Vec<String>)>,
        meta: std::collections::HashMap<String, PushHost>,
        picked: std::collections::HashSet<String>,
        target: gpui_kit::WeakEntity<PushWindow>,
        _w: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Self {
        Self {
            groups,
            meta,
            picked,
            target,
        }
    }

    fn group_state(&self, hosts: &[String]) -> char {
        let n = hosts.iter().filter(|h| self.picked.contains(*h)).count();
        if n == 0 {
            '☐'
        } else if n == hosts.len() {
            '☑'
        } else {
            '▣'
        }
    }
}

impl Render for HostPicker {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let faint = cx.theme().muted_foreground;
        let mut tree = gpui_component::v_flex().w_full().min_w_0().gap_1();

        for (gi, (gname, hosts)) in self.groups.clone().into_iter().enumerate() {
            let gstate = self.group_state(&hosts);
            let hosts_for_group = hosts.clone();
            tree = tree.child(
                div()
                    .id(gpui_kit::SharedString::from(format!("g-{gi}")))
                    .w_full()
                    .h(gpui_kit::px(26.0))
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().text_sm().child(format!("{gstate} {gname}")))
                    .on_mouse_down(
                        gpui_kit::MouseButton::Left,
                        cx.listener(move |this: &mut Self, _e, _w, cx| {
                            // 三态：全选 → 全不选 → 全选
                            let all = hosts_for_group
                                .iter()
                                .all(|h| this.picked.contains(h));
                            for h in &hosts_for_group {
                                if all {
                                    this.picked.remove(h);
                                } else {
                                    this.picked.insert(h.clone());
                                }
                            }
                            cx.notify();
                        }),
                    ),
            );
            for (hi, h) in hosts.iter().enumerate() {
                let checked = self.picked.contains(h);
                let addr = h.clone();
                tree = tree.child(
                    div()
                        .id(gpui_kit::SharedString::from(format!("h-{gi}-{hi}")))
                        .w_full()
                        .h(gpui_kit::px(24.0))
                        .pl_4()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().text_sm().text_color(faint).child(format!(
                            "{} {}",
                            if checked { "☑" } else { "☐" },
                            h
                        )))
                        .on_mouse_down(
                            gpui_kit::MouseButton::Left,
                            cx.listener(move |this: &mut Self, _e, _w, cx| {
                                if !this.picked.remove(&addr) {
                                    this.picked.insert(addr.clone());
                                }
                                cx.notify();
                            }),
                        ),
                );
            }
        }

        let picked = self.picked.clone();
        let target = self.target.clone();
        gpui_component::v_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(
                gpui_component::TitleBar::new()
                    .bg(cx.theme().title_bar)
                    .child("选择主机"),
            )
            .child(
                gpui_component::v_flex()
                    .flex_1()
                    .min_w_0()
                    .p_3()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .child(tree),
                    )
                    .child(
                        gpui_component::h_flex()
                            .w_full()
                            .justify_end()
                            .gap_2()
                            .child(
                                gpui_component::button::Button::new("pick-cancel")
                                    .label("取消")
                                    .on_click(cx.listener(|_this: &mut Self, _e, w, _cx| {
                                        w.remove_window();
                                    })),
                            )
                            .child(
                                gpui_component::button::Button::new("pick-ok")
                                    .label("确认")
                                    .on_click(cx.listener(move |_this: &mut Self, _e, w, cx| {
                                        let set = picked.clone();
                                        let _ = target.update(cx, |push: &mut PushWindow, cx| {
                                            push.picked = set;
                                            push.sync_rows_from_picks();
                                            cx.notify();
                                        });
                                        w.remove_window();
                                    })),
                            ),
                    ),
            )
    }
}

impl PushWindow {
    /// 打开主机选择对话框（在真实 UI 回调里开窗口）。
    fn open_picker(&mut self, cx: &mut Context<Self>) {
        let groups = self.groups.clone();
        let meta = self.meta.clone();
        let picked = self.picked.clone();
        let weak = cx.entity().downgrade();
        let bounds = gpui_kit::WindowBounds::Windowed(gpui_kit::Bounds::centered(
            None,
            gpui_kit::size(gpui_kit::px(520.0), gpui_kit::px(640.0)),
            cx,
        ));
        let opts = WindowOptions {
            window_bounds: Some(bounds),
            is_resizable: false,
            ..gpui_component::TitleBar::window_options()
        };
        let opened = gpui_kit::open_window(opts, cx, move |w, cx| {
            cx.new(|cx| {
                HostPicker::new(groups.clone(), meta.clone(), picked.clone(), weak.clone(), w, cx)
            })
        });
        match opened {
            Ok(_) => tracing::info!("主机选择窗口已打开"),
            Err(e) => tracing::error!(error = %format!("{e:#}"), "主机选择窗口打开失败"),
        }
    }
}

/// 取 keys.json 里的默认密钥路径（推送窗要它来发起真协议连接）。
///
/// 顺序：`default` 指定的那把 → 列表第一把。两处都空就报错，
/// 因为真协议没有密钥连不上，而本地复制不需要密钥——这里是两者唯一的分叉点。
fn default_key_path() -> Result<std::path::PathBuf, String> {
    let path = crate::infra::book_io::book_json_path().with_file_name("keys.json");
    let pf = crate::infra::perm_io::PermFile::load(&path)
        .map_err(|e| format!("读 keys.json 失败: {e}"))?;
    let want = pf.default.clone().unwrap_or_default();
    let entry = pf
        .keys
        .iter()
        .find(|k| k.name == want)
        .or_else(|| pf.keys.first())
        .ok_or_else(|| "keys.json 里没有密钥，先在设置里加一把".to_string())?;
    if entry.path.trim().is_empty() {
        return Err(format!("密钥「{}」没有填文件路径", entry.name));
    }
    Ok(std::path::PathBuf::from(entry.path.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn book() -> Vec<(String, Vec<String>)> {
        vec![
            (
                "A".into(),
                vec!["10.0.0.1:21118".into(), "10.0.0.2:21118".into()],
            ),
            ("B".into(), vec!["10.0.0.3:21118".into()]),
        ]
    }

    /// 表格行按通讯录顺序，不按点选顺序。
    #[test]
    fn targets_follow_the_book_order_not_the_click_order() {
        let picked: HashSet<String> = ["10.0.0.3:21118", "10.0.0.2:21118"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(
            ordered_targets(&book(), &picked),
            vec!["10.0.0.2:21118".to_string(), "10.0.0.3:21118".to_string()]
        );
    }

    #[test]
    fn nothing_picked_means_no_targets() {
        assert!(ordered_targets(&book(), &HashSet::new()).is_empty());
        // 不在通讯录里的地址不能被带进表格（勾选集合只由通讯录填）。
        let stray: HashSet<String> = ["9.9.9.9:1".to_string()].into_iter().collect();
        assert!(ordered_targets(&book(), &stray).is_empty());
    }
}

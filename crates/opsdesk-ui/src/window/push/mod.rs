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

use crate::infra::local_copy::LocalCopyTransfer;
use crate::infra::preflight;
use crate::state::push::{PushState, RowState};
use crate::state::push_run::{self, HostTransfer as _, SendOutcome, SendSpec};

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
}

pub struct PushWindow {
    shared: Arc<Mutex<Shared>>,
    /// 可选主机（来自通讯录）
    hosts: Vec<String>,
    /// 勾选状态
    picked: std::collections::HashSet<String>,
    status: String,
    _tick: Option<gpui_kit::Task<()>>,
}

impl PushWindow {
    pub fn new(
        hosts: Vec<String>,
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
            hosts,
            picked,
            status: "选择文件与主机后点「开始分发」".into(),
            _tick: Some(task),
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
                let _ = this.update_in(cx, |v: &mut Self, _w, cx| {
                    v.status = format!("已选 {}（{} MB）", p.display(), bytes / (1024 * 1024));
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (src, base, conflict) = {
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

        // 组队列（勾选顺序无意义，按 hosts 顺序保证可复现）
        let targets: Vec<String> = self
            .hosts
            .iter()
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
        cx.spawn_in(window, async move |this, cx| {
            let results = cx
                .background_spawn(async move {
                    // 后台：真实复制 + 真实 SHA（本地实现）
                    let mut transfer = LocalCopyTransfer::new(&base_for_job, &src_for_job);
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
            let _ = this.update_in(cx, |v: &mut Self, _w, cx| {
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
        })
        .detach();
    }
}

impl Render for PushWindow {
    fn render(&mut self, _w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (rows, conflict, src_label, running, concurrency) = {
            let s = self.shared.lock().unwrap();
            (
                s.push
                    .rows()
                    .iter()
                    .map(|r| {
                        (
                            r.addr.clone(),
                            r.state,
                            r.percent,
                            r.note.clone(),
                        )
                    })
                    .collect::<Vec<_>>(),
                s.conflict,
                s.src
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "（未选择）".into()),
                s.running,
                s.push.concurrency(),
            )
        };

        // 主机选择（未开始时显示）
        let mut picker = gpui_component::v_flex().gap_1().w_full().min_w_0();
        for h in self.hosts.clone() {
            let checked = self.picked.contains(&h);
            let addr = h.clone();
            picker = picker.child(
                div()
                    .id(gpui_kit::SharedString::from(format!("pick-{h}")))
                    .w_full()
                    .h(gpui_kit::px(24.0))
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        gpui_component::Icon::new(if checked {
                            gpui_kit::assets::IconName::SquareCheck
                        } else {
                            gpui_kit::assets::IconName::Square
                        })
                        .w(gpui_kit::px(14.0))
                        .h(gpui_kit::px(14.0))
                        .text_color(cx.theme().primary),
                    )
                    .child(div().text_sm().child(h.clone()))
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

        // 进度表
        let mut table = gpui_component::v_flex().gap_1().w_full().min_w_0();
        for (i, (addr, state, percent, note)) in rows.iter().enumerate() {
            let color = match state {
                RowState::Done => cx.theme().success,
                RowState::Failed => cx.theme().danger,
                RowState::Skipped | RowState::Paused | RowState::Cancelled => {
                    cx.theme().muted_foreground
                }
                _ => cx.theme().foreground,
            };
            table = table.child(
                gpui_component::h_flex()
                    .w_full()
                    .min_w_0()
                    .gap_2()
                    .h(gpui_kit::px(26.0))
                    .child(
                        div()
                            .w(gpui_kit::px(150.0))
                            .flex_shrink_0()
                            .truncate()
                            .text_sm()
                            .child(addr.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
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
                            .w_10()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(color)
                            .child(format!("{percent}%")),
                    )
                    .child(
                        div()
                            .w_16()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(color)
                            .child(state.label()),
                    )
                    .child({
                        let a = addr.clone();
                        gpui_component::button::Button::new(gpui_kit::SharedString::from(format!(
                            "up-{i}"
                        )))
                        .label("优先")
                        .on_click(cx.listener(move |this: &mut Self, _e, _w, cx| {
                            if let Ok(mut s) = this.shared.lock() {
                                let idx = s.push.rows().iter().position(|r| r.addr == a).unwrap_or(0);
                                s.push.priority(idx);
                            }
                            cx.notify();
                        }))
                    })
                    .child({
                        let a = addr.clone();
                        gpui_component::button::Button::new(gpui_kit::SharedString::from(format!(
                            "pause-{i}"
                        )))
                        .label("暂停")
                        .on_click(cx.listener(move |this: &mut Self, _e, _w, cx| {
                            if let Ok(mut s) = this.shared.lock() {
                                let idx = s.push.rows().iter().position(|r| r.addr == a).unwrap_or(0);
                                s.push.toggle_pause(idx);
                            }
                            cx.notify();
                        }))
                    })
                    .child({
                        let a = addr.clone();
                        gpui_component::button::Button::new(gpui_kit::SharedString::from(format!(
                            "cancel-{i}"
                        )))
                        .label("取消")
                        .on_click(cx.listener(move |this: &mut Self, _e, _w, cx| {
                            if let Ok(mut s) = this.shared.lock() {
                                let idx = s.push.rows().iter().position(|r| r.addr == a).unwrap_or(0);
                                s.push.cancel(idx);
                            }
                            cx.notify();
                        }))
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(note.clone()),
                    ),
            );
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
                    .child(
                        gpui_component::h_flex()
                            .gap_2()
                            .child(
                                gpui_component::button::Button::new("pick")
                                    .label("选择文件")
                                    .on_click(cx.listener(|this: &mut Self, _e, w, cx| {
                                        this.pick_file(w, cx);
                                    })),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_sm()
                                    .child(src_label),
                            ),
                    )
                    .child(
                        gpui_component::h_flex()
                            .gap_2()
                            .child(
                                gpui_component::button::Button::new("conflict")
                                    .label(conflict.label())
                                    .on_click(cx.listener(|this: &mut Self, _e, _w, cx| {
                                        if let Ok(mut s) = this.shared.lock() {
                                            s.conflict = s.conflict.next();
                                        }
                                        cx.notify();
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
                                gpui_component::button::Button::new("start")
                                    .label(if running { "分发中…" } else { "开始分发" })
                                    .on_click(cx.listener(|this: &mut Self, _e, w, cx| {
                                        if !this.shared.lock().unwrap().running {
                                            this.start(w, cx);
                                        }
                                    })),
                            ),
                    )
                    .child(div().text_xs().text_color(cx.theme().muted_foreground).child(self.status.clone()))
                    .child(
                        gpui_component::v_flex()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .gap_2()
                            .child(div().text_xs().child("主机（勾选要分发到的机器）"))
                            .child(gpui_component::v_flex().max_h(gpui_kit::px(150.0)).overflow_hidden().child(picker))
                            .child(div().text_xs().child("进度"))
                            .child(div().flex_1().min_w_0().overflow_hidden().child(table)),
                    ),
            )
    }
}

/// 在**同一个 App** 里开推送窗口（不能起第二个 `application()`）。
pub fn open(
    cx: &mut App,
    hosts: Vec<String>,
    preselect: Option<String>,
    data_dir: PathBuf,
) {
    let bounds = gpui_kit::WindowBounds::Windowed(gpui_kit::Bounds::centered(
        None,
        gpui_kit::size(gpui_kit::px(820.0), gpui_kit::px(560.0)),
        cx,
    ));
    let opts = WindowOptions {
        window_bounds: Some(bounds),
        ..gpui_component::TitleBar::window_options()
    };
    let base = data_dir.join("push-targets");
    tracing::info!(hosts = hosts.len(), ?preselect, base = %base.display(), "push::open");
    let _ = gpui_kit::open_window(opts, cx, move |w, cx| {
        cx.new(|cx| PushWindow::new(hosts.clone(), base.clone(), preselect.clone(), w, cx))
    });
}

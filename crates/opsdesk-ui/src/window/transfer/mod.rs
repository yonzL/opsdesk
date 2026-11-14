//! 两栏传输窗口（S5 第一步）：左本地、右远程、下队列。
//!
//! 本轮范围：
//! - **左栏**读真实目录（可进子目录、返回上级、选中文件）；
//! - **右栏**在 S4 会话未实现前显示"未连接"，结构与交互先立起来；
//! - **队列**用 `state::transfer::TransferQueue`（冲突三档、续传、只重发失败）；
//! - 传输入口先用 `LocalCopyTransfer` 真复制到本地模拟目录，等协议接好只换实现。
//!
//! 设计遵循 design-guides：命令都用 `Button`（quiet 的用 ghost）、
//! 颜色只用 `cx.theme()`、选中态可见、队列空态有说明文案。

use std::path::PathBuf;

use gpui_component::ActiveTheme as _;
use gpui_component::button::ButtonVariants as _;
use gpui_kit::{App, Context, IntoElement, Render, Window, WindowOptions, div, prelude::*};

use crate::infra::local_copy::LocalCopyTransfer;
use crate::state::push_run::{HostTransfer as _, SendOutcome, SendSpec};
use crate::state::transfer::{Conflict, Direction, TaskState, TransferQueue};

pub struct TransferWindow {
    /// 本机当前目录
    local_dir: PathBuf,
    /// 本机目录条目（名, 是否目录, 大小）
    local_items: Vec<(String, bool, u64)>,
    /// 选中项（名字）
    selected: Option<String>,
    queue: TransferQueue,
    /// 模拟的目标端根目录（S4 未接前用它证明链路）
    remote_base: PathBuf,
    status: String,
}

impl TransferWindow {
    pub fn new(remote_base: PathBuf, _w: &mut Window, _cx: &mut Context<Self>) -> Self {
        let local_dir = dirs_home();
        let mut me = Self {
            local_items: Vec::new(),
            local_dir,
            selected: None,
            queue: TransferQueue::new(),
            remote_base,
            status: "选中左侧文件后点「上传」；S4 未接前传输落到本地模拟目录".into(),
        };
        me.reload_local();
        me
    }

    fn reload_local(&mut self) {
        let mut items = Vec::new();
        if let Some(parent) = self.local_dir.parent() {
            let _ = parent;
            items.push(("..".to_string(), true, 0));
        }
        if let Ok(rd) = std::fs::read_dir(&self.local_dir) {
            let mut files: Vec<(String, bool, u64)> = rd
                .filter_map(|e| e.ok())
                .filter_map(|e| {
                    let name = e.file_name().to_string_lossy().to_string();
                    let meta = e.metadata().ok()?;
                    Some((name, meta.is_dir(), meta.len()))
                })
                .collect();
            files.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
            items.extend(files);
        }
        self.local_items = items;
    }

    fn enter(&mut self, name: &str) {
        if name == ".." {
            if let Some(p) = self.local_dir.parent() {
                self.local_dir = p.to_path_buf();
            }
        } else {
            let p = self.local_dir.join(name);
            if p.is_dir() {
                self.local_dir = p;
            }
        }
        self.selected = None;
        self.reload_local();
    }

    /// 入队上传：目标端是否已有同名文件 → 交给冲突策略
    fn upload_selected(&mut self) {
        let Some(name) = self.selected.clone() else {
            self.status = "先在左侧选一个文件".into();
            return;
        };
        let src = self.local_dir.join(&name);
        if src.is_dir() {
            self.status = "目录上传暂未支持，请选文件".into();
            return;
        }
        let size = std::fs::metadata(&src).map(|m| m.len()).unwrap_or(0);
        let dst_dir = self.remote_base.clone();
        let dst = dst_dir.join(&name);
        let exists = |n: &str| dst_dir.join(n).exists();
        let queued = self
            .queue
            .enqueue(Direction::Upload, src, dst, size, exists);
        self.status = if queued {
            format!("已加入队列：{name}（{}）", self.queue.conflict().label())
        } else {
            format!("{name}：目标端已有同名文件，按「跳过」未入队")
        };
    }

    fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.queue.next_runnable() else {
            self.status = "队列里没有待传任务".into();
            return;
        };
        if !self.queue.mark_running(index) {
            return;
        }
        let task = self.queue.tasks()[index].clone();
        let spec = SendSpec {
            file_name: task.name(),
            bytes: task.size,
            sha256: crate::infra::hash::sha256_file(&task.src).unwrap_or_default(),
            resume_from: task.resume_from(),
        };
        let base = self.remote_base.clone();
        let src = task.src.clone();
        self.status = format!("正在传输 {}…", task.name());

        cx.spawn_in(window, async move |this, cx| {
            let outcome = cx
                .background_spawn(async move {
                    let mut t = LocalCopyTransfer::new(&base, &src);
                    let mut progress = |_sent: u64, _note: &str| {};
                    t.send("local", &spec, &mut progress)
                })
                .await;
            let _ = this.update_in(cx, |v: &mut Self, _w, cx| {
                match outcome {
                    SendOutcome::Sent { .. } => {
                        v.queue.finish(index, true, "完成");
                        v.status = "传输完成（SHA256 已校验）".into();
                    }
                    SendOutcome::Failed(reason) => {
                        v.queue.finish(index, false, &reason);
                        v.status = format!("传输失败：{reason}");
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

/// 用户主目录（拿不到就回落到当前目录）。
fn dirs_home() -> PathBuf {
    std::env::var("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}

fn human_size(n: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    const GB: u64 = 1024 * MB;
    if n >= GB {
        format!("{:.1} GB", n as f64 / GB as f64)
    } else if n >= MB {
        format!("{:.1} MB", n as f64 / MB as f64)
    } else if n >= KB {
        format!("{:.0} KB", n as f64 / KB as f64)
    } else {
        format!("{n} B")
    }
}

impl Render for TransferWindow {
    fn render(&mut self, _w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let faint = cx.theme().muted_foreground;
        let primary = cx.theme().primary;

        // ── 左栏：本地目录
        let mut local_list = gpui_component::v_flex().w_full().min_w_0().gap_0();
        for (name, is_dir, size) in self.local_items.clone() {
            let is_sel = self.selected.as_deref() == Some(name.as_str());
            let name_click = name.clone();
            let name_enter = name.clone();
            local_list = local_list.child(
                gpui_component::h_flex()
                    .id(gpui_kit::SharedString::from(format!("lf-{name}")))
                    .w_full()
                    .gap_2()
                    .h(gpui_kit::px(24.0))
                    .px_1()
                    .bg(if is_sel {
                        cx.theme().list_active
                    } else {
                        cx.theme().background
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .child(if is_dir {
                                format!("📁 {name}")
                            } else {
                                format!("📄 {name}")
                            }),
                    )
                    .child(
                        div()
                            .w(gpui_kit::px(70.0))
                            .text_xs()
                            .text_color(faint)
                            .child(if is_dir { String::new() } else { human_size(size) }),
                    )
                    .on_mouse_down(
                        gpui_kit::MouseButton::Left,
                        cx.listener(
                            move |this: &mut Self, e: &gpui_kit::MouseDownEvent, _w: &mut Window, cx: &mut Context<Self>| {
                            if is_dir {
                                this.enter(&name_enter);
                            } else if e.click_count >= 2 {
                                this.selected = Some(name_click.clone());
                                this.upload_selected();
                            } else {
                                this.selected = Some(name_click.clone());
                            }
                            cx.notify();
                        },
                        ),
                    ),
            );
        }

        // ── 右栏：远程（S4 未接）
        let remote_pane = gpui_component::v_flex()
            .flex_1()
            .min_w_0()
            .gap_1()
            .p_2()
            .child(div().text_xs().child("远程（被控端）"))
            .child(
                div()
                    .text_xs()
                    .text_color(faint)
                    .child("S4 会话未接入：这里将显示被控端目录，可浏览全盘"),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(faint)
                    .child(format!("当前传输落到：{}", self.remote_base.display())),
            );

        // ── 队列
        let mut rows = gpui_component::v_flex().w_full().min_w_0().gap_0();
        let tasks = self.queue.tasks().to_vec();
        if tasks.is_empty() {
            rows = rows.child(
                div()
                    .text_xs()
                    .text_color(faint)
                    .child("队列为空：左侧双击文件即可上传"),
            );
        }
        for (i, t) in tasks.iter().enumerate() {
            let color = match t.state {
                TaskState::Done => cx.theme().success,
                TaskState::Failed => cx.theme().danger,
                TaskState::Skipped | TaskState::Cancelled => faint,
                _ => cx.theme().foreground,
            };
            let idx = i;
            rows = rows.child(
                gpui_component::h_flex()
                    .id(gpui_kit::SharedString::from(format!("tq-{i}")))
                    .w_full()
                    .gap_2()
                    .h(gpui_kit::px(24.0))
                    .child(
                        div()
                            .w(gpui_kit::px(40.0))
                            .text_xs()
                            .text_color(faint)
                            .child(t.dir.label()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .child(t.name()),
                    )
                    .child(
                        div()
                            .w(gpui_kit::px(68.0))
                            .text_xs()
                            .text_color(faint)
                            .child(human_size(t.size)),
                    )
                    .child(
                        div()
                            .w(gpui_kit::px(60.0))
                            .text_xs()
                            .text_color(color)
                            .child(t.state.label()),
                    )
                    .child(
                        gpui_component::button::Button::new(gpui_kit::SharedString::from(format!(
                            "tq-cancel-{idx}"
                        )))
                        .label("取消")
                        .ghost()
                        .on_click(cx.listener(move |this: &mut Self, _e, _w, cx| {
                            this.queue.cancel(idx);
                            cx.notify();
                        })),
                    ),
            );
        }

        let (done, failed, pending, skipped, cancelled) = self.queue.summary();

        gpui_component::v_flex()
            .size_full()
            .min_w_0()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(
                gpui_component::TitleBar::new()
                    .bg(cx.theme().title_bar)
                    .child("文件传输"),
            )
            .child(
                gpui_component::v_flex()
                    .flex_1()
                    .min_w_0()
                    .p_3()
                    .gap_2()
                    .child(
                        gpui_component::h_flex()
                            .w_full()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .text_color(faint)
                                    .child(format!("本地：{}", self.local_dir.display())),
                            )
                            .child(
                                gpui_component::button::Button::new("up")
                                    .label("上传 →")
                                    .primary()
                                    .on_click(cx.listener(|this: &mut Self, _e, _w, cx| {
                                        this.upload_selected();
                                        cx.notify();
                                    })),
                            )
                            .child(
                                gpui_component::button::Button::new("conflict")
                                    .label(format!("冲突：{}", this_conflict_label(&self.queue)))
                                    .on_click(cx.listener(|this: &mut Self, _e, _w, cx| {
                                        this.queue.cycle_conflict();
                                        cx.notify();
                                    })),
                            )
                            .child(
                                gpui_component::button::Button::new("start")
                                    .label("开始传输")
                                    .on_click(cx.listener(|this: &mut Self, _e, w, cx| {
                                        this.start(w, cx);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                gpui_component::button::Button::new("retry")
                                    .label("重试失败")
                                    .ghost()
                                    .on_click(cx.listener(|this: &mut Self, _e, _w, cx| {
                                        let n = this.queue.retry_failed();
                                        this.status = format!("已重新排队 {n} 个任务");
                                        cx.notify();
                                    })),
                            )
                            .child(
                                gpui_component::button::Button::new("clear")
                                    .label("清空已完成")
                                    .ghost()
                                    .on_click(cx.listener(|this: &mut Self, _e, _w, cx| {
                                        let n = this.queue.clear_finished();
                                        this.status = format!("清掉 {n} 个已完成任务");
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        gpui_component::h_flex()
                            .w_full()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .h(gpui_kit::px(260.0))
                                    .overflow_hidden()
                                    .p_2()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(cx.theme().border)
                                    .child(gpui_component::v_flex().w_full().min_w_0().gap_0().child(
                                        div().text_xs().text_color(primary).child("本机"),
                                    ).child(local_list)),
                            )
                            .child(remote_pane),
                    )
                    .child(div().text_xs().child("队列"))
                    .child(
                        div()
                            .w_full()
                            .h(gpui_kit::px(130.0))
                            .overflow_hidden()
                            .child(rows),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(faint)
                            .child(format!(
                                "完成 {done} · 失败 {failed} · 待办 {pending} · 跳过 {skipped} · 取消 {cancelled}"
                            )),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(self.status.clone()),
                    ),
            )
    }
}

fn this_conflict_label(q: &TransferQueue) -> &'static str {
    q.conflict().label()
}

/// 打开文件传输窗口。
pub fn open(cx: &mut App, remote_base: PathBuf) {
    let bounds = gpui_kit::WindowBounds::Windowed(gpui_kit::Bounds::centered(
        None,
        gpui_kit::size(gpui_kit::px(1000.0), gpui_kit::px(700.0)),
        cx,
    ));
    let opts = WindowOptions {
        window_bounds: Some(bounds),
        window_min_size: Some(gpui_kit::size(gpui_kit::px(840.0), gpui_kit::px(560.0))),
        ..gpui_component::TitleBar::window_options()
    };
    let opened = gpui_kit::open_window(opts, cx, move |w, cx| {
        cx.new(|cx| TransferWindow::new(remote_base.clone(), w, cx))
    });
    match opened {
        Ok(_) => tracing::info!("文件传输窗口已打开"),
        Err(e) => tracing::error!(error = %format!("{e:#}"), "文件传输窗口打开失败"),
    }
}

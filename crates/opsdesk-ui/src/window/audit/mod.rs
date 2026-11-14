//! 审计日志查看窗口：只读列出最近的会话记录。
//!
//! 关注三列：**时间 / 目标 / 用的哪把密钥**，再加意图与结果。
//! 密钥相当于密码，所以"这次用的是哪把钥匙"必须一眼能看到。

use std::path::PathBuf;

use gpui_component::ActiveTheme as _;
use gpui_component::button::ButtonVariants as _;
use gpui_kit::{App, Context, IntoElement, Render, Window, WindowOptions, div, prelude::*};

use crate::infra::audit_log::{self, AuditRecord};

pub struct AuditWindow {
    dir: PathBuf,
    rows: Vec<AuditRecord>,
    status: String,
}

impl AuditWindow {
    pub fn new(dir: PathBuf, _w: &mut Window, _cx: &mut Context<Self>) -> Self {
        let rows = audit_log::tail(&dir, 200);
        let status = if rows.is_empty() {
            format!(
                "{} 里还没有审计记录（打开一次会话就会写入）",
                dir.display()
            )
        } else {
            format!("最近 {} 条（最新在上）", rows.len())
        };
        Self { dir, rows, status }
    }

    fn reload(&mut self) {
        self.rows = audit_log::tail(&self.dir, 200);
        self.status = format!("已刷新：{} 条", self.rows.len());
    }
}

impl Render for AuditWindow {
    fn render(&mut self, _w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let faint = cx.theme().muted_foreground;

        let header = gpui_component::h_flex()
            .w_full()
            .gap_2()
            .h(gpui_kit::px(26.0))
            .border_b_1()
            .border_color(cx.theme().border)
            .child(div().w(gpui_kit::px(150.0)).text_xs().child("时间"))
            .child(div().w(gpui_kit::px(150.0)).text_xs().child("目标"))
            .child(div().w(gpui_kit::px(120.0)).text_xs().child("密钥"))
            .child(div().w(gpui_kit::px(70.0)).text_xs().child("意图"))
            .child(div().w(gpui_kit::px(70.0)).text_xs().child("结果"))
            .child(div().flex_1().min_w_0().text_xs().child("说明"));

        let mut list = gpui_component::v_flex().w_full().min_w_0().gap_0();
        list = list.child(header);
        if self.rows.is_empty() {
            list = list.child(
                div()
                    .p_2()
                    .text_xs()
                    .text_color(faint)
                    .child("暂无记录"),
            );
        }
        for (i, r) in self.rows.iter().enumerate() {
            let color = if r.result == "opened" {
                cx.theme().success
            } else {
                cx.theme().danger
            };
            list = list.child(
                gpui_component::h_flex()
                    .id(gpui_kit::SharedString::from(format!("au-{i}")))
                    .w_full()
                    .gap_2()
                    .h(gpui_kit::px(24.0))
                    .child(
                        div()
                            .w(gpui_kit::px(150.0))
                            .flex_shrink_0()
                            .truncate()
                            .text_xs()
                            .text_color(faint)
                            .child(r.ts.clone()),
                    )
                    .child(
                        div()
                            .w(gpui_kit::px(150.0))
                            .flex_shrink_0()
                            .truncate()
                            .text_xs()
                            .child(r.target.clone()),
                    )
                    .child(
                        div()
                            .w(gpui_kit::px(120.0))
                            .flex_shrink_0()
                            .truncate()
                            .text_xs()
                            .child(if r.key_name.is_empty() {
                                "（默认）".to_string()
                            } else {
                                r.key_name.clone()
                            }),
                    )
                    .child(
                        div()
                            .w(gpui_kit::px(70.0))
                            .flex_shrink_0()
                            .text_xs()
                            .child(if r.intent == "monitor" { "监视" } else { "控制" }),
                    )
                    .child(
                        div()
                            .w(gpui_kit::px(70.0))
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(color)
                            .child(r.result.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(faint)
                            .child(r.note.clone()),
                    ),
            );
        }

        gpui_component::v_flex()
            .size_full()
            .min_w_0()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(
                gpui_component::TitleBar::new()
                    .bg(cx.theme().title_bar)
                    .child("审计日志"),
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
                                gpui_component::button::Button::new("refresh")
                                    .label("刷新")
                                    .primary()
                                    .on_click(cx.listener(|this: &mut Self, _e, _w, cx| {
                                        this.reload();
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .text_color(faint)
                                    .child(self.dir.display().to_string()),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .child(list),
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

/// 打开审计日志窗口。
pub fn open(cx: &mut App, dir: PathBuf) {
    let bounds = gpui_kit::WindowBounds::Windowed(gpui_kit::Bounds::centered(
        None,
        gpui_kit::size(gpui_kit::px(900.0), gpui_kit::px(560.0)),
        cx,
    ));
    let opts = WindowOptions {
        window_bounds: Some(bounds),
        window_min_size: Some(gpui_kit::size(gpui_kit::px(760.0), gpui_kit::px(420.0))),
        ..gpui_component::TitleBar::window_options()
    };
    let opened = gpui_kit::open_window(opts, cx, move |w, cx| {
        cx.new(|cx| AuditWindow::new(dir.clone(), w, cx))
    });
    match opened {
        Ok(_) => tracing::info!("审计窗口已打开"),
        Err(e) => tracing::error!(error = %format!("{e:#}"), "审计窗口打开失败"),
    }
}

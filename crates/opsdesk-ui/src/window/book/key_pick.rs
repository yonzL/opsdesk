//! 选择密钥：官方 `Select` 组件（不是自绘下拉）。
//!
//! 用途：给某台主机指定"用哪把密钥"。列表来自 `keys.json`，第一项是「（默认密钥）」。
//! 客户端只是选钥匙——能不能操作仍由服务端按公钥角色裁决。

use gpui_component::ActiveTheme as _;
use gpui_component::button::ButtonVariants as _;
use gpui_component::select::{Select, SelectState};
use gpui_kit::{App, Context, IntoElement, Render, SharedString, Window, WindowOptions, div, prelude::*};

/// 第一项：留空 = 用默认密钥。
const DEFAULT_LABEL: &str = "（默认密钥）";

pub struct KeyPickWindow {
    select: gpui_kit::Entity<SelectState<Vec<SharedString>>>,
    /// 目标主机地址（标题里显示，便于确认在改哪台）
    target: String,
    /// 回写目标
    book: gpui_kit::WeakEntity<crate::window::book::BookWindow>,
    group: usize,
    host: usize,
}

impl KeyPickWindow {
    pub fn new(
        keys: Vec<String>,
        current: Option<String>,
        target: String,
        book: gpui_kit::WeakEntity<crate::window::book::BookWindow>,
        group: usize,
        host: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut items: Vec<SharedString> = vec![DEFAULT_LABEL.into()];
        items.extend(keys.into_iter().map(SharedString::from));
        let cur = current.unwrap_or_default();
        let index = if cur.trim().is_empty() {
            Some(gpui_component::IndexPath::default())
        } else {
            items
                .iter()
                .position(|i| i.as_ref() == cur)
                .map(|row| gpui_component::IndexPath::default().row(row))
                .or(Some(gpui_component::IndexPath::default()))
        };
        let select = cx.new(|cx| SelectState::new(items, index, window, cx));
        Self {
            select,
            target,
            book,
            group,
            host,
        }
    }
}

impl Render for KeyPickWindow {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let faint = cx.theme().muted_foreground;

        gpui_component::v_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(
                gpui_component::TitleBar::new()
                    .bg(cx.theme().title_bar)
                    .child("选择密钥"),
            )
            .child(
                gpui_component::v_flex()
                    .flex_1()
                    .min_w_0()
                    .p_3()
                    .gap_3()
                    .child(
                        div()
                            .text_xs()
                            .text_color(faint)
                            .child(format!("主机：{}", self.target)),
                    )
                    .child(div().w_full().child(Select::new(&self.select).w_full()))
                    .child(
                        div()
                            .text_xs()
                            .text_color(faint)
                            .child("留空=默认密钥；能否操作由服务端给这把公钥绑的角色决定"),
                    )
                    .child(
                        gpui_component::h_flex()
                            .w_full()
                            .justify_end()
                            .gap_2()
                            .child(
                                gpui_component::button::Button::new("key-cancel")
                                    .label("取消")
                                    .ghost()
                                    .on_click(cx.listener(|_t: &mut Self, _e, w, _cx| {
                                        w.remove_window();
                                    })),
                            )
                            .child(
                                gpui_component::button::Button::new("key-ok")
                                    .label("确定")
                                    .primary()
                                    .on_click(cx.listener(|this: &mut Self, _e, w, cx| {
                                        let picked = this
                                            .select
                                            .read(cx)
                                            .selected_value()
                                            .map(|v| v.to_string())
                                            .unwrap_or_default();
                                        let value = if picked == DEFAULT_LABEL {
                                            None
                                        } else if picked.trim().is_empty() {
                                            None
                                        } else {
                                            Some(picked)
                                        };
                                        let g = this.group;
                                        let h = this.host;
                                        let _ = this.book.update(cx, |book, cx| {
                                            book.set_host_key(g, h, value, cx);
                                        });
                                        w.remove_window();
                                    })),
                            ),
                    ),
            )
    }
}

/// 打开「选择密钥」窗口。
pub fn open(
    cx: &mut App,
    keys: Vec<String>,
    current: Option<String>,
    target: String,
    book: gpui_kit::WeakEntity<crate::window::book::BookWindow>,
    group: usize,
    host: usize,
) {
    let bounds = gpui_kit::WindowBounds::Windowed(gpui_kit::Bounds::centered(
        None,
        gpui_kit::size(gpui_kit::px(440.0), gpui_kit::px(320.0)),
        cx,
    ));
    let opts = WindowOptions {
        window_bounds: Some(bounds),
        is_resizable: false,
        ..gpui_component::TitleBar::window_options()
    };
    let opened = gpui_kit::open_window(opts, cx, move |w, cx| {
        cx.new(|cx| {
            KeyPickWindow::new(
                keys.clone(),
                current.clone(),
                target.clone(),
                book.clone(),
                group,
                host,
                w,
                cx,
            )
        })
    });
    match opened {
        Ok(_) => tracing::info!("选择密钥窗口已打开"),
        Err(e) => tracing::error!(error = %format!("{e:#}"), "选择密钥窗口打开失败"),
    }
}

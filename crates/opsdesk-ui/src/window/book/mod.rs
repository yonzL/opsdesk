//! 通讯录窗口：标题栏 + 搜索行 + 分组/主机列表。
//!
//! 只做两件事：把 [`BookState`] 画出来、把用户动作翻译成状态修改。
//! 不做 I/O（落盘走 `state::book::BookState::save` → `infra::book_io`）。

use gpui_component::ActiveTheme as _;
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_kit::{
    App, Context, IntoElement, MouseButton, Render, Window, WindowOptions, div, prelude::*,
};

pub mod edit;

use crate::state::book::BookState;

pub struct BookWindow {
    state: BookState,
    search: gpui_kit::Entity<InputState>,
    _search_sub: gpui_kit::Subscription,
}

impl BookWindow {
    pub fn new(book_path: std::path::PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = BookState::load(book_path);
        let search = cx.new(|cx| {
            InputState::new(window, cx).placeholder("搜索主机名 / IP / 分组名")
        });
        let _search_sub = cx.subscribe(
            &search,
            |this: &mut Self, _p, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    let text = this.search.read(cx).value().to_string();
                    this.state.set_filter(text);
                    cx.notify();
                }
            },
        );
        Self {
            state,
            search,
            _search_sub,
        }
    }

    /// 首次运行：磁盘上没有通讯录时建一个默认分组，避免界面全空。
    pub fn ensure_seed(&mut self) -> anyhow::Result<()> {
        if self.state.groups().is_empty() {
            self.state.add_group("默认分组");
            self.state.save_force()?;
        }
        Ok(())
    }

    fn save_or_log(&mut self) {
        if let Err(e) = self.state.save() {
            tracing::error!(error = %format!("{e:#}"), "写通讯录失败");
        }
    }

    fn group_row(&self, gi: usize, name: &str, hosts: usize, open: bool, selected: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let theme_bg: gpui_kit::Hsla = if selected {
            cx.theme().list_active
        } else {
            cx.theme().background
        };
        let muted = cx.theme().muted_foreground;
        let fg = cx.theme().foreground;
        let id = gpui_kit::SharedString::from(format!("grp-{gi}"));

        div()
            .id(id)
            .w_full()
            .h(gpui_kit::px(30.0))
            .px_2()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .bg(theme_bg)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this: &mut Self, _e, _w, cx| {
                    let new_open = !this.state.groups()[gi].open;
                    if this.state.set_group_open(gi, new_open) {
                        this.save_or_log();
                    }
                    cx.notify();
                }),
            )
            .child(
                gpui_component::h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .child(
                        gpui_component::Icon::new(if open {
                            gpui_kit::assets::IconName::ChevronDown
                        } else {
                            gpui_kit::assets::IconName::ChevronRight
                        })
                        .w(gpui_kit::px(14.0))
                        .h(gpui_kit::px(14.0))
                        .flex_shrink_0()
                        .text_color(muted),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .font_weight(gpui_kit::FontWeight::BOLD)
                            .text_color(fg)
                            .child(format!("{name}  ({hosts})")),
                    ),
            )
    }
}

impl Render for BookWindow {
    fn render(&mut self, _w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let visible = self
            .state
            .visible()
            .into_iter()
            .map(|(gi, group, hosts)| {
                (
                    gi,
                    group.name.clone(),
                    group.open,
                    hosts
                        .into_iter()
                        .map(|(hi, h)| (hi, h.name.clone(), h.addr.clone(), h.note.clone()))
                        .collect::<Vec<_>>(),
                )
            })
            .collect::<Vec<_>>();
        let selected = self.state.selected();
        let total = self.state.host_count();

        let mut list = gpui_component::v_flex().w_full().min_w_0().gap_0();
        if visible.is_empty() {
            list = list.child(
                div()
                    .p_3()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("没有匹配的主机"),
            );
        }
        for (gi, gname, open, hosts) in visible {
            let group_selected = selected.is_some_and(|(g, _)| g == gi);
            list = list.child(self.group_row(gi, &gname, hosts.len(), open, group_selected, cx));
            if !open {
                continue;
            }
            for (hi, name, addr, note) in hosts {
                let is_sel = selected == Some((gi, hi));
                let bg: gpui_kit::Hsla = if is_sel {
                    cx.theme().list_active
                } else {
                    cx.theme().background
                };
                let muted = cx.theme().muted_foreground;
                let tip = if note.is_empty() {
                    addr.clone()
                } else {
                    format!("{note}\n{addr}")
                };
                // 单行只显示主机名（决策 U2），其余信息走官方 tooltip
                list = list.child(
                    div()
                        .id(gpui_kit::SharedString::from(format!("host-{gi}-{hi}")))
                        .w_full()
                        .min_w_0()
                        .h(gpui_kit::px(30.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this: &mut Self, _e, _w, cx| {
                                this.state.select(gi, hi);
                                cx.notify();
                            }),
                        )
                        .child(
                            gpui_component::button::Button::new(
                                gpui_kit::SharedString::from(format!("row-{gi}-{hi}")),
                            )
                            .h(gpui_kit::px(30.0))
                            .w_full()
                            .bg(bg)
                            .tooltip(tip)
                            .child(
                                gpui_component::h_flex()
                                    .w_full()
                                    .min_w_0()
                                    .gap_2()
                                    .pl_4()
                                    .child(
                                        div()
                                            .w_2()
                                            .h_2()
                                            .rounded_full()
                                            .flex_shrink_0()
                                            .bg(muted),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_sm()
                                            .child(name),
                                    ),
                            ),
                        ),
                );
            }
        }

        gpui_component::v_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(
                gpui_component::TitleBar::new()
                    .bg(cx.theme().title_bar)
                    .text_color(cx.theme().foreground)
                    .child("opsdesk"),
            )
            .child(
                gpui_component::h_flex()
                    .w_full()
                    .px_3()
                    .pt_3()
                    .pb_2()
                    .gap_2()
                    .child(
                        div()
                            .w_64()
                            .min_w_0()
                            .child(
                                Input::new(&self.search).prefix(
                                    gpui_component::Icon::new(
                                        gpui_kit::assets::IconName::Search,
                                    )
                                    .w(gpui_kit::px(14.0))
                                    .h(gpui_kit::px(14.0))
                                    .text_color(cx.theme().muted_foreground),
                                ),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("{total} 台")),
                    ),
            )
            .child(div().flex_1().min_w_0().overflow_hidden().child(list))
    }
}

/// 打开通讯录窗口（S1 入口）。
pub fn run(book_path: std::path::PathBuf, pref: crate::app::ThemePreference) -> anyhow::Result<()> {
    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx: &mut App| {
            gpui_kit::init(cx);
            gpui_component::init(cx);
            gpui_component::Theme::change(pref.mode(), None, cx);

            let bounds = gpui_kit::WindowBounds::Windowed(gpui_kit::Bounds::centered(
                None,
                gpui_kit::size(gpui_kit::px(520.0), gpui_kit::px(820.0)),
                cx,
            ));
            let opts = WindowOptions {
                window_bounds: Some(bounds),
                ..gpui_component::TitleBar::window_options()
            };
            let path = book_path.clone();
            let _ = gpui_kit::open_window(opts, cx, move |w, cx| {
                let mut view = cx.new(|cx| BookWindow::new(path.clone(), w, cx));
                // 首次运行建默认分组
                let _ = view.update(cx, |v: &mut BookWindow, _cx| {
                    let _ = v.ensure_seed();
                });
                view
            });
        });
    Ok(())
}

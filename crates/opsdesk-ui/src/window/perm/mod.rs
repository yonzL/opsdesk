//! 密钥设置窗口：登记**密钥名称 → 角色 → 私钥文件**，并设默认密钥。
//!
//! 权限不在这里配置——它由**被控端**按公钥裁决。这里只回答一个问题：
//! "通讯录里写的密钥名称，对应哪把私钥、是控制还是监视"。
//!
//! 另外维护 TOFU 的信任目标（可解绑）。

use std::path::PathBuf;

use gpui_component::ActiveTheme as _;
use gpui_component::button::ButtonVariants as _;
use gpui_kit::{App, Context, IntoElement, Render, Window, WindowOptions, div, prelude::*};

use crate::infra::perm_io::PermFile;
use crate::state::perm::{KeyRegistry, Role};

pub struct PermWindow {
    reg: KeyRegistry,
    path: PathBuf,
    /// 通讯录里出现过的密钥名称（提示"哪些名字还没登记"）
    used_names: Vec<String>,
    /// 加载时发现的同名多角色冲突
    conflicts: Vec<String>,
    status: String,
}

impl PermWindow {
    pub fn new(
        reg: KeyRegistry,
        path: PathBuf,
        used_names: Vec<String>,
        conflicts: Vec<String>,
        _w: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Self {
        let status = if conflicts.is_empty() {
            "改动即时生效；点「保存」写入 keys.json".to_string()
        } else {
            format!(
                "⚠ 这些名称在文件里配了两种角色，已按更严格的「监视」处理：{}",
                conflicts.join("、")
            )
        };
        Self {
            reg,
            path,
            used_names,
            conflicts,
            status,
        }
    }

    fn save(&mut self) {
        match PermFile::from_registry(&self.reg).save(&self.path) {
            Ok(()) => {
                self.status = format!("已保存到 {}", self.path.display());
                tracing::info!(path = %self.path.display(), "密钥表已保存");
            }
            Err(e) => {
                self.status = format!("保存失败: {e}");
                tracing::error!(error = %format!("{e:#}"), "保存密钥表失败");
            }
        }
    }
}

impl Render for PermWindow {
    fn render(&mut self, _w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let faint = cx.theme().muted_foreground;
        let primary = cx.theme().primary;

        // ── 密钥表
        let keys = self.reg.keys().to_vec();
        let default_name = self.reg.default_key().map(|s| s.to_string());
        let mut list = gpui_component::v_flex().w_full().min_w_0().gap_1();
        if keys.is_empty() {
            list = list.child(
                div()
                    .text_xs()
                    .text_color(faint)
                    .child("还没有密钥：这里登记的名字要与通讯录「密钥名称」一致"),
            );
        }
        for k in keys {
            let is_default = default_name.as_deref() == Some(k.name.as_str());
            let name_toggle = k.name.clone();
            let role_toggle = k.name.clone();
            let color = match k.role {
                Role::Control => primary,
                Role::Monitor => faint,
            };
            list = list.child(
                gpui_component::h_flex()
                    .w_full()
                    .gap_2()
                    .h(gpui_kit::px(30.0))
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        div()
                            .w(gpui_kit::px(26.0))
                            .text_sm()
                            .child(if is_default { "★" } else { " " }),
                    )
                    .child(div().w(gpui_kit::px(180.0)).min_w_0().truncate().text_sm().child(k.name.clone()))
                    .child(
                        div()
                            .w(gpui_kit::px(70.0))
                            .text_sm()
                            .text_color(color)
                            .child(k.role.label()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(faint)
                            .child(if k.path.is_empty() {
                                "（未登记私钥路径）".to_string()
                            } else {
                                k.path.clone()
                            }),
                    )
                    .child(
                        gpui_component::button::Button::new(gpui_kit::SharedString::from(format!(
                            "role-{}",
                            k.name
                        )))
                        .label("切换角色").ghost()
                        .on_click(cx.listener(move |this: &mut Self, _e, _w, cx| {
                            if let Some(cur) = this.reg.get(&role_toggle) {
                                let next = match cur.role {
                                    Role::Control => Role::Monitor,
                                    Role::Monitor => Role::Control,
                                };
                                let mut spec = cur.clone();
                                spec.role = next;
                                this.reg.upsert(spec);
                                this.status = match next {
                                    Role::Monitor => "已改成监视：这台机器用这把钥匙时只能看".into(),
                                    Role::Control => "已改成控制：这台机器用这把钥匙时可操作".into(),
                                };
                            }
                            cx.notify();
                        })),
                    )
                    .child(
                        gpui_component::button::Button::new(gpui_kit::SharedString::from(format!(
                            "def-{}",
                            k.name
                        )))
                        .label("设为默认").ghost()
                        .on_click(cx.listener(move |this: &mut Self, _e, _w, cx| {
                            this.reg.set_default(Some(name_toggle.clone()));
                            this.status = "已设为默认密钥（通讯录未填密钥名时用它）".into();
                            cx.notify();
                        })),
                    ),
            );
        }

        // ── 信任目标
        let mut hosts: Vec<(String, String)> = self
            .reg
            .hosts()
            .map(|(t, fp)| (t.clone(), fp.clone()))
            .collect();
        hosts.sort();
        let host_count = hosts.len();
        let mut host_list = gpui_component::v_flex().w_full().min_w_0().gap_1();
        if hosts.is_empty() {
            host_list = host_list.child(
                div()
                    .text_xs()
                    .text_color(faint)
                    .child("还没有信任的目标：首次连接时按提示手工绑定指纹"),
            );
        }
        for (t, fp) in hosts {
            let t_unbind = t.clone();
            host_list = host_list.child(
                gpui_component::h_flex()
                    .w_full()
                    .gap_2()
                    .h(gpui_kit::px(26.0))
                    .child(div().w(gpui_kit::px(220.0)).truncate().text_sm().child(t))
                    .child(
                        div()
                            .w(gpui_kit::px(170.0))
                            .text_xs()
                            .text_color(faint)
                            .child(shorten(&fp)),
                    )
                    .child(
                        gpui_component::button::Button::new(gpui_kit::SharedString::from(format!(
                            "unbind-{t_unbind}"
                        )))
                        .label("解绑").ghost()
                        .on_click(cx.listener(move |this: &mut Self, _e, _w, cx| {
                            this.reg.unbind_host(&t_unbind);
                            this.status = "已解绑：下次连这台会要求重新绑定".into();
                            cx.notify();
                        })),
                    ),
            );
        }

        // 通讯录里用到但没登记的名字
        let unregistered: Vec<String> = self
            .used_names
            .iter()
            .filter(|n| !n.trim().is_empty() && self.reg.get(n).is_none())
            .cloned()
            .collect();

        let control_count = self
            .reg
            .keys()
            .iter()
            .filter(|k| k.role == Role::Control)
            .count();
        let monitor_count = self.reg.key_count() - control_count;

        let mut root = gpui_component::v_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(
                gpui_component::TitleBar::new()
                    .bg(cx.theme().title_bar)
                    .child("密钥设置"),
            )
            .child(
                gpui_component::v_flex()
                    .flex_1()
                    .min_w_0()
                    .p_3()
                    .gap_2()
                    .child(div().text_xs().child(format!(
                        "控制密钥 {control_count} 把 · 监视密钥 {monitor_count} 把 · 默认：{} · 信任目标 {host_count} 个",
                        default_name.clone().unwrap_or_else(|| "（未设置）".into())
                    )))
                    .child(div().text_xs().text_color(faint).child(
                        "角色只在控制端用于提示：真正能做什么由被控端按公钥裁决——绑定监视公钥的主机不响应控制消息",
                    )),
            )
            .child(
                gpui_component::v_flex()
                    .flex_1()
                    .min_w_0()
                    .px_3()
                    .gap_2()
                    .child(list)
                    .child(
                        gpui_component::h_flex().gap_2().child(
                            gpui_component::button::Button::new("save")
                                .label("保存")
                                .primary()
                                .on_click(cx.listener(|this: &mut Self, _e, _w, cx| {
                                    this.save();
                                    cx.notify();
                                })),
                        ),
                    )
                    .child(div().text_xs().child("信任的目标指纹（known_hosts）"))
                    .child(
                        div()
                            .w_full()
                            .h(gpui_kit::px(190.0))
                            .overflow_hidden()
                            .child(host_list),
                    ),
            );

        if !self.conflicts.is_empty() {
            root = root.child(
                div()
                    .px_3()
                    .pb_1()
                    .text_xs()
                    .text_color(cx.theme().danger)
                    .child(format!("⚠ 同名多角色：{}", self.conflicts.join("、"))),
            );
        }
        if !unregistered.is_empty() {
            root = root.child(
                div()
                    .px_3()
                    .pb_1()
                    .text_xs()
                    .text_color(cx.theme().warning)
                    .child(format!(
                        "通讯录里用到但未登记的密钥名称：{}",
                        unregistered.join("、")
                    )),
            );
        }
        root.child(
            div()
                .px_3()
                .pb_2()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(self.status.clone()),
        )
    }
}

fn shorten(s: &str) -> String {
    let body = s.strip_prefix("SHA256:").unwrap_or(s);
    if body.len() > 18 {
        format!("{}…", &body[..18])
    } else {
        body.to_string()
    }
}

/// 打开密钥设置窗口。
pub fn open(
    cx: &mut App,
    reg: KeyRegistry,
    path: PathBuf,
    used_names: Vec<String>,
    conflicts: Vec<String>,
) {
    let bounds = gpui_kit::WindowBounds::Windowed(gpui_kit::Bounds::centered(
        None,
        gpui_kit::size(gpui_kit::px(900.0), gpui_kit::px(620.0)),
        cx,
    ));
    let opts = WindowOptions {
        window_bounds: Some(bounds),
        window_min_size: Some(gpui_kit::size(gpui_kit::px(780.0), gpui_kit::px(500.0))),
        ..gpui_component::TitleBar::window_options()
    };
    let opened = gpui_kit::open_window(opts, cx, move |w, cx| {
        cx.new(|cx| {
            PermWindow::new(
                reg.clone(),
                path.clone(),
                used_names.clone(),
                conflicts.clone(),
                w,
                cx,
            )
        })
    });
    match opened {
        Ok(_) => tracing::info!("密钥设置窗口已打开"),
        Err(e) => tracing::error!(error = %format!("{e:#}"), "密钥设置窗口打开失败"),
    }
}

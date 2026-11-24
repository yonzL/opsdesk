//! 密钥设置窗口：**像管理密码一样管理密钥**——名字 + 私钥路径 + 备注 + 默认项。
//!
//! 没有角色切换：能不能操作由**服务端**按公钥绑定的角色决定。
//! 这里只回答"我有哪几把钥匙、通讯录默认用哪把"。

use std::path::PathBuf;

use gpui_component::ActiveTheme as _;
use gpui_component::button::ButtonVariants as _;
use gpui_kit::{App, Context, IntoElement, Render, Window, WindowOptions, div, prelude::*};

use crate::infra::perm_io::PermFile;
use crate::state::perm::{KeyRegistry, KeySpec};

pub struct PermWindow {
    reg: KeyRegistry,
    path: PathBuf,
    /// 通讯录里出现过、但这里没登记的名称（提示用）
    used_names: Vec<String>,
    status: String,
}

impl PermWindow {
    pub fn new(
        reg: KeyRegistry,
        path: PathBuf,
        used_names: Vec<String>,
        _w: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Self {
        Self {
            reg,
            path,
            used_names,
            status: "改动即时生效；点「保存」写入 keys.json".into(),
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

    /// 导入一把密钥：弹系统文件对话框（后台线程），拿到路径后按文件名建一条记录。
    fn import_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            let picked = cx
                .background_spawn(async move {
                    crate::infra::file_dialog::pick_file("选择私钥文件")
                })
                .await;
            let Some(p) = picked else {
                return;
            };
            let name = p
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "未命名密钥".into());
            let r = this.update_in(cx, |v: &mut Self, _w, cx| {
                v.reg.upsert(KeySpec {
                    name: name.clone(),
                    path: p.display().to_string(),
                    note: String::new(),
                });
                // 第一把导入的密钥自动成为默认
                if v.reg.default_key().is_none() {
                    v.reg.set_default(Some(name.clone()));
                }
                v.status = format!("已导入密钥「{name}」");
                cx.notify();
            });
            if r.is_err() {
                tracing::warn!("密钥窗已关闭，界面回写被丢弃");
            }
        })
        .detach();
    }
}

impl Render for PermWindow {
    fn render(&mut self, _w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let faint = cx.theme().muted_foreground;
        let default_name = self.reg.default_key().map(|s| s.to_string());
        let keys = self.reg.keys().to_vec();

        let mut list = gpui_component::v_flex().w_full().min_w_0().gap_1();
        if keys.is_empty() {
            list = list.child(
                div()
                    .text_xs()
                    .text_color(faint)
                    .child("还没有密钥：点「导入密钥」选私钥文件，名字要跟通讯录里填的一致"),
            );
        }
        for k in keys {
            let is_default = default_name.as_deref() == Some(k.name.as_str());
            let for_default = k.name.clone();
            let for_remove = k.name.clone();
            list = list.child(
                gpui_component::h_flex()
                    .w_full()
                    .gap_2()
                    .h(gpui_kit::px(32.0))
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        div()
                            .w(gpui_kit::px(22.0))
                            .text_sm()
                            .text_color(if is_default {
                                cx.theme().primary
                            } else {
                                faint
                            })
                            .child(if is_default { "★" } else { "" }),
                    )
                    .child(
                        div()
                            .w(gpui_kit::px(170.0))
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .child(k.name.clone()),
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
                        div()
                            .w(gpui_kit::px(120.0))
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(faint)
                            .child(k.note.clone()),
                    )
                    .child(
                        gpui_component::button::Button::new(gpui_kit::SharedString::from(format!(
                            "def-{}",
                            k.name
                        )))
                        .label(if is_default { "已是默认" } else { "设为默认" })
                        .ghost()
                        .on_click(cx.listener(move |this: &mut Self, _e, _w, cx| {
                            this.reg.set_default(Some(for_default.clone()));
                            this.status = "已设为默认密钥（通讯录未填密钥名时用它）".into();
                            cx.notify();
                        })),
                    )
                    .child(
                        gpui_component::button::Button::new(gpui_kit::SharedString::from(format!(
                            "rm-{}",
                            k.name
                        )))
                        .label("移除")
                        .ghost()
                        .on_click(cx.listener(move |this: &mut Self, _e, _w, cx| {
                            this.reg.remove(&for_remove);
                            this.status = format!("已移除密钥「{for_remove}」");
                            cx.notify();
                        })),
                    ),
            );
        }

        // 信任目标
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
                        .label("解绑")
                        .ghost()
                        .on_click(cx.listener(move |this: &mut Self, _e, _w, cx| {
                            this.reg.unbind_host(&t_unbind);
                            this.status = "已解绑：下次连这台会要求重新绑定".into();
                            cx.notify();
                        })),
                    ),
            );
        }

        let unregistered: Vec<String> = self
            .used_names
            .iter()
            .filter(|n| !n.trim().is_empty() && self.reg.get(n).is_none())
            .cloned()
            .collect();

        let mut root = gpui_component::v_flex()
            .size_full()
            .min_w_0()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(
                gpui_component::TitleBar::new()
                    .bg(cx.theme().title_bar)
                    .child("密钥设置"),
            )
            .child(
                gpui_component::v_flex()
                    .w_full()
                    .min_w_0()
                    .p_3()
                    .gap_2()
                    .child(div().text_xs().child(format!(
                        "密钥 {} 把 · 默认：{} · 信任目标 {} 个",
                        self.reg.key_count(),
                        default_name.clone().unwrap_or_else(|| "（未设置）".into()),
                        host_count
                    )))
                    .child(div().text_xs().text_color(faint).child(
                        "客户端只保管密钥；能不能操作由服务端给这把公钥绑的角色（控制/监视）决定",
                    ))
                    .child(
                        gpui_component::h_flex()
                            .gap_2()
                            .child(
                                gpui_component::button::Button::new("import")
                                    .label("导入密钥")
                                    .primary()
                                    .on_click(cx.listener(|this: &mut Self, _e, w, cx| {
                                        this.import_key(w, cx);
                                    })),
                            )
                            .child(
                                gpui_component::button::Button::new("save")
                                    .label("保存")
                                    .on_click(cx.listener(|this: &mut Self, _e, _w, cx| {
                                        this.save();
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(list)
                    .child(div().text_xs().child("信任的目标指纹（known_hosts）"))
                    .child(
                        div()
                            .w_full()
                            .h(gpui_kit::px(180.0))
                            .overflow_hidden()
                            .child(host_list),
                    ),
            );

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
pub fn open(cx: &mut App, reg: KeyRegistry, path: PathBuf, used_names: Vec<String>) {
    let bounds = gpui_kit::WindowBounds::Windowed(gpui_kit::Bounds::centered(
        None,
        gpui_kit::size(gpui_kit::px(900.0), gpui_kit::px(600.0)),
        cx,
    ));
    let opts = WindowOptions {
        window_bounds: Some(bounds),
        window_min_size: Some(gpui_kit::size(gpui_kit::px(780.0), gpui_kit::px(480.0))),
        ..gpui_component::TitleBar::window_options()
    };
    let opened = gpui_kit::open_window(opts, cx, move |w, cx| {
        cx.new(|cx| PermWindow::new(reg.clone(), path.clone(), used_names.clone(), w, cx))
    });
    match opened {
        Ok(_) => tracing::info!("密钥设置窗口已打开"),
        Err(e) => tracing::error!(error = %format!("{e:#}"), "密钥设置窗口打开失败"),
    }
}

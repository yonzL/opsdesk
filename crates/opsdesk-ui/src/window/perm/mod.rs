//! 权限窗口（简化版）：**两把钥匙 + 角色 + 信任目标**。
//!
//! 简化后这里没有能力矩阵了：
//! - 每把钥匙只有一个角色（控制 / 监视），角色决定能做什么；
//! - 监视 = 只能看 + 截图；控制 = 全功能；
//! - TOFU 的信任目标单独列出来，可解绑。
//!
//! 判定逻辑全在 `state::perm`，界面只负责编辑并落盘。

use std::path::PathBuf;

use gpui_component::ActiveTheme as _;
use gpui_kit::{App, Context, IntoElement, Render, Window, WindowOptions, div, prelude::*};

use crate::infra::perm_io::PermFile;
use crate::state::perm::{Authorizer, Role};

pub struct PermWindow {
    auth: Authorizer,
    path: PathBuf,
    /// 加载时就发现的重复指纹（同一把钥匙占两个角色）
    dup_keys: Vec<String>,
    /// 通讯录里的目标（用于提示"哪些目标还没绑定指纹"）
    book_targets: Vec<String>,
    status: String,
}

impl PermWindow {
    pub fn new(
        auth: Authorizer,
        path: PathBuf,
        book_targets: Vec<String>,
        dup_keys: Vec<String>,
        _w: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Self {
        let status = if dup_keys.is_empty() {
            "改动即时生效；点「保存」写入 keys.json".to_string()
        } else {
            format!(
                "⚠ keys.json 里这些指纹配了两种角色，已按更严格的「监视」处理：{}",
                dup_keys.join("、")
            )
        };
        Self {
            auth,
            path,
            book_targets,
            dup_keys,
            status,
        }
    }

    fn save(&mut self) {
        match PermFile::from_authorizer(&self.auth).save(&self.path) {
            Ok(()) => {
                self.status = format!("已保存到 {}", self.path.display());
                tracing::info!(path = %self.path.display(), "钥匙表已保存");
            }
            Err(e) => {
                self.status = format!("保存失败: {e}");
                tracing::error!(error = %format!("{e:#}"), "保存钥匙表失败");
            }
        }
    }
}

impl Render for PermWindow {
    fn render(&mut self, _w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let faint = cx.theme().muted_foreground;
        let primary = cx.theme().primary;

        // ── 钥匙列表：每行 指纹 + 备注 + 角色切换
        let keys = self.auth.keys().to_vec();
        let mut key_list = gpui_component::v_flex().w_full().min_w_0().gap_1();
        if keys.is_empty() {
            key_list = key_list.child(
                div()
                    .text_xs()
                    .text_color(faint)
                    .child("还没有公钥：导入控制钥匙与监视钥匙各一把"),
            );
        }
        for k in keys {
            let fp_short = short_fp(&k.fp);
            let fp_toggle = k.fp.clone();
            let role = k.role;
            let label_color = match role {
                Role::Control => primary,
                Role::Monitor => faint,
            };
            key_list = key_list.child(
                gpui_component::h_flex()
                    .w_full()
                    .gap_2()
                    .h(gpui_kit::px(30.0))
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        div()
                            .w(gpui_kit::px(120.0))
                            .text_sm()
                            .text_color(label_color)
                            .child(role.label()),
                    )
                    .child(
                        div()
                            .w(gpui_kit::px(220.0))
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .child(k.label.clone()),
                    )
                    .child(div().w(gpui_kit::px(160.0)).text_xs().text_color(faint).child(fp_short))
                    .child(
                        gpui_component::button::Button::new(gpui_kit::SharedString::from(format!(
                            "role-{}",
                            k.fp
                        )))
                        .label("切换角色")
                        .on_click(cx.listener(move |this: &mut Self, _e, _w, cx| {
                            let next = match this.auth.role_of(&fp_toggle) {
                                Some(Role::Control) => Role::Monitor,
                                _ => Role::Control,
                            };
                            let fp2 = fp_toggle.clone();
                            this.auth.set_role(&fp2, next);
                            this.status = match next {
                                Role::Monitor => {
                                    "已改成监视：这把钥匙将失去控制/传文件/剪贴板权限（已建立的会话要重连才生效）".into()
                                }
                                Role::Control => {
                                    "已改成控制：这把钥匙将获得全部权限（已建立的会话要重连才生效）".into()
                                }
                            };
                            cx.notify();
                        })),
                    ),
            );
        }

        // ── 信任目标
        let mut hosts: Vec<(String, String)> = self
            .auth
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
                    .child(div().w(gpui_kit::px(240.0)).truncate().text_sm().child(t))
                    .child(div().w(gpui_kit::px(160.0)).text_xs().text_color(faint).child(short_fp(&fp)))
                    .child(
                        gpui_component::button::Button::new(gpui_kit::SharedString::from(format!(
                            "unbind-{t_unbind}"
                        )))
                        .label("解绑")
                        .on_click(cx.listener(move |this: &mut Self, _e, _w, cx| {
                            this.auth.unbind_host(&t_unbind);
                            this.status = "已解绑：下次连这台会要求重新绑定".into();
                            cx.notify();
                        })),
                    ),
            );
        }

        // 通讯录里还没绑定的目标（提示用）
        let unbound: Vec<String> = self
            .book_targets
            .iter()
            .filter(|t| self.auth.known_host(t).is_none())
            .cloned()
            .collect();

        if !self.dup_keys.is_empty() {
            key_list = key_list.child(
                div()
                    .text_xs()
                    .text_color(cx.theme().danger)
                    .child(format!(
                        "⚠ 这些指纹被配了两种角色，当前按「监视」处理：{}",
                        self.dup_keys.join("、")
                    )),
            );
        }

        let control_count = self
            .auth
            .keys()
            .iter()
            .filter(|k| k.role == Role::Control)
            .count();
        let monitor_count = self.auth.key_count() - control_count;

        gpui_component::v_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(
                gpui_component::TitleBar::new()
                    .bg(cx.theme().title_bar)
                    .child("钥匙与权限"),
            )
            .child(
                gpui_component::v_flex()
                    .flex_1()
                    .min_w_0()
                    .p_3()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .child(format!(
                                "控制钥匙 {control_count} 把 · 监视钥匙 {monitor_count} 把 · 信任目标 {host_count} 个"
                            )),
                    )
                    .child(div().text_xs().text_color(faint).child(
                        "控制 = 查看 + 键鼠 + 剪贴板 + 上传下载 + 电源 + 截图；监视 = 只能查看 + 截图",
                    ))
                    .child(key_list)
                    .child(
                        gpui_component::h_flex().gap_2().child(
                            gpui_component::button::Button::new("save")
                                .label("保存")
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
                            .h(gpui_kit::px(200.0))
                            .overflow_hidden()
                            .child(host_list),
                    )
                    .child(div().text_xs().text_color(faint).child(if unbound.is_empty() {
                        "通讯录里的目标都已绑定".to_string()
                    } else {
                        format!("通讯录里还有 {} 台未绑定指纹：{}", unbound.len(), unbound.join("、"))
                    }))
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(self.status.clone()),
                    ),
            )
    }
}

fn short_fp(fp: &str) -> String {
    let body = fp.strip_prefix("SHA256:").unwrap_or(fp);
    if body.len() > 18 {
        format!("{}…", &body[..18])
    } else {
        body.to_string()
    }
}

/// 打开权限窗口。
pub fn open(
    cx: &mut App,
    auth: Authorizer,
    path: PathBuf,
    book_targets: Vec<String>,
    dup_keys: Vec<String>,
) {
    let bounds = gpui_kit::WindowBounds::Windowed(gpui_kit::Bounds::centered(
        None,
        gpui_kit::size(gpui_kit::px(820.0), gpui_kit::px(600.0)),
        cx,
    ));
    let opts = WindowOptions {
        window_bounds: Some(bounds),
        window_min_size: Some(gpui_kit::size(gpui_kit::px(720.0), gpui_kit::px(480.0))),
        ..gpui_component::TitleBar::window_options()
    };
    let opened = gpui_kit::open_window(opts, cx, move |w, cx| {
        cx.new(|cx| {
            PermWindow::new(
                auth.clone(),
                path.clone(),
                book_targets.clone(),
                dup_keys.clone(),
                w,
                cx,
            )
        })
    });
    match opened {
        Ok(_) => tracing::info!("权限窗口已打开"),
        Err(e) => tracing::error!(error = %format!("{e:#}"), "权限窗口打开失败"),
    }
}

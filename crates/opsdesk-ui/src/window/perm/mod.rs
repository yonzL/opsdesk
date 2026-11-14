//! 权限窗口：公钥指纹、每个目标的能力矩阵、known_hosts 信任列表。
//!
//! 对应 `docs/24-key-permission-model.md`：
//! - 两把独立公钥（控制 / 监视），这里只显示指纹与角色，不碰私钥；
//! - 能力按 **目标 × 钥匙** 勾选（grant caps），落在 `keys.json`；
//! - known_hosts 是 TOFU 的信任锚，可手工解绑。
//!
//! 界面只做"编辑意图 → 写回 Authorizer → 落盘"，判定逻辑全部在 `state::perm`。

use std::path::PathBuf;

use gpui_component::ActiveTheme as _;
use gpui_kit::{App, Context, IntoElement, Render, Window, WindowOptions, div, prelude::*};

use crate::infra::perm_io::PermFile;
use crate::state::perm::{
    Authorizer, CAP_CLIPBOARD, CAP_CONTROL, CAP_FILE_DOWN, CAP_FILE_UP, CAP_POWER, CAP_SCREENSHOT,
    CAP_VIEW, caps_label,
};

/// 一行能力勾选的定义：(能力位, 中文名)
const CAPS: [(u32, &str); 7] = [
    (CAP_VIEW, "查看"),
    (CAP_CONTROL, "控制"),
    (CAP_CLIPBOARD, "剪贴板"),
    (CAP_FILE_UP, "上传"),
    (CAP_FILE_DOWN, "下载"),
    (CAP_POWER, "电源"),
    (CAP_SCREENSHOT, "截图"),
];

pub struct PermWindow {
    auth: Authorizer,
    path: PathBuf,
    /// 界面里可以勾选的目标（通讯录里的地址 + 已有授权的目标）
    targets: Vec<String>,
    /// 当前选中的钥匙指纹（能力矩阵针对它编辑）
    selected_key: Option<String>,
    status: String,
}

impl PermWindow {
    pub fn new(
        auth: Authorizer,
        path: PathBuf,
        mut targets: Vec<String>,
        _w: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Self {
        // 把已有授权里的目标并进来（可能通讯录里已删掉这台）
        for g in auth.grants() {
            if !targets.contains(&g.target) {
                targets.push(g.target.clone());
            }
        }
        targets.sort();
        targets.dedup();
        let selected_key = auth.installed_keys().next().map(|(fp, _)| fp.clone());
        Self {
            auth,
            path,
            targets,
            selected_key,
            status: "勾选能力后点「保存」写入 keys.json".into(),
        }
    }

    fn save(&mut self) {
        match PermFile::from_authorizer(&self.auth).save(&self.path) {
            Ok(()) => {
                self.status = format!("已保存到 {}", self.path.display());
                tracing::info!(path = %self.path.display(), "权限表已保存");
            }
            Err(e) => {
                self.status = format!("保存失败: {e}");
                tracing::error!(error = %format!("{e:#}"), "保存权限表失败");
            }
        }
    }
}

impl Render for PermWindow {
    fn render(&mut self, _w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let faint = cx.theme().muted_foreground;
        let primary = cx.theme().primary;

        // ── 公钥列表
        let keys: Vec<(String, String)> = self
            .auth
            .installed_keys()
            .map(|(fp, label)| (fp.clone(), label.clone()))
            .collect();
        let mut key_list = gpui_component::v_flex().w_full().min_w_0().gap_1();
        if keys.is_empty() {
            key_list = key_list.child(
                div()
                    .text_xs()
                    .text_color(faint)
                    .child("还没有安装公钥——先在运维机上生成并导入（S3 剩余项）"),
            );
        }
        for (fp, label) in keys.clone() {
            let picked = self.selected_key.as_deref() == Some(fp.as_str());
            let fp_for_click = fp.clone();
            key_list = key_list.child(
                div()
                    .id(gpui_kit::SharedString::from(format!("k-{fp}")))
                    .w_full()
                    .h(gpui_kit::px(26.0))
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().text_sm().child(format!(
                        "{} {}",
                        if picked { "▣" } else { "☐" },
                        label
                    )))
                    .child(
                        div()
                            .text_xs()
                            .text_color(faint)
                            .child(short_fp(&fp)),
                    )
                    .on_mouse_down(
                        gpui_kit::MouseButton::Left,
                        cx.listener(move |this: &mut Self, _e, _w, cx| {
                            this.selected_key = Some(fp_for_click.clone());
                            cx.notify();
                        }),
                    ),
            );
        }

        // ── 能力矩阵（目标 × 当前钥匙）
        let selected = self.selected_key.clone();
        let mut matrix = gpui_component::v_flex().w_full().min_w_0().gap_1();
        let mut header = gpui_component::h_flex()
            .w_full()
            .gap_2()
            .h(gpui_kit::px(24.0))
            .border_b_1()
            .border_color(cx.theme().border)
            .child(div().w(gpui_kit::px(230.0)).text_xs().child("目标"));
        for (_, name) in CAPS {
            header = header.child(div().w(gpui_kit::px(52.0)).text_xs().child(name));
        }
        matrix = matrix.child(header);

        if self.targets.is_empty() {
            matrix = matrix.child(div().text_xs().text_color(faint).child("通讯录里没有主机"));
        }
        for target in self.targets.clone() {
            let caps_now = match &selected {
                Some(k) => self.auth.caps_for(&target, k),
                None => 0,
            };
            let mut row = gpui_component::h_flex()
                .w_full()
                .gap_2()
                .h(gpui_kit::px(28.0))
                .child(
                    div()
                        .w(gpui_kit::px(230.0))
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .child(target.clone()),
                );
            for (bit, _name) in CAPS {
                let on = caps_now & bit != 0;
                let t = target.clone();
                let k = selected.clone();
                row = row.child(
                    div()
                        .id(gpui_kit::SharedString::from(format!("{t}-{bit}")))
                        .w(gpui_kit::px(52.0))
                        .text_sm()
                        .text_color(if on { primary } else { faint })
                        .child(if on { "☑" } else { "☐" })
                        .on_mouse_down(
                            gpui_kit::MouseButton::Left,
                            cx.listener(move |this: &mut Self, _e, _w, cx| {
                                let Some(key) = k.clone() else {
                                    this.status = "先在上面选一把钥匙".into();
                                    cx.notify();
                                    return;
                                };
                                let has = this.auth.caps_for(&t, &key) & bit != 0;
                                if has {
                                    this.auth.revoke_caps(&t, &key, bit);
                                } else {
                                    this.auth.grant(t.clone(), key.clone(), bit);
                                }
                                cx.notify();
                            }),
                        ),
                );
            }
            matrix = matrix.child(row);
        }

        // ── known_hosts
        let hosts: Vec<(String, String)> = self
            .auth
            .known_hosts()
            .map(|(t, fp)| (t.clone(), fp.clone()))
            .collect();
        let mut host_list = gpui_component::v_flex().w_full().min_w_0().gap_1();
        if hosts.is_empty() {
            host_list = host_list.child(
                div()
                    .text_xs()
                    .text_color(faint)
                    .child("还没有信任的目标：首次连接时按提示手工绑定指纹"),
            );
        }
        let host_count = hosts.len();
        for (t, fp) in hosts {
            host_list = host_list.child(
                gpui_component::h_flex()
                    .w_full()
                    .gap_2()
                    .h(gpui_kit::px(24.0))
                    .child(div().w(gpui_kit::px(230.0)).truncate().text_sm().child(t))
                    .child(div().text_xs().text_color(faint).child(short_fp(&fp))),
            );
        }

        let summary = format!(
            "公钥 {} 把 · 授权 {} 条 · 信任目标 {} 个 · 当前钥匙：{}",
            keys.len(),
            self.auth.grants().len(),
            host_count,
            self.selected_key
                .as_ref()
                .map(|k| short_fp(k))
                .unwrap_or_else(|| "（未选择）".into())
        );

        gpui_component::v_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(
                gpui_component::TitleBar::new()
                    .bg(cx.theme().title_bar)
                    .child("密钥与权限"),
            )
            .child(
                gpui_component::v_flex()
                    .flex_1()
                    .min_w_0()
                    .p_3()
                    .gap_2()
                    .child(div().text_xs().text_color(faint).child(summary))
                    .child(div().text_xs().child("公钥（点一行选为当前钥匙）"))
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
                    .child(div().text_xs().child(format!(
                        "能力矩阵（当前钥匙：{}）",
                        self.selected_key
                            .as_ref()
                            .map(|k| caps_label(self.auth.caps_for(
                                self.targets.first().map(|s| s.as_str()).unwrap_or(""),
                                k
                            )))
                            .unwrap_or_else(|| "未选".into())
                    )))
                    .child(
                        div()
                            .w_full()
                            .h(gpui_kit::px(220.0))
                            .overflow_hidden()
                            .child(matrix),
                    )
                    .child(div().text_xs().child("信任的目标指纹（known_hosts）"))
                    .child(host_list)
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(self.status.clone()),
                    ),
            )
    }
}

/// 指纹只显示前 16 位，避免撑破列宽。
fn short_fp(fp: &str) -> String {
    let body = fp.strip_prefix("SHA256:").unwrap_or(fp);
    if body.len() > 16 {
        format!("{}…", &body[..16])
    } else {
        body.to_string()
    }
}

/// 打开权限窗口。
pub fn open(cx: &mut App, auth: Authorizer, path: PathBuf, targets: Vec<String>) {
    let bounds = gpui_kit::WindowBounds::Windowed(gpui_kit::Bounds::centered(
        None,
        gpui_kit::size(gpui_kit::px(760.0), gpui_kit::px(620.0)),
        cx,
    ));
    let opts = WindowOptions {
        window_bounds: Some(bounds),
        window_min_size: Some(gpui_kit::size(gpui_kit::px(680.0), gpui_kit::px(520.0))),
        ..gpui_component::TitleBar::window_options()
    };
    let opened = gpui_kit::open_window(opts, cx, move |w, cx| {
        cx.new(|cx| PermWindow::new(auth.clone(), path.clone(), targets.clone(), w, cx))
    });
    match opened {
        Ok(_) => tracing::info!("权限窗口已打开"),
        Err(e) => tracing::error!(error = %format!("{e:#}"), "权限窗口打开失败"),
    }
}

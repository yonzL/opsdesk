//! 设置窗口：官方 `Settings` 外壳 + 官方 `Button` 控件。
//!
//! 为什么三处用 `SettingItem::render` 而不是 `SettingItem::new(…, SettingField::…)`：
//! 实测 `SettingField`（dropdown / input / switch 三种都试过）在本机高 DPI 下
//! **一个控件都不画**——分组标题与条目文案正常，右侧控件区域是空的。
//! 换成 `SettingItem::render` 自己摆官方 `Button`，控件立刻正常显示。
//! 取舍：仍是官方 Settings 的三段式（页面/分组/条目），只是条目内容自己组合，
//! 这也是设计指南「Composition before invention」允许的做法。
//!
//! 交互表达按设计指南：选中态用 Button 的 `Primary`，未选中用 `Ghost`，
//! 不用自绘颜色。

use std::path::PathBuf;

use gpui_component::ActiveTheme as _;
use gpui_component::button::ButtonVariants as _;
use gpui_component::setting::{SettingGroup, SettingItem, SettingPage, Settings};
use gpui_kit::{
    App, Context, IntoElement, Render, SharedString, Window, WindowOptions, div, prelude::*,
};

use crate::state::prefs;

pub struct SettingsWindow {
    config_path: PathBuf,
    /// 可选密钥名称（来自 keys.json，构造时读一次）
    key_names: Vec<String>,
    keys: gpui_kit::Entity<crate::window::perm::PermWindow>,
    audit: gpui_kit::Entity<crate::window::audit::AuditWindow>,
}

impl SettingsWindow {
    pub fn new(
        config_path: PathBuf,
        keys_path: PathBuf,
        log_dir: PathBuf,
        key_names: Vec<String>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // 两个子页都是独立视图，收进来当子标签；它们自己不带标题栏（embedded）。
        let reg = match crate::infra::perm_io::PermFile::load(&keys_path) {
            Ok(f) => f.to_registry(),
            Err(e) => {
                tracing::warn!(error = %e, path = %keys_path.display(), "读不到 keys.json，按空表打开");
                crate::state::perm::KeyRegistry::new()
            }
        };
        let keys = cx.new(|cx| {
            crate::window::perm::PermWindow::embedded(reg, keys_path.clone(), Vec::new(), w, cx)
        });
        let audit = cx.new(|cx| crate::window::audit::AuditWindow::embedded(log_dir, w, cx));
        Self {
            config_path,
            key_names,
            keys,
            audit,
        }
    }

    /// 一行按钮组：选中项用 Primary，其余 Ghost。
    fn choice_row(
        current: String,
        options: Vec<(String, String)>,
        on_pick: impl Fn(&mut App, String) + Clone + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mut row = gpui_component::h_flex().gap_2().flex_wrap();
        for (value, label) in options {
            let selected = current == value;
            let pick = on_pick.clone();
            let v = value.clone();
            let mut btn = gpui_component::button::Button::new(SharedString::from(format!(
                "pick-{value}"
            )))
            .label(label);
            btn = if selected { btn.primary() } else { btn.ghost() };
            row = row.child(btn.on_click(cx.listener(move |_this: &mut Self, _e, _w, cx| {
                pick(cx, v.clone());
            })));
        }
        row
    }
}

/// 一行按钮组（选中用 Primary，未选中 Ghost）。
///
/// 用普通函数而不是 `self` 方法：`SettingItem::render` 的闭包拿到的是
/// `&mut Window, &mut App`，没有 `Context<Self>`；按钮的点击回调走
/// `window.listener` 不方便，所以这里改用 `on_click` + 全局偏好写入
/// （`cx` 是 `&mut App`，可以直接改 Global）。
fn build_choice_row(
    _w: &mut Window,
    cx: &mut App,
    current: String,
    options: Vec<(String, String)>,
    on_pick: fn(&mut App, String),
) -> gpui_kit::AnyElement {
    use gpui_component::button::ButtonVariants as _;
    let mut row = gpui_component::h_flex().gap_2().flex_wrap();
    for (value, label) in options {
        let selected = current == value;
        let v = value.clone();
        let mut btn = gpui_component::button::Button::new(SharedString::from(format!(
            "pick-{value}-{label}"
        )))
        .label(label);
        btn = if selected { btn.primary() } else { btn.ghost() };
        let _ = cx;
        row = row.child(btn.on_click(move |_e, _w, cx: &mut App| {
            on_pick(cx, v.clone());
        }));
    }
    row.into_any_element()
}
impl Render for SettingsWindow {
    fn render(&mut self, _w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let cur = prefs::get(cx);

        // ── 交互：双击默认行为
        let double_row = Self::choice_row(
            cur.double_click.to_string(),
            vec![
                ("control".to_string(), "远程控制".to_string()),
                ("monitor".to_string(), "远程监视".to_string()),
            ],
            |cx, v| set_double_click(cx, v),
            cx,
        );
        let interaction = SettingGroup::new()
            .title("交互")
            .description("双击主机时的默认动作")
            .item(SettingItem::render(move |_opts, w, cx| {
                build_choice_row(
                    w,
                    cx,
                    prefs::get(cx).double_click.to_string(),
                    vec![
                        ("control".to_string(), "远程控制".to_string()),
                        ("monitor".to_string(), "远程监视".to_string()),
                    ],
                    |cx, v| set_double_click(cx, v),
                )
            }))
            .description("真实权限仍由服务端按公钥绑定的角色裁决，这里只决定默认发起哪种请求");

        // ── 外观：主题
        let theme_row = Self::choice_row(
            cur.theme.to_string(),
            vec![
                ("system".to_string(), "跟随系统".to_string()),
                ("light".to_string(), "浅色".to_string()),
                ("dark".to_string(), "深色".to_string()),
            ],
            |cx, v| set_theme(cx, v),
            cx,
        );
        let appearance = SettingGroup::new()
            .title("外观")
            .description("界面配色")
            .item(SettingItem::render(move |_opts, w, cx| {
                build_choice_row(
                    w,
                    cx,
                    prefs::get(cx).theme.to_string(),
                    vec![
                        ("system".to_string(), "跟随系统".to_string()),
                        ("light".to_string(), "浅色".to_string()),
                        ("dark".to_string(), "深色".to_string()),
                    ],
                    |cx, v| set_theme(cx, v),
                )
            }));

        // ── 密钥：默认密钥（列出 keys.json 里的名称，点了就设）
        let mut key_options = vec![(String::new(), "（用 keys.json 的默认项）".to_string())];
        for n in &self.key_names {
            key_options.push((n.clone(), n.clone()));
        }
        let key_row = Self::choice_row(
            cur.default_key.to_string(),
            key_options.clone(),
            |cx, v| set_default_key(cx, v),
            cx,
        );
        let key_empty_hint = if self.key_names.is_empty() {
            "还没有导入任何密钥：先到主窗口「密钥」里导入，再回来选".to_string()
        } else {
            format!("共 {} 把可选：{}", self.key_names.len(), self.key_names.join("、"))
        };
        let keys = SettingGroup::new()
            .title("默认密钥")
            .description(key_empty_hint)
            .item(SettingItem::render({
                let opts = key_options.clone();
                move |_opts, w, cx| {
                    build_choice_row(
                        w,
                        cx,
                        prefs::get(cx).default_key.to_string(),
                        opts.clone(),
                        |cx, v| set_default_key(cx, v),
                    )
                }
            }))
            .description("通讯录里没指定密钥的主机用它；密钥相当于密码，请妥善保管私钥文件");

        let page = SettingPage::new("常规")
            .description("这些设置只影响这台机器")
            .group(interaction)
            .group(appearance)
            .group(keys);

        gpui_component::v_flex()
            .size_full()
            .min_h_0()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(
                gpui_component::TitleBar::new()
                    .bg(cx.theme().title_bar)
                    .child("设置"),
            )
            .child(
                div()
                    .w_full()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .overflow_hidden()
                    .child(
                        {
                            // 密钥与审计作为设置的两个子页：官方 Settings 组件的侧栏就是标签栏
                            let keys_page = SettingPage::new("密钥")
                                .description("客户端只保管密钥；服务端按公钥绑定的角色裁决权限")
                                .group(
                                    SettingGroup::new().title("我的密钥").item(
                                        SettingItem::render({
                                            let panel = self.keys.clone();
                                            move |_o, _w, _cx| {
                                                div()
                                                    .w_full()
                                                    .h(gpui_kit::px(420.0))
                                                    .child(panel.clone())
                                                    .into_any_element()
                                            }
                                        }),
                                    ),
                                );
                            let audit_page = SettingPage::new("审计")
                                .description("本机记录的连接与操作")
                                .group(
                                    SettingGroup::new().title("审计日志").item(
                                        SettingItem::render({
                                            let panel = self.audit.clone();
                                            move |_o, _w, _cx| {
                                                div()
                                                    .w_full()
                                                    .h(gpui_kit::px(420.0))
                                                    .child(panel.clone())
                                                    .into_any_element()
                                            }
                                        }),
                                    ),
                                );
                            div().size_full().min_w_0().child(
                                Settings::new("aerlyn-settings")
                                    .sidebar_width(gpui_kit::px(180.0))
                                    .page(page)
                                    .page(keys_page)
                                    .page(audit_page),
                            )
                        },
                    ),
            )
    }
}

/// 写偏好并落盘。
fn save_pref(cx: &mut App, f: impl FnOnce(&mut prefs::Prefs)) {
    let mut p = prefs::get(cx);
    f(&mut p);
    cx.set_global(p.clone());
    p.save();
}

fn set_double_click(cx: &mut App, v: String) {
    save_pref(cx, |p| p.double_click = v.into());
    cx.refresh_windows();
}

fn set_default_key(cx: &mut App, v: String) {
    save_pref(cx, |p| p.default_key = v.into());
    cx.refresh_windows();
}

fn set_theme(cx: &mut App, v: String) {
    save_pref(cx, |p| p.theme = v.clone().into());
    apply_theme(cx, &v);
}

/// 应用主题。
///
/// 官方 `ThemeMode` 只有 Light/Dark，所以「跟随系统」由我们读
/// Windows 的 `AppsUseLightTheme` 后落到具体模式（与启动时逻辑一致）。
fn apply_theme(cx: &mut App, value: &str) {
    use gpui_component::ThemeMode;
    let mode = match value {
        "light" => ThemeMode::Light,
        "dark" => ThemeMode::Dark,
        _ => {
            if crate::infra::theme::system_prefers_dark() {
                ThemeMode::Dark
            } else {
                ThemeMode::Light
            }
        }
    };
    gpui_component::Theme::global_mut(cx).mode = mode;
    cx.refresh_windows();
}

/// 打开设置窗口。
pub fn open(
    cx: &mut App,
    config_path: PathBuf,
    keys_path: PathBuf,
    log_dir: PathBuf,
    key_names: Vec<String>,
) {
    let bounds = gpui_kit::WindowBounds::Windowed(gpui_kit::Bounds::centered(
        None,
        gpui_kit::size(gpui_kit::px(820.0), gpui_kit::px(560.0)),
        cx,
    ));
    let opts = WindowOptions {
        window_bounds: Some(bounds),
        window_min_size: Some(gpui_kit::size(gpui_kit::px(640.0), gpui_kit::px(420.0))),
        ..gpui_component::TitleBar::window_options()
    };
    let path = config_path.clone();
    let keys = keys_path.clone();
    let logs = log_dir.clone();
    let opened = gpui_kit::open_window(opts, cx, move |w, cx| {
        cx.new(|cx| {
            SettingsWindow::new(
                path.clone(),
                keys.clone(),
                logs.clone(),
                key_names.clone(),
                w,
                cx,
            )
        })
    });
    match opened {
        Ok(_) => tracing::info!("设置窗口已打开"),
        Err(e) => tracing::error!(error = %format!("{e:#}"), "设置窗口打开失败"),
    }
}

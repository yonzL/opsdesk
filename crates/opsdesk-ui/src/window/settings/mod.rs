//! 设置窗口：用官方 `Settings` 组件（`gpui_component::setting`）承载本机偏好。
//!
//! 任务：调三件与"这台机器的行为"有关的事——双击主机默认干什么、界面主题、默认密钥。
//! 这里的每一项改动都会立刻落盘（`opsdesk.json`），关掉窗口不会丢。

use std::path::PathBuf;

use gpui_component::ActiveTheme as _;
use gpui_component::setting::{
    SettingField, SettingGroup, SettingItem, SettingPage, Settings,
};
use gpui_kit::{App, Context, IntoElement, Render, SharedString, Window, WindowOptions, div, prelude::*};

use crate::state::prefs::{self, Prefs};

pub struct SettingsWindow {
    config_path: PathBuf,
}

impl SettingsWindow {
    pub fn new(config_path: PathBuf, _w: &mut Window, _cx: &mut Context<Self>) -> Self {
        Self { config_path }
    }
}

impl Render for SettingsWindow {
    fn render(&mut self, _w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let path_for_save = self.config_path.clone();

        // ── 常规：双击默认行为 + 主题
        let interaction = SettingGroup::new()
            .title("交互")
            .description("双击主机时的默认动作")
            .item(SettingItem::new(
                "双击主机默认行为",
                SettingField::dropdown(
                    vec![
                        ("control".into(), "远程控制".into()),
                        ("monitor".into(), "远程监视".into()),
                    ],
                    |cx: &App| prefs::get(cx).double_click,
                    move |v: SharedString, cx: &mut App| {
                        update_global(cx, |p| p.double_click = v.clone());
                        let _ = &path_for_save;
                    },
                )
                .default_value("control"),
            ))
            .description("真实权限仍由服务端按公钥绑定的角色裁决，这里只决定默认发起哪种请求");

        let theme_path = self.config_path.clone();
        let appearance = SettingGroup::new()
            .title("外观")
            .description("界面配色")
            .item(SettingItem::new(
                "主题",
                SettingField::dropdown(
                    vec![
                        ("system".into(), "跟随系统".into()),
                        ("light".into(), "浅色".into()),
                        ("dark".into(), "深色".into()),
                    ],
                    |cx: &App| prefs::get(cx).theme,
                    move |v: SharedString, cx: &mut App| {
                        update_global(cx, |p| p.theme = v.clone());
                        apply_theme(cx, &v);
                        let _ = &theme_path;
                    },
                )
                .default_value("system"),
            ));

        // ── 密钥：默认密钥名称
        let key_path = self.config_path.clone();
        let keys = SettingGroup::new()
            .title("默认密钥")
            .description("通讯录里没指定密钥的主机用它")
            .item(SettingItem::new(
                "密钥名称",
                SettingField::input(
                    |cx: &App| prefs::get(cx).default_key,
                    move |v: SharedString, cx: &mut App| {
                        update_global(cx, |p| p.default_key = v.clone());
                        let _ = &key_path;
                    },
                ),
            ))
            .description("留空表示用 keys.json 里标记为默认的那把；密钥本身相当于密码，请注意保管私钥文件");

        let page = SettingPage::new("常规")
            .description("这些设置只影响这台机器")
            .group(interaction)
            .group(appearance)
            .group(keys);

        gpui_component::v_flex()
            .size_full()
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
                        div()
                            .size_full()
                            .min_w_0()
                            .child(Settings::new("opsdesk-settings").page(page)),
                    ),
            )
    }
}

/// 改全局偏好并立刻落盘。
fn update_global(cx: &mut App, f: impl FnOnce(&mut Prefs)) {
    let mut p = prefs::get(cx);
    f(&mut p);
    cx.set_global(p.clone());
    p.save();
}

/// 应用主题。
///
/// 官方 `ThemeMode` 只有 Light/Dark 两种，所以「跟随系统」由我们读
/// Windows 的 `AppsUseLightTheme` 后落到具体模式（与启动时的逻辑一致）。
fn apply_theme(cx: &mut App, value: &str) {
    use gpui_component::ThemeMode;
    let mode = match value {
        "light" => ThemeMode::Light,
        "dark" => ThemeMode::Dark,
        // system：读系统偏好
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
pub fn open(cx: &mut App, config_path: PathBuf) {
    let bounds = gpui_kit::WindowBounds::Windowed(gpui_kit::Bounds::centered(
        None,
        gpui_kit::size(gpui_kit::px(1000.0), gpui_kit::px(720.0)),
        cx,
    ));
    let opts = WindowOptions {
        window_bounds: Some(bounds),
        window_min_size: Some(gpui_kit::size(gpui_kit::px(720.0), gpui_kit::px(420.0))),
        ..gpui_component::TitleBar::window_options()
    };
    let opened = gpui_kit::open_window(opts, cx, move |w, cx| {
        cx.new(|cx| SettingsWindow::new(config_path.clone(), w, cx))
    });
    match opened {
        Ok(_) => tracing::info!("设置窗口已打开"),
        Err(e) => tracing::error!(error = %format!("{e:#}"), "设置窗口打开失败"),
    }
}

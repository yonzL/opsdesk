//! 应用入口：初始化 GPUI + 主题 + 打开主窗口。
//!
//! S0 只做"能开一个窗口"，窗口内容是一个占位标题 + 一行说明；
//! S1 开始往里装通讯录（`window/book/`）。

use gpui_component::ActiveTheme as _;
use gpui_kit::{App, Context, IntoElement, Render, Window, WindowOptions, div, prelude::*};

/// 主题偏好：跟随系统 / 深色 / 浅色（用户决策 U5）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemePreference {
    System,
    Dark,
    Light,
}

impl ThemePreference {
    pub(crate) fn mode(self) -> gpui_component::ThemeMode {
        match self {
            // TODO(S1): 读 HKCU\...\Themes\Personalize\AppsUseLightTheme 决定深/浅
            ThemePreference::System => gpui_component::ThemeMode::Light,
            ThemePreference::Dark => gpui_component::ThemeMode::Dark,
            ThemePreference::Light => gpui_component::ThemeMode::Light,
        }
    }
}

/// 主视图占位。S1 会替换成 `window::book::BookWindow`。
struct RootPlaceholder;

impl Render for RootPlaceholder {
    fn render(&mut self, _w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
                gpui_component::v_flex()
                    .flex_1()
                    .min_w_0()
                    .p_4()
                    .gap_2()
                    .child(div().text_sm().child("S0 骨架：窗口已能打开"))
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("下一步 S1：通讯录（JSON/CSV + Tree + 搜索 + 右键菜单）"),
                    ),
            )
    }
}

/// 打开控制台主窗口。
pub fn run(pref: ThemePreference) -> anyhow::Result<()> {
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
            gpui_kit::open_window(opts, cx, |_w, cx| cx.new(|_| RootPlaceholder))
                .expect("打开主窗口失败");
        });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::ThemePreference;
    use gpui_component::ThemeMode;

    #[test]
    fn explicit_preferences_map_to_modes() {
        assert_eq!(ThemePreference::Dark.mode(), ThemeMode::Dark);
        assert_eq!(ThemePreference::Light.mode(), ThemeMode::Light);
    }

    #[test]
    fn system_preference_falls_back_to_light_for_now() {
        // S1 接入注册表检测后，这条会改成断言"跟随系统"
        assert_eq!(ThemePreference::System.mode(), ThemeMode::Light);
    }
}
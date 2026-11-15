//! 本机偏好（全局状态）：设置窗口通过官方 `Settings` 组件直接读写这里，
//! 每次改动都会落盘到 `opsdesk.json`。
//!
//! 为什么用 `Global`：`SettingField::dropdown(options, get, set)` 的取值/设值
//! 闭包签名是 `Fn(&App) -> T` / `Fn(T, &mut App)`，只能访问 App 级状态。
//! 把偏好放进 `Global` 是官方组件的用法前提，而不是我们另起一套。

use std::path::PathBuf;

use gpui_kit::{App, Global, SharedString};

use crate::infra::config::AppConfig;

/// 界面偏好（与 `AppConfig` 同步）。
#[derive(Clone)]
pub struct Prefs {
    /// 双击主机默认行为：`control` / `monitor`
    pub double_click: SharedString,
    /// 主题：`system` / `light` / `dark`
    pub theme: SharedString,
    /// 默认密钥名称（空 = 用 keys.json 的默认项）
    pub default_key: SharedString,
    /// 落盘路径（由启动时注入；空表示不落盘，测试用）
    pub config_path: PathBuf,
}

impl Default for Prefs {
    fn default() -> Self {
        let c = AppConfig::default();
        Self {
            double_click: c.double_click.into(),
            theme: c.theme.into(),
            default_key: c.default_key.into(),
            config_path: PathBuf::new(),
        }
    }
}

impl Global for Prefs {}

impl Prefs {
    /// 由已加载的配置构造。
    pub fn from_config(cfg: &AppConfig, config_path: PathBuf) -> Self {
        Self {
            double_click: cfg.double_click.clone().into(),
            theme: cfg.theme.clone().into(),
            default_key: cfg.default_key.clone().into(),
            config_path,
        }
    }

    /// 写回磁盘（路径为空则跳过，方便单测）。
    pub fn save(&self) {
        if self.config_path.as_os_str().is_empty() {
            return;
        }
        let mut cfg = AppConfig::load(&self.config_path);
        cfg.double_click = self.double_click.to_string();
        cfg.theme = self.theme.to_string();
        cfg.default_key = self.default_key.to_string();
        if let Err(e) = cfg.save(&self.config_path) {
            tracing::warn!(error = %e, "保存界面偏好失败");
        }
    }
}

/// 初始化全局偏好（启动时调一次）。
pub fn init(cx: &mut App, cfg: &AppConfig, config_path: PathBuf) {
    cx.set_global(Prefs::from_config(cfg, config_path));
}

/// 读当前偏好（未初始化时给默认值）。
pub fn get(cx: &App) -> Prefs {
    cx.try_global::<Prefs>().cloned().unwrap_or_default()
}

/// 双击默认行为对应的意图字符串。
pub fn double_click_intent(cx: &App) -> String {
    get(cx).double_click.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_config_copies_all_fields() {
        let cfg = AppConfig {
            window_w: 1.0,
            window_h: 2.0,
            double_click: "monitor".into(),
            theme: "dark".into(),
            default_key: "值班密钥".into(),
        };
        let p = Prefs::from_config(&cfg, PathBuf::from("x.json"));
        assert_eq!(p.double_click, "monitor");
        assert_eq!(p.theme, "dark");
        assert_eq!(p.default_key, "值班密钥");
        assert_eq!(p.config_path, PathBuf::from("x.json"));
    }

    #[test]
    fn default_prefs_follow_system_theme_and_control_intent() {
        let p = Prefs::default();
        assert_eq!(p.theme, "system");
        assert_eq!(p.double_click, "control");
        assert!(p.default_key.is_empty());
    }

    #[test]
    fn save_without_path_is_a_noop() {
        // 路径为空时不应 panic、也不该写盘
        Prefs::default().save();
    }

    #[test]
    fn save_writes_through_to_config_file() {
        let dir = std::env::temp_dir().join(format!("opsdesk-prefs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("opsdesk.json");

        let mut p = Prefs::default();
        p.config_path = path.clone();
        p.theme = "light".into();
        p.default_key = "运维密钥".into();
        p.save();

        let back = AppConfig::load(&path);
        assert_eq!(back.theme, "light");
        assert_eq!(back.default_key, "运维密钥");
        // 未改动的字段不应被覆盖掉
        assert_eq!(back.double_click, "control");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

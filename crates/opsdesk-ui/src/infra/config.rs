//! 应用配置：窗口尺寸等本机偏好。
//!
//! 落在 `<数据目录>/opsdesk.json`（与 `book.json` 同目录，用户看得见、可备份）。
//! 只存"界面偏好"，不存业务数据。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// 本机界面偏好。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    /// 主窗口宽（逻辑像素）
    #[serde(default = "default_w")]
    pub window_w: f32,
    /// 主窗口高（逻辑像素）
    #[serde(default = "default_h")]
    pub window_h: f32,
    /// 双击主机时的默认行为：`control`（默认）或 `monitor`
    #[serde(default = "default_double_click")]
    pub double_click: String,
    /// 主题：`system`（默认）/ `light` / `dark`
    #[serde(default = "default_theme")]
    pub theme: String,
    /// 默认密钥名称（空 = 用 keys.json 里的默认项）
    #[serde(default)]
    pub default_key: String,
}

fn default_w() -> f32 {
    520.0
}
fn default_h() -> f32 {
    820.0
}

fn default_double_click() -> String {
    "control".to_string()
}

fn default_theme() -> String {
    "system".to_string()
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            window_w: default_w(),
            window_h: default_h(),
            double_click: default_double_click(),
            theme: default_theme(),
            default_key: String::new(),
        }
    }
}

impl AppConfig {
    /// 配置文件路径：`<book.json 所在目录>/opsdesk.json`。
    pub fn path_beside(book_path: &Path) -> PathBuf {
        book_path.with_file_name("opsdesk.json")
    }

    /// 读配置；文件缺失或损坏都退回默认值（不阻断启动）。
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let text = serde_json::to_string_pretty(self)?;
        std::fs::write(path, text)?;
        Ok(())
    }

    /// 尺寸是否与当前不同（避免每帧都写盘）。
    pub fn differs(&self, w: f32, h: f32) -> bool {
        (self.window_w - w).abs() > 0.5 || (self.window_h - h).abs() > 0.5
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_fields_default_and_roundtrip() {
        let c = AppConfig::default();
        assert_eq!(c.theme, "system", "主题默认跟随系统");
        assert_eq!(c.double_click, "control");
        assert!(c.default_key.is_empty(), "默认密钥默认为空 = 用 keys.json 的默认项");

        let dir = std::env::temp_dir().join(format!("opsdesk-cfg2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("opsdesk.json");
        let mut c2 = AppConfig::default();
        c2.theme = "dark".into();
        c2.default_key = "值班密钥".into();
        c2.save(&path).unwrap();
        let back = AppConfig::load(&path);
        assert_eq!(back.theme, "dark");
        assert_eq!(back.default_key, "值班密钥");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn old_config_without_new_fields_still_loads() {
        // 兼容旧文件：只有 window_w/window_h/double_click
        let json = r#"{"window_w":600.0,"window_h":700.0,"double_click":"monitor"}"#;
        let c: AppConfig = serde_json::from_str(json).expect("旧配置要能读");
        assert_eq!(c.double_click, "monitor");
        assert_eq!(c.theme, "system", "缺失字段用默认值");
        assert!(c.default_key.is_empty());
    }

    #[test]
    fn missing_file_falls_back_to_default() {
        let cfg = AppConfig::load(Path::new(":definitely-not-here:/opsdesk.json"));
        assert_eq!(cfg.window_w, 520.0);
        assert_eq!(cfg.window_h, 820.0);
    }

    #[test]
    fn roundtrip_save_load() {
        let dir = std::env::temp_dir().join(format!("opsdesk-cfg-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("opsdesk.json");
        let cfg = AppConfig {
            window_w: 900.0,
            window_h: 640.0,
            double_click: "monitor".to_string(),
            theme: "dark".to_string(),
            default_key: "值班密钥".to_string(),
        };
        cfg.save(&path).expect("save");
        let back = AppConfig::load(&path);
        assert_eq!(back.window_w, 900.0);
        assert_eq!(back.window_h, 640.0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn differs_ignores_subpixel_noise() {
        let cfg = AppConfig::default();
        assert!(!cfg.differs(520.2, 820.2));
        assert!(cfg.differs(521.0, 820.0));
    }
}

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

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            window_w: default_w(),
            window_h: default_h(),
            double_click: default_double_click(),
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

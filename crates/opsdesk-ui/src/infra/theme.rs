//! 系统主题偏好（Windows）。
//!
//! `ThemeMode` 只有 Light/Dark，所以「跟随系统」需要读注册表里的
//! `AppsUseLightTheme`：0 = 深色，1 = 浅色。读不到时按浅色处理。

/// 系统是否偏好深色。
#[cfg(windows)]
pub fn system_prefers_dark() -> bool {
    use windows::core::w;
    use windows::Win32::System::Registry::{
        HKEY_CURRENT_USER, KEY_READ, REG_DWORD, RegCloseKey, RegOpenKeyExW, RegQueryValueExW,
    };

    unsafe {
        let mut key = windows::Win32::System::Registry::HKEY::default();
        let path = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
        if RegOpenKeyExW(HKEY_CURRENT_USER, path, Some(0), KEY_READ, &mut key).is_err() {
            return false;
        }
        let mut ty = REG_DWORD;
        let mut buf = [0u8; 4];
        let mut len = 4u32;
        let ok = RegQueryValueExW(
            key,
            w!("AppsUseLightTheme"),
            None,
            Some(&mut ty),
            Some(buf.as_mut_ptr()),
            Some(&mut len),
        )
        .is_ok();
        let _ = RegCloseKey(key);
        if !ok {
            return false;
        }
        // 值为 0 表示系统用深色
        u32::from_le_bytes(buf) == 0
    }
}

#[cfg(not(windows))]
pub fn system_prefers_dark() -> bool {
    false
}

#[cfg(test)]
mod tests {
    #[test]
    fn probing_system_theme_does_not_panic() {
        // 只是读注册表；读不到也要返回一个确定值，不能 panic
        let _ = super::system_prefers_dark();
    }
}

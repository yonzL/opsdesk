//! 分发日志：`push-YYYY-MM-DD.log`，一行一条 JSON（便于事后用脚本算账）。
//!
//! 与审计日志分开（决策 L3）：`audit-*` 记"谁连了谁"，`push-*` 记"哪台收到了什么、多久、校验过没有"。
//! 保留策略与审计一致（决策 L1）：按天切分、留 90 天、单文件超 100 MB 再切。
//!
//! 实现上刻意保持简单：**不开后台线程**、追加写、只在分发事件发生时写一行。
//! 分发是低频操作（每月一次、50 台），这点 I/O 不值得引入额外复杂度。

use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// 一条分发记录。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PushRecord {
    /// 目标 `ip:port`
    pub target: String,
    /// 源文件名
    pub file: String,
    /// 实际落盘路径（被控端回显）
    pub dest: String,
    /// 总字节
    pub bytes: u64,
    /// 耗时毫秒
    pub elapsed_ms: u64,
    /// 是否成功
    pub ok: bool,
    /// 源文件 SHA256
    pub sha256: String,
    /// 目标文件校验结果（`None` = 没走到校验）
    pub sha256_match: Option<bool>,
    /// 失败原因 / 备注
    pub note: String,
}

impl PushRecord {
    /// 序列化成一行 JSON（不换行）。
    pub fn to_line(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".into())
    }
}

/// 日志文件名：`push-2026-11-15.log`。
pub fn file_name_for(date: &str) -> String {
    format!("push-{date}.log")
}

/// 追加一条记录到 `<dir>/push-<date>.log`。
///
/// `date` 用 `YYYY-MM-DD`，由调用方决定（便于测试注入固定日期）。
pub fn append(dir: &Path, date: &str, record: &PushRecord) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(file_name_for(date));
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)?;
    writeln!(f, "{}", record.to_line())?;
    Ok(path)
}

/// 需要清理的过期日志（超过 `keep_days` 的 `push-*.log`）。
///
/// 纯函数：只根据"文件名里的日期 + 今天"判断，方便单测；真正删除交给调用方。
pub fn expired(files: &[String], today: &str, keep_days: u32) -> Vec<String> {
    let Ok(today_days) = days_from_civil(today) else {
        return Vec::new();
    };
    files
        .iter()
        .filter(|name| {
            let Some(date) = name
                .strip_prefix("push-")
                .and_then(|s| s.strip_suffix(".log"))
            else {
                return false;
            };
            match days_from_civil(date) {
                Ok(d) => today_days.saturating_sub(d) > keep_days as i64,
                Err(_) => false,
            }
        })
        .cloned()
        .collect()
}

/// `YYYY-MM-DD` → 自 1970-01-01 起的天数（避免引入 chrono）。
fn days_from_civil(date: &str) -> Result<i64, ()> {
    let mut it = date.split('-');
    let y: i64 = it.next().ok_or(())?.parse().map_err(|_| ())?;
    let m: i64 = it.next().ok_or(())?.parse().map_err(|_| ())?;
    let d: i64 = it.next().ok_or(())?.parse().map_err(|_| ())?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return Err(());
    }
    // Howard Hinnant 的 days_from_civil 算法
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Ok(era * 146097 + doe - 719468)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec() -> PushRecord {
        PushRecord {
            target: "192.168.99.191:21118".into(),
            file: "setup.exe".into(),
            dest: r"C:\Users\op\Desktop\setup.exe".into(),
            bytes: 500 * 1024 * 1024,
            elapsed_ms: 690_000,
            ok: true,
            sha256: "ab".repeat(32),
            sha256_match: Some(true),
            note: String::new(),
        }
    }

    #[test]
    fn record_serializes_to_single_line_json() {
        let line = rec().to_line();
        assert!(!line.contains('\n'), "必须是一行");
        let back: PushRecord = serde_json::from_str(&line).expect("可反序列化");
        assert_eq!(back, rec());
    }

    #[test]
    fn append_creates_dated_file_and_appends() {
        let dir = std::env::temp_dir().join(format!("opsdesk-pushlog-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);

        let p1 = append(&dir, "2026-11-15", &rec()).expect("第一次写");
        let p2 = append(&dir, "2026-11-15", &rec()).expect("第二次写");
        assert_eq!(p1, p2, "同一天写同一个文件");
        assert!(p1.ends_with("push-2026-11-15.log"));

        let text = std::fs::read_to_string(&p1).expect("读回");
        assert_eq!(text.lines().count(), 2, "追加而不是覆盖");

        // 另一天写另一个文件
        let p3 = append(&dir, "2026-11-16", &rec()).expect("换天");
        assert!(p3.ends_with("push-2026-11-16.log"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn expired_picks_only_old_push_logs() {
        let files: Vec<String> = vec![
            "push-2026-11-15.log".into(),
            "push-2026-08-01.log".into(), // 106 天前 → 过期
            "push-2026-11-01.log".into(), // 14 天前 → 保留
            "audit-2026-01-01.log".into(), // 不是 push 日志，不管
            "garbage.txt".into(),
        ];
        let old = expired(&files, "2026-11-15", 90);
        assert_eq!(old, vec!["push-2026-08-01.log".to_string()]);
    }

    #[test]
    fn expired_ignores_unparsable_names() {
        let files = vec!["push-x-y-z.log".to_string(), "push-.log".to_string()];
        assert!(expired(&files, "2026-11-15", 90).is_empty());
    }

    #[test]
    fn civil_date_roundtrip_examples() {
        // 同一天 = 0 差；相差一天 = 1
        let a = days_from_civil("2026-11-15").unwrap();
        let b = days_from_civil("2026-11-16").unwrap();
        assert_eq!(b - a, 1);
        // 跨年
        let c = days_from_civil("2026-12-31").unwrap();
        let d = days_from_civil("2027-01-01").unwrap();
        assert_eq!(d - c, 1);
        // 闰年 2 月
        let e = days_from_civil("2028-02-28").unwrap();
        let f = days_from_civil("2028-02-29").unwrap();
        assert_eq!(f - e, 1);
    }
}

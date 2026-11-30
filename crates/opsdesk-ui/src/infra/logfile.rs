//! 分文件日志的通用规则：**按天切、超限再切、过期清理**。
//!
//! 审计日志与分发日志共用这套规则（`docs/25-decisions.md` L1–L3）：
//! - 文件名 `<prefix>-YYYY-MM-DD.log`，每天一个；
//! - 单文件超过上限（默认 100 MB）就追加序号 `<prefix>-YYYY-MM-DD.1.log`；
//! - 保留 90 天，更早的删掉；
//! - 只写文件，不推事件日志（现场用记事本/脚本就能看）。

use std::io::Write;
use std::path::{Path, PathBuf};

/// 单文件上限：100 MB。
pub const MAX_BYTES: u64 = 100 * 1024 * 1024;
/// 保留天数：90 天。
pub const KEEP_DAYS: u32 = 90;

/// `<prefix>-2026-11-15.log`
pub fn file_name(prefix: &str, date: &str, seq: u32) -> String {
    if seq == 0 {
        format!("{prefix}-{date}.log")
    } else {
        format!("{prefix}-{date}.{seq}.log")
    }
}

/// 追加一行；必要时自动换到下一个序号文件。返回实际写入的文件。
pub fn append_line(
    dir: &Path,
    prefix: &str,
    date: &str,
    line: &str,
    max_bytes: u64,
) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    // 从 0 开始找第一个还没超限的序号
    let mut seq = 0u32;
    loop {
        let path = dir.join(file_name(prefix, date, seq));
        let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        if size < max_bytes {
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)?;
            // 一次 write_all 写出正文 + 换行：追加写在 Windows 上只保证单次 WriteFile
            // 原子，分成两次写时两个写者（多窗口/后台线程）会把两行粘在一起。
            let mut buf = String::with_capacity(line.len() + 1);
            buf.push_str(line);
            buf.push('\n');
            f.write_all(buf.as_bytes())?;
            return Ok(path);
        }
        seq = seq.saturating_add(1);
        if seq > 999 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Other,
                "同一天的分片文件过多",
            ));
        }
    }
}

/// 需要清理的过期文件（纯函数，便于单测）。
///
/// 只认 `<prefix>-YYYY-MM-DD[.n].log` 这种名字，别的一律不管。
pub fn expired(files: &[String], prefix: &str, today: &str, keep_days: u32) -> Vec<String> {
    let Ok(today_days) = days_from_civil(today) else {
        return Vec::new();
    };
    files
        .iter()
        .filter(|name| {
            let Some(rest) = name.strip_prefix(&format!("{prefix}-")) else {
                return false;
            };
            let Some(rest) = rest.strip_suffix(".log") else {
                return false;
            };
            // rest 形如 2026-11-15 或 2026-11-15.1
            let date = rest.split('.').next().unwrap_or(rest);
            match days_from_civil(date) {
                Ok(d) => today_days.saturating_sub(d) > keep_days as i64,
                Err(_) => false,
            }
        })
        .cloned()
        .collect()
}

/// `YYYY-MM-DD` → 自 1970-01-01 起的天数（不引 chrono）。
pub fn days_from_civil(date: &str) -> Result<i64, ()> {
    let mut it = date.split('-');
    let y: i64 = it.next().ok_or(())?.parse().map_err(|_| ())?;
    let m: i64 = it.next().ok_or(())?.parse().map_err(|_| ())?;
    let d: i64 = it.next().ok_or(())?.parse().map_err(|_| ())?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return Err(());
    }
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Ok(era * 146097 + doe - 719468)
}

/// 今天（UTC 日期，够用；日志按天切分不要求时区精确）。
pub fn today() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let z = (secs / 86_400) as i64 + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("aerlyn-log-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn file_name_carries_prefix_date_and_seq() {
        assert_eq!(file_name("audit", "2026-11-15", 0), "audit-2026-11-15.log");
        assert_eq!(file_name("audit", "2026-11-15", 2), "audit-2026-11-15.2.log");
    }

    #[test]
    fn append_rolls_to_next_seq_when_over_limit() {
        let dir = tmp("roll");
        // 上限设得很小，写两行就会滚到 .1
        // 判定发生在"写之前"：文件已超限才换号
        let p1 = append_line(&dir, "audit", "2026-11-15", "aaaaaa", 5).expect("写1");
        assert!(p1.ends_with("audit-2026-11-15.log"));
        assert!(std::fs::metadata(&p1).unwrap().len() > 5, "第一行已超限");
        let p2 = append_line(&dir, "audit", "2026-11-15", "bbbbbbbb", 5).expect("写2");
        assert!(
            p2.ends_with("audit-2026-11-15.1.log"),
            "超限应换到序号文件，实际 {}",
            p2.display()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn append_keeps_appending_under_limit() {
        let dir = tmp("under");
        append_line(&dir, "audit", "2026-11-15", "one", MAX_BYTES).unwrap();
        append_line(&dir, "audit", "2026-11-15", "two", MAX_BYTES).unwrap();
        let text = std::fs::read_to_string(dir.join("audit-2026-11-15.log")).unwrap();
        assert_eq!(text.lines().count(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn expired_only_picks_old_files_of_this_prefix() {
        let files = vec![
            "audit-2026-11-15.log".to_string(),
            "audit-2026-08-01.log".to_string(),      // 106 天前
            "audit-2026-08-01.3.log".to_string(),    // 分片也算
            "push-2026-08-01.log".to_string(),       // 前缀不对，不管
            "audit-2026-11-01.log".to_string(),      // 14 天前，保留
            "audit-garbage.log".to_string(),         // 日期不可解析，跳过
        ];
        let old = expired(&files, "audit", "2026-11-15", 90);
        assert_eq!(
            old,
            vec![
                "audit-2026-08-01.log".to_string(),
                "audit-2026-08-01.3.log".to_string()
            ]
        );
    }

    #[test]
    fn civil_date_and_today_are_sane() {
        assert_eq!(
            days_from_civil("2026-11-16").unwrap() - days_from_civil("2026-11-15").unwrap(),
            1
        );
        let t = today();
        assert_eq!(t.len(), 10, "今天是 {t}");
        assert!(days_from_civil(&t).is_ok());
    }
}

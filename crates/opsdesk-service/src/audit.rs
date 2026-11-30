//! 被控端权威审计：`audit-YYYY-MM-DD.log`，一行一条 JSON。
//!
//! 控制端也有一份审计（`crates/opsdesk-ui/src/infra/audit_log.rs`），但那份记的是
//! "我这台机器尝试连了谁"——它由**被审计方自己**写，连不上、被拒、中途掉线都记不全。
//! 这里这份写在**被控端**：会话是它接受的、权限是它裁决的、文件是它写的，所以它记的
//! 是事实。两份对不上时以这份为准（`docs/known-issues.md` 第 3 条）。
//!
//! 记什么、不记什么：
//!
//! - 记**动作的发起**：谁（公钥指纹 + 对端地址 + 角色）在什么时候要做什么（动作 + 目标），
//!   结果如何（`ok` / `denied` / `failed`）。
//! - 不记每个输入事件。鼠标移动一秒几十条，写进去只会把有用的行淹掉；一个会话只记
//!   第一条输入（`input.first`），用来回答"这个会话到底动过键鼠没有"。
//! - 不记 `Ping`/`Pong`/`PlanePriorities` 这类链路层心跳，它们不是操作。
//!
//! ## 一个文件只有一个写者
//!
//! 进程内所有会话共享同一个 [`Audit`]（调用方用 `Arc<Mutex<Audit>>` 传进来）。
//! 每个会话各自 open 一个句柄的写法会让两个句柄同时 rename 滚动、把对方正在写的
//! 文件改名或删掉；共享一个句柄以后，滚动只发生在一个地方。
//!
//! 一条记录**一次 `write_all` 写出**（正文 + 换行在同一个缓冲里）。追加写在 Windows
//! 上只保证单次 `WriteFile` 原子，分成两次写就会让两个进程（例如升级期新旧代理并存）
//! 的行粘在一起，`serde_json` 解析失败——审计就不成其为证据了。
//!
//! ## 容量
//!
//! 决策 L1：按天切文件、保留 **90 天**、单文件超过 **100 MB** 滚成 `.1`（只留一代）。
//! 过期文件按**文件名里的日期**清理，不依赖 mtime（拷目录、改系统时间都不影响判断）。

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// 单文件上限：100 MiB（决策 L1）。
pub const MAX_BYTES: u64 = 100 << 20;

/// 保留天数（决策 L1）。
pub const RETENTION_DAYS: i64 = 90;

/// 一条审计记录。
///
/// 字段名与控制端那份保持一致的部分（`ts`/`target`/`role`/`result`/`note`）是为了两边
/// 能放进同一张表里看；`peer`/`key_fp` 是被控端独有的——控制端记的是"我要连谁"，
/// 被控端记的是"谁连进来了"。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Record {
    /// 本地时间 `YYYY-MM-DDTHH:MM:SS`
    pub ts: String,
    /// 对端地址 `ip:port`
    pub peer: String,
    /// 控制公钥指纹 `SHA256:...`
    pub key_fp: String,
    /// `control` | `monitor`
    pub role: String,
    /// 动作：`session.open` / `video.start` / `file.upload` / …
    pub action: String,
    /// 目标：文件相对路径、显示器编号、剪贴板的方向等
    pub target: String,
    /// `ok` | `denied` | `failed`
    pub result: String,
    /// 说明（拒绝原因、错误码）
    pub note: String,
}

impl Record {
    /// 一行 JSON（不带换行）。
    pub fn to_line(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".into())
    }
}

/// 审计写入器。`open` 失败时上层拿 `None`——审计写不进去不该让会话连不上。
pub struct Audit {
    dir: PathBuf,
    day: String,
    file: Option<File>,
    written: u64,
}

impl Audit {
    /// 打开（或创建）今天的审计文件。目录不存在就建。
    ///
    /// 同一个进程只该 open 一次，然后把 `Arc<Mutex<Audit>>` 发给每个会话——
    /// 两个 `Audit` 同时写一个目录会让滚动互相踩。
    pub fn open(dir: impl Into<PathBuf>) -> std::io::Result<Self> {
        let dir = dir.into();
        std::fs::create_dir_all(&dir)?;
        let mut me = Self {
            dir,
            day: today(),
            file: None,
            written: 0,
        };
        me.prune_old();
        me.open_for_day()?;
        Ok(me)
    }

    /// 目录（测试与文档用）。
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// 今天的文件名 `audit-YYYY-MM-DD.log`。
    pub fn file_name(day: &str) -> String {
        format!("audit-{day}.log")
    }

    /// 写一条。时间戳在调用方给的记录里，这里只负责落盘与滚动。
    pub fn record(&mut self, rec: &Record) {
        if let Err(e) = self.write_line(&rec.to_line()) {
            // 审计失败不能反过来把会话搞挂，但必须留下痕迹。
            log::warn!("审计写入失败：{e}");
        }
    }

    fn write_line(&mut self, line: &str) -> std::io::Result<()> {
        if self.day != today() {
            self.file = None;
            self.day = today();
            self.prune_old();
            self.open_for_day()?;
        }
        if self.written >= MAX_BYTES {
            self.roll()?;
        }
        let file = match self.file.as_mut() {
            Some(f) => f,
            None => return Ok(()),
        };
        // 正文与换行拼成一个缓冲，只发一次 WriteFile：追加写的原子性只覆盖单次写。
        let mut buf = String::with_capacity(line.len() + 1);
        buf.push_str(line);
        buf.push('\n');
        file.write_all(buf.as_bytes())?;
        file.flush()?;
        self.written = self.written.saturating_add(buf.len() as u64);
        Ok(())
    }

    fn open_for_day(&mut self) -> std::io::Result<()> {
        let path = self.dir.join(Self::file_name(&self.day));
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        self.written = file.metadata().map(|m| m.len()).unwrap_or(0);
        self.file = Some(file);
        Ok(())
    }

    /// 超限：把今天的文件滚成 `.1`（旧 `.1` 覆盖），再开一个新的。
    fn roll(&mut self) -> std::io::Result<()> {
        let path = self.dir.join(Self::file_name(&self.day));
        let rolled = self.dir.join(format!("{}.1", Self::file_name(&self.day)));
        self.file = None;
        let _ = std::fs::remove_file(&rolled);
        if path.is_file() {
            let _ = std::fs::rename(&path, &rolled);
        }
        self.open_for_day()
    }

    /// 删掉超过 [`RETENTION_DAYS`] 天的文件（`.log` 与 `.log.1`）。
    ///
    /// 按文件名里的日期判断：拷目录、改系统时间都不该让审计永远留着。
    pub fn prune_old(&self) {
        let Some(cutoff_day) = shift_day(&self.day, -RETENTION_DAYS) else {
            return;
        };
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let Some(rest) = name.strip_prefix("audit-") else {
                continue;
            };
            let Some(day) = rest.split('.').next() else {
                continue;
            };
            if !rest.ends_with(".log") && !rest.contains(".log.") {
                continue;
            }
            let Some(_) = parse_day(day) else {
                continue;
            };
            if day < cutoff_day.as_str() {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

/// 本地日期 `YYYY-MM-DD`。时间本身由 `opsdesk-host`（OS 层）提供。
pub fn today() -> String {
    opsdesk_host::paths::local_day()
}

/// 本地时间 `YYYY-MM-DDTHH:MM:SS`。
pub fn now_stamp() -> String {
    opsdesk_host::paths::local_stamp()
}

/// `YYYY-MM-DD` → (年, 月, 日)。
fn parse_day(day: &str) -> Option<(i32, u32, u32)> {
    let b = day.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let y: i32 = day[0..4].parse().ok()?;
    let m: u32 = day[5..7].parse().ok()?;
    let d: u32 = day[8..10].parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    Some((y, m, d))
}

/// 公历日期 → 距 1970-01-01 的天数（Howard Hinnant 的 days_from_civil）。
fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y } as i64;
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = m as i64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// 天数 → 公历日期（days_from_civil 的逆）。
fn civil_from_days(mut z: i64) -> (i32, u32, u32) {
    z += 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y as i32, m as u32, d as u32)
}

/// `day` 前后挪 `delta` 天，返回 `YYYY-MM-DD`。
fn shift_day(day: &str, delta: i64) -> Option<String> {
    let (y, m, d) = parse_day(day)?;
    let (y, m, d) = civil_from_days(days_from_civil(y, m, d) + delta);
    Some(format!("{y:04}-{m:02}-{d:02}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tempdir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "opsdesk-audit-{tag}-{}-{}",
            std::process::id(),
            0u16
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn rec(action: &str) -> Record {
        Record {
            ts: now_stamp(),
            peer: "10.0.0.5:51234".into(),
            key_fp: "SHA256:abc".into(),
            role: "control".into(),
            action: action.into(),
            target: "a.txt".into(),
            result: "ok".into(),
            note: String::new(),
        }
    }

    #[test]
    fn one_record_is_one_json_line() {
        let dir = tempdir("line");
        let mut a = Audit::open(&dir).expect("open");
        let r = rec("file.upload");
        a.record(&r);
        let path = dir.join(Audit::file_name(&today()));
        let text = std::fs::read_to_string(&path).expect("read");
        assert_eq!(text.lines().count(), 1, "一条记录必须只占一行");
        let back: Record = serde_json::from_str(text.trim()).expect("json");
        assert_eq!(back, r, "写进去和读出来必须一样");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn records_append_in_order() {
        let dir = tempdir("append");
        let mut a = Audit::open(&dir).expect("open");
        for i in 0..3 {
            a.record(&rec(&format!("step{i}")));
        }
        let text = std::fs::read_to_string(dir.join(Audit::file_name(&today()))).expect("read");
        let actions: Vec<String> = text
            .lines()
            .map(|l| serde_json::from_str::<Record>(l).expect("json").action)
            .collect();
        assert_eq!(actions, vec!["step0", "step1", "step2"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn day_rollover_starts_a_new_file() {
        let dir = tempdir("roll");
        let mut a = Audit::open(&dir).expect("open");
        a.day = "1999-01-01".to_string(); // 假装上一轮是古早的某天
        a.record(&rec("after_roll"));
        let today_file = dir.join(Audit::file_name(&today()));
        assert!(today_file.is_file(), "跨天必须写到今天的文件里");
        assert!(
            !dir.join(Audit::file_name("1999-01-01")).is_file(),
            "旧日期不该被新建出来"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 多个会话（多个线程）共用同一个写入器：每行都必须能被 serde_json 解析。
    ///
    /// 旧实现每条记录分两次 `write_all`（正文、换行），两个线程交错就会把两行粘在
    /// 一起，现场表现为"审计里有坏行"。
    #[test]
    fn concurrent_sessions_never_tear_a_line() {
        let dir = tempdir("threads");
        let audit = std::sync::Arc::new(std::sync::Mutex::new(Audit::open(&dir).expect("open")));
        let mut handles = Vec::new();
        for t in 0..8 {
            let audit = std::sync::Arc::clone(&audit);
            handles.push(std::thread::spawn(move || {
                for i in 0..50 {
                    audit
                        .lock()
                        .expect("lock")
                        .record(&rec(&format!("t{t}-{i}")));
                }
            }));
        }
        for h in handles {
            h.join().expect("join");
        }
        let text = std::fs::read_to_string(dir.join(Audit::file_name(&today()))).expect("read");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 400, "400 条记录应当是 400 行");
        for line in &lines {
            serde_json::from_str::<Record>(line).expect("每一行都必须是完整 JSON");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn full_file_rolls_to_dot_one_and_reopens() {
        let dir = tempdir("full");
        let mut a = Audit::open(&dir).expect("open");
        a.record(&rec("before_roll"));
        a.written = MAX_BYTES; // 假装写满了
        a.record(&rec("after_roll"));
        let rolled = dir.join(format!("{}.1", Audit::file_name(&today())));
        assert!(rolled.is_file(), "超限要滚成 .1");
        let text = std::fs::read_to_string(&rolled).expect("read rolled");
        assert_eq!(text.lines().count(), 1, ".1 里是滚动前的那一条");
        let current = std::fs::read_to_string(dir.join(Audit::file_name(&today()))).expect("read");
        assert_eq!(current.lines().count(), 1, "新文件从一条开始");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn files_older_than_the_retention_are_deleted() {
        let dir = tempdir("prune");
        std::fs::create_dir_all(&dir).expect("mkdir");
        let old = shift_day(&today(), -(RETENTION_DAYS + 1)).expect("old day");
        let recent = shift_day(&today(), -5).expect("recent day");
        std::fs::write(dir.join(Audit::file_name(&old)), "{}\n").expect("write old");
        std::fs::write(dir.join(format!("{}.1", Audit::file_name(&old))), "{}\n")
            .expect("write old rolled");
        std::fs::write(dir.join(Audit::file_name(&recent)), "{}\n").expect("write recent");
        std::fs::write(dir.join("keep.txt"), "not ours").expect("write other");

        let _a = Audit::open(&dir).expect("open");
        assert!(
            !dir.join(Audit::file_name(&old)).exists(),
            "过期文件要清掉"
        );
        assert!(
            !dir.join(format!("{}.1", Audit::file_name(&old))).exists(),
            "过期的 .1 也要清掉"
        );
        assert!(
            dir.join(Audit::file_name(&recent)).exists(),
            "保留期内的不能动"
        );
        assert!(dir.join("keep.txt").exists(), "不是审计文件的一律不碰");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn date_math_roundtrips() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        for day in ["1999-12-31", "2000-02-29", "2026-11-30", "2100-03-01"] {
            let (y, m, d) = parse_day(day).expect("parse");
            assert_eq!(
                shift_day(&shift_day(day, -1).expect("prev"), 1).expect("next"),
                day
            );
            assert_eq!(civil_from_days(days_from_civil(y, m, d)), (y, m, d));
        }
    }
}

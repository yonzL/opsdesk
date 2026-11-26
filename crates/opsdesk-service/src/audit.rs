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

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// 单文件上限。与 `upgrade.log` 一样，超了就滚成 `.1`，只留一代。
pub const MAX_BYTES: u64 = 8 << 20;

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
    pub fn open(dir: impl Into<PathBuf>) -> std::io::Result<Self> {
        let dir = dir.into();
        std::fs::create_dir_all(&dir)?;
        let mut me = Self {
            dir,
            day: today(),
            file: None,
            written: 0,
        };
        me.rotate_if_needed()?;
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
        self.rotate_if_needed()?;
        let file = match self.file.as_mut() {
            Some(f) => f,
            None => return Ok(()),
        };
        file.write_all(line.as_bytes())?;
        file.write_all(b"\n")?;
        file.flush()?;
        self.written = self.written.saturating_add(line.len() as u64 + 1);
        Ok(())
    }

    /// 跨天换文件、超限滚成 `.1`。两件事都在每次写之前检查，避免长时间运行的
    /// 被控端（工控机常年不重启）一直往同一个文件里堆。
    fn rotate_if_needed(&mut self) -> std::io::Result<()> {
        let day = today();
        let need_roll = self
            .file
            .as_ref()
            .map(|_| self.day != day || self.written >= MAX_BYTES)
            .unwrap_or(true);
        if !need_roll {
            return Ok(());
        }
        self.file = None;
        let path = self.dir.join(Self::file_name(&day));
        if path.is_file() && self.written >= MAX_BYTES {
            let rolled = self.dir.join(format!("{}.1", Self::file_name(&day)));
            let _ = std::fs::remove_file(&rolled);
            let _ = std::fs::rename(&path, &rolled);
        }
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        self.written = file.metadata().map(|m| m.len()).unwrap_or(0);
        self.day = day;
        self.file = Some(file);
        Ok(())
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

    #[test]
    fn one_record_is_one_json_line() {
        let dir = tempdir("line");
        let mut a = Audit::open(&dir).expect("open");
        let rec = Record {
            ts: now_stamp(),
            peer: "10.0.0.5:51234".into(),
            key_fp: "SHA256:abc".into(),
            role: "control".into(),
            action: "file.upload".into(),
            target: "a.txt".into(),
            result: "ok".into(),
            note: String::new(),
        };
        a.record(&rec);
        let path = dir.join(Audit::file_name(&today()));
        let text = std::fs::read_to_string(&path).expect("read");
        assert_eq!(text.lines().count(), 1, "一条记录必须只占一行");
        let back: Record = serde_json::from_str(text.trim()).expect("json");
        assert_eq!(back, rec, "写进去和读出来必须一样");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn records_append_in_order() {
        let dir = tempdir("append");
        let mut a = Audit::open(&dir).expect("open");
        for i in 0..3 {
            a.record(&Record {
                ts: now_stamp(),
                peer: "127.0.0.1:1".into(),
                key_fp: "fp".into(),
                role: "control".into(),
                action: format!("step{i}"),
                target: String::new(),
                result: "ok".into(),
                note: String::new(),
            });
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
        a.record(&Record {
            ts: now_stamp(),
            peer: String::new(),
            key_fp: String::new(),
            role: "control".into(),
            action: "after_roll".into(),
            target: String::new(),
            result: "ok".into(),
            note: String::new(),
        });
        let today_file = dir.join(Audit::file_name(&today()));
        assert!(today_file.is_file(), "跨天必须写到今天的文件里");
        assert!(
            !dir.join(Audit::file_name("1999-01-01")).is_file(),
            "旧日期不该被新建出来"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

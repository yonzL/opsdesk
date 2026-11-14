//! 文件传输队列：**纯状态**，不碰网络也不碰磁盘。
//!
//! S5 两栏传输（上传/下载）的核心规则，全部可单测：
//! - 队列顺序执行，一次一个（单台链路 0.5–0.8 MB/s，并行没有收益，见 D2）；
//! - **冲突三档**（D6）：覆盖 / 跳过 / 自动改名；
//! - **断点续传**：失败/暂停的任务保留已传字节，重试从偏移继续；
//! - 只重发失败项；
//! - 传输方向（上传/下载）只是 `dir` 字段，规则相同。

use std::path::{Path, PathBuf};

/// 冲突策略（决策 D6）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Conflict {
    /// 直接覆盖
    Overwrite,
    /// 跳过同名文件（不传）
    Skip,
    /// 自动改名：`a.txt` → `a (1).txt` → `a (2).txt`
    Rename,
}

impl Conflict {
    pub fn label(self) -> &'static str {
        match self {
            Conflict::Overwrite => "覆盖",
            Conflict::Skip => "跳过",
            Conflict::Rename => "改名",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Conflict::Overwrite => Conflict::Skip,
            Conflict::Skip => Conflict::Rename,
            Conflict::Rename => Conflict::Overwrite,
        }
    }
}

/// 传输方向。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    /// 本机 → 被控端
    Upload,
    /// 被控端 → 本机
    Download,
}

impl Direction {
    pub fn label(self) -> &'static str {
        match self {
            Direction::Upload => "上传",
            Direction::Download => "下载",
        }
    }
}

/// 单个任务的阶段。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskState {
    Queued,
    Running,
    Done,
    Failed,
    Skipped,
    Cancelled,
}

impl TaskState {
    pub fn label(self) -> &'static str {
        match self {
            TaskState::Queued => "排队",
            TaskState::Running => "传输中",
            TaskState::Done => "完成",
            TaskState::Failed => "失败",
            TaskState::Skipped => "已跳过",
            TaskState::Cancelled => "已取消",
        }
    }
}

/// 一个传输任务。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Task {
    pub dir: Direction,
    pub src: PathBuf,
    /// 目标路径（冲突策略确定后才是最终值）
    pub dst: PathBuf,
    pub size: u64,
    pub sent: u64,
    pub state: TaskState,
    pub note: String,
}

impl Task {
    pub fn new(dir: Direction, src: PathBuf, dst: PathBuf, size: u64) -> Self {
        Self {
            dir,
            src,
            dst,
            size,
            sent: 0,
            state: TaskState::Queued,
            note: String::new(),
        }
    }

    pub fn percent(&self) -> u8 {
        if self.size == 0 {
            0
        } else {
            ((self.sent.min(self.size) * 100) / self.size) as u8
        }
    }

    /// 需要从哪个偏移继续。
    pub fn resume_from(&self) -> u64 {
        match self.state {
            TaskState::Failed | TaskState::Cancelled => self.sent,
            _ => 0,
        }
    }

    pub fn name(&self) -> String {
        self.src
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default()
    }
}

/// 自动改名的候选：`a.txt` → `a (1).txt`、`a (2).txt` …
///
/// `taken` 提供"目标端已存在的名字"，避免我们改出来的名字又撞上。
pub fn renamed(dst: &Path, taken: impl Fn(&str) -> bool) -> PathBuf {
    let stem = dst
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let ext = dst
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    for n in 1..=9999 {
        let candidate = format!("{stem} ({n}){ext}");
        if !taken(&candidate) {
            return dst.with_file_name(candidate);
        }
    }
    dst.to_path_buf()
}

/// 队列 + 冲突策略。
#[derive(Debug, Default)]
pub struct TransferQueue {
    tasks: Vec<Task>,
    conflict: Conflict,
}

impl Default for Conflict {
    fn default() -> Self {
        // 默认"跳过"最安全：意外覆盖现场文件比多问一句更糟
        Conflict::Skip
    }
}

impl TransferQueue {
    pub fn new() -> Self {
        Self {
            tasks: Vec::new(),
            conflict: Conflict::default(),
        }
    }

    pub fn conflict(&self) -> Conflict {
        self.conflict
    }

    pub fn set_conflict(&mut self, c: Conflict) {
        self.conflict = c;
    }

    pub fn cycle_conflict(&mut self) -> Conflict {
        self.conflict = self.conflict.next();
        self.conflict
    }

    pub fn tasks(&self) -> &[Task] {
        &self.tasks
    }

    /// 入队。`exists` 判断目标端是否已有同名文件（由调用方去问）。
    ///
    /// 返回是否真的入队（`Skip` 遇到同名时会返回 false 并记一条"已跳过"）。
    pub fn enqueue(
        &mut self,
        dir: Direction,
        src: PathBuf,
        dst: PathBuf,
        size: u64,
        exists: impl Fn(&str) -> bool,
    ) -> bool {
        let taken = |name: &str| exists(name);
        if exists(&task_name(&dst)) {
            match self.conflict {
                Conflict::Skip => {
                    let mut t = Task::new(dir, src, dst, size);
                    t.state = TaskState::Skipped;
                    t.note = "同名文件已存在，按策略跳过".into();
                    self.tasks.push(t);
                    return false;
                }
                Conflict::Rename => {
                    let new_dst = renamed(&dst, taken);
                    self.tasks.push(Task::new(dir, src, new_dst, size));
                    return true;
                }
                Conflict::Overwrite => {}
            }
        }
        self.tasks.push(Task::new(dir, src, dst, size));
        true
    }

    /// 下一个该跑的任务（队列顺序，一次一个）。
    pub fn next_runnable(&self) -> Option<usize> {
        if self.tasks.iter().any(|t| t.state == TaskState::Running) {
            return None;
        }
        self.tasks.iter().position(|t| t.state == TaskState::Queued)
    }

    pub fn mark_running(&mut self, index: usize) -> bool {
        match self.tasks.get_mut(index) {
            Some(t) if t.state == TaskState::Queued => {
                t.state = TaskState::Running;
                t.note.clear();
                true
            }
            _ => false,
        }
    }

    pub fn report(&mut self, index: usize, sent: u64) {
        if let Some(t) = self.tasks.get_mut(index) {
            t.sent = sent.min(t.size);
        }
    }

    pub fn finish(&mut self, index: usize, ok: bool, note: &str) {
        if let Some(t) = self.tasks.get_mut(index) {
            if ok {
                t.state = TaskState::Done;
                t.sent = t.size;
            } else {
                t.state = TaskState::Failed;
            }
            t.note = note.to_string();
        }
    }

    pub fn cancel(&mut self, index: usize) -> bool {
        match self.tasks.get_mut(index) {
            Some(t) if matches!(t.state, TaskState::Queued | TaskState::Running) => {
                t.state = TaskState::Cancelled;
                t.note = "已取消".into();
                true
            }
            _ => false,
        }
    }

    /// 只重发失败/取消的（D5 同款语义），保留已传字节。
    pub fn retry_failed(&mut self) -> usize {
        let mut n = 0;
        for t in &mut self.tasks {
            if matches!(t.state, TaskState::Failed | TaskState::Cancelled) {
                t.state = TaskState::Queued;
                t.note = "重试".into();
                n += 1;
            }
        }
        n
    }

    /// 清掉已完成/已跳过/已取消的任务（队列变干净）。
    pub fn clear_finished(&mut self) -> usize {
        let before = self.tasks.len();
        self.tasks
            .retain(|t| matches!(t.state, TaskState::Queued | TaskState::Running));
        before - self.tasks.len()
    }

    /// `(完成, 失败, 待办, 跳过, 取消)`
    pub fn summary(&self) -> (usize, usize, usize, usize, usize) {
        let mut s = (0, 0, 0, 0, 0);
        for t in &self.tasks {
            match t.state {
                TaskState::Done => s.0 += 1,
                TaskState::Failed => s.1 += 1,
                TaskState::Queued | TaskState::Running => s.2 += 1,
                TaskState::Skipped => s.3 += 1,
                TaskState::Cancelled => s.4 += 1,
            }
        }
        s
    }

    /// 一行汇总，界面底部直接显示。
    pub fn summary_line(&self) -> String {
        let (done, failed, pending, skipped, cancelled) = self.summary();
        format!("完成 {done} · 失败 {failed} · 待办 {pending} · 跳过 {skipped} · 取消 {cancelled}")
    }

    pub fn is_finished(&self) -> bool {
        !self
            .tasks
            .iter()
            .any(|t| matches!(t.state, TaskState::Queued | TaskState::Running))
    }
}

fn task_name(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q() -> TransferQueue {
        TransferQueue::new()
    }

    #[test]
    fn default_conflict_is_skip() {
        assert_eq!(q().conflict(), Conflict::Skip, "默认跳过最安全");
    }

    #[test]
    fn conflict_cycles_three_ways() {
        let mut queue = q();
        assert_eq!(queue.cycle_conflict(), Conflict::Rename);
        assert_eq!(queue.cycle_conflict(), Conflict::Overwrite);
        assert_eq!(queue.cycle_conflict(), Conflict::Skip);
    }

    #[test]
    fn skip_policy_marks_skipped_and_does_not_queue() {
        let mut queue = q();
        let ok = queue.enqueue(
            Direction::Upload,
            PathBuf::from("C:/a/readme.txt"),
            PathBuf::from("C:/dst/readme.txt"),
            100,
            |_| true,
        );
        assert!(!ok, "跳过策略下不入队");
        assert_eq!(queue.tasks()[0].state, TaskState::Skipped);
        assert!(queue.next_runnable().is_none());
    }

    #[test]
    fn overwrite_policy_keeps_target_name() {
        let mut queue = q();
        queue.set_conflict(Conflict::Overwrite);
        assert!(queue.enqueue(
            Direction::Upload,
            PathBuf::from("C:/a/x.bin"),
            PathBuf::from("C:/dst/x.bin"),
            10,
            |_| true,
        ));
        assert_eq!(queue.tasks()[0].dst, PathBuf::from("C:/dst/x.bin"));
    }

    #[test]
    fn rename_policy_picks_first_free_name() {
        let mut queue = q();
        queue.set_conflict(Conflict::Rename);
        // 目标端已有 x.bin 与 "x (1).bin"
        let taken = |n: &str| n == "x.bin" || n == "x (1).bin";
        assert!(queue.enqueue(
            Direction::Upload,
            PathBuf::from("C:/a/x.bin"),
            PathBuf::from("C:/dst/x.bin"),
            10,
            taken,
        ));
        assert_eq!(queue.tasks()[0].dst, PathBuf::from("C:/dst/x (2).bin"));
    }

    #[test]
    fn renamed_keeps_extension_and_directory() {
        let out = renamed(Path::new("/dst/report.tar.gz"), |n| n == "report.tar (1).gz");
        assert_eq!(out, PathBuf::from("/dst/report.tar (2).gz"));
    }

    #[test]
    fn one_at_a_time_runner() {
        let mut queue = q();
        queue.enqueue(Direction::Upload, "a".into(), "d/a".into(), 1, |_| false);
        queue.enqueue(Direction::Upload, "b".into(), "d/b".into(), 1, |_| false);
        let i = queue.next_runnable().expect("应有任务");
        queue.mark_running(i);
        assert!(queue.next_runnable().is_none(), "有在跑的就不再开新的");
        queue.finish(i, true, "");
        assert_eq!(queue.next_runnable(), Some(1), "完成一个才轮到下一个");
    }

    #[test]
    fn download_and_upload_share_rules() {
        let mut queue = q();
        queue.enqueue(Direction::Download, "r/a".into(), "l/a".into(), 5, |_| false);
        let i = queue.next_runnable().unwrap();
        queue.mark_running(i);
        queue.report(i, 2);
        assert_eq!(queue.tasks()[i].percent(), 40);
        queue.finish(i, false, "连接断开");
        assert_eq!(queue.tasks()[i].resume_from(), 2, "失败保留断点");
        assert_eq!(queue.retry_failed(), 1);
        assert_eq!(queue.tasks()[i].resume_from(), 0, "重新排队后从头");
    }

    #[test]
    fn clear_finished_keeps_pending_iteration() {
        let mut queue = q();
        queue.enqueue(Direction::Upload, "a".into(), "d/a".into(), 1, |_| false);
        queue.enqueue(Direction::Upload, "b".into(), "d/b".into(), 1, |_| false);
        let i = queue.next_runnable().unwrap();
        queue.mark_running(i);
        queue.finish(i, true, "");
        assert_eq!(queue.clear_finished(), 1);
        assert_eq!(queue.tasks().len(), 1);
    }

    #[test]
    fn summary_counts_each_state() {
        let mut queue = q();
        queue.enqueue(Direction::Upload, "a".into(), "d/a".into(), 1, |_| false);
        queue.enqueue(Direction::Upload, "b".into(), "d/b".into(), 1, |_| false);
        queue.enqueue(Direction::Upload, "c".into(), "d/c".into(), 1, |_| true); // Skip
        let i = queue.next_runnable().unwrap();
        queue.mark_running(i);
        queue.cancel(i);
        let (done, failed, pending, skipped, cancelled) = queue.summary();
        assert_eq!((done, failed, pending, skipped, cancelled), (0, 0, 1, 1, 1));
    }
}

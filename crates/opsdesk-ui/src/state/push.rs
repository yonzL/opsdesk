//! 分发状态机：**纯状态**，不碰网络、不碰文件系统。
//!
//! 为什么先做这一层：并发数、失败重试、优先级、离线跳过的规则最容易写错，
//! 而它们不依赖真实被控端就能用单测钉死（200 台现场没法天天试）。
//!
//! 决策依据（`docs/25-decisions.md` §6）：
//! - 并发 **1–4 可调**（1 = 串行）；
//! - 失败**只重发失败项**，不重发已成功的；
//! - 离线主机**跳过且不占并发名额**；
//! - 单台可「优先 / 暂停 / 取消」；
//! - 支持**断点续传**（同一台重来不从头传）。

/// 单台主机的状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowState {
    /// 排队中，等待分配
    Queued,
    /// 正在传输
    Running,
    /// 完成（含 SHA256 校验通过）
    Done,
    /// 失败（连接断、校验不符、磁盘不足、文件被占用……）
    Failed,
    /// 离线，未尝试（不占并发名额）
    Skipped,
    /// 用户取消（未开始的不会再推）
    Cancelled,
    /// 用户暂停（轮到时也不推）
    Paused,
}

impl RowState {
    /// 是否还需要（或正在）传输。
    pub fn is_active(self) -> bool {
        matches!(self, RowState::Queued | RowState::Running)
    }

    /// 是否已经结束（不论成败）。
    pub fn is_finished(self) -> bool {
        matches!(
            self,
            RowState::Done | RowState::Failed | RowState::Skipped | RowState::Cancelled
        )
    }

    pub fn label(self) -> &'static str {
        match self {
            RowState::Queued => "排队中",
            RowState::Running => "传输中",
            RowState::Done => "完成",
            RowState::Failed => "失败",
            RowState::Skipped => "离线未尝试",
            RowState::Cancelled => "已取消",
            RowState::Paused => "已暂停",
        }
    }
}

/// 一台主机的分发进度。
#[derive(Clone, Debug)]
pub struct PushRow {
    pub addr: String,
    pub state: RowState,
    /// 0–100
    pub percent: u8,
    /// 已传字节 / 总字节（断点续传时用来算从哪继续）
    pub sent: u64,
    pub total: u64,
    /// 最近一条说明（当前文件名 / 失败原因）
    pub note: String,
}

impl PushRow {
    pub fn new(addr: impl Into<String>, total: u64) -> Self {
        Self {
            addr: addr.into(),
            state: RowState::Queued,
            percent: 0,
            sent: 0,
            total,
            note: String::new(),
        }
    }

    /// 断点续传用的起点偏移。
    pub fn resume_offset(&self) -> u64 {
        if self.state == RowState::Failed || self.state == RowState::Paused {
            self.sent
        } else {
            0
        }
    }

    fn recalc_percent(&mut self) {
        self.percent = if self.total == 0 {
            0
        } else {
            ((self.sent.min(self.total) * 100) / self.total) as u8
        };
    }
}

/// 一次分发任务的状态。
#[derive(Debug)]
pub struct PushState {
    rows: Vec<PushRow>,
    /// 并发上限（1–4）
    concurrency: usize,
    /// 每个文件的总大小（单文件分发；换文件要新建任务）
    total_bytes: u64,
}

/// 一次调度决策：现在应该开哪几台。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Batch {
    /// 新开传输的主机下标
    pub start: Vec<usize>,
    /// 已经在跑的数量（便于界面显示 x/y）
    pub running: usize,
}

impl PushState {
    pub fn new(targets: impl IntoIterator<Item = String>, total_bytes: u64) -> Self {
        Self {
            rows: targets
                .into_iter()
                .map(|a| PushRow::new(a, total_bytes))
                .collect(),
            concurrency: 1,
            total_bytes,
        }
    }

    pub fn rows(&self) -> &[PushRow] {
        &self.rows
    }

    pub fn total_bytes(&self) -> u64 {
        self.total_bytes
    }

    pub fn concurrency(&self) -> usize {
        self.concurrency
    }

    /// 设置并发：夹在 1–4（决策 D2）。
    pub fn set_concurrency(&mut self, n: usize) -> usize {
        self.concurrency = n.clamp(1, 4);
        self.concurrency
    }

    /// 汇总：`(完成, 失败, 待办, 跳过, 取消, 暂停)`
    pub fn summary(&self) -> (usize, usize, usize, usize, usize, usize) {
        let mut s = (0, 0, 0, 0, 0, 0);
        for r in &self.rows {
            match r.state {
                RowState::Done => s.0 += 1,
                RowState::Failed => s.1 += 1,
                RowState::Queued | RowState::Running => s.2 += 1,
                RowState::Skipped => s.3 += 1,
                RowState::Cancelled => s.4 += 1,
                RowState::Paused => s.5 += 1,
            }
        }
        s
    }

    /// 是否全部结束（没有排队/传输中）。
    pub fn is_finished(&self) -> bool {
        self.rows.iter().all(|r| !r.state.is_active())
    }

    /// 调度：在并发上限内，从队首挑出该开的主机。
    ///
    /// 规则（每条都有单测）：
    /// 1. 已在跑的不重复开；
    /// 2. 离线跳过、暂停、取消、完成、失败的一律不碰；
    /// 3. 并发名额 = 上限 − 正在跑的数量；
    /// 4. 按 `rows` 顺序取（「优先」通过把行挪到前面实现）。
    pub fn next_batch(&self) -> Batch {
        let running = self
            .rows
            .iter()
            .filter(|r| r.state == RowState::Running)
            .count();
        let slots = self.concurrency.saturating_sub(running);
        let start: Vec<usize> = if slots == 0 {
            Vec::new()
        } else {
            self.rows
                .iter()
                .enumerate()
                .filter(|(_, r)| r.state == RowState::Queued)
                .map(|(i, _)| i)
                .take(slots)
                .collect()
        };
        Batch { start, running }
    }

    /// 标记开始传输。
    pub fn mark_running(&mut self, index: usize) -> bool {
        match self.rows.get_mut(index) {
            Some(r) if r.state == RowState::Queued => {
                r.state = RowState::Running;
                r.note.clear();
                true
            }
            _ => false,
        }
    }

    /// 上报进度（字节）。
    pub fn report_progress(&mut self, index: usize, sent: u64, note: &str) {
        if let Some(r) = self.rows.get_mut(index) {
            r.sent = sent.min(r.total);
            r.note = note.to_string();
            r.recalc_percent();
        }
    }

    /// 传完一台；`sha_ok == false` 视为失败（决策 D3）。
    pub fn finish(&mut self, index: usize, sha_ok: bool, note: &str) {
        if let Some(r) = self.rows.get_mut(index) {
            if sha_ok {
                r.state = RowState::Done;
                r.sent = r.total;
                r.percent = 100;
            } else {
                r.state = RowState::Failed;
            }
            r.note = note.to_string();
        }
    }

    /// 传输失败（连接断、磁盘不足、文件被占用……）。
    pub fn fail(&mut self, index: usize, reason: &str) {
        if let Some(r) = self.rows.get_mut(index) {
            r.state = RowState::Failed;
            r.note = reason.to_string();
        }
    }

    /// 探活结果回来：离线且还没开始的，直接标「离线未尝试」。
    pub fn mark_offline(&mut self, index: usize) {
        if let Some(r) = self.rows.get_mut(index) {
            if r.state == RowState::Queued {
                r.state = RowState::Skipped;
                r.note = "离线未尝试".into();
            }
        }
    }

    /// 只重发失败项（决策 D5）：失败的回到排队，**保留已传字节**做断点续传。
    pub fn retry_failed(&mut self) -> usize {
        let mut n = 0;
        for r in &mut self.rows {
            if r.state == RowState::Failed {
                r.state = RowState::Queued;
                r.note = "重试中".into();
                n += 1;
            }
        }
        n
    }

    /// 停止仍在排队或暂停的行（决策 D5 的「取消」）。
    ///
    /// 已在传输中的不动：断开正在传的连接需要传输层配合，交给调用方决定。
    pub fn cancel_pending(&mut self) -> usize {
        let mut n = 0;
        for r in &mut self.rows {
            if matches!(r.state, RowState::Queued | RowState::Paused) {
                r.state = RowState::Cancelled;
                n += 1;
            }
        }
        n
    }

    /// 单台重试：失败的行回到排队（保留已传字节 = 断点续传）。
    pub fn retry_row(&mut self, index: usize) -> bool {
        match self.rows.get_mut(index) {
            Some(r) if r.state == RowState::Failed => {
                r.state = RowState::Queued;
                r.note = "重试中".into();
                true
            }
            Some(r) if r.state == RowState::Cancelled => {
                r.state = RowState::Queued;
                r.sent = 0;
                r.percent = 0;
                r.note = "重新排队".into();
                true
            }
            _ => false,
        }
    }

    /// 单台取消。
    pub fn cancel(&mut self, index: usize) -> bool {
        match self.rows.get_mut(index) {
            Some(r) if matches!(r.state, RowState::Queued | RowState::Paused) => {
                r.state = RowState::Cancelled;
                r.note = "已取消".into();
                true
            }
            _ => false,
        }
    }

    /// 单台暂停 / 恢复。
    pub fn toggle_pause(&mut self, index: usize) -> bool {
        match self.rows.get_mut(index) {
            Some(r) => {
                r.state = match r.state {
                    RowState::Queued => RowState::Paused,
                    RowState::Paused => RowState::Queued,
                    _ => return false,
                };
                true
            }
            None => false,
        }
    }

    /// 优先：把这一台挪到**还没结束的第一位**（不打断正在跑的）。
    pub fn priority(&mut self, index: usize) -> bool {
        if index >= self.rows.len() || !matches!(
            self.rows[index].state,
            RowState::Queued | RowState::Paused
        ) {
            return false;
        }
        // 找到第一个「排队中」的位置
        let Some(front) = self.rows.iter().position(|r| r.state == RowState::Queued) else {
            return false;
        };
        if front == index {
            return true;
        }
        let row = self.rows.remove(index);
        let insert_at = if front > index { index } else { front };
        self.rows.insert(insert_at, row);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(n: usize, total: u64) -> PushState {
        PushState::new((0..n).map(|i| format!("10.0.0.{i}:21118")), total)
    }

    #[test]
    fn concurrency_is_clamped_to_1_4() {
        let mut s = state(3, 100);
        assert_eq!(s.set_concurrency(0), 1);
        assert_eq!(s.set_concurrency(9), 4);
        assert_eq!(s.set_concurrency(2), 2);
    }

    #[test]
    fn batch_respects_concurrency_and_running() {
        let mut s = state(5, 100);
        s.set_concurrency(2);
        assert_eq!(s.next_batch().start, vec![0, 1]);

        s.mark_running(0);
        s.mark_running(1);
        assert!(s.next_batch().start.is_empty(), "名额已满，不该再开");

        s.finish(0, true, "");
        assert_eq!(s.next_batch().start, vec![2], "空出一个名额");
    }

    #[test]
    fn serial_mode_starts_one_at_a_time() {
        let mut s = state(3, 100);
        s.set_concurrency(1);
        assert_eq!(s.next_batch().start, vec![0]);
        s.mark_running(0);
        assert!(s.next_batch().start.is_empty());
    }

    #[test]
    fn offline_rows_are_skipped_and_free_their_slot() {
        let mut s = state(3, 100);
        s.set_concurrency(1);
        s.mark_offline(0);
        assert_eq!(s.rows()[0].state, RowState::Skipped);
        assert_eq!(s.next_batch().start, vec![1], "离线的不占名额");
        // 已经在跑的不该被改成跳过
        s.mark_running(1);
        s.mark_offline(1);
        assert_eq!(s.rows()[1].state, RowState::Running);
    }

    #[test]
    fn retry_only_touches_failed_and_keeps_resume_offset() {
        let mut s = state(3, 1000);
        s.mark_running(0);
        s.report_progress(0, 400, "传了一半");
        s.fail(0, "连接断开");
        s.finish(1, true, "");
        s.mark_offline(2);

        assert_eq!(s.rows()[0].resume_offset(), 400, "断点续传保留偏移");
        let n = s.retry_failed();
        assert_eq!(n, 1, "只重发失败项");
        assert_eq!(s.rows()[0].state, RowState::Queued);
        assert_eq!(s.rows()[1].state, RowState::Done, "已成功的不动");
        assert_eq!(s.rows()[2].state, RowState::Skipped, "离线的不动");
    }

    #[test]
    fn sha_mismatch_counts_as_failure() {
        let mut s = state(1, 100);
        s.mark_running(0);
        s.finish(0, false, "SHA256 不匹配");
        assert_eq!(s.rows()[0].state, RowState::Failed);
        assert_eq!(s.summary().1, 1);
    }

    #[test]
    fn priority_moves_row_to_front_of_queue() {
        let mut s = state(4, 100);
        s.set_concurrency(2);
        s.mark_running(0); // 0 在跑，不打断，但还有 1 个名额
        assert!(s.priority(3));
        let batch = s.next_batch();
        assert_eq!(batch.start.len(), 1, "只剩一个名额");
        assert_eq!(
            s.rows()[batch.start[0]].addr, "10.0.0.3:21118",
            "优先的那台排在队首，先开它"
        );
        assert_eq!(s.rows()[0].state, RowState::Running, "正在跑的不被打断");
    }

    #[test]
    fn pause_prevents_start_and_toggle_resumes() {
        let mut s = state(2, 100);
        s.set_concurrency(1);
        assert!(s.toggle_pause(0));
        assert_eq!(
            s.next_batch().start,
            vec![1],
            "0 被暂停，名额让给 1"
        );
        assert!(s.toggle_pause(0), "恢复 0");
        assert_eq!(s.next_batch().start, vec![0], "恢复后按顺序先开 0");
    }

    #[test]
    fn cancel_pending_leaves_running_alone() {
        let mut s = state(3, 100);
        s.mark_running(0);
        let n = s.cancel_pending();
        assert_eq!(n, 2);
        assert_eq!(s.rows()[0].state, RowState::Running, "在传的不动");
        assert!(s.is_finished() == false);
    }

    #[test]
    fn progress_percent_is_bounded() {
        let mut s = state(1, 200);
        s.report_progress(0, 100, "");
        assert_eq!(s.rows()[0].percent, 50);
        s.report_progress(0, 999, "");
        assert_eq!(s.rows()[0].percent, 100, "超出总量也要夹住");
    }

    #[test]
    fn summary_counts_each_state() {
        let mut s = state(4, 100);
        s.finish(0, true, "");
        s.fail(1, "x");
        s.mark_offline(2);
        let (done, failed, pending, skipped, cancelled, paused) = s.summary();
        assert_eq!((done, failed, pending, skipped, cancelled, paused), (1, 1, 1, 1, 0, 0));
    }
}

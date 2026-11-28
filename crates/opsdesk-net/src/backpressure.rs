//! 出站背压队列：按平面给出容量与丢弃策略。
//!
//! 协议库只提供确定性的队列语义，不绑定运行时。默认容量按 D21：
//! control 16、input 4096、video 1（只留最新）、cursor 4。

use std::collections::VecDeque;

/// control 队列容量。
pub const CONTROL_QUEUE_CAPACITY: usize = 16;
/// input 队列容量。
pub const INPUT_QUEUE_CAPACITY: usize = 4096;
/// video 队列容量；1 表示只留最新一帧。
pub const VIDEO_QUEUE_CAPACITY: usize = 1;
/// cursor 队列容量。
pub const CURSOR_QUEUE_CAPACITY: usize = 4;

/// 队列所属平面。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum QueueKind {
    Control,
    Input,
    Video,
    Cursor,
}

/// 队列满时的策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueuePolicy {
    /// 拒绝新元素，由调用方等待/重试（control）。
    Backpressure,
    /// 丢弃最旧元素，保留新元素。
    DropOldest,
}

/// `push` 的结果。`Full`/`DroppedOldest` 都携带被移出的元素，便于调用方记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PushOutcome<T> {
    Enqueued,
    DroppedOldest(T),
    Full(T),
}

/// 单平面队列统计。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueueStats {
    pub kind: QueueKind,
    pub depth: usize,
    pub capacity: usize,
    pub dropped: u64,
    pub rejected: u64,
}

/// 单平面有界队列。
#[derive(Debug, Clone)]
pub struct BackpressureQueue<T> {
    kind: QueueKind,
    capacity: usize,
    policy: QueuePolicy,
    items: VecDeque<T>,
    dropped: u64,
    rejected: u64,
}

impl<T> BackpressureQueue<T> {
    pub fn new(kind: QueueKind, capacity: usize, policy: QueuePolicy) -> Self {
        assert!(capacity > 0, "queue capacity must be > 0");
        Self {
            kind,
            capacity,
            policy,
            items: VecDeque::with_capacity(capacity.min(64)),
            dropped: 0,
            rejected: 0,
        }
    }

    pub fn kind(&self) -> QueueKind {
        self.kind
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn policy(&self) -> QueuePolicy {
        self.policy
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn is_full(&self) -> bool {
        self.items.len() >= self.capacity
    }

    pub fn push(&mut self, item: T) -> PushOutcome<T> {
        if self.is_full() {
            match self.policy {
                QueuePolicy::Backpressure => {
                    self.rejected += 1;
                    return PushOutcome::Full(item);
                }
                QueuePolicy::DropOldest => {
                    let old = self.items.pop_front().expect("full queue has an item");
                    self.dropped += 1;
                    self.items.push_back(item);
                    return PushOutcome::DroppedOldest(old);
                }
            }
        }
        self.items.push_back(item);
        PushOutcome::Enqueued
    }

    pub fn pop(&mut self) -> Option<T> {
        self.items.pop_front()
    }

    pub fn drain(&mut self) -> impl Iterator<Item = T> + '_ {
        self.items.drain(..)
    }

    pub fn stats(&self) -> QueueStats {
        QueueStats {
            kind: self.kind,
            depth: self.items.len(),
            capacity: self.capacity,
            dropped: self.dropped,
            rejected: self.rejected,
        }
    }
}

/// 四平面出站队列集合。
#[derive(Debug, Clone)]
pub struct PlaneQueues<T> {
    control: BackpressureQueue<T>,
    input: BackpressureQueue<T>,
    video: BackpressureQueue<T>,
    cursor: BackpressureQueue<T>,
}

impl<T> Default for PlaneQueues<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> PlaneQueues<T> {
    pub fn new() -> Self {
        Self {
            control: BackpressureQueue::new(
                QueueKind::Control,
                CONTROL_QUEUE_CAPACITY,
                QueuePolicy::Backpressure,
            ),
            // 输入用 Backpressure 而不是 DropOldest：队列满时丢最旧会把一次点击或
            // 一个 key_up 静默吃掉，表现为"少点了一下"或按键粘住。容量 4096 让它
            // 事实上永不触发；真触发时向上返回 WouldBlock，由调用方决定重试。
            input: BackpressureQueue::new(
                QueueKind::Input,
                INPUT_QUEUE_CAPACITY,
                QueuePolicy::Backpressure,
            ),
            video: BackpressureQueue::new(
                QueueKind::Video,
                VIDEO_QUEUE_CAPACITY,
                QueuePolicy::DropOldest,
            ),
            cursor: BackpressureQueue::new(
                QueueKind::Cursor,
                CURSOR_QUEUE_CAPACITY,
                QueuePolicy::DropOldest,
            ),
        }
    }

    pub fn push(&mut self, kind: QueueKind, item: T) -> PushOutcome<T> {
        match kind {
            QueueKind::Control => self.control.push(item),
            QueueKind::Input => self.input.push(item),
            QueueKind::Video => self.video.push(item),
            QueueKind::Cursor => self.cursor.push(item),
        }
    }

    pub fn pop(&mut self, kind: QueueKind) -> Option<T> {
        match kind {
            QueueKind::Control => self.control.pop(),
            QueueKind::Input => self.input.pop(),
            QueueKind::Video => self.video.pop(),
            QueueKind::Cursor => self.cursor.pop(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.control.is_empty()
            && self.input.is_empty()
            && self.video.is_empty()
            && self.cursor.is_empty()
    }

    pub fn stats(&self, kind: QueueKind) -> QueueStats {
        match kind {
            QueueKind::Control => self.control.stats(),
            QueueKind::Input => self.input.stats(),
            QueueKind::Video => self.video.stats(),
            QueueKind::Cursor => self.cursor.stats(),
        }
    }

    pub fn all_stats(&self) -> [QueueStats; 4] {
        [
            self.control.stats(),
            self.input.stats(),
            self.video.stats(),
            self.cursor.stats(),
        ]
    }

    pub fn clear(&mut self) {
        while self.control.pop().is_some() {}
        while self.input.pop().is_some() {}
        while self.video.pop().is_some() {}
        while self.cursor.pop().is_some() {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_queue_applies_backpressure_at_16() {
        let mut q = BackpressureQueue::new(
            QueueKind::Control,
            CONTROL_QUEUE_CAPACITY,
            QueuePolicy::Backpressure,
        );
        for i in 0..CONTROL_QUEUE_CAPACITY {
            assert_eq!(q.push(i), PushOutcome::Enqueued);
        }
        assert_eq!(q.push(99), PushOutcome::Full(99));
        assert_eq!(q.stats().rejected, 1);
        assert_eq!(q.stats().dropped, 0);
        assert_eq!(q.len(), CONTROL_QUEUE_CAPACITY);
    }

    #[test]
    fn input_queue_refuses_instead_of_dropping() {
        let mut q = PlaneQueues::new();
        for i in 0..INPUT_QUEUE_CAPACITY {
            assert_eq!(q.push(QueueKind::Input, i), PushOutcome::Enqueued);
        }
        // 满队时拒绝新元素，而不是把最旧的挤掉——一次点击或一个 key_up
        // 静默消失，在远端表现为"少点了一下"或按键粘住。
        assert_eq!(
            q.push(QueueKind::Input, 4096),
            PushOutcome::Full(4096)
        );
        assert_eq!(q.stats(QueueKind::Input).rejected, 1);
        assert_eq!(q.stats(QueueKind::Input).dropped, 0);
        assert_eq!(q.stats(QueueKind::Input).depth, INPUT_QUEUE_CAPACITY);
        assert_eq!(q.pop(QueueKind::Input), Some(0));
    }

    #[test]
    fn video_queue_keeps_only_latest() {
        let mut q = PlaneQueues::new();
        assert_eq!(q.push(QueueKind::Video, "a"), PushOutcome::Enqueued);
        assert_eq!(
            q.push(QueueKind::Video, "b"),
            PushOutcome::DroppedOldest("a")
        );
        assert_eq!(q.pop(QueueKind::Video), Some("b"));
        assert_eq!(q.stats(QueueKind::Video).dropped, 1);
    }

    #[test]
    fn cursor_queue_drops_oldest_at_4() {
        let mut q = PlaneQueues::new();
        for i in 0..4 {
            assert_eq!(q.push(QueueKind::Cursor, i), PushOutcome::Enqueued);
        }
        assert_eq!(q.push(QueueKind::Cursor, 4), PushOutcome::DroppedOldest(0));
        assert_eq!(q.pop(QueueKind::Cursor), Some(1));
        assert_eq!(q.stats(QueueKind::Cursor).dropped, 1);
    }

    #[test]
    fn all_stats_report_four_planes() {
        let mut q = PlaneQueues::new();
        q.push(QueueKind::Control, 1);
        q.push(QueueKind::Input, 2);
        q.push(QueueKind::Video, 3);
        q.push(QueueKind::Cursor, 4);
        let stats = q.all_stats();
        assert_eq!(stats[0].kind, QueueKind::Control);
        assert_eq!(stats[1].kind, QueueKind::Input);
        assert_eq!(stats[2].kind, QueueKind::Video);
        assert_eq!(stats[3].kind, QueueKind::Cursor);
    }
}

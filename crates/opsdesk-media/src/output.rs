//! `MFT_OUTPUT_DATA_BUFFER` 的所有权容器。
//!
//! `pSample` / `pEvents` 在 `windows` crate 里是 `ManuallyDrop`：`ProcessOutput`
//! 成功时可能把调用方给的 sample **换成 MFT 自己的**，`NEED_MORE_INPUT` /
//! `STREAM_CHANGE` 这些"失败"分支也可能留下 sample。任何一条返回路径不把
//! `pSample` 取回来，sample 与它的 `IMFMediaBuffer` 就永远不会 Release。
//!
//! 用法：
//!
//! ```ignore
//! let mut out = OutputBuffer::new(provides_samples.then(make_sample));
//! match transform.ProcessOutput(0, out.buffers_mut(), &mut status) {
//!     Ok(()) => {
//!         if let Some(sample) = out.take_sample() { /* ... */ }
//!     }
//!     Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break, // Drop 也会释放
//!     Err(e) => return Err(e.into()),
//! }
//! ```
//!
//! `Drop` 里也会把剩下的输出收走：即使某条分支忘了取，COM 对象也不会泄漏；
//! 取走时把槽位换成 `None`，同一个 sample 不会被释放第二次。

use std::mem::ManuallyDrop;

use windows::Win32::Media::MediaFoundation::{IMFCollection, IMFSample, MFT_OUTPUT_DATA_BUFFER};

/// 一个（单流）`ProcessOutput` 输出缓冲。
pub struct OutputBuffer {
    buffers: [MFT_OUTPUT_DATA_BUFFER; 1],
}

impl OutputBuffer {
    /// `caller_sample`：调用方提供的空 sample；MFT 自己提供 sample 时传 `None`。
    pub fn new(caller_sample: Option<IMFSample>) -> Self {
        Self {
            buffers: [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: ManuallyDrop::new(caller_sample),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            }],
        }
    }

    /// 交给 `ProcessOutput` 的缓冲指针。
    pub fn buffers_mut(&mut self) -> &mut [MFT_OUTPUT_DATA_BUFFER; 1] {
        &mut self.buffers
    }

    /// 取回输出 sample（成功后调用）。所有权从这里拿走，调用方负责释放。
    pub fn take_sample(&mut self) -> Option<IMFSample> {
        let (sample, events) = self.take_outputs();
        drop(events);
        sample
    }

    fn take_outputs(&mut self) -> (Option<IMFSample>, Option<IMFCollection>) {
        let buf = &mut self.buffers[0];
        (take_slot(&mut buf.pSample), take_slot(&mut buf.pEvents))
    }

    /// 取过之后槽位是否真的空了（`Drop` 依赖这个不变量）。
    #[cfg(test)]
    fn slots_are_empty(&self) -> bool {
        let buf = &self.buffers[0];
        (*buf.pSample).is_none() && (*buf.pEvents).is_none()
    }
}

impl Drop for OutputBuffer {
    fn drop(&mut self) {
        let _ = self.take_outputs();
    }
}

/// 把一个 `ManuallyDrop` 槽位里的值取走，并把槽位换成 `None`。
///
/// 不能用 `ManuallyDrop::take`：它只做 `ptr::read`，槽里还留着同一个指针，
/// `Drop` 时会把已经交出去的对象再释放一次（COM 的 `Release` 会被调两遍）。
fn take_slot<T>(slot: &mut ManuallyDrop<Option<T>>) -> Option<T> {
    ManuallyDrop::into_inner(std::mem::replace(slot, ManuallyDrop::new(None)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;

    /// 空缓冲取两次都不能 panic。
    #[test]
    fn empty_buffer_takes_nothing_twice() {
        let mut buf = OutputBuffer::new(None);
        assert!(buf.take_sample().is_none());
        assert!(buf.take_sample().is_none());
        assert!(buf.slots_are_empty());
        drop(buf);
    }

    struct Counted(Rc<Cell<u32>>);

    impl Drop for Counted {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }

    /// 取走即清空：交出去的值只被释放一次，`Drop` 不会再重复释放。
    #[test]
    fn take_slot_moves_the_value_out_once() {
        let drops = Rc::new(Cell::new(0));
        let mut slot = ManuallyDrop::new(Some(Counted(drops.clone())));

        let first = take_slot(&mut slot);
        assert!(first.is_some());
        assert_eq!(drops.get(), 0, "取走时不应释放");

        assert!(take_slot(&mut slot).is_none(), "第二次必须取到空");
        drop(first);
        assert_eq!(drops.get(), 1, "只释放一次");
    }
}

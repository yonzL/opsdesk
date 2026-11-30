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
//! `Drop` 里也做一次 `take`：即使某个分支忘了取，COM 对象也不会泄漏。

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
        // SAFETY: 两个字段只在本类型里以 ManuallyDrop 保存，且只会被取出一次。
        unsafe {
            let sample = ManuallyDrop::take(&mut self.buffers[0].pSample);
            let events = ManuallyDrop::take(&mut self.buffers[0].pEvents);
            (sample, events)
        }
    }
}

impl Drop for OutputBuffer {
    fn drop(&mut self) {
        let _ = self.take_outputs();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 空缓冲取两次都不能 panic：`ManuallyDrop` 已经被 `take_outputs` 置空。
    #[test]
    fn empty_buffer_takes_nothing_twice() {
        let mut buf = OutputBuffer::new(None);
        assert!(buf.take_sample().is_none());
        assert!(buf.take_sample().is_none());
        drop(buf);
    }
}

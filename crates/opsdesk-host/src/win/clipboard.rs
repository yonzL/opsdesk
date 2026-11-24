//! 剪贴板读写（`OpenClipboard` / `GetClipboardData` / `SetClipboardData`）。
//!
//! 只做 `CF_UNICODETEXT`：协议里 `ClipFormat::Text` 是产品实际会用到的那个，
//! RTF/HTML/PNG 等格式本版返回 [`HostError::ClipboardBusy`]——也就是"该格式
//! 没有承载"，让上层按"取不到"处理，而不是假装成功。
//!
//! 剪贴板是**进程全局**资源：`OpenClipboard` 失败通常是别的进程正持有它，
//! 这里重试几次后报 [`HostError::ClipboardBusy`]。

use windows::Win32::Foundation::{HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::CF_UNICODETEXT;

use crate::types::{ClipFormat, ClipPayload};
use crate::HostError;

const CF_TEXT_CODE: u32 = CF_UNICODETEXT.0 as u32;

fn open_with_retry() -> Result<(), HostError> {
    for _ in 0..5 {
        if unsafe { OpenClipboard(None) }.is_ok() {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    Err(HostError::ClipboardBusy)
}

/// 读文本剪贴板；空剪贴板返回 `Ok(None)`。
pub fn get_text() -> Result<Option<ClipPayload>, HostError> {
    open_with_retry()?;
    let result = read_locked();
    unsafe {
        let _ = CloseClipboard();
    }
    result
}

fn read_locked() -> Result<Option<ClipPayload>, HostError> {
    if unsafe { IsClipboardFormatAvailable(CF_TEXT_CODE) }.is_err() {
        return Ok(None);
    }
    let handle = unsafe { GetClipboardData(CF_TEXT_CODE) }.map_err(|_| HostError::ClipboardBusy)?;
    if handle.is_invalid() {
        return Ok(None);
    }
    let global = HGLOBAL(handle.0);
    let ptr = unsafe { GlobalLock(global) };
    if ptr.is_null() {
        return Err(HostError::ClipboardBusy);
    }
    // 扫到结尾 NUL 为止；上限防止异常数据把内存吃满
    let mut units: Vec<u16> = Vec::new();
    unsafe {
        let mut p = ptr as *const u16;
        loop {
            let u = std::ptr::read(p);
            if u == 0 {
                break;
            }
            units.push(u);
            p = p.add(1);
            if units.len() > crate::MAX_CLIP_BYTES / 2 {
                break;
            }
        }
        let _ = GlobalUnlock(global);
    }
    let text = String::from_utf16_lossy(&units);
    Ok(Some(ClipPayload {
        format: ClipFormat::Text,
        bytes: text.into_bytes(),
    }))
}

/// 写文本剪贴板。
pub fn set_text(text: &str) -> Result<(), HostError> {
    if text.len() > crate::MAX_CLIP_BYTES {
        return Err(HostError::ClipboardTooLarge);
    }
    let units: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = units.len() * 2;

    open_with_retry()?;
    let result = write_locked(&units, bytes);
    unsafe {
        let _ = CloseClipboard();
    }
    result
}

fn write_locked(units: &[u16], bytes: usize) -> Result<(), HostError> {
    unsafe {
        EmptyClipboard().map_err(|_| HostError::ClipboardBusy)?;
        let global = GlobalAlloc(GMEM_MOVEABLE, bytes).map_err(|_| HostError::ClipboardBusy)?;
        if global.is_invalid() {
            return Err(HostError::ClipboardBusy);
        }
        let ptr = GlobalLock(global);
        if ptr.is_null() {
            return Err(HostError::ClipboardBusy);
        }
        std::ptr::copy_nonoverlapping(units.as_ptr(), ptr as *mut u16, units.len());
        let _ = GlobalUnlock(global);
        // 成功后所有权转移给系统，不能自己释放
        SetClipboardData(CF_TEXT_CODE, Some(HANDLE(global.0)))
            .map_err(|_| HostError::ClipboardBusy)?;
    }
    Ok(())
}

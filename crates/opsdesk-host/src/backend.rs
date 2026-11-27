//! `HostBackend`：被控端唯一对外暴露的执行面。
//!
//! 17 个方法，全部同步、全部返回 `Result`、**不留 `unwrap`**：release 构建里
//! `panic = "abort"`，一次 panic 等于进程消失（`newdocs/development.md` 三条铁律）。
//!
//! 这里不认识任何 wire 消息类型；`opsdesk-service` 负责把 53 条控制消息 match 成调用。

use std::path::Path;
use std::sync::mpsc::Sender;

use crate::error::HostError;
use crate::types::{
    ClipPayload, Display, DisplaySelector, FileEntry, FileStat, Frame, Injected, InputEvent,
    SessionInfo, ShotFormat, WatchHandle,
};

/// 被控端执行层。
///
/// 实现者负责把「数据」交给系统：抓屏、注入、读写文件、剪贴板、抓 SAS。
/// 生命周期里只有 `capture` / `inject` / `clipboard_*` 需要 `&mut`，
/// 其余均为 `&self`，方便多线程共享（真实实现内部用锁保护会话句柄）。
pub trait HostBackend: Send + Sync + 'static {
    // —— 显示 ——

    /// 当前所有显示器。**至少 1 块，`primary` 有且只有 1 块**。
    fn displays(&self) -> Result<Vec<Display>, HostError>;

    /// 热插拔监听：每次变化推一次**完整列表**（不推增量）。
    ///
    /// 返回的 [`WatchHandle`] 被 drop 或 `stop()` 时停止监听。
    fn watch_displays(&self, tx: Sender<Vec<Display>>) -> Result<WatchHandle, HostError>;

    // —— 画面 ——

    /// 抓一帧。`pixels.len()` 必须等于 `stride * h`。
    fn capture(&mut self, sel: DisplaySelector) -> Result<Frame, HostError>;

    /// 归还一帧的像素缓冲，供下一次 `capture` 复用。
    ///
    /// DXGI 这条路径的缓冲本来就在我们手里，收回去就不用每帧新分配 7.5 MB、
    /// 也不用把抓好的画面再克隆一份。默认实现什么也不做：后端不关心缓冲
    /// 复用时不必实现它。
    /// 系统剪贴板自上次调用以来变过没有。默认 `false`（后端不支持通知）。
    ///
    /// 上游都不让用户按按钮：RustDesk 监听 `WM_CLIPBOARDUPDATE`，FreeRDP 的
    /// cliprdr 同理。这条信号就是"同步一次"的触发器，读内容与去重由调用方做。
    fn clipboard_changed(&mut self) -> bool {
        false
    }

    /// 这个选择器下，"抓到了一帧"是不是就等价于"画面变了"。
    ///
    /// DXGI 只在有新的呈现时返回（没变化时 `capture` 报 `VideoStalled`），所以
    /// 抓到即变化，上层不必再拿 7.5 MB 去 memcmp；GDI 没有这个信号，只能比像素。
    fn arrival_implies_change(&self, _sel: DisplaySelector) -> bool {
        false
    }

    /// 当前**输入桌面**是不是安全桌面（登录界面 / 锁屏 / UAC）。
    ///
    /// 运行时用它决定会话几何：安全桌面只有一块屏在工作，按 `All` 的包围盒报
    /// `VideoReady` 会与随后抓到的 `Primary` 尺寸不一致，解码器尺寸对不上就出不来帧。
    fn input_desktop_secure(&mut self) -> bool {
        false
    }

    fn recycle_frame(&mut self, frame: Frame) {
        let _ = frame;
    }

    // —— 输入 ——

    /// 注入一批事件（协议上限 16 条）。`applied + dropped` 必须等于 `events.len()`。
    fn inject(&mut self, events: &[InputEvent]) -> Result<Injected, HostError>;

    // —— 剪贴板 ——

    /// 读剪贴板。`None` 表示当前为空，不是错误。
    fn clipboard_get(&mut self) -> Result<Option<ClipPayload>, HostError>;

    /// 写剪贴板。
    fn clipboard_set(&mut self, payload: &ClipPayload) -> Result<(), HostError>;

    // —— 文件 ——

    /// 列目录。返回 `(本页条目, 总数)`；`offset`/`limit` 的协议校验在 service 层。
    fn fs_list(
        &self,
        root: &Path,
        dir: &str,
        offset: u32,
        limit: u16,
        show_hidden: bool,
    ) -> Result<(Vec<FileEntry>, u32), HostError>;

    /// 单条目信息（目录也可）。
    fn fs_stat(&self, root: &Path, dir: &str, name: &str) -> Result<FileStat, HostError>;

    /// 按块读（下载方向）。允许短读，返回实际字节数。
    fn fs_read_block(
        &self,
        root: &Path,
        dir: &str,
        name: &str,
        offset: u64,
        len: u32,
    ) -> Result<Vec<u8>, HostError>;

    /// 按块写（上传方向）。允许乱序，供续传。
    fn fs_write_block(
        &self,
        root: &Path,
        dir: &str,
        name: &str,
        offset: u64,
        data: &[u8],
    ) -> Result<(), HostError>;

    /// 上传收尾：落盘 + 校验。`expect_sha256` 不符时必须报 [`HostError::ShaMismatch`]
    /// 并清掉临时文件。返回最终大小。
    fn fs_finish(
        &self,
        root: &Path,
        dir: &str,
        name: &str,
        expect_sha256: Option<[u8; 32]>,
    ) -> Result<u64, HostError>;

    /// 建目录（已存在视为成功）。
    fn fs_mkdir(&self, root: &Path, dir: &str) -> Result<(), HostError>;

    /// 重命名。
    fn fs_rename(&self, root: &Path, dir: &str, from: &str, to: &str) -> Result<(), HostError>;

    /// 删除（不存在视为成功）。
    fn fs_delete(&self, root: &Path, dir: &str, name: &str) -> Result<(), HostError>;

    // —— 桌面 / 会话 ——

    /// 抓屏并**落到本机** `path`，返回写入字节数。
    fn screenshot_to_file(
        &self,
        sel: DisplaySelector,
        format: ShotFormat,
        path: &Path,
    ) -> Result<u64, HostError>;

    /// 发送 Ctrl+Alt+Del。真实现需要 `SendSAS` 且进程在 `winsta0\Winlogon`。
    fn send_sas(&self) -> Result<(), HostError>;

    /// 当前会话信息。
    fn session_info(&self) -> Result<SessionInfo, HostError>;
}

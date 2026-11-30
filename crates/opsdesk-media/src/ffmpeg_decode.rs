//! ffmpeg 子进程的流式 H.264 解码。
//!
//! 为什么不走 MFT：本机那个 software decoder 不 `DRAIN` 就不给输出，`DRAIN`
//! 之后又停在 EOS 只肯吐首帧（五种复位方式全试过，见 docs/68 §19.4）。
//! 上游三家也都不拿裸 MFT 当实时解码：A 用 openh264、B 用 libavcodec、
//! C 可选但默认 ffmpeg。
//!
//! 结构上**读管道放在独立线程**：ffmpeg 有内部延迟，主线程不能阻塞在
//! `read_exact` 上（否则 UI 的后台 worker 卡死、帧队列永远是满的）。
//! 生产者线程按整帧读取并投进有界队列，消费者拿不到就丢帧。

use std::io::{Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TryRecvError};

/// 排队上限。远程桌面宁可丢帧也不要积压——积压就是越来越大的延迟。
const QUEUE_FRAMES: usize = 8;

/// 一路流一个 ffmpeg 进程。
pub struct FfmpegDecoder {
    child: Child,
    stdin: Option<ChildStdin>,
    frames: Receiver<Vec<u8>>,
    width: u32,
    height: u32,
    /// 管道或子进程已经废了（写失败、短写、进程退出）。
    dead: bool,
}

impl FfmpegDecoder {
    /// 起一个解码管道。`width`/`height` 是**期望输出**尺寸，ffmpeg 会把解码结果
    /// 缩放成这个尺寸——H.264 的编码高度按 16 对齐（1080 → 1088），这里统一掉。
    pub fn new(ffmpeg: impl AsRef<Path>, width: u32, height: u32) -> Result<Self, String> {
        let w = (width.max(2) & !1).max(2);
        let h = (height.max(2) & !1).max(2);
        let mut cmd = Command::new(ffmpeg.as_ref());
        // 关键：控制台程序（我们的 host）spawn 的子进程会继承控制台，
        // 每开一个会话就多一个黑窗口。CREATE_NO_WINDOW 让它无窗口运行。
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = cmd
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "h264",
                "-i",
                "pipe:0",
                "-an",
                "-sn",
                "-dn",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "bgra",
                "-vf",
                // 编码端（MFT H.264）按 BT.709 有限范围转 YUV；ffmpeg 若不
                // 显式声明，scale 会用 BT.601 解，画面会整体偏紫。
                &format!(
                    "scale={w}:{h}:in_color_matrix=bt709:in_range=tv:out_range=pc"
                ),
                "pipe:1",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("启动 ffmpeg 失败：{e}"))?;
        let stdin = child.stdin.take();
        let mut stdout = child.stdout.take().ok_or("ffmpeg stdout 不可用")?;

        let (tx, frames): (SyncSender<Vec<u8>>, Receiver<Vec<u8>>) = sync_channel(QUEUE_FRAMES);
        let frame_bytes = (w as usize) * (h as usize) * 4;
        // 生产者线程：按整帧读，队列满就丢弃这一帧（丢帧优于积压）。
        std::thread::Builder::new()
            .name("ffmpeg-decoder".into())
            .spawn(move || {
                let mut buf = vec![0u8; frame_bytes];
                loop {
                    if stdout.read_exact(&mut buf).is_err() {
                        return; // ffmpeg 退出或管道断
                    }
                    // 队列满时 try_send 返回 Err(Full)，这一帧直接扔掉。
                    let _ = tx.try_send(buf.clone());
                }
            })
            .map_err(|e| format!("起解码线程失败：{e}"))?;

        Ok(Self {
            child,
            stdin,
            frames,
            width: w,
            height: h,
            dead: false,
        })
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// 喂一个访问单元（Annex B 字节），有就绪帧时返回一帧 BGRA。
    ///
    /// 非阻塞：ffmpeg 还没解出来就返回 `Ok(None)`，调用方丢帧。
    ///
    /// `Err` 表示这个解码器**已经废了**：管道写失败、只收下半条 AU（字节流错位）、
    /// 或 ffmpeg 进程退出。旧实现把三种情况都归到“没有新帧”，于是 ffmpeg 死掉后
    /// 画面永久冻结、日志里只有 debug 级的“解码无输出”。调用方拿到 `Err` 应该
    /// 丢掉并重建解码器（并请一个 IDR）。
    pub fn decode(&mut self, au: &[u8]) -> Result<Option<Vec<u8>>, String> {
        if self.dead {
            return Err("解码器已失效".into());
        }
        {
            let si = self
                .stdin
                .as_mut()
                .ok_or_else(|| "ffmpeg stdin 已关闭".to_string())?;
            // 不用 `write_all`：管道满时它会阻塞整条解码线程。短写意味着这条 AU
            // 已经被截断，字节流错位，继续喂只会让解码器乱掉——直接当作失效。
            match si.write(au) {
                Ok(n) if n == au.len() => {}
                Ok(n) => {
                    self.dead = true;
                    return Err(format!(
                        "ffmpeg 管道只收下 {n}/{} 字节（AU 被截断）",
                        au.len()
                    ));
                }
                Err(e) => {
                    self.dead = true;
                    return Err(format!("写 ffmpeg 失败：{e}"));
                }
            }
            if let Err(e) = si.flush() {
                self.dead = true;
                return Err(format!("ffmpeg 管道 flush 失败：{e}"));
            }
        }
        match self.frames.try_recv() {
            Ok(f) => Ok(Some(f)),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => {
                self.dead = true;
                Err("ffmpeg 解码进程已退出".into())
            }
        }
    }
}

impl Drop for FfmpegDecoder {
    fn drop(&mut self) {
        // 先关 stdin，ffmpeg 收到 EOF 会自己退出；再兜底 kill 防止留僵尸。
        self.stdin.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// 找一个可用的 ffmpeg。
///
/// 顺序：`OPSDESK_FFMPEG` 环境变量 → exe 同级的 `ffmpeg.exe` →
/// exe 同级 `ffmpeg/bin/ffmpeg.exe` → 开发期的 `tools/ffmpeg/...`。
pub fn find_ffmpeg() -> Option<std::path::PathBuf> {
    if let Ok(p) = std::env::var("OPSDESK_FFMPEG") {
        let p = std::path::PathBuf::from(p);
        if p.is_file() {
            return Some(p);
        }
    }
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?.to_path_buf();
    for rel in [
        "ffmpeg.exe",
        "ffmpeg/bin/ffmpeg.exe",
        "tools/ffmpeg/ffmpeg-master-latest-win64-gpl/bin/ffmpeg.exe",
    ] {
        let cand = dir.join(rel);
        if cand.is_file() {
            return Some(cand);
        }
    }
    // 开发期：向上找仓库根下的 tools/ffmpeg
    for up in [1, 2, 3] {
        let mut base = dir.clone();
        for _ in 0..up {
            base = base.parent()?.to_path_buf();
        }
        let cand = base.join("tools/ffmpeg/ffmpeg-master-latest-win64-gpl/bin/ffmpeg.exe");
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

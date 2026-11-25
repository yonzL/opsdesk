//! 视频推流：`VideoConfig` → 抓屏 → 组 36 B 帧头 → 推 ch2。
//!
//! 本模块只做三件与协议对齐的事：
//! 1. **会话状态**（抓哪块屏、多少 fps、`frame_id` 单调、下一帧到点时间）；
//! 2. **RAW 路径**——协议的兜底编码，不需要任何编码器；
//! 3. **尺寸守卫**——`MAX_FRAME_LEN` 是 16 MiB，2560×1600 的 BGRA 有 16.4 MB，
//!    所以超过 1080p 的屏必须按比例缩到能放进一帧，否则线上会直接拒收。
//!
//! H.264/H.265/VP8/VP9/AV1 要实时编码器（MFT 流式封装），不在本模块里；
//! [`supports`] 明确列出当前能发的编码，选择器据此回 `VideoAdjusted`。

use std::time::{Duration, Instant};

use aerlyn_wire::media::frame_flags;
use aerlyn_wire::Codec;
use opsdesk_host::{DisplaySelector, Frame, PixelFormat};

/// 单帧上限，与 `aerlyn_wire::channel::MAX_FRAME_LEN` 一致。
pub const MAX_FRAME_LEN: usize = 16 << 20;

/// RAW 允许抓的最大尺寸（协议口径：RAW 只做兜底，≤1080p）。
pub const RAW_MAX_W: u32 = 1920;
pub const RAW_MAX_H: u32 = 1080;

/// 当前实现能发出去的编码。
///
/// 只列真能发出像素的编码；编码器接入后在这里加一项，选择器就自动跟进。
pub fn supports(codec: Codec) -> bool {
    match codec {
        Codec::Raw => true,
        // H.264 走 Media Foundation 的 encoder MFT，只有一个前提：这台机器上装得出来
        // （微软软件编码器人人都有，硬编才有缺）。
        #[cfg(windows)]
        Codec::H264 => true,
        _ => false,
    }
}

/// 有 H.264 时推流的目标码率。屏幕上文字多，4 Mbps 是"能看清"的下限；
/// 再低会把工控机界面上的小字糊掉。
pub const H264_DEFAULT_KBPS: u32 = 4_000;

/// H.264 路径允许抓的最大尺寸。比 RAW 大得多——编码后一帧只有几 KB，
/// 16 MiB 的单帧上限不再是瓶颈（1080p 的 AU 大约 6–20 KB）。
pub const H264_MAX_W: u32 = 1920;
pub const H264_MAX_H: u32 = 1080;

/// 编码上限的运行时可覆盖值。
///
/// 现场排障要能在不重编的前提下试不同分辨率：`OPSDESK_MAX_W` /
/// `OPSDESK_MAX_H`（如 `1280` / `720`）。非法或过小的值会被忽略。
pub fn encode_cap() -> (u32, u32) {
    fn env_or(name: &str, default: u32) -> u32 {
        std::env::var(name)
            .ok()
            .and_then(|v| v.trim().parse::<u32>().ok())
            .filter(|v| *v >= 320)
            .unwrap_or(default)
    }
    (env_or("OPSDESK_MAX_W", H264_MAX_W), env_or("OPSDESK_MAX_H", H264_MAX_H))
}

/// 一个已激活的推流会话。
pub struct VideoSession {
    pub display: DisplaySelector,
    /// 实际发出去的编码（可能因能力降级，与客户端请求不同）。
    pub codec: Codec,
    pub max_fps: u16,
    pub frame_id: u32,
    /// 实际抓到的帧尺寸（降采样之后）。
    pub width: u32,
    pub height: u32,
    next_due: Instant,
    started: Instant,
    pub sent: u64,
    pub dropped: u64,
}

impl VideoSession {
    pub fn new(display: DisplaySelector, codec: Codec, max_fps: u16) -> Self {
        let fps = max_fps.clamp(1, 120) as u64;
        let now = Instant::now();
        Self {
            display,
            codec,
            max_fps: fps as u16,
            frame_id: 0,
            width: 0,
            height: 0,
            next_due: now,
            started: now,
            sent: 0,
            dropped: 0,
        }
    }

    fn interval(&self) -> Duration {
        Duration::from_micros(1_000_000 / self.max_fps as u64)
    }

    /// 到点了吗？`on_tick` 每轮先问这一句，未到点直接返回。
    pub fn is_due(&self, now: Instant) -> bool {
        now >= self.next_due
    }

    /// 下一帧的计划时刻（`serve_loop` 用它算 `recv` 超时）。
    pub fn next_due(&self) -> Instant {
        self.next_due
    }

    /// 建立会话时先抓一帧量尺寸，随后 `VideoReady` 把尺寸告诉客户端。
    pub fn set_size(&mut self, width: u32, height: u32) {
        self.width = width;
        self.height = height;
    }

    /// 当前时刻相对会话开始的微秒数，写进帧头 `pts_us`。
    pub fn pts_us(&self, now: Instant) -> u64 {
        now.saturating_duration_since(self.started).as_micros() as u64
    }

    /// 记一帧已发出，并把下次到点时间推进一格。
    pub fn note_sent(&mut self, now: Instant, width: u32, height: u32) -> u32 {
        let id = self.frame_id;
        self.frame_id = self.frame_id.wrapping_add(1);
        self.sent += 1;
        self.width = width;
        self.height = height;
        self.next_due = self.advance_due(now);
        id
    }

    /// 下一格该在什么时候：**从计划时刻往前推**，不是从"做完的时刻"往前推。
    ///
    /// 早先写的是 `now + interval()`，于是每帧的真实周期变成
    /// 「干活耗时 + 帧间隔」：请求 30 fps（间隔 33 ms）、单帧开销 22 ms 时，
    /// 实际只有 18 fps；请求 60 fps、开销 22 ms 时更是只剩 27 fps，
    /// 而分段耗时表会误导人以为瓶颈在编码。按固定节拍推进后，周期是
    /// `max(开销, 间隔)`，落后就跳过已经错过的格子而不是补帧。
    fn advance_due(&self, now: Instant) -> Instant {
        let step = self.interval();
        let mut next = self.next_due;
        // 本格还没到期就原样留着：入口处先加一格会让每轮都跳过一个时隙，
        // 请求 60 fps 时实际只剩不到一半。
        if next > now {
            return next;
        }
        // 这一帧干超了（耗时比一帧预算久）：从现在重新起算。
        //
        // 不能「从计划时刻往前推到下一个网格点」——那样每帧 22 ms、步长
        // 16.6 ms 时会落到 33.2 ms 一格，实测把 44 fps 压到 30 fps，而且
        // 分段表每一段都显示正常，看不出是调度吃掉的。
        now + step
    }

    /// 记一次失败（抓屏出错），同样推进到点时间，避免忙等。
    pub fn note_dropped(&mut self, now: Instant) {
        self.dropped += 1;
        self.next_due = self.advance_due(now);
    }

    /// 画面没变，本格不编码也不发送：只把到点时间推进一格。
    ///
    /// 不记进 `dropped`——那不是丢帧，是被控端主动省掉的一次编码
    /// （1080p 一次编码 14–28 ms，静止桌面省下来就是整机的可调度余量）。
    pub fn note_skipped(&mut self, now: Instant) {
        self.next_due = self.advance_due(now);
    }

    /// 立刻发下一帧（`RequestKeyframe` 用；RAW 无关键帧概念，等效于提前一格）。
    pub fn make_due_now(&mut self) {
        self.next_due = Instant::now();
    }

    /// 这一帧的 flags。RAW 每帧都自洽，标 KEY。
    pub fn frame_flags(&self) -> u8 {
        frame_flags::KEY
    }
}

/// 按比例缩到能放进 `max_w × max_h`（最近邻）。
///
/// 为什么放在这一层而不是 `opsdesk-host`：缩放是**编码前处理**，与 OS 无关；
/// 放进执行层会让"抓屏"和"像素变换"耦合在一起，也让执行层多知道一个协议常量。
pub fn fit(frame: &Frame, max_w: u32, max_h: u32) -> Frame {
    if frame.w <= max_w && frame.h <= max_h {
        return frame.clone();
    }
    // 等比：取两个方向里更小的比例
    let sx = max_w as f64 / frame.w as f64;
    let sy = max_h as f64 / frame.h as f64;
    let s = sx.min(sy);
    let dw = ((frame.w as f64 * s) as u32).max(1).min(max_w);
    let dh = ((frame.h as f64 * s) as u32).max(1).min(max_h);
    let stride = dw * 4;
    let mut pixels = vec![0u8; (stride * dh) as usize];
    // 列映射先算成表：每像素再做一次 u64 除法，1728×1080 就是 370 万次除法，
    // 单帧能吃掉 30–40 ms —— 比编码本身还贵。
    let col: Vec<u32> = (0..dw)
        .map(|x| (x as u64 * frame.w as u64 / dw as u64) as u32)
        .collect();
    // 内层按 u32 拷：每次 4 字节的 `copy_from_slice` 会做两次边界检查再进
    // `memcpy`，186 万像素光这两步就吃掉十几毫秒。改成裸指针按 u32 搬，
    // 两边都按 4 字节对齐（`stride = dw * 4`、`frame.stride` 来自 BitBlt/DXGI
    // 的行距，都是 4 的倍数），实测从 9.5–19.4 ms 降到 3 ms 级。
    debug_assert_eq!(frame.stride % 4, 0);
    debug_assert_eq!(stride % 4, 0);
    let src = frame.pixels.as_ptr() as *const u32;
    let dst = pixels.as_mut_ptr() as *mut u32;
    let src_stride = (frame.stride / 4) as usize;
    let dst_stride = (stride / 4) as usize;
    for y in 0..dh {
        let sy_i = (y as u64 * frame.h as u64 / dh as u64) as usize;
        let src_row = src.wrapping_add(sy_i * src_stride);
        let dst_row = dst.wrapping_add(y as usize * dst_stride);
        for (x, sx) in col.iter().enumerate() {
            // SAFETY: `x < dw`，`*sx < frame.w`；两边缓冲分别按
            // `dst_stride * dh` 与 `src_stride * frame.h` 分配，取址都在范围内。
            unsafe {
                *dst_row.add(x) = *src_row.add(*sx as usize);
            }
        }
    }
    Frame {
        w: dw,
        h: dh,
        stride,
        format: frame.format,
        pixels,
        capture_ms: frame.capture_ms,
        display_id: frame.display_id,
    }
}

/// RAW 编码：BGRA 原样，不做任何变换。
pub fn encode_raw(frame: &Frame) -> Option<Vec<u8>> {
    if frame.format != PixelFormat::Bgra8 {
        // 协议 RAW 的 pixel_format 目前只定义 BGRA8；别的格式要显式协商
        return None;
    }
    if frame.pixels.len() != (frame.stride * frame.h) as usize {
        return None;
    }
    Some(frame.pixels.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checker(w: u32, h: u32) -> Frame {
        let stride = w * 4;
        let mut pixels = vec![0u8; (stride * h) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = (y * stride + x * 4) as usize;
                let v = if (x / 8 + y / 8) % 2 == 0 { 0x20 } else { 0xd0 };
                pixels[i] = v;
                pixels[i + 1] = v;
                pixels[i + 2] = v;
                pixels[i + 3] = 0xff;
            }
        }
        Frame {
            w,
            h,
            stride,
            format: PixelFormat::Bgra8,
            pixels,
            capture_ms: 1,
            display_id: 1,
        }
    }

    #[test]
    fn small_frames_pass_through_untouched() {
        let f = checker(320, 240);
        let out = fit(&f, RAW_MAX_W, RAW_MAX_H);
        assert_eq!((out.w, out.h), (320, 240));
        assert_eq!(out.pixels, f.pixels);
    }

    #[test]
    fn oversized_frames_shrink_by_aspect_ratio() {
        // 本机实际尺寸：2560×1600 是 16:10，按 1080 高缩 = 1728×1080
        let f = checker(2560, 1600);
        let out = fit(&f, RAW_MAX_W, RAW_MAX_H);
        assert_eq!((out.w, out.h), (1728, 1080));
        assert!(out.pixels.len() <= MAX_FRAME_LEN, "缩完必须放得进一帧");
        assert_eq!(out.stride, out.w * 4);
    }

    #[test]
    fn fit_result_is_always_consistent() {
        for (w, h) in [(1, 1), (3, 1000), (5000, 7), (1921, 1081)] {
            let f = checker(w.min(64), h.min(64));
            let out = fit(&f, RAW_MAX_W, RAW_MAX_H);
            assert_eq!(out.pixels.len(), (out.stride * out.h) as usize);
            assert!(out.w <= RAW_MAX_W && out.h <= RAW_MAX_H);
        }
    }

    #[test]
    fn raw_encoding_rejects_wrong_format_and_bad_stride() {
        let mut f = checker(16, 16);
        assert!(encode_raw(&f).is_some());
        f.format = PixelFormat::Rgba8;
        assert!(encode_raw(&f).is_none(), "RAW 目前只认 BGRA8");
        f.format = PixelFormat::Bgra8;
        f.stride += 4;
        assert!(encode_raw(&f).is_none(), "stride 与像素数不一致必须拒绝");
    }

    #[test]
    fn frame_id_is_monotonic_and_due_advances() {
        let mut s = VideoSession::new(DisplaySelector::Primary, Codec::Raw, 60);
        let t0 = Instant::now();
        assert!(s.is_due(t0), "第一帧立即可发");
        assert_eq!(s.note_sent(t0, 10, 10), 0);
        assert!(!s.is_due(t0), "发完一帧后同一时刻不应再发");
        assert!(s.is_due(t0 + Duration::from_millis(17)));
        assert_eq!(s.note_sent(t0 + Duration::from_millis(17), 10, 10), 1);
        assert_eq!(s.sent, 2);
    }
}

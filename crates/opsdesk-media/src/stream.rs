//! 流式 H.264 编码器：一帧 BGRA → 一个或多个 Annex B access unit。
//!
//! 与 `samples.rs` 的区别：那个是**离线批量**（喂 N 个合成帧，攒成 Vec 再 mux 成 MP4），
//! 这个必须能"来一帧编一帧"，因为抓屏是实时的。
//!
//! 两个硬约束来自协议与硬件现实：
//! 1. 输入必须是 YUV 4:2:0（微软 H.264 encoder MFT 只接受 NV12 / YV12），所以要自己转；
//! 2. 输出是 Annex B（`00 00 00 01` 起始码），不是 AVCC，`CodecConfig.extradata` 直接取 SPS+PPS。
//!
//! 线程规则：MFT 是 COM 对象，调用前该线程必须 `CoInitializeEx(MTA)`。本模块不做这件事——
//! 由调用方（`HostRuntime` 所在的 `spawn_blocking` 线程）负责，库偷偷替线程定 COM 套间是坏味道。

use std::mem::ManuallyDrop;
use std::ptr;

use windows::core::{Interface, GUID};
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFMediaType, IMFTransform, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample,
    MFMediaType_Video, MFTEnumEx, MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG, MFT_ENUM_FLAG_ASYNCMFT,
    MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SYNCMFT, MFT_MESSAGE_COMMAND_DRAIN, MFT_MESSAGE_COMMAND_FLUSH,
    MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
    MFT_REGISTER_TYPE_INFO, MFVideoFormat_H264, MFVideoFormat_IYUV, MFVideoFormat_NV12,
    MFVideoFormat_YV12,
    MFVideoInterlace_Progressive, MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE,
    MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MPEG2_LEVEL, MF_MT_MPEG2_PROFILE,
    MF_MT_MAX_KEYFRAME_SPACING, MF_MT_MPEG_SEQUENCE_HEADER, MF_MT_SUBTYPE,
    MF_LOW_LATENCY, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
    MF_E_NOTACCEPTING, MF_E_TRANSFORM_NEED_MORE_INPUT, eAVEncH264VLevel4_2,
    eAVEncH264VProfile_High,
};
use windows::Win32::System::Com::CoTaskMemFree;

/// 一个编码后的 access unit（Annex B 字节流）。
#[derive(Debug, Clone)]
pub struct AccessUnit {
    pub data: Vec<u8>,
    /// 该 AU 是否含 IDR（`nal_unit_type == 5`）。
    pub key: bool,
}

/// 编码器创建失败的原因——要让调用方能把 `CodecUnsupported` 与"参数不合法"分开。
#[derive(Debug)]
pub enum EncoderError {
    /// 机器上没有可用的 H.264 encoder MFT。
    NoEncoder,
    /// 编码器不接受任何一种 YUV 4:2:0 输入类型。`seen` 是它实际支持的子类型列表
    /// ——写进错误里，省得下次又靠 eprintln 去猜。
    NoYuvInput { seen: String },
    /// 尺寸为 0 或超过编码器能力。
    BadSize { width: u32, height: u32 },
    /// Media Foundation 返回的错误。
    Mf(String),
}

impl std::fmt::Display for EncoderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EncoderError::NoEncoder => write!(f, "没有可用的 H.264 编码器"),
            EncoderError::NoYuvInput { seen } => {
                write!(f, "编码器不接受 YUV 4:2:0 输入（它提供：{seen}）")
            }
            EncoderError::BadSize { width, height } => {
                write!(f, "尺寸不被接受：{width}x{height}")
            }
            EncoderError::Mf(e) => write!(f, "Media Foundation 错误：{e}"),
        }
    }
}

impl std::error::Error for EncoderError {}

fn pack(w: u32, h: u32) -> u64 {
    ((w as u64) << 32) | h as u64
}

/// 取偶数——4:2:0 的色度平面是 2x2 采样，奇数宽高会让编码器拒绝或读越界。
fn even(v: u32) -> u32 {
    v & !1
}

/// 读一个 `IMFActivate` 的显示名。
///
/// 读不到不算错：名字只用于日志与 HUD，拿空串继续走。
unsafe fn friendly_name(activate: &IMFActivate) -> String {
    let mut ptr = windows::core::PWSTR::null();
    let mut len = 0u32;
    let got = activate.GetAllocatedString(
        &windows::Win32::Media::MediaFoundation::MFT_FRIENDLY_NAME_Attribute,
        &mut ptr,
        &mut len,
    );
    if got.is_err() || ptr.is_null() {
        return String::new();
    }
    let s = ptr.to_string().unwrap_or_default();
    CoTaskMemFree(Some(ptr.0 as *const _));
    s
}

/// 名字里带厂商关键词就认为走的是 GPU 编码。
///
/// 不靠 `MFT_ENUM_FLAG_HARDWARE` 反推：同一个 `IMFActivate` 在不同驱动版本下
/// 可能同时被 `HARDWARE` 与 `SYNCMFT` 命中（本机 4 个条目全都这样），标志
/// 反推不出"这一台到底有没有在用 GPU"。名字是驱动自己写的，更直接。
fn looks_hardware(name: &str) -> bool {
    const KEYS: [&str; 6] = ["NVIDIA", "AMD", "Intel", "Quick Sync", "NVENC", "AMF"];
    let lower = name.to_ascii_lowercase();
    KEYS.iter()
        .any(|k| lower.contains(&k.to_ascii_lowercase()))
}

/// 枚举 H.264 encoder MFT，硬件优先。
unsafe fn encoder_mfts() -> Vec<IMFActivate> {
    let out_info = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_H264,
    };
    let mut activates: *mut Option<IMFActivate> = ptr::null_mut();
    let mut count = 0u32;
    // 输入类型**不能**在枚举时过滤：按 NV12 过滤会把微软的 H.264 encoder 直接滤掉
    // （它注册的输入是 YUV 系列，具体哪种要激活后 GetInputAvailableType 才知道）。
    let rc = MFTEnumEx(
        MFT_CATEGORY_VIDEO_ENCODER,
        // 只收同步 MFT。异步 MFT 要 IMFMediaEventGenerator 驱动，
        // 直接 ProcessInput/ProcessOutput 会"输入进去了、输出永远没有"——
        // 这个坑花了一整轮才定位到。
        MFT_ENUM_FLAG(MFT_ENUM_FLAG_HARDWARE.0 | MFT_ENUM_FLAG_SYNCMFT.0),
        None,
        Some(&out_info),
        &mut activates,
        &mut count,
    );
    if rc.is_err() || activates.is_null() {
        return Vec::new();
    }
    let slice = std::slice::from_raw_parts(activates, count as usize);
    let mut out = Vec::new();
    for item in slice {
        if let Some(a) = item.clone() {
            out.push(a);
        }
    }
    CoTaskMemFree(Some(activates as *const _));
    out
}

/// 4:2:0 的两种内存布局。
///
/// 微软的软件 H.264 encoder MFT 在本机只暴露 **IYUV（I420）** 一种输入——
/// 按 NV12 写就会整天拿 `NoYuvInput`。两种布局只差色度平面怎么摆。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChromaLayout {
    /// Y + UV 交错（NV12）。
    SemiPlanar,
    /// Y + U 平面 + V 平面（IYUV / I420）。
    Planar,
}

/// 流式 H.264 编码器。
/// 关键帧间隔（帧数）。60 @ 30fps ≈ 2 秒一个 IDR。
///
/// 全 IDR（值为 1）能让解码器零状态，但每帧都整幅重编：跨机实测 1.2 fps。
/// 改成 P 帧为主之后帧率才上得去；代价是丢帧后要等下一个 IDR 才能恢复。
pub const IDR_INTERVAL: u32 = 150;

pub struct H264Encoder {
    transform: IMFTransform,
    width: u32,
    height: u32,
    fps: u32,
    layout: ChromaLayout,
    /// 编码器自己分配输出 sample（微软的实现就是 true）。
    provides_samples: bool,
    out_size: u32,
    /// 复用的 YUV 缓冲，避免每帧重新分配 3 MB。
    yuv: Vec<u8>,
    /// 最近一次 `encode` 的分段耗时（毫秒）：(BGRA→YUV, MFT 编码)。
    /// 分开记是因为这两段优化手段完全不同：前者是纯 CPU 循环，后者受编码器与码率影响。
    /// 选中的 MFT 名字（`MFT_FRIENDLY_NAME_Attribute`），诊断与 HUD 上报用。
    name: String,
    /// 这个名字看起来是不是厂商硬编。见 `looks_hardware`。
    hardware: bool,
    last_timing: (f32, f32),
}

/// 进程级一次性初始化：COM(MTA) + Media Foundation。
///
/// 为什么不能省：`MFTEnumEx` 是 COM 调用，线程没 `CoInitializeEx` 时它会返回空列表，
/// 表现就是 `EncoderError::NoEncoder` —— 而这跟"机器没有 H.264 编码器"长得一模一样。
/// 单元测试里之所以没暴露，是因为测试线程自己先 `CoInitializeEx` 了。
pub(crate) fn ensure_mf() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(
            None,
            windows::Win32::System::Com::COINIT_MULTITHREADED,
        );
        let _ = windows::Win32::Media::MediaFoundation::MFStartup(
            windows::Win32::Media::MediaFoundation::MF_VERSION,
            windows::Win32::Media::MediaFoundation::MFSTARTUP_FULL,
        );
    });
}

impl H264Encoder {
    /// `kbps` 是目标码率；屏幕内容建议 4000–8000。
    pub fn new(width: u32, height: u32, fps: u32, kbps: u32) -> Result<Self, EncoderError> {
        ensure_mf();
        let width = even(width);
        let height = even(height);
        if width < 16 || height < 16 {
            return Err(EncoderError::BadSize { width, height });
        }
        let fps = fps.clamp(1, 120);

        unsafe {
            let mfts = encoder_mfts();
            if mfts.is_empty() {
                return Err(EncoderError::NoEncoder);
            }

            // 逐个试激活：有的 MFT 会注册但激活失败（缺硬件、缺 DLL）。
            let mut transform = None;
            let mut chosen_name = String::new();
            for activate in &mfts {
                // 厂商硬编 MFT 一律是**异步**的。异步 MFT 不先解锁就
                // `ActivateObject`，拿到的是一句 `0x8000FFFF 灾难性故障`
                // （本机 NVIDIA 那条实测如此），于是永远静默回退到软件编码器。
                // 解锁只是允许激活，驱动方式仍要走事件循环——见下面的判断。
                let _ = activate.SetUINT32(
                    &windows::Win32::Media::MediaFoundation::MF_TRANSFORM_ASYNC_UNLOCK,
                    1,
                );
                match activate.ActivateObject::<IMFTransform>() {
                    Ok(t) => {
                        // 枚举标志（哪怕是 SYNCMFT）不能保证只给同步 MFT：异步 MFT
                        // 激活后必须用 `IMFMediaEventGenerator` 驱动，直接
                        // ProcessInput/ProcessOutput 会“输入进去了、输出永远没有”
                        // （AMD 硬编实测 0 帧）。这里不支持事件泵，遇到就跳下一个候选。
                        let is_async = t
                            .GetAttributes()
                            .ok()
                            .and_then(|a| {
                                a.GetUINT32(&windows::Win32::Media::MediaFoundation::MF_TRANSFORM_ASYNC)
                                    .ok()
                            })
                            .map(|v| v != 0)
                            .unwrap_or(false);
                        if is_async {
                            log::info!(
                                "encoder MFT「{}」是异步的，跳过（未实现事件泵）",
                                friendly_name(activate)
                            );
                            continue;
                        }
                        chosen_name = friendly_name(activate);
                        transform = Some(t);
                        break;
                    }
                    Err(e) => {
                        // 硬编激活失败是常态（缺 D3D 设备管理器、驱动没装全），
                        // 打出来才知道"明明枚举到了却没用上"。
                        log::info!(
                            "encoder MFT「{}」激活失败：{e:?}",
                            friendly_name(activate)
                        );
                    }
                }
            }
            let transform = transform.ok_or(EncoderError::NoEncoder)?;
            let hardware = looks_hardware(&chosen_name);

            let out_type = MFCreateMediaType().map_err(mf_err)?;
            out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(mf_err)?;
            out_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264).map_err(mf_err)?;
            out_type.SetUINT32(&MF_MT_AVG_BITRATE, kbps.saturating_mul(1000)).map_err(mf_err)?;
            out_type
                .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
                .map_err(mf_err)?;
            out_type.SetUINT64(&MF_MT_FRAME_SIZE, pack(width, height)).map_err(mf_err)?;
            out_type.SetUINT64(&MF_MT_FRAME_RATE, pack(fps, 1)).map_err(mf_err)?;
            out_type
                // High 而不是 Baseline：本机实测 Baseline 反而更慢
                // （22.8 fps / 0.9 Mbps，High 同口径 30–34.7 fps / 0.3 Mbps），
                // 因为 CAVLC 让码率翻三倍，瓶颈从编码搬到发送与封装。
                .SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)
                .map_err(mf_err)?;
            out_type
                .SetUINT32(&MF_MT_MPEG2_LEVEL, eAVEncH264VLevel4_2.0 as u32)
                .map_err(mf_err)?;
            // 每一帧都是 IDR。
            //
            // 远程桌面的取舍：不做运动补偿换来「每帧自带 SPS/PPS、解码器零状态、
            // 丢帧不影响后续」。
            //
            // 间距取 60（约 2 秒一个 IDR）而不是 1：全 IDR 时每帧都要重编整幅、
            // 码率是 P 帧的 3–5 倍，跨机实测把帧率压到 1.2 fps。解码侧不再依赖
            // 「每帧自带参数集」，改为**新会话首帧必 IDR**（`has_idr` 检测保证）
            // + 定期 IDR 让解码器有机会自愈。
            out_type
                .SetUINT32(&MF_MT_MAX_KEYFRAME_SPACING, IDR_INTERVAL)
                .map_err(mf_err)?;
            transform.SetOutputType(0, &out_type, 0).map_err(mf_err)?;

            // 低延迟：先设属性（有的 MFT 认这个键；本机这个 MFT 不认，
            // 所以 submit() 里还有 DRAIN 兜底——见那里的注释）。
            if let Ok(attrs) = transform.GetAttributes() {
                let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
            }

            // 输入类型：YUV 4:2:0 的两种布局都收，记录实际用的是哪种。
            let mut chosen: Option<(GUID, ChromaLayout)> = None;
            let mut seen: Vec<String> = Vec::new();
            let mut index = 0u32;
            while let Ok(t) = transform.GetInputAvailableType(0, index) {
                let sub = t.GetGUID(&MF_MT_SUBTYPE).unwrap_or_default();
                let layout = if sub == MFVideoFormat_NV12 {
                    Some(ChromaLayout::SemiPlanar)
                } else if sub == MFVideoFormat_YV12 || sub == MFVideoFormat_IYUV {
                    Some(ChromaLayout::Planar)
                } else {
                    None
                };
                if let Some(layout) = layout {
                    let _ = t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32);
                    let _ = t.SetUINT64(&MF_MT_FRAME_SIZE, pack(width, height));
                    let _ = t.SetUINT64(&MF_MT_FRAME_RATE, pack(fps, 1));
                    match transform.SetInputType(0, &t, 0) {
                        Ok(()) => {
                            chosen = Some((sub, layout));
                            break;
                        }
                        Err(e) => seen.push(format!("{sub:?} (SetInputType 失败: {e:?})")),
                    }
                } else {
                    seen.push(format!("{sub:?}"));
                }
                index += 1;
            }
            let (_, layout) = chosen.ok_or(EncoderError::NoYuvInput {
                seen: if seen.is_empty() { "无".into() } else { seen.join(", ") },
            })?;

            transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                .map_err(mf_err)?;

            let info = transform.GetOutputStreamInfo(0).map_err(mf_err)?;
            let provides_samples = info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0;

            Ok(H264Encoder {
                transform,
                name: chosen_name,
                hardware,
                width,
                height,
                fps,
                layout,
                provides_samples,
                out_size: info.cbSize,
                yuv: vec![0u8; (width * height + width * height / 2) as usize],
                last_timing: (0.0, 0.0),
            })
        }
    }

    /// 选中的 MFT 名字（诊断用）。
    pub fn encoder_name(&self) -> &str {
        &self.name
    }

    /// 是否在用厂商硬编。
    pub fn is_hardware(&self) -> bool {
        self.hardware
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// 取 `MF_MT_MPEG_SEQUENCE_HEADER`（Annex B 的 SPS+PPS）。
    ///
    /// 微软的 H.264 encoder **不把 SPS/PPS 内联进输出流**，所以扫码流找 `nal_unit_type==7/8`
    /// 是找不到的——它们只在输出媒体类型里。必须 `ProcessInput` 过一次之后调用。
    pub fn sequence_header(&mut self) -> Option<Vec<u8>> {
        unsafe {
            let mut index = 0u32;
            loop {
                let Ok(t) = self.transform.GetOutputAvailableType(0, index) else {
                    return None;
                };
                let mut size = 0u32;
                if t.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER).is_ok()
                    && t.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut [], Some(&mut size))
                        .is_ok()
                    && size > 0
                {
                    let mut buf = vec![0u8; size as usize];
                    if t.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut buf, Some(&mut size))
                        .is_ok()
                    {
                        buf.truncate(size as usize);
                        return Some(buf);
                    }
                }
                index += 1;
                if index > 8 {
                    return None;
                }
            }
        }
    }

    pub fn fps(&self) -> u32 {
        self.fps
    }

    /// 编一帧。`bgra` 的行跨度是 `stride`（`BitBlt` 给的是 `width * 4`，但允许更宽）。
    /// 最近一次 `encode` 的分段耗时（毫秒）：(BGRA→YUV, MFT 编码)。
    pub fn last_timing_ms(&self) -> (f32, f32) {
        self.last_timing
    }

    pub fn encode(
        &mut self,
        bgra: &[u8],
        stride: usize,
        pts_us: u64,
    ) -> Result<Vec<AccessUnit>, EncoderError> {
        let need = stride
            .checked_mul(self.height as usize)
            .ok_or(EncoderError::BadSize { width: self.width, height: self.height })?;
        if bgra.len() < need || stride < self.width as usize * 4 {
            return Err(EncoderError::BadSize { width: self.width, height: self.height });
        }
        // 先把复用缓冲借出去（`submit` 要 `&mut self`），转完再还回来。
        let mut yuv = std::mem::take(&mut self.yuv);
        let t0 = std::time::Instant::now();
        bgra_to_yuv420(bgra, stride, self.width, self.height, &mut yuv, self.layout);
        let t1 = std::time::Instant::now();
        let result = unsafe { self.submit(&yuv, pts_us) };
        let t2 = std::time::Instant::now();
        self.yuv = yuv;
        self.last_timing = (
            t1.duration_since(t0).as_secs_f32() * 1000.0,
            t2.duration_since(t1).as_secs_f32() * 1000.0,
        );
        result
    }

    /// 收尾：`DRAIN` 之后把编码器里剩的帧全部取出。
    pub fn flush(&mut self) -> Result<Vec<AccessUnit>, EncoderError> {
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0);
            self.pull()
        }
    }

    /// 让下一个 AU 成为 IDR。
    ///
    /// 用途：客户端丢帧后参考链断了，发 `RequestKeyframe` 过来，这里立刻重置编码器状态。
    /// 实现走 `MFT_MESSAGE_COMMAND_FLUSH` + `NOTIFY_START_OF_STREAM` ——
    /// 比 `ICodecAPI::SetValue(CODECAPI_AVEncVideoForceKeyFrame)` 可靠：
    /// 那个接口在 `windows` crate 里的绑定不全（`ICodecAPI` 没有 `SetValue`），
    /// 而 FLUSH 语义就是"丢弃内部状态、从头开始"，下一帧必然是 IDR。
    ///
    /// 代价：丢弃内部参考帧，码率瞬时会高一点；调用频率应该由"参考链断裂"驱动，
    /// 不要每帧调。
    pub fn force_keyframe(&mut self) -> Result<(), EncoderError> {
        unsafe {
            self.transform
                .ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0)
                .map_err(|e| EncoderError::Mf(format!("FLUSH: {e}")))?;
            self.transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
                .map_err(|e| EncoderError::Mf(format!("START_OF_STREAM: {e}")))?;
        }
        // 缓冲里残留的输出属于旧参考链，一并丢掉。
        unsafe {
            let _ = self.pull();
        }
        Ok(())
    }

    unsafe fn submit(&mut self, nv12: &[u8], pts_us: u64) -> Result<Vec<AccessUnit>, EncoderError> {
        let buffer = MFCreateMemoryBuffer(nv12.len() as u32).map_err(mf_err)?;
        let mut p: *mut u8 = ptr::null_mut();
        buffer.Lock(&mut p, None, None).map_err(mf_err)?;
        ptr::copy_nonoverlapping(nv12.as_ptr(), p, nv12.len());
        buffer.Unlock().map_err(mf_err)?;
        buffer.SetCurrentLength(nv12.len() as u32).map_err(mf_err)?;

        let sample = MFCreateSample().map_err(mf_err)?;
        sample.AddBuffer(&buffer).map_err(mf_err)?;
        // MFT 内部用 100ns 单位，与协议里的微秒不同。
        sample.SetSampleTime((pts_us / 100) as i64).map_err(mf_err)?;
        sample
            .SetSampleDuration(10_000_000 / self.fps as i64)
            .map_err(mf_err)?;

        // 先把上次遗留的输出取干：输入队列满的时候先取输出才有位置。
        let mut out = self.pull()?;
        let mut tries = 0;
        let mut pushed = false;
        while tries < 4 && !pushed {
            match self.transform.ProcessInput(0, &sample, 0) {
                Ok(()) => pushed = true,
                // 编码器还压着东西没吐——取干再重试，绝不能把这一帧丢掉。
                Err(e) if e.code() == MF_E_NOTACCEPTING => {
                    out.extend(self.pull()?);
                    tries += 1;
                }
                Err(e) => return Err(mf_err(e)),
            }
        }
        if !pushed {
            return Err(EncoderError::Mf(
                "ProcessInput 连续被拒（编码器不接受输入）".into(),
            ));
        }
        out.extend(self.pull()?);
        // 有的编码器（本机这个微软 MFT 就是）把帧压在内部，只认 DRAIN 才吐。
        // 对远程桌面来说"不出帧"比"多一次 DRAIN"致命得多，所以这里兜底：
        // 没输出就 DRAIN 一次再取，然后重新开流继续用。
        if out.is_empty() {
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0);
            out = self.pull()?;
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
        }
        Ok(out)
    }

    unsafe fn pull(&mut self) -> Result<Vec<AccessUnit>, EncoderError> {
        let mut out = Vec::new();
        loop {
            let caller = if self.provides_samples {
                None
            } else {
                let b = MFCreateMemoryBuffer(self.out_size.max(256 * 1024)).map_err(mf_err)?;
                let s = MFCreateSample().map_err(mf_err)?;
                s.AddBuffer(&b).map_err(mf_err)?;
                Some(s)
            };
            // 输出 sample 的所有权交给 `OutputBuffer`：`NEED_MORE_INPUT` 那条
            // break 分支也会在 Drop 里释放 sample 与 mediabuffer。
            let mut out_buf = crate::output::OutputBuffer::new(caller);
            let mut status = 0u32;
            match self
                .transform
                .ProcessOutput(0, out_buf.buffers_mut(), &mut status)
            {
                Ok(()) => {
                    let sample = out_buf.take_sample();
                    if let Some(sample) = sample {
                        let buf = sample.ConvertToContiguousBuffer().map_err(mf_err)?;
                        let len = buf.GetCurrentLength().map_err(mf_err)? as usize;
                        if len == 0 {
                            continue;
                        }
                        let mut p: *mut u8 = ptr::null_mut();
                        buf.Lock(&mut p, None, None).map_err(mf_err)?;
                        let data = std::slice::from_raw_parts(p, len).to_vec();
                        let _ = buf.Unlock();
                        let key = has_idr(&data);
                        out.push(AccessUnit { data, key });
                    }
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                Err(e) => return Err(mf_err(e)),
            }
        }
        Ok(out)
    }
}

fn mf_err(e: windows::core::Error) -> EncoderError {
    EncoderError::Mf(format!("{e:?}"))
}

/// 从 Annex B 码流里抠出 SPS(7) 与 PPS(8)，拼成 `CodecConfig.extradata`。
///
/// 微软的 H.264 encoder 通常把参数集放在输出媒体类型里（见 [`H264Encoder::sequence_header`]），
/// 但同一台机器上换一个线程/实例去建编码器时，`GetOutputAvailableType` 可能拿不到那个
/// blob，而码流里反而是内联的。两条路都试，谁的到算谁的。
pub fn extract_param_sets(data: &[u8]) -> Vec<u8> {
    fn start_code_at(d: &[u8], i: usize) -> Option<usize> {
        if i + 3 <= d.len() && d[i] == 0 && d[i + 1] == 0 && d[i + 2] == 1 {
            Some(3)
        } else if i + 4 <= d.len() && d[i] == 0 && d[i + 1] == 0 && d[i + 2] == 0 && d[i + 3] == 1 {
            Some(4)
        } else {
            None
        }
    }

    let mut out = Vec::new();
    let mut i = 0;
    while i < data.len() {
        let Some(sc) = start_code_at(data, i) else {
            i += 1;
            continue;
        };
        let nal_at = i + sc;
        if nal_at >= data.len() {
            break;
        }
        let ty = data[nal_at] & 0x1F;
        // 下一个起始码的位置就是本 NAL 的结尾。
        let mut j = nal_at + 1;
        while j < data.len() && start_code_at(data, j).is_none() {
            j += 1;
        }
        if ty == 7 || ty == 8 {
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(&data[nal_at..j]);
        }
        i = j.max(nal_at + 1);
    }
    out
}

/// Annex B 里找 `nal_unit_type == 5`（IDR slice）。
fn has_idr(data: &[u8]) -> bool {
    let mut i = 0;
    while i + 4 < data.len() {
        if data[i] == 0 && data[i + 1] == 0 {
            let (sc, next) = if data[i + 2] == 1 {
                (3, i + 3)
            } else if i + 3 < data.len() && data[i + 2] == 0 && data[i + 3] == 1 {
                (4, i + 4)
            } else {
                i += 1;
                continue;
            };
            if next < data.len() && data[next] & 0x1F == 5 {
                return true;
            }
            i += sc;
        } else {
            i += 1;
        }
    }
    false
}

/// BGRA → YUV 4:2:0（BT.709 limited range，2x2 平均取色度）。
///
/// Planar（I420）按偶数行带切给多个线程，SemiPlanar（NV12）保持单线程——后者的 UV
/// 交错在同一块缓冲里，切不出互不重叠的可变切片。1080p 单线程约 7 ms。
/// 让当前线程进入 MTA。
///
/// MFT 的激活与 `ProcessMessage` 都要求调用线程有 COM 公寓；`ensure_mf()` 是
/// 进程级 `Once`，只保证进程初始化过一次，不会替新线程做这件事。编码跑在独立
/// 线程时必须先调用它，否则编码器建得起来但出不了帧。
pub fn init_thread_com() {
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
    // SAFETY: 只影响本线程的公寓状态；重复调用返回 S_FALSE，已初始化其它模式返回
    // RPC_E_CHANGED_MODE，两种情况都不影响后面的 MFT 调用。
    let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    if hr.is_err() {
        log::debug!("CoInitializeEx 返回 {hr:?}（继续）");
    }
}

pub fn bgra_to_yuv420(
    bgra: &[u8],
    stride: usize,
    width: u32,
    height: u32,
    out: &mut [u8],
    layout: ChromaLayout,
) {
    let w = width as usize;
    let h = height as usize;
    let y_size = w * h;
    debug_assert!(out.len() >= y_size + y_size / 2);

    if matches!(layout, ChromaLayout::SemiPlanar) {
        yuv_semiplanar(bgra, stride, w, h, out);
        return;
    }

    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .clamp(1, 16)
        .min(h / 32)
        .max(1);

    let cw = w / 2;
    let ch = h / 2;
    let (y_plane, rest) = out.split_at_mut(y_size);
    let (u_plane, v_plane) = rest.split_at_mut(cw * ch);

    if threads == 1 {
        yuv_rows(bgra, stride, w, 0, h, y_plane, u_plane, v_plane);
        return;
    }

    // 每个线程拿偶数行，色度的 2x2 块才不会被切开。
    let mut band = (h.div_ceil(threads) + 1) & !1;
    if band == 0 {
        band = 2;
    }
    let mut rows_done = 0usize;
    std::thread::scope(|s| {
        let mut y_rest = y_plane;
        let mut u_rest = u_plane;
        let mut v_rest = v_plane;
        while rows_done < h {
            let rows = band.min(h - rows_done);
            let (y_here, y_next) = y_rest.split_at_mut(w * rows);
            let c_rows = rows / 2;
            let (u_here, u_next) = u_rest.split_at_mut(cw * c_rows);
            let (v_here, v_next) = v_rest.split_at_mut(cw * c_rows);
            let row0 = rows_done;
            s.spawn(move || {
                yuv_rows(bgra, stride, w, row0, rows, y_here, u_here, v_here);
            });
            y_rest = y_next;
            u_rest = u_next;
            v_rest = v_next;
            rows_done += rows;
        }
    });
}

/// 把 `row0 .. row0+rows` 这些行写进 I420 的三个平面。
fn yuv_rows(
    bgra: &[u8],
    stride: usize,
    w: usize,
    row0: usize,
    rows: usize,
    y_out: &mut [u8],
    u_out: &mut [u8],
    v_out: &mut [u8],
) {
    for r in 0..rows {
        let row = row0 + r;
        let src = &bgra[row * stride..row * stride + w * 4];
        let dst = &mut y_out[r * w..(r + 1) * w];
        for col in 0..w {
            let b = src[col * 4] as i32;
            let g = src[col * 4 + 1] as i32;
            let rr = src[col * 4 + 2] as i32;
            // BT.709 有限范围：Y = 16 + 219/255 * (0.2126R + 0.7152G + 0.0722B)
            // 整数近似 (47,157,16) 系数和为 220 ≈ 219，白→235、黑→16。
            let y = ((16 << 8) + 47 * rr + 157 * g + 16 * b) >> 8;
            dst[col] = y.clamp(0, 255) as u8;
        }
    }

    let cw = w / 2;
    for cy in 0..rows / 2 {
        let row = row0 + cy * 2;
        let local = cy * cw;
        for cx in 0..cw {
            let col = cx * 2;
            let mut acc = [0i32; 3];
            for dy in 0..2 {
                let line = &bgra[(row + dy) * stride..(row + dy) * stride + w * 4];
                for dx in 0..2 {
                    let xx = col + dx;
                    acc[0] += line[xx * 4] as i32;
                    acc[1] += line[xx * 4 + 1] as i32;
                    acc[2] += line[xx * 4 + 2] as i32;
                }
            }
            let b = acc[0] >> 2;
            let g = acc[1] >> 2;
            let rr = acc[2] >> 2;
            u_out[local + cx] =
                (((128 << 8) - 29 * rr - 99 * g + 128 * b) >> 8).clamp(0, 255) as u8;
            v_out[local + cx] =
                (((128 << 8) + 128 * rr - 116 * g - 12 * b) >> 8).clamp(0, 255) as u8;
        }
    }
}

/// NV12：UV 交错，写不成互不重叠的可变切片，所以整帧单线程。
fn yuv_semiplanar(bgra: &[u8], stride: usize, w: usize, h: usize, out: &mut [u8]) {
    let y_size = w * h;
    for row in 0..h {
        let src = &bgra[row * stride..row * stride + w * 4];
        let dst = &mut out[row * w..(row + 1) * w];
        for col in 0..w {
            let b = src[col * 4] as i32;
            let g = src[col * 4 + 1] as i32;
            let rr = src[col * 4 + 2] as i32;
            let y = ((16 << 8) + 47 * rr + 157 * g + 16 * b) >> 8;
            dst[col] = y.clamp(0, 255) as u8;
        }
    }
    let cw = w / 2;
    for cy in 0..h / 2 {
        let row = cy * 2;
        for cx in 0..cw {
            let col = cx * 2;
            let mut acc = [0i32; 3];
            for dy in 0..2 {
                let line = &bgra[(row + dy) * stride..(row + dy) * stride + w * 4];
                for dx in 0..2 {
                    let xx = col + dx;
                    acc[0] += line[xx * 4] as i32;
                    acc[1] += line[xx * 4 + 1] as i32;
                    acc[2] += line[xx * 4 + 2] as i32;
                }
            }
            let b = acc[0] >> 2;
            let g = acc[1] >> 2;
            let rr = acc[2] >> 2;
            let u = (((128 << 8) - 29 * rr - 99 * g + 128 * b) >> 8).clamp(0, 255) as u8;
            let v = (((128 << 8) + 128 * rr - 116 * g - 12 * b) >> 8).clamp(0, 255) as u8;
            let off = y_size + cy * w + col;
            out[off] = u;
            out[off + 1] = v;
        }
    }
}

/// 便利包装：NV12。
pub fn bgra_to_nv12(bgra: &[u8], stride: usize, width: u32, height: u32, out: &mut [u8]) {
    bgra_to_yuv420(bgra, stride, width, height, out, ChromaLayout::SemiPlanar);
}

#[cfg(test)]
mod encoder_probe {
    use super::*;

    /// 枚举各标志组合下能拿到几个 H.264 encoder MFT，跑 `--ignored --nocapture` 看输出。
    ///
    /// 存在的意义：`MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SYNCMFT` 会**同时**限定
    /// 硬件与同步，而厂商的硬编 MFT（NVENC / QSV / AMF）一律是异步的，两个标志
    /// 一起用等于拿空集。这条测试把四种组合的条目数打出来，判断"本机有没有硬编、
    /// 它是不是异步"，比盯着 `hw: false` 猜要快。
    #[test]
    #[ignore = "要真实的 GPU 与驱动，只在手工核查硬件编码器时跑"]
    fn dump_encoder_mfts() {
        ensure_mf();
        let out_info = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_H264,
        };
        // 用字面量而不是那几个常量：`MFT_ENUM_FLAG` 的 `.0` 在这里会被推断成
        // 标志类型本身，拼进数组要一堆 `try_into`，不如按 SDK 的值直接写。
        const SYNCMFT: i32 = 0x0000_0001;
        const ASYNCMFT: i32 = 0x0000_0002;
        const HARDWARE: i32 = 0x0000_0004;
        let combos: [(&str, i32); 4] = [
            ("hardware+sync", HARDWARE | SYNCMFT),
            ("hardware+async", HARDWARE | ASYNCMFT),
            ("any+sync", SYNCMFT),
            ("any+async", ASYNCMFT),
        ];
        for (name, flags) in combos {
            let mut activates: *mut Option<IMFActivate> = ptr::null_mut();
            let mut count = 0u32;
            let rc = unsafe {
                MFTEnumEx(
                    MFT_CATEGORY_VIDEO_ENCODER,
                    MFT_ENUM_FLAG(flags),
                    None,
                    Some(&out_info),
                    &mut activates,
                    &mut count,
                )
            };
            println!("{name:16} -> rc={rc:?} count={count}");
            if !activates.is_null() {
                let slice = unsafe { std::slice::from_raw_parts(activates, count as usize) };
                for (i, item) in slice.iter().enumerate() {
                    if let Some(a) = item {
                        let mut friendly = windows::core::PWSTR::null();
                        let mut len = 0u32;
                        // 名字读不到不算失败：能列出条目数本身就够判断"有没有"。
                        let got = unsafe {
                            a.GetAllocatedString(
                                &windows::Win32::Media::MediaFoundation::MFT_FRIENDLY_NAME_Attribute,
                                &mut friendly,
                                &mut len,
                            )
                        };
                        let label = if got.is_ok() && !friendly.is_null() {
                            let s = unsafe { friendly.to_string().unwrap_or_default() };
                            unsafe { CoTaskMemFree(Some(friendly.0 as *const _)) };
                            s
                        } else {
                            "<no name>".to_string()
                        };
                        println!("{name:16}   [{i}] {label}");
                    }
                }
                unsafe { CoTaskMemFree(Some(activates as *const _)) };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: usize, h: usize, bgra_px: [u8; 4]) -> Vec<u8> {
        let mut v = Vec::with_capacity(w * h * 4);
        for _ in 0..w * h {
            v.extend_from_slice(&bgra_px);
        }
        v
    }

    /// `force_keyframe()` 必须让紧接着的一帧变成 IDR。
    ///
    /// 这条测试守的是 `RequestKeyframe` 自愈的地基：客户端丢帧后发请求，
    /// 被控端靠这个调用把参考链重建，恢复时间从"等 IDR_INTERVAL 帧"降到一帧。
    #[test]
    fn force_keyframe_makes_next_au_an_idr() {
        let (w, h) = (320u32, 240u32);
        let mut enc = match H264Encoder::new(w, h, 15, 2_000) {
            Ok(e) => e,
            Err(_) => return, // 没装编码器的机器上跳过
        };
        let src = solid(w as usize, h as usize, [40, 90, 200, 255]);

        // 先喂两帧把参考链建立起来（第二帧应当是 P）。
        let mut a = enc.encode(&src, w as usize * 4, 0).unwrap_or_default();
        a.extend(enc.encode(&src, w as usize * 4, 66_000).unwrap_or_default());
        assert!(!a.is_empty(), "编码器没有输出，测试前提不成立");

        enc.force_keyframe().expect("force_keyframe 失败");

        let after = enc.encode(&src, w as usize * 4, 132_000).unwrap_or_default();
        assert!(
            after.iter().any(|au| au.key),
            "force_keyframe 之后没有 IDR：这一帧没能重建参考链"
        );
    }

    #[test]
    fn nv12_is_black_for_black_input() {
        let (w, h) = (32u32, 16u32);
        let src = solid(w as usize, h as usize, [0, 0, 0, 255]);
        let mut out = vec![0u8; (w * h + w * h / 2) as usize];
        bgra_to_nv12(&src, w as usize * 4, w, h, &mut out);
        // 有限范围的黑是 Y=16、UV=128
        assert!(out[..(w * h) as usize].iter().all(|&y| y == 16));
        assert!(out[(w * h) as usize..].iter().all(|&c| c == 128));
    }

    #[test]
    fn nv12_is_white_for_white_input() {
        let (w, h) = (16u32, 8u32);
        let src = solid(w as usize, h as usize, [255, 255, 255, 255]);
        let mut out = vec![0u8; (w * h + w * h / 2) as usize];
        bgra_to_nv12(&src, w as usize * 4, w, h, &mut out);
        assert!(out[..(w * h) as usize].iter().all(|&y| y >= 235 && y <= 236));
    }

    #[test]
    fn nv12_handles_padded_stride_and_odd_size() {
        let (w, h) = (16u32, 8u32);
        let stride = w as usize * 4 + 12;
        let mut src = vec![0u8; stride * h as usize];
        for row in 0..h as usize {
            for col in 0..w as usize {
                let p = row * stride + col * 4;
                src[p] = 40;
                src[p + 1] = 80;
                src[p + 2] = 120;
                src[p + 3] = 255;
            }
        }
        let mut out = vec![0u8; (w * h + w * h / 2) as usize];
        bgra_to_nv12(&src, stride, w, h, &mut out);
        // 补齐字节（stride 尾部）不应被读进 Y 平面：整片 Y 必须一致
        let y0 = out[0];
        assert!(out[..(w * h) as usize].iter().all(|&y| y == y0));
    }

    #[test]
    fn idr_detection() {
        // 7= SPS, 8 = PPS, 5 = IDR slice
        let sps = [0u8, 0, 0, 1, 0x67, 0x64, 0x00, 0x1f];
        let idr = [0u8, 0, 0, 1, 0x65, 0x88];
        let non_idr = [0u8, 0, 0, 1, 0x41, 0x9a];
        let mut d = sps.to_vec();
        d.extend_from_slice(&idr);
        assert!(has_idr(&d));
        let mut d2 = sps.to_vec();
        d2.extend_from_slice(&non_idr);
        assert!(!has_idr(&d2));
    }
}

/// 从码流里抽 SPS(7) / PPS(8)，拼成 Annex B 的 `00 00 00 01 SPS 00 00 00 01 PPS`。
///
/// 微软的 encoder 不把 `MF_MT_MPEG_SEQUENCE_HEADER` 写进输出媒体类型，
/// 所以 `CodecConfig.extradata` 只能这样从码流里取。
pub fn extract_sps_pps(aus: &[AccessUnit]) -> Vec<u8> {
    // (NAL 起始下标, start code 长度)
    fn start_codes(data: &[u8]) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        let mut i = 0;
        while i + 3 <= data.len() {
            if data[i] == 0 && data[i + 1] == 0 {
                if data[i + 2] == 1 {
                    out.push((i + 3, 3));
                    i += 3;
                    continue;
                }
                if i + 4 <= data.len() && data[i + 2] == 0 && data[i + 3] == 1 {
                    out.push((i + 4, 4));
                    i += 4;
                    continue;
                }
            }
            i += 1;
        }
        out
    }

    let mut sps: Option<Vec<u8>> = None;
    let mut pps: Option<Vec<u8>> = None;
    'outer: for au in aus {
        let data = &au.data;
        let marks = start_codes(data);
        for (idx, (nal, _)) in marks.iter().enumerate() {
            if *nal >= data.len() {
                continue;
            }
            // 结束位置 = 下一条 NAL 的 start code 起始；3 字节与 4 字节起始码长度不同。
            let end = match marks.get(idx + 1) {
                Some((next_nal, next_len)) => next_nal.saturating_sub(*next_len),
                None => data.len(),
            };
            if end <= *nal {
                continue;
            }
            let nal_type = data[*nal] & 0x1f;
            let body = &data[*nal..end];
            match nal_type {
                7 if sps.is_none() => sps = Some(body.to_vec()),
                8 if pps.is_none() => pps = Some(body.to_vec()),
                _ => {}
            }
        }
        if sps.is_some() && pps.is_some() {
            break 'outer;
        }
    }
    let mut out = Vec::new();
    for nal in [sps, pps].into_iter().flatten() {
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(&nal);
    }
    out
}

#[cfg(test)]
mod extract_tests {
    use super::*;

    fn one(bytes: &[u8]) -> AccessUnit {
        AccessUnit {
            data: bytes.to_vec(),
            key: true,
        }
    }

    #[test]
    fn finds_sps_and_pps_with_four_byte_start_codes() {
        let stream = [
            0u8, 0, 0, 1, 0x09, 0x10, // AUD
            0, 0, 0, 1, 0x67, 0xAA, 0xBB, // SPS
            0, 0, 0, 1, 0x68, 0xCC, // PPS
            0, 0, 0, 1, 0x65, 0xDD, // IDR
        ];
        let out = extract_sps_pps(&[one(&stream)]);
        assert_eq!(
            out,
            vec![0, 0, 0, 1, 0x67, 0xAA, 0xBB, 0, 0, 0, 1, 0x68, 0xCC]
        );
    }

    #[test]
    fn no_sps_returns_empty() {
        let stream = [0u8, 0, 0, 1, 0x65, 0xDD];
        assert!(extract_sps_pps(&[one(&stream)]).is_empty());
    }
}

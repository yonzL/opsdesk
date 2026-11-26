//! H.264 编码线程。
//!
//! 编码是串行链路上最大的一段（软件 MFT 单帧 7–13 ms），把它搬到独占线程后
//! 主线程只剩"抓屏 + 缩放"，一段 60 fps 的时隙才装得下。
//!
//! **关键帧请求不用 `force_keyframe`**：MFT 的 `ProcessMessage` 和线程的消息泵
//! 绑在一起，换到别的线程里调用会静默失效（实测 `quic_keyframe` 半数失败）。
//! 这里的做法是**丢掉编码器重新建一个**——新编码器的第一帧必然是 IDR，不依赖
//! 任何 COM 状态，也就绕开了 `H264Encoder` 不能跨线程移动的问题（编码器始终
//! 只在这个线程里创建和使用）。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use opsdesk_media::stream::{extract_param_sets, AccessUnit, H264Encoder};

/// 建编码器需要的参数。
#[derive(Clone, Copy)]
pub struct StartSpec {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub kbps: u32,
}

/// 编码器建好之后回给主线程的信息。
pub struct Ready {
    pub name: String,
    pub hardware: bool,
    pub extradata: Vec<u8>,
}

/// 一帧待编的 BGRA。
pub struct Job {
    pub pixels: Vec<u8>,
    pub stride: usize,
    pub pts_us: u64,
}

/// 编好的一批 AU，附带这一帧的分段耗时。
pub struct Out {
    pub aus: Vec<AccessUnit>,
    pub yuv_ms: f32,
    pub enc_ms: f32,
}

/// 编码线程的门把手。
pub struct EncoderWorker {
    tx: Option<SyncSender<Job>>,
    rx: Receiver<Out>,
    join: Option<JoinHandle<()>>,
    name: String,
    hardware: bool,
    extradata: Vec<u8>,
    idr: Arc<AtomicBool>,
}

impl EncoderWorker {
    /// 起线程、建编码器、预热抠 SPS/PPS，等这些都做完才返回。
    pub fn spawn(spec: StartSpec, warm: &[u8], warm_stride: usize) -> Result<Self, String> {
        let (tx, job_rx) = sync_channel::<Job>(1);
        let (out_tx, out_rx) = std::sync::mpsc::channel::<Out>();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<Ready, String>>();
        let idr = Arc::new(AtomicBool::new(false));
        let idr_worker = Arc::clone(&idr);
        let warm = warm.to_vec();

        let join = std::thread::Builder::new()
            .name("h264-encode".into())
            .spawn(move || run_encoder(spec, warm, warm_stride, job_rx, out_tx, ready_tx, idr_worker))
            .map_err(|e| format!("起编码线程失败：{e}"))?;

        match ready_rx.recv() {
            Ok(Ok(ready)) => Ok(Self {
                tx: Some(tx),
                rx: out_rx,
                join: Some(join),
                name: ready.name,
                hardware: ready.hardware,
                extradata: ready.extradata,
                idr,
            }),
            Ok(Err(e)) => {
                let _ = join.join();
                Err(e)
            }
            Err(_) => {
                let _ = join.join();
                Err("编码线程没回话就退出了".into())
            }
        }
    }

    /// 编码器名字。
    pub fn encoder_name(&self) -> &str {
        &self.name
    }

    /// 是否硬件编码器。
    pub fn is_hardware(&self) -> bool {
        self.hardware
    }

    /// 预热得到的 SPS+PPS（Annex B）。
    pub fn extradata(&self) -> &[u8] {
        &self.extradata
    }

    /// 请求下一帧是 IDR：编码线程会重建编码器。
    pub fn request_idr(&self) {
        self.idr.store(true, Ordering::Release);
    }

    /// 投一帧进去。槽满返回 false——远控要最新帧，排队没有意义。
    pub fn try_submit(&self, job: Job) -> bool {
        match self.tx.as_ref() {
            Some(tx) => tx.try_send(job).is_ok(),
            None => false,
        }
    }

    /// 取回已经编好的帧。
    pub fn drain(&self) -> Vec<Out> {
        let mut outs = Vec::new();
        while let Ok(out) = self.rx.try_recv() {
            outs.push(out);
        }
        outs
    }
}

impl Drop for EncoderWorker {
    fn drop(&mut self) {
        self.tx = None;
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn run_encoder(
    spec: StartSpec,
    warm: Vec<u8>,
    warm_stride: usize,
    job_rx: Receiver<Job>,
    out_tx: std::sync::mpsc::Sender<Out>,
    ready_tx: std::sync::mpsc::Sender<Result<Ready, String>>,
    idr: Arc<AtomicBool>,
) {
    // MFT 要求调用线程有 COM 公寓；`ensure_mf()` 是进程级 Once，不会替新线程做。
    opsdesk_media::stream::init_thread_com();

    let mut enc = match H264Encoder::new(spec.width, spec.height, spec.fps, spec.kbps) {
        Ok(enc) => enc,
        Err(e) => {
            let _ = ready_tx.send(Err(format!("{e:?}")));
            return;
        }
    };
    let name = enc.encoder_name().to_string();
    let hardware = enc.is_hardware();

    // 预热：喂首帧直到拿到 SPS+PPS。参数集可能在输出媒体类型里，也可能内联在码流里。
    let mut extradata = Vec::new();
    for attempt in 0..3u64 {
        match enc.encode(&warm, warm_stride, attempt * 16_666) {
            Ok(aus) => {
                if let Some(h) = enc.sequence_header().filter(|h| !h.is_empty()) {
                    extradata = h;
                    break;
                }
                for au in &aus {
                    let ps = extract_param_sets(&au.data);
                    if !ps.is_empty() {
                        extradata = ps;
                        break;
                    }
                }
                if !extradata.is_empty() {
                    break;
                }
            }
            Err(_) => {}
        }
    }
    if extradata.is_empty() {
        let _ = ready_tx.send(Err("预热之后仍拿不到 SPS/PPS".into()));
        return;
    }

    // 预热过的编码器下一帧多半不是 IDR，客户端会把第一帧当参考帧解错。
    // 直接重建一个：新编码器的第一帧必定是 IDR。
    let fresh = match H264Encoder::new(spec.width, spec.height, spec.fps, spec.kbps) {
        Ok(enc) => enc,
        Err(e) => {
            let _ = ready_tx.send(Err(format!("重建编码器失败：{e:?}")));
            return;
        }
    };
    let mut enc = fresh;
    let _ = ready_tx.send(Ok(Ready { name, hardware, extradata }));

    loop {
        let job = match job_rx.recv_timeout(Duration::from_millis(200)) {
            Ok(job) => job,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
        };

        // 关键帧请求：重建编码器而不是 ProcessMessage。
        if idr.swap(false, Ordering::AcqRel) {
            match H264Encoder::new(spec.width, spec.height, spec.fps, spec.kbps) {
                Ok(next) => enc = next,
                Err(e) => log::warn!("重建编码器失败，沿用旧的：{e:?}"),
            }
        }

        let aus = match enc.encode(&job.pixels, job.stride, job.pts_us) {
            Ok(aus) => aus,
            Err(e) => {
                log::warn!("编码失败：{e:?}");
                continue;
            }
        };
        let (yuv_ms, enc_ms) = enc.last_timing_ms();
        if out_tx.send(Out { aus, yuv_ms, enc_ms }).is_err() {
            return;
        }
    }
}

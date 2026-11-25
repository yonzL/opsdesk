//! 把 MFT 编码放到独占线程，让它和抓屏/缩放重叠。
//!
//! 编码是整条串行路径上唯一超过一帧预算的一段（1728×1080 软件 MFT 实测
//! 8–15 ms，而 60 fps 只有 16.6 ms）。把它挪出主线程之后，主线程每拍只剩
//! 抓屏 + 缩放（约 10 ms），编好的 AU 下一拍再发，代价是一帧（约 16 ms）的
//! 呈递延迟，换来的是串行路径不再被编码吞吐限住。
//!
//! 背压用容量为 1 的信道：编码跟不上时新帧直接丢，不排队——远控要的是
//! 最新的一帧，不是迟到十帧的旧画面。

use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender};
use std::thread::JoinHandle;
use std::time::Instant;

use opsdesk_media::stream::{extract_sps_pps, AccessUnit, H264Encoder};

/// 建编码器要的参数，加上预热用的首帧。
pub struct StartSpec {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub kbps: u32,
    /// 首帧像素（BGRA），只用来把 MFT 喂热、抠出 SPS/PPS。
    pub warm: Vec<u8>,
    pub warm_stride: usize,
}

/// 编码器建好之后主线程需要的那几样。
pub struct Ready {
    pub name: String,
    pub hardware: bool,
    pub extradata: Vec<u8>,
    /// 预热阶段产出的 AU；重置成功时为空。
    pub prewarm: Vec<AccessUnit>,
}

/// 交给编码线程的一帧。`pixels` 是已缩放的 BGRA（`encode` 内部自己转 YUV）。
pub struct Job {
    pub pixels: Vec<u8>,
    pub stride: usize,
    pub pts_us: u64,
    pub force_idr: bool,
}

/// 编码线程交回来的一批 AU 及其分段耗时。
pub struct Out {
    pub aus: Vec<AccessUnit>,
    pub yuv_ms: f32,
    pub enc_ms: f32,
    #[allow(dead_code)]
    pub t0: Instant,
}

pub struct EncoderWorker {
    tx: Option<SyncSender<Job>>,
    rx: Receiver<Out>,
    join: Option<JoinHandle<()>>,
    pub name: String,
    pub hardware: bool,
    pub extradata: Vec<u8>,
    pub prewarm: Vec<AccessUnit>,
}

impl EncoderWorker {
    /// 建线程并把编码器建好。返回时 `name`/`extradata` 已可用，可以直接发
    /// `VideoReady` 与 `CodecConfig`。
    pub fn spawn(spec: StartSpec) -> Result<Self, String> {
        let (job_tx, job_rx) = sync_channel::<Job>(1);
        let (out_tx, out_rx) = std::sync::mpsc::channel::<Out>();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<Ready, String>>();

        let join = std::thread::Builder::new()
            .name("h264-encode".into())
            .spawn(move || run_encoder(spec, job_rx, out_tx, ready_tx))
            .map_err(|e| format!("起编码线程失败：{e}"))?;

        match ready_rx.recv() {
            Ok(Ok(ready)) => Ok(Self {
                tx: Some(job_tx),
                rx: out_rx,
                join: Some(join),
                name: ready.name,
                hardware: ready.hardware,
                extradata: ready.extradata,
                prewarm: ready.prewarm,
            }),
            Ok(Err(e)) => {
                let _ = join.join();
                Err(e)
            }
            Err(_) => {
                let _ = join.join();
                Err("编码线程没回报就退出了".into())
            }
        }
    }

    /// 把这一帧交给编码线程；槽里已经有活就丢掉这一帧并返回 false。
    pub fn try_submit(&self, job: Job) -> bool {
        match &self.tx {
            Some(tx) => tx.try_send(job).is_ok(),
            None => false,
        }
    }

    /// 取走已经编好的批次（可能为空）。
    pub fn drain(&self) -> Vec<Out> {
        let mut out = Vec::new();
        while let Ok(o) = self.rx.try_recv() {
            out.push(o);
        }
        out
    }
}

impl Drop for EncoderWorker {
    fn drop(&mut self) {
        self.tx = None; // 关掉发送端，线程读到 Err 就收工
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn run_encoder(
    spec: StartSpec,
    job_rx: Receiver<Job>,
    out_tx: std::sync::mpsc::Sender<Out>,
    ready_tx: std::sync::mpsc::Sender<Result<Ready, String>>,
) {
    let mut enc = match H264Encoder::new(spec.width, spec.height, spec.fps, spec.kbps) {
        Ok(enc) => enc,
        Err(e) => {
            let _ = ready_tx.send(Err(format!("{e:?}")));
            return;
        }
    };

    // 首帧不一定立刻出货（MFT 会缓冲），喂到拿全 SPS+PPS 为止。
    let mut prewarm: Vec<AccessUnit> = Vec::new();
    let mut extradata = Vec::new();
    for attempt in 0..3u32 {
        match enc.encode(
            &spec.warm,
            spec.warm_stride,
            u64::from(attempt) * 1_000_000 / u64::from(spec.fps.max(1)),
        ) {
            Ok(mut batch) => prewarm.append(&mut batch),
            Err(e) => {
                let _ = ready_tx.send(Err(format!("{e:?}")));
                return;
            }
        }
        if let Some(h) = enc.sequence_header().filter(|h| !h.is_empty()) {
            extradata = h;
            break;
        }
        extradata = extract_sps_pps(&prewarm);
        if !extradata.is_empty() {
            break;
        }
    }

    // 重置一次，让下一帧是干净的 IDR（预热帧往往只有参数集没有 IDR slice）。
    if enc.force_keyframe().is_err() {
        // 重置不了就把预热帧发给主线程兜底。
    } else {
        prewarm.clear();
    }

    let ready = Ready {
        name: enc.encoder_name().to_string(),
        hardware: enc.is_hardware(),
        extradata,
        prewarm,
    };
    if ready_tx.send(Ok(ready)).is_err() {
        return;
    }

    loop {
        match job_rx.recv_timeout(std::time::Duration::from_millis(200)) {
            Ok(job) => {
                if job.force_idr {
                    if let Err(e) = enc.force_keyframe() {
                        log::warn!("强制关键帧失败：{e}");
                    }
                }
                match enc.encode(&job.pixels, job.stride, job.pts_us) {
                    Ok(aus) => {
                        let (yuv_ms, enc_ms) = enc.last_timing_ms();
                        if out_tx
                            .send(Out { aus, yuv_ms, enc_ms, t0: Instant::now() })
                            .is_err()
                        {
                            return;
                        }
                    }
                    Err(e) => log::warn!("h264 encode 失败：{e:?}"),
                }
            }
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

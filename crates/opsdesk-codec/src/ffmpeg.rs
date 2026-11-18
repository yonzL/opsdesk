use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

use opsdesk_proto::Codec;

use crate::cpu::ProcessCpu;
use crate::{CodecError, EncoderConfig, Frame, VideoDecoder, VideoEncoder};

#[derive(Clone, Debug)]
pub struct CodecCommand {
    pub encoder: &'static str,
    pub args: Vec<String>,
}

/// 五编码到 ffmpeg encoder 的映射。选择“实时优先”的 preset/cpu-used，
/// 这样基线代表会话可用的速度，而不是离线最高画质。
pub fn encode_command(config: &EncoderConfig) -> Result<CodecCommand, CodecError> {
    config.validate()?;
    let fps = config.fps.to_string();
    let bitrate = format!("{}k", config.bitrate_kbps);
    let mut args = Vec::new();
    let encoder = match config.codec {
        Codec::H264 => {
            args.extend([
                "-preset".into(),
                config.preset.clone(),
                "-tune".into(),
                "zerolatency".into(),
            ]);
            "libx264"
        }
        Codec::H265 => {
            args.extend([
                "-preset".into(),
                config.preset.clone(),
                "-x265-params".into(),
                format!("log-level=error:keyint={fps}:min-keyint={fps}"),
            ]);
            "libx265"
        }
        Codec::Vp8 => {
            args.extend([
                "-deadline".into(),
                "realtime".into(),
                "-cpu-used".into(),
                "8".into(),
                "-lag-in-frames".into(),
                "0".into(),
            ]);
            "libvpx"
        }
        Codec::Vp9 => {
            args.extend([
                "-deadline".into(),
                "realtime".into(),
                "-cpu-used".into(),
                "8".into(),
                "-row-mt".into(),
                "1".into(),
                "-lag-in-frames".into(),
                "0".into(),
            ]);
            "libvpx-vp9"
        }
        Codec::Av1 => {
            args.extend(["-preset".into(), "12".into()]);
            "libsvtav1"
        }
        Codec::Raw => {
            return Err(CodecError::Unsupported(
                "RAW is not an ffmpeg video codec".to_string(),
            ))
        }
    };
    args.extend(["-b:v".into(), bitrate, "-g".into(), fps]);
    Ok(CodecCommand { encoder, args })
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Benchmark {
    pub utime_s: f64,
    pub stime_s: f64,
    pub rtime_s: f64,
    pub maxrss_kib: u64,
}

impl Benchmark {
    pub fn cpu_ms(self) -> u128 {
        ((self.utime_s + self.stime_s) * 1000.0).round() as u128
    }

    pub fn cpu_pct(self) -> f64 {
        if self.rtime_s <= 0.0 {
            0.0
        } else {
            (self.utime_s + self.stime_s) / self.rtime_s * 100.0
        }
    }
}

/// 解析 ffmpeg `-benchmark` 的两行输出。
///
/// `bench: utime=0.016s stime=0.000s rtime=0.007s`
/// `bench: maxrss=35628KiB`
pub fn parse_benchmark(log: &str) -> Option<Benchmark> {
    let mut bench = Benchmark::default();
    let mut found = false;
    for line in log.lines() {
        let mut parts = line.split_whitespace();
        if parts.next() != Some("bench:") {
            continue;
        }
        for part in parts {
            if let Some(v) = part
                .strip_prefix("utime=")
                .and_then(|v| v.strip_suffix('s'))
            {
                bench.utime_s = v.parse().ok()?;
                found = true;
            } else if let Some(v) = part
                .strip_prefix("stime=")
                .and_then(|v| v.strip_suffix('s'))
            {
                bench.stime_s = v.parse().ok()?;
            } else if let Some(v) = part
                .strip_prefix("rtime=")
                .and_then(|v| v.strip_suffix('s'))
            {
                bench.rtime_s = v.parse().ok()?;
            } else if let Some(v) = part
                .strip_prefix("maxrss=")
                .and_then(|v| v.strip_suffix("KiB"))
            {
                bench.maxrss_kib = v.parse().ok()?;
            }
        }
    }
    found.then_some(bench)
}

#[derive(Clone, Debug)]
pub struct EncodeReport {
    pub frames: u64,
    pub wall_ms: u128,
    pub fps: f64,
    pub bytes: u64,
    pub output: PathBuf,
    pub cpu_ms: u128,
    pub cpu_pct: f64,
    pub maxrss_kib: u64,
}

#[derive(Clone, Debug)]
pub struct DecodeReport {
    pub frames: u64,
    pub wall_ms: u128,
    pub fps: f64,
    pub cpu_ms: u128,
    pub cpu_pct: f64,
    pub maxrss_kib: u64,
}

pub struct FfmpegProbe {
    pub path: PathBuf,
    pub version: String,
}

impl FfmpegProbe {
    pub fn probe(path: impl AsRef<Path>) -> Result<Self, CodecError> {
        let path = path.as_ref().to_path_buf();
        let out = Command::new(&path)
            .args(["-hide_banner", "-version"])
            .output()
            .map_err(CodecError::Io)?;
        if !out.status.success() {
            return Err(CodecError::Process(format!(
                "{} -version failed: {}",
                path.display(),
                String::from_utf8_lossy(&out.stderr)
            )));
        }
        let version = String::from_utf8_lossy(&out.stdout)
            .lines()
            .next()
            .unwrap_or_default()
            .to_string();
        Ok(Self { path, version })
    }
}

/// 通过 stdin 喂 BGRA 原始帧，ffmpeg 负责 BGRA→YUV 与编码。
pub struct FfmpegEncoder {
    config: EncoderConfig,
    output: PathBuf,
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    log: Arc<Mutex<String>>,
    reader: Option<JoinHandle<()>>,
    start: Option<Instant>,
    frames: u64,
    finished: bool,
    process_cpu: Option<ProcessCpu>,
}

impl FfmpegEncoder {
    pub fn new(
        ffmpeg: impl AsRef<Path>,
        config: EncoderConfig,
        output: impl AsRef<Path>,
    ) -> Result<Self, CodecError> {
        config.validate()?;
        let output = output.as_ref().to_path_buf();
        if let Some(parent) = output.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let cmd = encode_command(&config)?;
        let mut command = Command::new(ffmpeg.as_ref());
        command.args([
            "-hide_banner",
            "-loglevel",
            "info",
            "-nostdin",
            "-nostats",
            "-benchmark",
            "-f",
            "rawvideo",
            "-pixel_format",
            "yuv420p",
            "-video_size",
            &format!("{}x{}", config.width, config.height),
            "-framerate",
            &config.fps.to_string(),
            "-i",
            "pipe:0",
            "-an",
            "-c:v",
            cmd.encoder,
        ]);
        command.args(&cmd.args);
        command.args([
            "-pix_fmt",
            "yuv420p",
            "-f",
            "matroska",
            "-y",
            output.to_string_lossy().as_ref(),
        ]);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let start = Instant::now();
        let mut child = command.spawn().map_err(|e| {
            CodecError::Process(format!("spawn {}: {e}", ffmpeg.as_ref().display()))
        })?;
        let process_cpu = ProcessCpu::open(child.id());
        let stdin = child.stdin.take();
        let log = Arc::new(Mutex::new(String::new()));
        let reader = child.stderr.take().map(|mut stderr| {
            let log = Arc::clone(&log);
            std::thread::spawn(move || {
                let mut text = String::new();
                let _ = stderr.read_to_string(&mut text);
                if let Ok(mut slot) = log.lock() {
                    *slot = text;
                }
            })
        });
        Ok(Self {
            config,
            output,
            child: Some(child),
            stdin,
            log,
            reader,
            start: Some(start),
            frames: 0,
            finished: false,
            process_cpu,
        })
    }

    pub fn frames(&self) -> u64 {
        self.frames
    }

    fn log_text(&self) -> String {
        self.log.lock().map(|s| s.clone()).unwrap_or_default()
    }
}

impl VideoEncoder for FfmpegEncoder {
    fn encode(&mut self, frame: &Frame) -> Result<(), CodecError> {
        if self.finished {
            return Err(CodecError::Encode("encoder already finished".to_string()));
        }
        if frame.width != self.config.width || frame.height != self.config.height {
            return Err(CodecError::InvalidFrame(format!(
                "frame {}x{} != config {}x{}",
                frame.width, frame.height, self.config.width, self.config.height
            )));
        }
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| CodecError::Encode("stdin closed".to_string()))?;
        let yuv = frame.to_i420();
        stdin.write_all(&yuv)?;
        self.frames += 1;
        Ok(())
    }

    fn finish(&mut self) -> Result<EncodeReport, CodecError> {
        if self.finished {
            return Err(CodecError::Encode("encoder already finished".to_string()));
        }
        self.finished = true;
        self.stdin.take();
        let status = self
            .child
            .as_mut()
            .ok_or_else(|| CodecError::Encode("missing child".to_string()))?
            .wait()
            .map_err(CodecError::Io)?;
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        if !status.success() {
            return Err(CodecError::Encode(format!(
                "ffmpeg exited {status}: {}",
                self.log_text()
            )));
        }
        let wall_ms = self
            .start
            .take()
            .map(|s| s.elapsed().as_millis())
            .unwrap_or(0);
        let bytes = std::fs::metadata(&self.output)
            .map(|m| m.len())
            .unwrap_or(0);
        if bytes == 0 {
            return Err(CodecError::Encode(format!(
                "empty output {}: {}",
                self.output.display(),
                self.log_text()
            )));
        }
        let bench = parse_benchmark(&self.log_text()).unwrap_or_default();
        let sampled = self.process_cpu.as_ref().and_then(ProcessCpu::cpu_ms);
        let (cpu_ms, cpu_pct) = match sampled {
            Some((cpu_ms, _)) => (cpu_ms, ProcessCpu::with_pct(cpu_ms, wall_ms)),
            None => (bench.cpu_ms(), bench.cpu_pct()),
        };
        Ok(EncodeReport {
            frames: self.frames,
            wall_ms,
            fps: self.frames as f64 * 1000.0 / wall_ms.max(1) as f64,
            bytes,
            output: self.output.clone(),
            cpu_ms,
            cpu_pct,
            maxrss_kib: bench.maxrss_kib,
        })
    }
}

impl Drop for FfmpegEncoder {
    fn drop(&mut self) {
        if !self.finished {
            self.stdin.take();
            if let Some(child) = self.child.as_mut() {
                let _ = child.kill();
                let _ = child.wait();
            }
            if let Some(reader) = self.reader.take() {
                let _ = reader.join();
            }
        }
    }
}

pub struct FfmpegDecoder {
    ffmpeg: PathBuf,
}

impl FfmpegDecoder {
    pub fn new(ffmpeg: impl AsRef<Path>) -> Self {
        Self {
            ffmpeg: ffmpeg.as_ref().to_path_buf(),
        }
    }
}

impl VideoDecoder for FfmpegDecoder {
    fn decode_file(&mut self, path: &Path) -> Result<DecodeReport, CodecError> {
        let start = Instant::now();
        let child = Command::new(&self.ffmpeg)
            .args([
                "-hide_banner",
                "-loglevel",
                "info",
                "-nostats",
                "-benchmark",
                "-progress",
                "pipe:1",
                "-i",
                path.to_string_lossy().as_ref(),
                "-an",
                "-f",
                "null",
                "-",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(CodecError::Io)?;
        let process_cpu = ProcessCpu::open(child.id());
        let out = child.wait_with_output().map_err(CodecError::Io)?;
        let wall_ms = start.elapsed().as_millis();
        if !out.status.success() {
            return Err(CodecError::Decode(format!(
                "ffmpeg decode {} failed: {}",
                path.display(),
                String::from_utf8_lossy(&out.stderr)
            )));
        }
        let stdout = String::from_utf8_lossy(&out.stdout);
        let frames = stdout
            .lines()
            .filter_map(|line| line.strip_prefix("frame="))
            .filter_map(|n| n.trim().parse::<u64>().ok())
            .max()
            .unwrap_or(0);
        if frames == 0 {
            return Err(CodecError::Decode(format!(
                "no decoded frames reported for {}",
                path.display()
            )));
        }
        let bench = parse_benchmark(&String::from_utf8_lossy(&out.stderr)).unwrap_or_default();
        let sampled = process_cpu.as_ref().and_then(ProcessCpu::cpu_ms);
        let (cpu_ms, cpu_pct) = match sampled {
            Some((cpu_ms, _)) => (cpu_ms, ProcessCpu::with_pct(cpu_ms, wall_ms)),
            None => (bench.cpu_ms(), bench.cpu_pct()),
        };
        Ok(DecodeReport {
            frames,
            wall_ms,
            fps: frames as f64 * 1000.0 / wall_ms.max(1) as f64,
            cpu_ms,
            cpu_pct,
            maxrss_kib: bench.maxrss_kib,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(codec: Codec) -> EncoderConfig {
        EncoderConfig::new(codec, 320, 240, 30, 1000)
    }

    #[test]
    fn maps_all_five_performance_codecs() {
        let cases = [
            (Codec::H264, "libx264"),
            (Codec::H265, "libx265"),
            (Codec::Vp8, "libvpx"),
            (Codec::Vp9, "libvpx-vp9"),
            (Codec::Av1, "libsvtav1"),
        ];
        for (codec, encoder) in cases {
            let cmd = encode_command(&cfg(codec)).unwrap();
            assert_eq!(cmd.encoder, encoder);
            assert!(cmd.args.windows(2).any(|w| w == ["-b:v", "1000k"]));
        }
    }

    #[test]
    fn rejects_raw_and_odd_sizes() {
        assert!(encode_command(&cfg(Codec::Raw)).is_err());
        let mut c = cfg(Codec::H264);
        c.width = 321;
        assert!(encode_command(&c).is_err());
    }

    #[test]
    fn parses_ffmpeg_benchmark() {
        let log = "bench: utime=0.016s stime=0.004s rtime=0.010s\n\
                   bench: maxrss=35628KiB\n";
        let b = parse_benchmark(log).expect("benchmark");
        assert_eq!(b.cpu_ms(), 20);
        assert!((b.cpu_pct() - 200.0).abs() < 0.01);
        assert_eq!(b.maxrss_kib, 35628);
        assert!(parse_benchmark("no benchmark here").is_none());
    }
}

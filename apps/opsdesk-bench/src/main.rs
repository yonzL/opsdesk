//! 五编码 1080p 基线。输入为合成 BGRA 帧，ffmpeg 负责 BGRA→YUV 与编解码。
//!
//! 用法：
//! `cargo run -p opsdesk-bench -- --ffmpeg tools/ffmpeg/.../ffmpeg.exe`
//! 输出：每个编码一行 JSON + 末尾表格；同时写 target/codec-bench/results.jsonl。

use std::env;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use opsdesk_proto::Codec;
use opsdesk_codec::{
    synthetic_frames, EncoderConfig, FfmpegDecoder, FfmpegEncoder, FfmpegProbe, VideoDecoder,
    VideoEncoder,
};
use serde_json::json;

#[derive(Debug, Clone)]
struct Options {
    ffmpeg: PathBuf,
    codecs: Vec<Codec>,
    frames: u64,
    width: u32,
    height: u32,
    fps: u32,
    bitrate_kbps: u32,
    source_frames: usize,
    out_dir: PathBuf,
}

impl Default for Options {
    fn default() -> Self {
        let ffmpeg = env::var_os("FFMPEG").map(PathBuf::from).unwrap_or_else(|| {
            PathBuf::from("tools/ffmpeg/ffmpeg-master-latest-win64-gpl/bin/ffmpeg.exe")
        });
        Self {
            ffmpeg,
            codecs: Codec::PERFORMANCE.to_vec(),
            frames: 120,
            width: 1920,
            height: 1080,
            fps: 60,
            bitrate_kbps: 8000,
            source_frames: 16,
            out_dir: PathBuf::from("target/codec-bench"),
        }
    }
}

fn parse_codec(s: &str) -> Result<Codec, String> {
    match s.to_ascii_lowercase().as_str() {
        "h264" | "avc" => Ok(Codec::H264),
        "h265" | "hevc" => Ok(Codec::H265),
        "vp8" => Ok(Codec::Vp8),
        "vp9" => Ok(Codec::Vp9),
        "av1" => Ok(Codec::Av1),
        "raw" => Ok(Codec::Raw),
        other => Err(format!("unknown codec {other}")),
    }
}

fn parse_args() -> Result<Options, String> {
    let mut o = Options::default();
    let mut args = env::args().skip(1);
    while let Some(a) = args.next() {
        let mut take = |name: &str| -> Result<String, String> {
            args.next().ok_or_else(|| format!("{name} needs a value"))
        };
        match a.as_str() {
            "--ffmpeg" => o.ffmpeg = PathBuf::from(take("--ffmpeg")?),
            "--codecs" => {
                let raw = take("--codecs")?;
                o.codecs = raw
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(parse_codec)
                    .collect::<Result<Vec<_>, _>>()?;
            }
            "--frames" => {
                o.frames = take("--frames")?
                    .parse::<u64>()
                    .map_err(|e| e.to_string())?
            }
            "--width" => o.width = take("--width")?.parse::<u32>().map_err(|e| e.to_string())?,
            "--height" => {
                o.height = take("--height")?
                    .parse::<u32>()
                    .map_err(|e| e.to_string())?
            }
            "--fps" => o.fps = take("--fps")?.parse::<u32>().map_err(|e| e.to_string())?,
            "--bitrate" => {
                o.bitrate_kbps = take("--bitrate")?
                    .parse::<u32>()
                    .map_err(|e| e.to_string())?
            }
            "--source-frames" => {
                o.source_frames = take("--source-frames")?
                    .parse::<usize>()
                    .map_err(|e| e.to_string())?
            }
            "--out-dir" => o.out_dir = PathBuf::from(take("--out-dir")?),
            "--help" | "-h" => {
                println!(
                    "opsdesk-bench [--ffmpeg PATH] [--codecs h264,h265,vp8,vp9,av1] \
                     [--frames N] [--width N] [--height N] [--fps N] [--bitrate KBPS] \
                     [--source-frames N] [--out-dir DIR]"
                );
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    if o.frames == 0 || o.width == 0 || o.height == 0 || o.fps == 0 {
        return Err("frames/width/height/fps must be non-zero".to_string());
    }
    if o.source_frames == 0 {
        o.source_frames = 1;
    }
    Ok(o)
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("opsdesk-bench: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let o = parse_args()?;
    std::fs::create_dir_all(&o.out_dir).map_err(|e| e.to_string())?;
    let probe = FfmpegProbe::probe(&o.ffmpeg).map_err(|e| e.to_string())?;
    println!("BENCH_FFMPEG {}", probe.version);
    println!(
        "BENCH_CONFIG width={} height={} fps={} bitrate_kbps={} frames={} source_frames={}",
        o.width, o.height, o.fps, o.bitrate_kbps, o.frames, o.source_frames
    );

    let sources = synthetic_frames(o.width, o.height, o.source_frames, o.fps);
    let mut results = Vec::new();
    let mut failed = Vec::new();

    for codec in &o.codecs {
        if codec.is_raw() {
            println!(
                "{}",
                json!({"codec": "raw", "ok": false, "error": "RAW is not an ffmpeg codec"})
            );
            failed.push("raw");
            continue;
        }
        let out = o.out_dir.join(format!("{}.mkv", codec.name()));
        let cfg = EncoderConfig::new(*codec, o.width, o.height, o.fps, o.bitrate_kbps);
        let result = (|| -> Result<serde_json::Value, String> {
            let mut enc =
                FfmpegEncoder::new(&o.ffmpeg, cfg.clone(), &out).map_err(|e| e.to_string())?;
            for i in 0..o.frames {
                let frame = &sources[i as usize % sources.len()];
                enc.encode(frame).map_err(|e| e.to_string())?;
            }
            let er = enc.finish().map_err(|e| e.to_string())?;
            let mut dec = FfmpegDecoder::new(&o.ffmpeg);
            let dr = dec.decode_file(&out).map_err(|e| e.to_string())?;
            let kbps = if er.wall_ms == 0 {
                0.0
            } else {
                er.bytes as f64 * 8.0 / er.wall_ms as f64
            };
            Ok(json!({
                "codec": codec.name(),
                "ok": true,
                "encoder": cfg.codec.name(),
                "width": o.width,
                "height": o.height,
                "fps_target": o.fps,
                "frames": er.frames,
                "encode_ms": er.wall_ms,
                "encode_fps": er.fps,
                "encode_cpu_ms": er.cpu_ms,
                "encode_cpu_pct": er.cpu_pct,
                "encode_maxrss_kib": er.maxrss_kib,
                "bytes": er.bytes,
                "kbps": kbps,
                "decode_frames": dr.frames,
                "decode_ms": dr.wall_ms,
                "decode_fps": dr.fps,
                "decode_cpu_ms": dr.cpu_ms,
                "decode_cpu_pct": dr.cpu_pct,
                "decode_maxrss_kib": dr.maxrss_kib,
                "output": er.output,
            }))
        })();

        match result {
            Ok(v) => {
                println!("{v}");
                results.push(v);
            }
            Err(e) => {
                let v = json!({"codec": codec.name(), "ok": false, "error": e});
                println!("{v}");
                failed.push(codec.name());
                results.push(v);
            }
        }
    }

    let jsonl = o.out_dir.join("results.jsonl");
    let mut text = String::new();
    for v in &results {
        text.push_str(&v.to_string());
        text.push('\n');
    }
    std::fs::write(&jsonl, text).map_err(|e| e.to_string())?;

    println!("\ncodec\tenc_fps\tdec_fps\tenc_cpu%\tdec_cpu%\tkbps\tbytes\tstatus");
    for v in &results {
        let codec = v["codec"].as_str().unwrap_or("?");
        if v["ok"].as_bool().unwrap_or(false) {
            println!(
                "{codec}\t{:.1}\t{:.1}\t{:.1}\t{:.1}\t{:.0}\t{}\tok",
                v["encode_fps"].as_f64().unwrap_or(0.0),
                v["decode_fps"].as_f64().unwrap_or(0.0),
                v["encode_cpu_pct"].as_f64().unwrap_or(0.0),
                v["decode_cpu_pct"].as_f64().unwrap_or(0.0),
                v["kbps"].as_f64().unwrap_or(0.0),
                v["bytes"].as_u64().unwrap_or(0)
            );
        } else {
            println!("{codec}\t-\t-\t-\t-\t-\t-\tFAIL: {}", v["error"]);
        }
    }
    println!("BENCH_RESULTS {}", jsonl.display());

    if failed.is_empty() {
        Ok(())
    } else {
        Err(format!("codecs failed: {}", failed.join(",")))
    }
}

#[allow(dead_code)]
fn _assert_path(_: &Path) {}

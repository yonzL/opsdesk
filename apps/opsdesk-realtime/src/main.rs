//! 实时视频链路验证：gdigrab → libx264 → QUIC → ffmpeg 解码。
//!
//! `--present window` 把解码后的 BGRA 帧推进 Win32 DIB 窗口；默认 memory
//! sink 只计数，便于无桌面环境做回归。目标是为 T18 提供可复现的
//! capture/encode/send/decode/present 全链路数据。

mod audio;
mod present;

use std::io::{self, Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use opsdesk_client_core::{ClientConfig, ClientSession};
use opsdesk_net::{
    client_endpoint_with_ca, server_endpoint_from_pem_on, sync_conn::QuicConnection,
};
use opsdesk_proto::{
    bit_depth, chroma, type_id, AudioFmt, AudioFrame, AudioHeader, AudioPacket, AudioRed,
    ClientConfig as HandshakeClientConfig, Codec, CodecCap, CodecConfig, MediaHeader, PlaneEvent,
    ServerConfig, Signer, StreamEnd, StreamHello, Verifier, VideoConfig,
};
use opsdesk_service::{HostSession, ServiceConfig};
use tokio::runtime::Handle;

const DEFAULT_FFMPEG: &str = "tools/ffmpeg/ffmpeg-master-latest-win64-gpl/bin/ffmpeg.exe";

struct FakeSigner;

impl Signer for FakeSigner {
    fn sign(&self, _transcript: &[u8]) -> Vec<u8> {
        vec![0xAB; 64]
    }
}

struct FakeVerifier;

impl Verifier for FakeVerifier {
    fn verify(&self, _transcript: &[u8], signature: &[u8]) -> bool {
        signature == [0xAB; 64]
    }
}

fn service_config(_width: u16, _height: u16, _fps: u8, _kbps: u32) -> ServiceConfig {
    ServiceConfig {
        handshake: ServerConfig {
            version_min: 400,
            version_max: 400,
            host_fp: vec![9; 32],
            nonce: vec![1; 32],
            caps: 0x3,
            session_id: 42,
            token: vec![3; 32],
            resume_ticket: None,
        },
        host_caps: vec![CodecCap::new(Codec::H264)],
        codec_configs: vec![CodecConfig {
            display: 0,
            codec: Codec::H264.id(),
            profile: 2,
            level: 51,
            chroma: chroma::I420,
            bit_depth: bit_depth::EIGHT,
            extradata: vec![0, 0, 0, 1, 0x67, 0x64, 0x00, 0x1f],
        }],
        frame_id: 1,
        frame_payload: vec![],
    }
}

fn client_config(_width: u16, _height: u16, fps: u8, kbps: u32) -> ClientConfig {
    ClientConfig {
        handshake: HandshakeClientConfig {
            version_min: 400,
            version_max: 400,
            public_key: vec![7; 32],
            caps: 0x3,
            caps_required: 0,
            codec_caps: vec![CodecCap::new(Codec::H264)],
            actor_host: "opsdesk-realtime".into(),
            expected_host_fp: None,
        },
        video: VideoConfig {
            req_id: 1,
            display: 0,
            codec_pref: vec![Codec::H264.id()],
            max_fps: fps as u16,
            max_kbps: kbps,
            ..VideoConfig::default()
        },
    }
}

fn arg_value(args: &[String], name: &str) -> Option<String> {
    args.windows(2)
        .find(|pair| pair[0] == name)
        .map(|pair| pair[1].clone())
}

fn arg_u16(args: &[String], name: &str, default: u16) -> Result<u16> {
    match arg_value(args, name) {
        Some(s) => Ok(s.parse().with_context(|| format!("{name}"))?),
        None => Ok(default),
    }
}

fn arg_u8(args: &[String], name: &str, default: u8) -> Result<u8> {
    match arg_value(args, name) {
        Some(s) => Ok(s.parse().with_context(|| format!("{name}"))?),
        None => Ok(default),
    }
}

fn arg_u32(args: &[String], name: &str, default: u32) -> Result<u32> {
    match arg_value(args, name) {
        Some(s) => Ok(s.parse().with_context(|| format!("{name}"))?),
        None => Ok(default),
    }
}

fn arg_u64(args: &[String], name: &str, default: u64) -> Result<u64> {
    match arg_value(args, name) {
        Some(s) => Ok(s.parse().with_context(|| format!("{name}"))?),
        None => Ok(default),
    }
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("host") => run_host(&args),
        Some("client") => run_client(&args),
        _ => bail!(
            "usage: opsdesk-realtime host|client [--bind ADDR] [--addr ADDR] [--cert FILE] [--key FILE] [--ca FILE] [--server-name NAME] [--ffmpeg FILE] [--seconds N] [--width W] [--height H] [--fps F] [--bitrate KBPS] [--encoder libx264|h264_mf|h264_amf] [--present memory|window] [--audio on|off] [--audio-play] [--audio-jitter-ms N] [--audio-drop-every N] [--av-sync]"
        ),
    }
}

fn run_host(args: &[String]) -> Result<()> {
    let bind = arg_value(args, "--bind")
        .unwrap_or_else(|| "0.0.0.0:9470".into())
        .parse()
        .context("--bind")?;
    let cert = arg_value(args, "--cert").unwrap_or_else(|| "certs/server.crt".into());
    let key = arg_value(args, "--key").unwrap_or_else(|| "certs/server.key".into());
    let ffmpeg = arg_value(args, "--ffmpeg").unwrap_or_else(|| DEFAULT_FFMPEG.into());
    let seconds = arg_u64(args, "--seconds", 10)?;
    let width = arg_u16(args, "--width", 1920)?;
    let height = arg_u16(args, "--height", 1080)?;
    let fps = arg_u8(args, "--fps", 60)?;
    let kbps = arg_u32(args, "--bitrate", 8_000)?;
    let encoder = arg_value(args, "--encoder").unwrap_or_else(|| "libx264".into());
    if encoder != "libx264" && encoder != "h264_mf" && encoder != "h264_amf" {
        bail!("--encoder must be libx264, h264_mf, or h264_amf, got {encoder}");
    }
    let audio_on = arg_value(args, "--audio").unwrap_or_else(|| "on".into()) != "off";

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let endpoint = runtime.block_on(async { server_endpoint_from_pem_on(bind, &cert, &key) })?;
    println!(
        "HOST_LISTEN {} cert={} key={} ffmpeg={}",
        endpoint.local_addr()?,
        cert,
        key,
        ffmpeg
    );

    runtime.block_on(async move {
        let incoming = endpoint
            .accept()
            .await
            .ok_or_else(|| anyhow!("endpoint closed"))?;
        let conn = incoming.await.context("accept QUIC connection")?;
        let handle = Handle::current();
        let worker = thread::spawn(move || {
            if let Err(e) = serve_conn(
                conn, handle, &ffmpeg, &encoder, seconds, width, height, fps, kbps, audio_on,
            ) {
                eprintln!("HOST_ERROR {e:#}");
            }
        });
        // 连接线程负责整个采集/发送周期；主线程等它结束再退出。
        worker.join().ok();
        Ok::<(), anyhow::Error>(())
    })
}

fn serve_conn(
    conn: quinn::Connection,
    handle: Handle,
    ffmpeg: &str,
    encoder: &str,
    seconds: u64,
    width: u16,
    height: u16,
    fps: u8,
    kbps: u32,
    audio_on: bool,
) -> Result<()> {
    let transport = QuicConnection::accept(conn, handle)?;
    let mut host = HostSession::accept(
        transport,
        &service_config(width, height, fps, kbps),
        &FakeVerifier,
    )
    .map_err(|e| anyhow!("HostSession::accept: {e:?}"))?;
    println!("HOST_READY session_id={}", host.session.session_id);
    let send_fps = (fps as u32).min(host.selected.max_fps as u32).max(1);

    let mut child = spawn_capture(ffmpeg, encoder, width, height, send_fps as u8, kbps)?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("ffmpeg stdout"))?;
    let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(8);
    let reader = thread::spawn(move || read_access_units(stdout, tx));

    // Encoder startup is slow for some hardware MFTs (AMD h264_mf can take
    // several seconds).  Keep the measured stream window free of that cost,
    // otherwise a 10 s run reports the startup ramp instead of steady state.
    let warm_start = Instant::now();
    let first_au = loop {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(au) => break au,
            Err(RecvTimeoutError::Timeout) => {
                if warm_start.elapsed() >= Duration::from_secs(15) {
                    bail!("capture produced no access unit within 15s");
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                bail!("capture exited before producing an access unit");
            }
        }
    };
    let warmup_ms = warm_start.elapsed().as_millis();
    println!(
        "HOST_WARMUP first_au_ms={warmup_ms} bytes={}",
        first_au.len()
    );

    let mut audio = if audio_on {
        let mut source = audio::AudioSource::spawn(ffmpeg, seconds + 3)?;
        source
            .wait_first(Duration::from_secs(5))
            .context("audio source warmup")?;
        println!("HOST_AUDIO_READY");
        Some(source)
    } else {
        None
    };
    let start = Instant::now();
    let deadline = start + Duration::from_secs(seconds);
    let _ = host.send_stream_hello(&StreamHello {
        channel: 2,
        display: 0,
        codec: Codec::H264.id(),
        profile: 2,
        chroma: chroma::I420,
        width,
        height,
        fps: send_fps as u8,
        kbps,
    });
    if audio_on {
        let _ = host.send_audio_fmt(&AudioFmt {
            codec: 1,
            rate: 48_000,
            channels: 2,
            frame_ms: 10,
        });
    }
    let mut frame_id = 0u32;
    let mut captured = 0u64;
    let mut bytes = 0u64;
    let mut key_frames = 0u64;
    let mut pending = Some(first_au);

    while Instant::now() < deadline {
        if let Some(source) = audio.as_mut() {
            for red in source.poll_reds()? {
                if let Some(primary) = red.packets.first() {
                    let _ = host.send_audio_frame(&AudioFrame {
                        header: AudioHeader {
                            seq: primary.seq,
                            pts_us: primary.pts_us,
                        },
                        data: red.encode(),
                    });
                }
            }
        }
        let au = match pending.take() {
            Some(au) => au,
            None => match rx.recv_timeout(Duration::from_millis(5)) {
                Ok(au) => au,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => break,
            },
        };
        captured += 1;
        let key = contains_nal_type(&au, 5) || contains_nal_type(&au, 7);
        frame_id = frame_id.saturating_add(1);
        let pts_us = start.elapsed().as_micros() as u64;
        if key {
            key_frames += 1;
        }
        bytes += au.len() as u64;
        if let Err(e) = host.send_video(frame_id, pts_us, key, &au) {
            eprintln!("HOST_SEND_ERROR frame={frame_id} {e:?}");
            break;
        }
    }
    let elapsed = start.elapsed();
    let _ = host.send_stream_end(&StreamEnd { reason: 0 });
    // 给 StreamEnd 一个小窗口落到 QUIC 流上，再关闭连接。
    thread::sleep(Duration::from_millis(100));
    let _ = host.io.close();
    // 接收端已退出；先释放 rx，避免 reader 卡在 sync_channel 的 send 上。
    drop(rx);
    let _ = child.kill();
    let _ = child.wait();
    let _ = reader.join();
    if let Some(source) = audio.take() {
        source.finish();
    }
    let secs = elapsed.as_secs_f64().max(0.001);
    println!(
        "HOST_STREAM encoder={} frames={} captured={} key_frames={} bytes={} elapsed_ms={} warmup_ms={} capture_fps={:.1} send_fps={:.1} max_fps={}",
        encoder,
        frame_id,
        captured,
        key_frames,
        bytes,
        elapsed.as_millis(),
        warmup_ms,
        captured as f64 / secs,
        frame_id as f64 / secs,
        send_fps,
    );
    Ok(())
}

fn spawn_capture(
    ffmpeg: &str,
    encoder: &str,
    width: u16,
    height: u16,
    fps: u8,
    kbps: u32,
) -> Result<Child> {
    let fps_s = fps.to_string();
    let bitrate = format!("{kbps}k");
    let maxrate = format!("{}k", kbps.saturating_mul(2));
    let bufsize = format!("{}k", kbps.saturating_mul(2));
    let mut cmd = Command::new(ffmpeg);
    cmd.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "gdigrab",
        "-framerate",
        &fps_s,
        "-i",
        "desktop",
    ]);
    match encoder {
        "h264_mf" => {
            let filter = format!("scale={width}:{height},format=nv12");
            cmd.args([
                "-vf",
                &filter,
                "-r",
                &fps_s,
                "-c:v",
                "h264_mf",
                "-hw_encoding",
                "1",
                "-scenario",
                "display_remoting",
                "-b:v",
                &bitrate,
                "-pix_fmt",
                "nv12",
            ]);
        }
        "h264_amf" => {
            let filter = format!("scale={width}:{height},format=nv12");
            cmd.args([
                "-vf",
                &filter,
                "-r",
                &fps_s,
                "-c:v",
                "h264_amf",
                "-usage",
                "ultralowlatency",
                "-quality",
                "speed",
                "-rc",
                "cbr",
                "-latency",
                "1",
                "-bf",
                "0",
                "-b:v",
                &bitrate,
                "-pix_fmt",
                "nv12",
            ]);
        }
        _ => {
            let scale = format!("scale={width}:{height}");
            let keyint = format!("aud=1:keyint={fps}:min-keyint={fps}:scenecut=0");
            cmd.args([
                "-vf",
                &scale,
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-tune",
                "zerolatency",
                "-x264-params",
                &keyint,
                "-b:v",
                &bitrate,
                "-maxrate",
                &maxrate,
                "-bufsize",
                &bufsize,
                "-pix_fmt",
                "yuv420p",
            ]);
        }
    }
    cmd.args(["-f", "h264", "pipe:1"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .with_context(|| format!("spawn ffmpeg capture: {ffmpeg}"))
}

fn read_access_units(mut stdout: std::process::ChildStdout, tx: mpsc::SyncSender<Vec<u8>>) {
    let mut buf = Vec::with_capacity(1 << 20);
    let mut chunk = [0u8; 64 << 10];
    loop {
        match stdout.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                while let Some(au) = take_access_unit(&mut buf) {
                    if tx.send(au).is_err() {
                        return;
                    }
                }
            }
            Err(_) => break,
        }
    }
    if !buf.is_empty() {
        let _ = tx.send(buf);
    }
}

fn take_access_unit(buf: &mut Vec<u8>) -> Option<Vec<u8>> {
    let first = find_aud(buf, 0)?;
    let second = find_aud(buf, first + 4)?;
    let au = buf[..second].to_vec();
    buf.drain(..second);
    Some(au)
}

fn find_aud(buf: &[u8], from: usize) -> Option<usize> {
    let mut i = from;
    while i + 4 <= buf.len() {
        if i + 5 <= buf.len() && buf[i..i + 4] == [0, 0, 0, 1] && buf[i + 4] & 0x1f == 9 {
            return Some(i);
        }
        if buf[i..i + 3] == [0, 0, 1] && buf[i + 3] & 0x1f == 9 {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn contains_nal_type(buf: &[u8], want: u8) -> bool {
    let mut i = 0;
    while i + 4 <= buf.len() {
        if i + 5 <= buf.len() && buf[i..i + 4] == [0, 0, 0, 1] {
            if buf[i + 4] & 0x1f == want {
                return true;
            }
            i += 1;
        } else if buf[i..i + 3] == [0, 0, 1] {
            if buf[i + 3] & 0x1f == want {
                return true;
            }
            i += 1;
        } else {
            i += 1;
        }
    }
    false
}

fn run_client(args: &[String]) -> Result<()> {
    let addr = arg_value(args, "--addr")
        .unwrap_or_else(|| "127.0.0.1:9470".into())
        .parse()
        .context("--addr")?;
    let ca = arg_value(args, "--ca").unwrap_or_else(|| "certs/ca.crt".into());
    let server_name = arg_value(args, "--server-name").unwrap_or_else(|| "opsdesk.test".into());
    let ffmpeg = arg_value(args, "--ffmpeg").unwrap_or_else(|| DEFAULT_FFMPEG.into());
    let seconds = arg_u64(args, "--seconds", 30)?;
    let width = arg_u16(args, "--width", 1920)?;
    let height = arg_u16(args, "--height", 1080)?;
    let fps = arg_u8(args, "--fps", 60)?;
    let kbps = arg_u32(args, "--bitrate", 8_000)?;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let endpoint = runtime.block_on(async { client_endpoint_with_ca(&ca) })?;
    let conn = runtime.block_on(async {
        endpoint
            .connect(addr, &server_name)?
            .await
            .context("connect QUIC")
    })?;
    println!("CLIENT_QUIC remote={addr} server_name={server_name}");
    let transport = QuicConnection::open(conn, runtime.handle().clone())?;
    let mut session = ClientSession::connect(
        transport,
        &client_config(width, height, fps, kbps),
        &FakeSigner,
    )
    .map_err(|e| anyhow!("ClientSession::connect: {e:?}"))?;
    println!(
        "CLIENT_READY codec={} {}x{} max_fps={}",
        session.ready.codec, session.ready.width, session.ready.height, session.ready.max_fps
    );
    if session.ready.codec == Codec::Raw.id() {
        println!("CLIENT_HUD RAW 兜底");
    }

    let audio_on = arg_value(args, "--audio").unwrap_or_else(|| "on".into()) != "off";
    let audio_play = args.iter().any(|a| a == "--audio-play");
    let audio_jitter_ms = arg_value(args, "--audio-jitter-ms")
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(0);
    let audio_drop_every = arg_value(args, "--audio-drop-every")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    let av_sync = args.iter().any(|a| a == "--av-sync");
    let audio_engine = if audio_on {
        match audio::AudioEngine::spawn_with_jitter(&ffmpeg, audio_play, audio_jitter_ms) {
            Ok(engine) => {
                println!("CLIENT_AUDIO_READY play={audio_play} jitter_ms={audio_jitter_ms}");
                Some(engine)
            }
            Err(e) => {
                eprintln!("CLIENT_AUDIO_DISABLED {e:#}");
                None
            }
        }
    } else {
        None
    };
    let present_mode = arg_value(args, "--present").unwrap_or_else(|| "memory".into());
    let presenter = match present_mode.as_str() {
        "memory" => None,
        "window" => Some(present::Presenter::spawn(width, height)?),
        other => bail!("--present must be memory or window, got {other}"),
    };
    let mut decoder = Decoder::spawn(&ffmpeg, width, height, presenter)?;
    let start = Instant::now();
    let deadline = start + Duration::from_secs(seconds);
    let mut rx_frames = 0u64;
    let mut rx_bytes = 0u64;
    let mut decode_ms_sum = 0u128;
    let mut first_frame_ms = None;
    let mut first_video_pts = None;
    let mut first_video_at = None;
    let mut first_audio_pts = None;
    let mut first_audio_at = None;
    let mut audio_seen = 0u64;
    let mut audio_injected_loss = 0u64;
    let mut pending_video: Vec<(Vec<u8>, u64)> = Vec::new();

    while Instant::now() < deadline {
        match session.recv() {
            Ok(PlaneEvent::Frame(frame)) => {
                if frame.channel == opsdesk_proto::CH_AUDIO
                    && frame.type_id == type_id::audio::AUDIO_FRAME
                {
                    audio_seen += 1;
                    if audio_drop_every > 0 && audio_seen % audio_drop_every == 0 {
                        audio_injected_loss += 1;
                        continue;
                    }
                    if let Some(engine) = audio_engine.as_ref() {
                        let af = AudioFrame::decode(&frame.payload)
                            .map_err(|e| anyhow!("AudioFrame::decode: {e:?}"))?;
                        if first_audio_pts.is_none() {
                            first_audio_pts = Some(af.header.pts_us);
                            first_audio_at = Some(Instant::now());
                            if av_sync {
                                for (payload, pts) in pending_video.drain(..) {
                                    if first_frame_ms.is_none() {
                                        first_frame_ms = Some(start.elapsed().as_millis() as u64);
                                        first_video_pts = Some(pts);
                                        first_video_at = Some(Instant::now());
                                    }
                                    decoder.write(&payload)?;
                                    rx_frames += 1;
                                    rx_bytes += payload.len() as u64;
                                }
                            }
                        }
                        let red = AudioRed::decode(&af.data).unwrap_or_else(|_| {
                            AudioRed::new(vec![AudioPacket {
                                seq: af.header.seq,
                                pts_us: af.header.pts_us,
                                data: af.data.clone(),
                            }])
                            .expect("single audio packet")
                        });
                        engine.push(red)?;
                    }
                    continue;
                }
                if frame.channel == 2 && frame.type_id == type_id::video::STREAM_END {
                    break;
                }
                if frame.channel != 2 || frame.type_id != type_id::video::VIDEO_FRAME {
                    continue;
                }
                let header = MediaHeader::decode(&frame.payload)
                    .map_err(|e| anyhow!("MediaHeader::decode: {e:?}"))?;
                let payload = &frame.payload[header.hdr_len()..];
                if payload.is_empty() {
                    continue;
                }
                if av_sync && first_audio_pts.is_none() {
                    pending_video.push((payload.to_vec(), header.pts_us));
                    continue;
                }
                if first_frame_ms.is_none() {
                    first_frame_ms = Some(start.elapsed().as_millis() as u64);
                    first_video_pts = Some(header.pts_us);
                    first_video_at = Some(Instant::now());
                }
                let t = Instant::now();
                if let Err(e) = decoder.write(payload) {
                    eprintln!("CLIENT_DECODER_WRITE_ERROR {e}");
                    break;
                }
                decode_ms_sum += t.elapsed().as_millis();
                rx_frames += 1;
                rx_bytes += payload.len() as u64;
            }
            Ok(_) => {}
            Err(e) => {
                eprintln!("CLIENT_RECV_END {e:?}");
                break;
            }
        }
    }
    let elapsed = start.elapsed();
    let audio_stats = match audio_engine {
        Some(engine) => Some(engine.finish()?),
        None => None,
    };
    let decoded = decoder.finish()?;
    let secs = elapsed.as_secs_f64().max(0.001);
    println!(
        "CLIENT_STREAM rx_frames={} rx_bytes={} decoded_frames={} decoded_bytes={} first_frame_ms={} elapsed_ms={} rx_fps={:.1} decode_fps={:.1} write_avg_ms={:.3}",
        rx_frames,
        rx_bytes,
        decoded.frames,
        decoded.bytes,
        first_frame_ms.unwrap_or(0),
        elapsed.as_millis(),
        rx_frames as f64 / secs,
        decoded.frames as f64 / secs,
        if rx_frames == 0 { 0.0 } else { decode_ms_sum as f64 / rx_frames as f64 },
    );
    match decoded.present {
        Some(p) => println!(
            "CLIENT_PRESENT frames={} sink=win32-window dropped={} first_present_ms={} present_ms={} present_fps={:.1}",
            p.frames,
            p.dropped,
            p.first_present_ms,
            p.elapsed_ms,
            p.frames as f64 / (p.elapsed_ms.max(1) as f64 / 1000.0),
        ),
        None => println!("CLIENT_PRESENT frames={} sink=memory-bgra", decoded.frames),
    }
    if let (Some(vp), Some(va), Some(ap), Some(aa)) = (
        first_video_pts,
        first_video_at,
        first_audio_pts,
        first_audio_at,
    ) {
        let v_off = va.duration_since(start).as_micros() as i64 - vp as i64;
        let a_off = aa.duration_since(start).as_micros() as i64 - ap as i64;
        println!(
            "CLIENT_AV av_drift_ms={:.1} first_video_pts_ms={:.1} first_audio_pts_ms={:.1}",
            (a_off - v_off) as f64 / 1000.0,
            vp as f64 / 1000.0,
            ap as f64 / 1000.0,
        );
    }
    if let Some(a) = audio_stats {
        println!(
            "CLIENT_AUDIO packets={} played={} dropped={} recovered={} decoded_bytes={} target_ms={} max_jitter_ms={} p95_latency_ms={}",
            a.packets,
            a.played,
            a.dropped,
            a.recovered,
            a.decoded_bytes,
            a.target_ms,
            a.max_jitter_ms,
            a.p95_latency_ms,
        );
        println!("CLIENT_AUDIO_LOSS injected={audio_injected_loss} seen={audio_seen}");
    }
    Ok(())
}

struct Decoder {
    child: Child,
    stdin: Option<std::process::ChildStdin>,
    reader: Option<thread::JoinHandle<DecodeRun>>,
}

struct DecodeRun {
    frames: u64,
    bytes: u64,
    present: Option<present::PresentReport>,
}

impl Decoder {
    fn spawn(
        ffmpeg: &str,
        width: u16,
        height: u16,
        presenter: Option<present::Presenter>,
    ) -> Result<Self> {
        let size = format!("{width}x{height}");
        let mut child = Command::new(ffmpeg)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-flags",
                "low_delay",
                "-f",
                "h264",
                "-i",
                "pipe:0",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "bgra",
                "-video_size",
                &size,
                "pipe:1",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .with_context(|| format!("spawn ffmpeg decoder: {ffmpeg}"))?;
        let stdin = child.stdin.take().ok_or_else(|| anyhow!("decoder stdin"))?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow!("decoder stdout"))?;
        let frame_size = width as usize * height as usize * 4;
        let reader = thread::spawn(move || {
            let presenter = presenter;
            let mut frames = 0u64;
            let mut bytes = 0u64;
            let mut buf = vec![0u8; frame_size];
            loop {
                match stdout.read_exact(&mut buf) {
                    Ok(()) => {
                        frames += 1;
                        bytes += frame_size as u64;
                        if let Some(p) = presenter.as_ref() {
                            p.submit(Arc::new(buf.clone()));
                        }
                    }
                    Err(_) => break,
                }
            }
            let present = presenter.and_then(|p| match p.finish() {
                Ok(report) => Some(report),
                Err(e) => {
                    eprintln!("CLIENT_PRESENT_ERROR {e:#}");
                    None
                }
            });
            DecodeRun {
                frames,
                bytes,
                present,
            }
        });
        Ok(Self {
            child,
            stdin: Some(stdin),
            reader: Some(reader),
        })
    }

    fn write(&mut self, data: &[u8]) -> io::Result<()> {
        self.stdin
            .as_mut()
            .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "decoder stdin closed"))?
            .write_all(data)
    }

    fn finish(mut self) -> Result<DecodeRun> {
        drop(self.stdin.take());
        let run = if let Some(reader) = self.reader.take() {
            reader
                .join()
                .map_err(|_| anyhow!("decoder reader panicked"))?
        } else {
            DecodeRun {
                frames: 0,
                bytes: 0,
                present: None,
            }
        };
        let _ = self.child.wait();
        Ok(run)
    }
}

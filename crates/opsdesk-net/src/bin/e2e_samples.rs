//! 逐帧 1080p60：SinkWriter MP4 → stsz 拆 sample → 每 sample 一个 36B 头 →
//! quinn → 客户端重组 MP4 → SourceReader 解码。
//!
//! `e2e_samples --role server` / `e2e_samples --role client`

use std::time::{Instant, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, Context, Result};
use opsdesk_net::{
    client_endpoint_with_ca, client_handshake, read_msg, server_endpoint_from_pem_on,
    server_handshake, write_msg,
};
use opsdesk_proto::{Codec, MediaHeader};
use serde_json::json;

const FRAMES: u32 = 120;
const ADDR: &str = "127.0.0.1:4455";

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn p95(mut v: Vec<u64>) -> u64 {
    if v.is_empty() {
        return 0;
    }
    v.sort_unstable();
    v[(v.len() * 95 / 100).min(v.len() - 1)]
}

async fn run_server(pace: bool, source: Option<String>, pace_fps: u32, codec: Codec) -> Result<()> {
    let (path, encode_ms, encode_fps, mp4_bytes) = match source {
        Some(p) => {
            let bytes = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
            (p, 0u128, 0.0f64, bytes)
        }
        None => {
            let e = opsdesk_media::encode_h264_mp4("target/e2e_samples_source.mp4", FRAMES)
                .map_err(|e| anyhow!("{e}"))?;
            (
                "target/e2e_samples_source.mp4".to_owned(),
                e.ms,
                e.fps,
                e.bytes,
            )
        }
    };
    let split = opsdesk_media::split_mp4(&path).map_err(|e| anyhow!("{e}"))?;
    println!(
        "SAMPLES_ENCODE {}",
        json!({
            "source": path,
            "pace_fps": pace_fps,
            "codec": format!("{codec:?}"),
            "mp4_bytes": mp4_bytes,
            "encode_ms": encode_ms,
            "encode_fps": encode_fps,
            "samples": split.samples.len(),
            "prefix_len": split.prefix.len(),
            "moov_len": split.moov.len(),
        })
    );

    let endpoint =
        server_endpoint_from_pem_on(ADDR.parse()?, "certs/server.crt", "certs/server.key")?;
    let incoming = endpoint.accept().await.ok_or_else(|| anyhow!("closed"))?;
    let conn = incoming.await.context("accept")?;
    server_handshake(&conn).await?;
    let mut video = conn.open_uni().await.context("open video")?;

    let meta_json = serde_json::to_vec(&json!({
        "count": split.samples.len(),
        "prefix_len": split.prefix.len(),
        "moov_len": split.moov.len(),
        "encode_ms": encode_ms,
        "encode_fps": encode_fps,
    }))?;
    let mut meta = Vec::new();
    meta.extend_from_slice(&(meta_json.len() as u32).to_be_bytes());
    meta.extend_from_slice(&meta_json);
    meta.extend_from_slice(&split.prefix);
    meta.extend_from_slice(&split.moov);

    let mut h = MediaHeader::new(Codec::H264, 0, 0);
    h.set_key(true);
    let mut first = h.encode().map_err(|e| anyhow!("{e:?}"))?;
    first.extend_from_slice(&meta);
    write_msg(&mut video, &first).await?;

    let mut pacer = opsdesk_net::pacer::Pacer::new(pace_fps);
    for (i, sample) in split.samples.iter().enumerate() {
        if pace {
            let wait = pacer.wait(Instant::now());
            if !wait.is_zero() {
                tokio::time::sleep(wait).await;
            }
        }
        let mut h = MediaHeader::new(codec, i as u32 + 1, i as u64 * 16_667);
        h.capture_ms = now_ms() as u32;
        h.set_key(i == 0);
        let mut frame = h.encode().map_err(|e| anyhow!("{e:?}"))?;
        frame.extend_from_slice(sample);
        write_msg(&mut video, &frame).await?;
        if pace {
            pacer.done(Instant::now());
        }
    }
    let _ = video.finish();
    println!("SAMPLES_SERVER sent={}", split.samples.len());
    conn.close(0u32.into(), b"done");
    endpoint.wait_idle().await;
    Ok(())
}

async fn run_client() -> Result<()> {
    let endpoint = client_endpoint_with_ca("certs/ca.crt")?;
    let conn = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        endpoint.connect(ADDR.parse()?, "opsdesk.test")?,
    )
    .await
    .context("connect timeout")??;
    client_handshake(&conn).await?;

    let mut video = conn.accept_uni().await.context("accept video")?;
    let first = read_msg(&mut video).await.context("read meta")?;
    let h = MediaHeader::decode(&first).map_err(|e| anyhow!("{e:?}"))?;
    let payload = &first[h.hdr_len()..];
    if payload.len() < 4 {
        return Err(anyhow!("short meta"));
    }
    let json_len = u32::from_be_bytes(payload[..4].try_into()?) as usize;
    let meta: serde_json::Value = serde_json::from_slice(&payload[4..4 + json_len])?;
    let count = meta["count"].as_u64().unwrap_or(0) as usize;
    let prefix_len = meta["prefix_len"].as_u64().unwrap_or(0) as usize;
    let moov_len = meta["moov_len"].as_u64().unwrap_or(0) as usize;
    let encode_ms = meta["encode_ms"].as_u64().unwrap_or(0) as u128;
    let encode_fps = meta["encode_fps"].as_f64().unwrap_or(0.0);

    let mut off = 4 + json_len;
    let prefix = payload[off..off + prefix_len].to_vec();
    off += prefix_len;
    let moov = payload[off..off + moov_len].to_vec();

    let transfer_start = Instant::now();
    let mut samples = Vec::with_capacity(count);
    let mut latencies = Vec::with_capacity(count);
    for _ in 0..count {
        let frame = read_msg(&mut video).await.context("read sample")?;
        let h = MediaHeader::decode(&frame).map_err(|e| anyhow!("{e:?}"))?;
        if h.capture_ms != 0 {
            latencies.push((now_ms() as u32).wrapping_sub(h.capture_ms) as u64);
        }
        samples.push(frame[h.hdr_len()..].to_vec());
    }
    let transfer_ms = transfer_start.elapsed().as_millis();

    let split = opsdesk_media::Mp4Split {
        prefix,
        moov,
        samples,
    };
    opsdesk_media::rebuild_mp4(&split, "target/e2e_samples_recv.mp4")
        .map_err(|e| anyhow!("{e}"))?;
    let decode = opsdesk_media::decode_h264_mp4("target/e2e_samples_recv.mp4")
        .map_err(|e| anyhow!("{e}"))?;
    let total_ms = encode_ms + transfer_ms + decode.ms;
    let effective_fps = decode.frames as f64 * 1000.0 / total_ms.max(1) as f64;
    let stream_fps = split.samples.len() as f64 * 1000.0 / transfer_ms.max(1) as f64;

    println!(
        "SAMPLES_CLIENT {}",
        json!({
            "samples": split.samples.len(),
            "decode_frames": decode.frames,
            "encode_ms": encode_ms,
            "encode_fps": encode_fps,
            "transfer_ms": transfer_ms,
            "transport_p95_ms": p95(latencies),
            "decode_ms": decode.ms,
            "decode_fps": decode.fps,
            "total_ms": total_ms,
            "effective_fps": effective_fps,
            "stream_fps": stream_fps,
        })
    );
    conn.close(0u32.into(), b"bye");
    endpoint.wait_idle().await;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let role = args.get(2).cloned().unwrap_or_else(|| "server".into());
    let pace = args.iter().any(|a| a == "--pace");
    let source = args
        .iter()
        .position(|a| a == "--source")
        .and_then(|i| args.get(i + 1).cloned());
    let pace_fps = args
        .iter()
        .position(|a| a == "--pace-fps")
        .and_then(|i| args.get(i + 1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(60u32);
    let codec = if args.iter().any(|a| a == "av1") {
        Codec::Av1
    } else {
        Codec::H264
    };
    match role.as_str() {
        "server" => run_server(pace, source, pace_fps, codec).await,
        "client" => run_client().await,
        other => Err(anyhow!("unknown role {other}")),
    }
}

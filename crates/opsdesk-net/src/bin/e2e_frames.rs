//! 逐帧 1080p60：直连 encoder 的每个 access unit 一个 36B 头 → quinn →
//! 客户端 mux 成 MP4 → SourceReader 解码。
//!
//! `e2e_frames --role server` / `e2e_frames --role client`

use std::time::Instant;

use anyhow::{anyhow, Context, Result};
use opsdesk_net::{
    client_endpoint_with_ca, client_handshake, read_msg, server_endpoint_from_pem_on,
    server_handshake, write_msg,
};
use opsdesk_proto::{Codec, MediaHeader};
use serde_json::json;

const FRAMES: u32 = 120;
const ADDR: &str = "127.0.0.1:4444";

async fn run_server() -> Result<()> {
    let start = Instant::now();
    let samples = tokio::task::spawn_blocking(|| opsdesk_media::encode_h264_samples(FRAMES))
        .await
        .context("encode join")?
        .map_err(|e| anyhow!("{e}"))?;
    let encode_ms = start.elapsed().as_millis();
    println!(
        "FRAMES_ENCODE {}",
        json!({
            "samples": samples.len(),
            "encode_ms": encode_ms,
            "bytes": samples.iter().map(|s| s.data.len()).sum::<usize>(),
        })
    );

    let endpoint =
        server_endpoint_from_pem_on(ADDR.parse()?, "certs/server.crt", "certs/server.key")?;
    let incoming = endpoint.accept().await.ok_or_else(|| anyhow!("closed"))?;
    let conn = incoming.await.context("accept")?;
    server_handshake(&conn).await?;
    let mut video = conn.open_uni().await.context("open video")?;

    let meta = serde_json::to_vec(&json!({
        "count": samples.len(),
        "encode_ms": encode_ms,
        "frames": FRAMES,
    }))?;
    let mut h = MediaHeader::new(Codec::H264, 0, 0);
    h.set_key(true);
    let mut first = h.encode().map_err(|e| anyhow!("{e:?}"))?;
    first.extend_from_slice(&meta);
    write_msg(&mut video, &first).await?;

    for (i, s) in samples.iter().enumerate() {
        let mut h = MediaHeader::new(Codec::H264, i as u32 + 1, s.pts_us);
        h.set_key(s.key);
        let mut frame = h.encode().map_err(|e| anyhow!("{e:?}"))?;
        frame.extend_from_slice(&s.data);
        write_msg(&mut video, &frame).await?;
    }
    let _ = video.finish();
    println!("FRAMES_SERVER sent={}", samples.len());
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
    let meta: serde_json::Value = serde_json::from_slice(&first[h.hdr_len()..])?;
    let count = meta["count"].as_u64().unwrap_or(0) as usize;
    let encode_ms = meta["encode_ms"].as_u64().unwrap_or(0) as u128;

    let transfer_start = Instant::now();
    let mut samples = Vec::with_capacity(count);
    for _ in 0..count {
        let frame = read_msg(&mut video).await.context("read sample")?;
        let h = MediaHeader::decode(&frame).map_err(|e| anyhow!("{e:?}"))?;
        samples.push(opsdesk_media::EncodedSample {
            data: frame[h.hdr_len()..].to_vec(),
            pts_us: h.pts_us,
            key: h.key(),
        });
    }
    let transfer_ms = transfer_start.elapsed().as_millis();

    let mux_start = Instant::now();
    let mux = opsdesk_media::mux_h264_samples(&samples, "target/e2e_frames.mp4")
        .map_err(|e| anyhow!("{e}"))?;
    let mux_ms = mux_start.elapsed().as_millis();
    let decode =
        opsdesk_media::decode_h264_mp4("target/e2e_frames.mp4").map_err(|e| anyhow!("{e}"))?;
    let total_ms = encode_ms + transfer_ms + mux_ms + decode.ms;
    let effective_fps = samples.len() as f64 * 1000.0 / total_ms.max(1) as f64;

    println!(
        "FRAMES_CLIENT {}",
        json!({
            "samples": samples.len(),
            "mp4_bytes": mux.bytes,
            "encode_ms": encode_ms,
            "transfer_ms": transfer_ms,
            "mux_ms": mux_ms,
            "decode_ms": decode.ms,
            "decode_frames": decode.frames,
            "total_ms": total_ms,
            "effective_fps": effective_fps,
        })
    );
    conn.close(0u32.into(), b"bye");
    endpoint.wait_idle().await;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let role = std::env::args().nth(2).unwrap_or_else(|| "server".into());
    match role.as_str() {
        "server" => run_server().await,
        "client" => run_client().await,
        other => Err(anyhow!("unknown role {other}")),
    }
}

//! Clip-level 端到端 1080p60：
//! SinkWriter 编码 MP4 → 36B MediaHeader 分块 → quinn → 客户端重组 → SourceReader 解码。
//!
//! 用法：
//! `e2e_clip --role server`（先编码再监听 127.0.0.1:4443）
//! `e2e_clip --role client`（连接、重组、解码）

use std::time::Instant;

use anyhow::{anyhow, Context, Result};
use opsdesk_net::{
    client_endpoint_with_ca, client_handshake, read_msg, server_endpoint_from_pem_on,
    server_handshake, write_msg,
};
use opsdesk_proto::{Codec, MediaHeader};
use serde_json::json;

const FRAMES: u32 = 120;
const CHUNK: usize = 100 * 1024;
const ADDR: &str = "127.0.0.1:4443";

async fn run_server() -> Result<()> {
    let encode = opsdesk_media::encode_h264_mp4("target/e2e_source.mp4", FRAMES)
        .map_err(|e| anyhow!("{e}"))?;
    let bytes = std::fs::read("target/e2e_source.mp4")?;
    println!(
        "E2E_ENCODE {}",
        json!({
            "frames": encode.frames,
            "ms": encode.ms,
            "bytes": encode.bytes,
            "fps": encode.fps,
        })
    );

    let endpoint =
        server_endpoint_from_pem_on(ADDR.parse()?, "certs/server.crt", "certs/server.key")?;
    let incoming = endpoint.accept().await.ok_or_else(|| anyhow!("closed"))?;
    let conn = incoming.await.context("accept")?;
    server_handshake(&conn).await?;
    let mut video = conn.open_uni().await.context("open video")?;

    let meta = serde_json::to_vec(&json!({
        "size": bytes.len(),
        "encode_ms": encode.ms,
        "encode_fps": encode.fps,
        "frames": FRAMES,
    }))?;
    let mut h = MediaHeader::new(Codec::H264, 0, 0);
    h.set_key(true);
    let mut first = h.encode().map_err(|e| anyhow!("{e:?}"))?;
    first.extend_from_slice(&meta);
    write_msg(&mut video, &first).await?;

    for (i, chunk) in bytes.chunks(CHUNK).enumerate() {
        let mut h = MediaHeader::new(Codec::H264, i as u32 + 1, (i as u64 + 1) * 16_667);
        h.set_key(i == 0);
        let mut frame = h.encode().map_err(|e| anyhow!("{e:?}"))?;
        frame.extend_from_slice(chunk);
        write_msg(&mut video, &frame).await?;
    }
    let _ = video.finish();
    println!("E2E_SERVER chunks_done");
    conn.close(0u32.into(), b"e2e-done");
    endpoint.wait_idle().await;
    Ok(())
}

async fn run_client() -> Result<()> {
    let endpoint = client_endpoint_with_ca("certs/ca.crt")?;
    let connect_start = Instant::now();
    let conn = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        endpoint.connect(ADDR.parse()?, "opsdesk.test")?,
    )
    .await
    .context("connect timeout")??;
    let connect_ms = connect_start.elapsed().as_millis();
    client_handshake(&conn).await?;

    let mut video = conn.accept_uni().await.context("accept video")?;
    let first = read_msg(&mut video).await.context("read meta")?;
    let h = MediaHeader::decode(&first).map_err(|e| anyhow!("{e:?}"))?;
    let meta: serde_json::Value = serde_json::from_slice(&first[h.hdr_len()..])?;
    let size = meta["size"].as_u64().unwrap_or(0) as usize;
    let encode_ms = meta["encode_ms"].as_u64().unwrap_or(0) as u128;
    let encode_fps = meta["encode_fps"].as_f64().unwrap_or(0.0);

    let transfer_start = Instant::now();
    let mut data = Vec::with_capacity(size);
    while data.len() < size {
        let frame = read_msg(&mut video).await.context("read chunk")?;
        let h = MediaHeader::decode(&frame).map_err(|e| anyhow!("{e:?}"))?;
        data.extend_from_slice(&frame[h.hdr_len()..]);
    }
    let transfer_ms = transfer_start.elapsed().as_millis();

    std::fs::write("target/e2e_recv.mp4", &data)?;
    let decode =
        opsdesk_media::decode_h264_mp4("target/e2e_recv.mp4").map_err(|e| anyhow!("{e}"))?;
    let total_ms = encode_ms + transfer_ms + decode.ms;
    let effective_fps = FRAMES as f64 * 1000.0 / total_ms.max(1) as f64;

    println!(
        "E2E_CLIENT {}",
        json!({
            "connect_ms": connect_ms,
            "encode_ms": encode_ms,
            "encode_fps": encode_fps,
            "transfer_ms": transfer_ms,
            "decode_ms": decode.ms,
            "decode_fps": decode.fps,
            "frames": decode.frames,
            "total_ms": total_ms,
            "effective_fps": effective_fps,
            "bytes": data.len(),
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

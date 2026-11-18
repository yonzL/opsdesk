//! VPS 服务端：握手 + 四平面（input/feedback/video）+ file 吞吐。
//!
//! `m2_server --full --listen 0.0.0.0:4433 --cert ... --key ...`

use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use opsdesk_net::{read_msg, server_endpoint_from_pem_on, server_handshake, write_msg};
use opsdesk_proto::{Codec, FrameAck, MediaHeader};
use serde_json::json;

const INPUT_BATCHES: usize = 1000;
const VIDEO_FRAMES: u32 = 120;
const VIDEO_PAYLOAD: usize = 100 * 1024;

async fn full_flow(conn: &quinn::Connection) -> Result<()> {
    server_handshake(conn).await?;

    let mut input = conn.accept_uni().await.context("accept input")?;
    for _ in 0..INPUT_BATCHES {
        let _ = read_msg(&mut input).await.context("read input")?;
    }
    let mut feedback = conn.accept_uni().await.context("accept feedback")?;
    let ack_bytes = read_msg(&mut feedback).await.context("read feedback")?;
    let ack: FrameAck = serde_json::from_slice(&ack_bytes)?;

    let mut video = conn.open_uni().await.context("open video")?;
    let payload = vec![0xAB; VIDEO_PAYLOAD];
    let video_start = Instant::now();
    for i in 0..VIDEO_FRAMES {
        let mut h = MediaHeader::new(Codec::H264, i, 1_000_000 + i as u64 * 16_667);
        h.set_key(i == 0);
        let mut frame = h.encode().map_err(|e| anyhow!("{e:?}"))?;
        frame.extend_from_slice(&payload);
        write_msg(&mut video, &frame).await?;
    }
    let _ = video.finish();
    let video_ms = video_start.elapsed().as_millis().max(1);

    let mut file = conn.accept_uni().await.context("accept file")?;
    let file_start = Instant::now();
    let mut file_bytes = 0usize;
    loop {
        let chunk = read_msg(&mut file).await.context("read file")?;
        if chunk.is_empty() {
            break;
        }
        file_bytes += chunk.len();
    }
    let file_ms = file_start.elapsed().as_millis().max(1);

    println!(
        "{}",
        json!({
            "role": "server",
            "input_batches": INPUT_BATCHES,
            "ack_frame_id": ack.ack_frame_id,
            "video_frames": VIDEO_FRAMES,
            "video_ms": video_ms,
            "video_mbps": (VIDEO_FRAMES as f64 * (VIDEO_PAYLOAD as f64 + 36.0) * 8.0 / 1_000_000.0) / (video_ms as f64 / 1000.0),
            "file_bytes": file_bytes,
            "file_ms": file_ms,
            "file_mbps": (file_bytes as f64 * 8.0 / 1_000_000.0) / (file_ms as f64 / 1000.0),
        })
    );
    conn.close(0u32.into(), b"flow-done");
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let mut listen = "0.0.0.0:4433".parse()?;
    let mut cert = "/opt/opsdesk/certs/server.crt".to_owned();
    let mut key = "/opt/opsdesk/certs/server.key".to_owned();
    let mut full = false;
    let args: Vec<String> = std::env::args().collect();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--listen" => {
                listen = args[i + 1].parse()?;
                i += 2;
            }
            "--cert" => {
                cert = args[i + 1].clone();
                i += 2;
            }
            "--key" => {
                key = args[i + 1].clone();
                i += 2;
            }
            "--full" => {
                full = true;
                i += 1;
            }
            other => return Err(anyhow!("unknown arg {other}")),
        }
    }

    let endpoint = server_endpoint_from_pem_on(listen, &cert, &key)?;
    println!("M2_SERVER listening on {}", endpoint.local_addr()?);

    let incoming = endpoint
        .accept()
        .await
        .ok_or_else(|| anyhow!("endpoint closed"))?;
    let conn = incoming.await.context("accept connection")?;
    println!("M2_SERVER peer {}", conn.remote_address());
    if full {
        full_flow(&conn).await?;
    } else {
        let welcome = server_handshake(&conn).await?;
        println!("M2_SERVER handshake ok type={}", welcome.type_name());
        tokio::time::sleep(Duration::from_millis(500)).await;
        conn.close(0u32.into(), b"bye");
    }
    endpoint.wait_idle().await;
    Ok(())
}

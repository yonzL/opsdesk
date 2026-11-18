//! VPS 客户端：握手 + 四平面 + 视频/文件吞吐。
//!
//! `m2_client --full --server 192.129.220.76:4433 --name opsdesk.test --ca certs/ca.crt --file-mb 16`

use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use opsdesk_net::{client_endpoint_with_ca, client_handshake, read_msg, write_msg};
use opsdesk_proto::{FrameAck, InputBatch, InputEvent, MediaHeader};
use serde_json::json;

const INPUT_BATCHES: usize = 1000;
const VIDEO_FRAMES: u32 = 120;

#[tokio::main]
async fn main() -> Result<()> {
    let mut server = "192.129.220.76:4433".to_owned();
    let mut name = "opsdesk.test".to_owned();
    let mut ca = "certs/ca.crt".to_owned();
    let mut full = false;
    let mut file_mb = 16usize;
    let args: Vec<String> = std::env::args().collect();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--server" => {
                server = args[i + 1].clone();
                i += 2;
            }
            "--name" => {
                name = args[i + 1].clone();
                i += 2;
            }
            "--ca" => {
                ca = args[i + 1].clone();
                i += 2;
            }
            "--file-mb" => {
                file_mb = args[i + 1].parse()?;
                i += 2;
            }
            "--full" => {
                full = true;
                i += 1;
            }
            other => return Err(anyhow::anyhow!("unknown arg {other}")),
        }
    }

    let endpoint = client_endpoint_with_ca(&ca)?;
    let addr = server.parse()?;
    let start = Instant::now();
    let conn = tokio::time::timeout(Duration::from_secs(8), endpoint.connect(addr, &name)?)
        .await
        .context("connect timeout")??;
    let connect_ms = start.elapsed().as_millis();

    let hs = Instant::now();
    let welcome = client_handshake(&conn).await?;
    let handshake_ms = hs.elapsed().as_millis();
    println!(
        "M2_CLIENT connect_ms={connect_ms} handshake_ms={handshake_ms} welcome={} full={full}",
        welcome.type_name()
    );

    if !full {
        conn.close(0u32.into(), b"bye");
        endpoint.wait_idle().await;
        return Ok(());
    }

    // input plane
    let input_start = Instant::now();
    let mut input = conn.open_uni().await.context("open input")?;
    for i in 0..INPUT_BATCHES {
        let batch = InputBatch {
            seq: i as u32,
            ts_us: 1_000_000 + i as u64 * 1000,
            monitor: 0,
            events: vec![InputEvent::Move { x: 100, y: 200 }],
        };
        let bytes = batch.encode().map_err(|e| anyhow::anyhow!("{e:?}"))?;
        write_msg(&mut input, &bytes).await?;
        tokio::time::sleep(Duration::from_micros(1000)).await;
    }
    let _ = input.finish();
    let input_ms = input_start.elapsed().as_millis().max(1);

    // feedback plane
    let mut feedback = conn.open_uni().await.context("open feedback")?;
    let ack = FrameAck {
        ack_frame_id: VIDEO_FRAMES - 1,
        recv_ts_us: 0,
        decode_done_us: 0,
        queue_depth: 0,
        dropped: 0,
    };
    write_msg(&mut feedback, &serde_json::to_vec(&ack)?).await?;
    let _ = feedback.finish();

    // video plane
    let mut video = conn.accept_uni().await.context("accept video")?;
    let video_start = Instant::now();
    for i in 0..VIDEO_FRAMES {
        let frame = read_msg(&mut video).await.context("read video")?;
        let header = MediaHeader::decode(&frame).map_err(|e| anyhow::anyhow!("{e:?}"))?;
        if header.frame_id != i {
            return Err(anyhow::anyhow!("frame id {} != {i}", header.frame_id));
        }
    }
    let video_ms = video_start.elapsed().as_millis().max(1);

    // file plane
    let mut file = conn.open_uni().await.context("open file")?;
    let chunk = vec![0xCD; 1024 * 1024];
    let file_start = Instant::now();
    for _ in 0..file_mb {
        write_msg(&mut file, &chunk).await?;
    }
    write_msg(&mut file, &[]).await?;
    let _ = file.finish();
    let _ = tokio::time::timeout(Duration::from_secs(30), conn.closed()).await;
    let file_ms = file_start.elapsed().as_millis().max(1);

    println!(
        "{}",
        json!({
            "role": "client",
            "connect_ms": connect_ms,
            "handshake_ms": handshake_ms,
            "input_batches": INPUT_BATCHES,
            "input_ms": input_ms,
            "video_frames": VIDEO_FRAMES,
            "video_ms": video_ms,
            "file_mb": file_mb,
            "file_ms": file_ms,
            "file_mbps": (file_mb as f64 * 8.0) / (file_ms as f64 / 1000.0),
        })
    );
    endpoint.wait_idle().await;
    Ok(())
}

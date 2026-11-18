//! M2 传输级 V3 T1–T5 子集。
//!
//! 真实 quinn + TLS1.3 + ALPN `opsdesk/4`；四平面：control/input/video/feedback，
//! T3 额外用 file 单向流。指标是传输级，不含 H.264/AV1 编解码。

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, Context, Result};
use opsdesk_net::{
    client_endpoint, client_handshake, read_msg, server_endpoint, server_handshake, write_msg,
    TestVerifier,
};
use opsdesk_proto::{Codec, FrameAck, InputBatch, InputEvent, MediaHeader};
use serde_json::json;
use tokio::time::{sleep, timeout};

const INPUT_BATCHES: usize = 1000;
const VIDEO_FRAMES: usize = 120;
const VIDEO_PAYLOAD: usize = 100 * 1024;
const FILE_BYTES: usize = 500 * 1024 * 1024;
const FILE_CHUNK: usize = 1024 * 1024;
const T2_BUDGET_MS: u64 = 50;
const T4_BUDGET_MS: u128 = 150;

fn now_us() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_micros() as u64
}

fn p95(mut values: Vec<u64>) -> u64 {
    if values.is_empty() {
        return 0;
    }
    values.sort_unstable();
    values[(values.len() * 95 / 100).min(values.len() - 1)]
}

struct ServerMetrics {
    input_p95_us: u64,
    file_bytes: usize,
    file_ms: u128,
}

async fn handle_conn(conn: quinn::Connection) -> Result<ServerMetrics> {
    server_handshake(&conn).await?;

    // input plane
    let mut input = conn.accept_uni().await?;
    let mut latencies = Vec::with_capacity(INPUT_BATCHES);
    for _ in 0..INPUT_BATCHES {
        let bytes = read_msg(&mut input).await.context("server read input")?;
        let batch = InputBatch::decode(&bytes).map_err(|e| anyhow!("{e:?}"))?;
        latencies.push(now_us().saturating_sub(batch.ts_us));
    }

    // feedback plane
    let mut feedback = conn.accept_uni().await?;
    let ack_bytes = read_msg(&mut feedback)
        .await
        .context("server read feedback")?;
    let ack: FrameAck = serde_json::from_slice(&ack_bytes)?;
    if ack.ack_frame_id != (VIDEO_FRAMES as u32 - 1) {
        return Err(anyhow!("unexpected ack {}", ack.ack_frame_id));
    }

    // video plane
    let mut video = conn.open_uni().await?;
    let payload = vec![0xAB; VIDEO_PAYLOAD];
    for i in 0..VIDEO_FRAMES as u32 {
        let mut header = MediaHeader::new(Codec::H264, i, now_us());
        header.set_key(i == 0);
        let mut frame = header.encode().map_err(|e| anyhow!("{e:?}"))?;
        frame.extend_from_slice(&payload);
        write_msg(&mut video, &frame).await?;
    }

    // file plane (extra for T3)
    let mut file = conn.accept_uni().await?;
    let start = Instant::now();
    let mut total = 0usize;
    loop {
        let chunk = read_msg(&mut file).await.context("server read file")?;
        if chunk.is_empty() {
            break;
        }
        total += chunk.len();
    }
    let file_ms = start.elapsed().as_millis();

    // Explicit done handshake on a fresh server->client stream.
    let mut done_stream = conn.open_uni().await?;
    write_msg(&mut done_stream, b"done").await?;
    let _ = done_stream.finish();
    let mut done_ack = conn.accept_uni().await?;
    let ack = read_msg(&mut done_ack)
        .await
        .context("server read done-ack")?;
    if ack != b"ack" {
        return Err(anyhow!("bad done-ack"));
    }
    conn.close(0u32.into(), b"file-done");
    Ok(ServerMetrics {
        input_p95_us: p95(latencies),
        file_bytes: total,
        file_ms,
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m2_transport_t1_t5() -> Result<()> {
    let server = server_endpoint()?;
    let addr = server.local_addr()?;

    let server_task = tokio::spawn(async move {
        let incoming = server
            .accept()
            .await
            .ok_or_else(|| anyhow!("server closed"))?;
        let conn = incoming.await.context("server accept conn1")?;
        let metrics = handle_conn(conn).await?;

        // T4: accept reconnect
        let reconnect_start = Instant::now();
        let incoming = server
            .accept()
            .await
            .ok_or_else(|| anyhow!("server closed"))?;
        let conn2 = incoming.await.context("server accept conn2")?;
        server_handshake(&conn2).await?;
        let mut ack = conn2.accept_uni().await?;
        let _ = read_msg(&mut ack).await.context("server read conn2 ack")?;
        conn2.close(0u32.into(), b"done");
        let reconnect_ms = reconnect_start.elapsed().as_millis();
        Ok::<_, anyhow::Error>((metrics, reconnect_ms))
    });

    let endpoint = client_endpoint(TestVerifier::new(true))?;
    let conn = timeout(Duration::from_secs(5), endpoint.connect(addr, "localhost")?).await??;
    // `into_0rtt` returns (Connection, ZeroRttAccepted); use first part.

    client_handshake(&conn).await?;

    // input plane
    let mut input = conn.open_uni().await?;
    for i in 0..INPUT_BATCHES {
        let batch = InputBatch {
            seq: i as u32,
            ts_us: now_us(),
            monitor: 0,
            events: vec![InputEvent::Move { x: 100, y: 200 }],
        };
        let bytes = batch.encode().map_err(|e| anyhow!("{e:?}"))?;
        write_msg(&mut input, &bytes).await?;
        sleep(Duration::from_micros(1000)).await;
    }
    let _ = input.finish();

    // feedback plane
    let mut feedback = conn.open_uni().await?;
    let ack = FrameAck {
        ack_frame_id: VIDEO_FRAMES as u32 - 1,
        recv_ts_us: now_us(),
        decode_done_us: 0,
        queue_depth: 0,
        dropped: 0,
    };
    write_msg(&mut feedback, &serde_json::to_vec(&ack)?).await?;
    let _ = feedback.finish();

    // video plane
    let mut video = conn.accept_uni().await?;
    let video_start = Instant::now();
    for i in 0..VIDEO_FRAMES {
        let frame = read_msg(&mut video).await.context("client read video")?;
        let header = MediaHeader::decode(&frame).map_err(|e| anyhow!("{e:?}"))?;
        if header.frame_id != i as u32 {
            return Err(anyhow!("frame id {} != {i}", header.frame_id));
        }
    }
    let video_ms = video_start.elapsed().as_millis().max(1) as f64;
    let fps = VIDEO_FRAMES as f64 * 1000.0 / video_ms;

    // file plane (T3)
    let mut file = conn.open_uni().await?;
    let chunk = vec![0xCD; FILE_CHUNK];
    for _ in 0..(FILE_BYTES / FILE_CHUNK) {
        write_msg(&mut file, &chunk).await?;
    }
    write_msg(&mut file, &[]).await?;
    let _ = file.finish();

    let mut done_stream = conn.accept_uni().await?;
    let done = read_msg(&mut done_stream)
        .await
        .context("client read done")?;
    if done != b"done" {
        return Err(anyhow!("expected file-done signal"));
    }
    let mut done_ack = conn.open_uni().await?;
    write_msg(&mut done_ack, b"ack").await?;
    let _ = done_ack.finish();
    // Server closes after reading the ack; wait for that close before T4 reconnect.
    let _ = timeout(Duration::from_secs(5), conn.closed()).await;

    // T4: reconnect (not resume)
    let reconnect_start = Instant::now();
    let conn2 = timeout(Duration::from_secs(5), endpoint.connect(addr, "localhost")?).await??;

    client_handshake(&conn2).await?;
    let mut ack = conn2.open_uni().await?;
    write_msg(&mut ack, b"ack").await?;
    let _ = ack.finish();
    let _ = timeout(Duration::from_secs(5), conn2.closed()).await;
    let reconnect_ms = reconnect_start.elapsed().as_millis();

    // Server task completes after accepting conn2.
    let server_result = timeout(Duration::from_secs(30), server_task)
        .await
        .context("server timeout")??;
    let (server_metrics, _server_reconnect_ms) = server_result?;

    // T5: wrong certificate must be rejected by a live server.
    let t5_server = server_endpoint()?;
    let t5_addr = t5_server.local_addr()?;
    let t5_task = tokio::spawn(async move {
        if let Some(incoming) = t5_server.accept().await {
            let _ = incoming.await;
        }
    });
    let reject_ep = client_endpoint(TestVerifier::new(false))?;
    let t5_rejected = timeout(
        Duration::from_secs(5),
        reject_ep.connect(t5_addr, "localhost")?,
    )
    .await
    .map(|r| r.is_err())
    .unwrap_or(false);
    t5_task.abort();

    let file_mbps = if server_metrics.file_ms == 0 {
        0.0
    } else {
        server_metrics.file_bytes as f64 / 1_000_000.0 / (server_metrics.file_ms as f64 / 1000.0)
    };

    let metrics = json!({
        "t1_fps": fps,
        "t1_frames": VIDEO_FRAMES,
        "t1_payload_bytes": VIDEO_PAYLOAD,
        "t2_input_p95_ms": server_metrics.input_p95_us as f64 / 1000.0,
        "t2_batches": INPUT_BATCHES,
        "t3_file_mb": server_metrics.file_bytes as f64 / 1_000_000.0,
        "t3_file_ms": server_metrics.file_ms,
        "t3_file_mbps": file_mbps,
        "t4_reconnect_ms": reconnect_ms,
        "t5_cert_rejected": t5_rejected,
        "transport": "quinn 0.11 + TLS1.3 + ALPN opsdesk/4",
        "note": "transport-level; no H.264/AV1 codec"
    });
    println!("M2_METRICS {metrics}");

    assert!(fps >= 60.0, "T1 fps {fps} < 60");
    assert!(
        server_metrics.input_p95_us / 1000 < T2_BUDGET_MS,
        "T2 p95 {} ms",
        server_metrics.input_p95_us / 1000
    );
    assert!(file_mbps > 50.0, "T3 throughput {file_mbps} MB/s too low");
    assert!(
        reconnect_ms < T4_BUDGET_MS,
        "T4 reconnect {reconnect_ms} ms"
    );
    assert!(t5_rejected, "T5 wrong certificate was accepted");

    Ok(())
}

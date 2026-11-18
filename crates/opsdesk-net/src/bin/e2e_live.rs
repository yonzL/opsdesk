//! 边抓边传：DXGI→H.264 写 MP4 的同时，server 尾随文件把新增字节按 36B 头切块
//! 经 QUIC 发出；client 落盘、收完后 SourceReader 解码。
//!
//! 这不是 per-sample 模式：文件还在写时拿不到 stsz，只能按 chunk 发。用来验证
//! capture/encode 与 transfer 的重叠，消除“先编码完整 2s 再传”的串行尾巴。
//!
//! `e2e_live --role server` / `e2e_live --role client`

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use opsdesk_net::{
    client_endpoint_with_ca, client_handshake, read_msg, server_endpoint_from_pem_on,
    server_handshake, write_msg,
};
use opsdesk_proto::{Codec, MediaHeader};
use serde_json::json;

const ADDR: &str = "127.0.0.1:4466";
const SRC: &str = "target/capture_encode.mp4";
const DST: &str = "target/e2e_live_recv.mp4";
const CHUNK: usize = 1024 * 1024;
const PATCH: u32 = u32::MAX;

async fn run_server(frames: usize) -> Result<()> {
    let _ = std::fs::remove_file(SRC);
    let spawn_t0 = Instant::now();
    let mut child = Command::new("target/debug/capture_encode.exe")
        .arg("--frames")
        .arg(frames.to_string())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()
        .context("spawn capture_encode")?;

    let endpoint =
        server_endpoint_from_pem_on(ADDR.parse()?, "certs/server.crt", "certs/server.key")?;
    let incoming = endpoint.accept().await.ok_or_else(|| anyhow!("closed"))?;
    let conn = incoming.await.context("accept")?;
    server_handshake(&conn).await?;
    let mut video = conn.open_uni().await.context("open video")?;

    let mut file: Option<File> = None;
    let mut off = 0u64;
    let mut idx = 0u32;
    let mut bytes = 0usize;
    let mut sent = Vec::with_capacity(4_200_000);
    let mut buf = vec![0u8; CHUNK];
    loop {
        if file.is_none() && Path::new(SRC).exists() {
            file = Some(File::open(SRC).context("open live mp4")?);
        }
        let mut sent_chunk = false;
        if let Some(f) = file.as_mut() {
            f.seek(SeekFrom::Start(off))?;
            let n = f.read(&mut buf)?;
            if n > 0 {
                off += n as u64;
                bytes += n;
                sent.extend_from_slice(&buf[..n]);
                let mut h = MediaHeader::new(Codec::H264, idx + 1, idx as u64 * 16_667);
                h.set_key(idx == 0);
                let mut frame = h.encode().map_err(|e| anyhow!("{e:?}"))?;
                frame.extend_from_slice(&buf[..n]);
                write_msg(&mut video, &frame).await?;
                idx += 1;
                sent_chunk = true;
            }
        }

        let exited = child.try_wait()?.is_some();
        if exited && !sent_chunk {
            break;
        }
        if !sent_chunk {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    // MP4 的 mdat/moov 长度字段可能在 Finalize 时被回填；边写边读拿到的是旧值。
    // 收完后对比最终文件，只补发变化的字节区间（patch 帧 request_id = u32::MAX）。
    let final_bytes = std::fs::read(SRC).context("read final mp4")?;
    let mut patches = 0u32;
    let mut cursor = 0usize;
    while cursor < final_bytes.len() {
        if cursor < sent.len() && sent[cursor] == final_bytes[cursor] {
            cursor += 1;
            continue;
        }
        let start = cursor;
        while cursor < final_bytes.len()
            && (cursor >= sent.len() || sent[cursor] != final_bytes[cursor])
        {
            cursor += 1;
        }
        let data = &final_bytes[start..cursor];
        let mut h = MediaHeader::new(Codec::H264, idx + 1, 0);
        h.request_id = PATCH;
        let mut frame = h.encode().map_err(|e| anyhow!("{e:?}"))?;
        frame.extend_from_slice(&(start as u64).to_be_bytes());
        frame.extend_from_slice(data);
        write_msg(&mut video, &frame).await?;
        idx += 1;
        patches += 1;
    }

    let mut end = MediaHeader::new(Codec::H264, idx + 1, idx as u64 * 16_667);
    end.set_key(false);
    let end_frame = end.encode().map_err(|e| anyhow!("{e:?}"))?;
    write_msg(&mut video, &end_frame).await?;
    let _ = video.finish();
    println!(
        "LIVE_SERVER {}",
        json!({"chunks": idx, "bytes": bytes, "off": off, "patches": patches,
               "child_wall_ms": spawn_t0.elapsed().as_millis()})
    );
    conn.close(0u32.into(), b"done");
    endpoint.wait_idle().await;
    Ok(())
}

async fn run_client() -> Result<()> {
    let t0 = Instant::now();
    let endpoint = client_endpoint_with_ca("certs/ca.crt")?;
    let conn = tokio::time::timeout(
        Duration::from_secs(10),
        endpoint.connect(ADDR.parse()?, "opsdesk.test")?,
    )
    .await
    .context("connect timeout")??;
    client_handshake(&conn).await?;

    let mut video = conn.accept_uni().await.context("accept video")?;
    let mut data = Vec::with_capacity(4_200_000);
    let mut chunks = 0usize;
    let mut patches = 0usize;
    let mut first_chunk_ms: Option<u128> = None;
    loop {
        let frame = read_msg(&mut video).await.context("read chunk")?;
        let h = MediaHeader::decode(&frame).map_err(|e| anyhow!("{e:?}"))?;
        let payload = &frame[h.hdr_len()..];
        if payload.is_empty() {
            break;
        }
        if first_chunk_ms.is_none() && h.request_id != PATCH {
            first_chunk_ms = Some(t0.elapsed().as_millis());
        }
        if h.request_id == PATCH {
            if payload.len() < 8 {
                return Err(anyhow!("short patch"));
            }
            let off = u64::from_be_bytes(payload[..8].try_into()?) as usize;
            let bytes = &payload[8..];
            if data.len() < off + bytes.len() {
                data.resize(off + bytes.len(), 0);
            }
            data[off..off + bytes.len()].copy_from_slice(bytes);
            patches += 1;
        } else {
            data.extend_from_slice(payload);
            chunks += 1;
        }
    }
    let transfer_ms = t0.elapsed().as_millis();
    std::fs::write(DST, &data).context("write recv")?;

    let decode = opsdesk_media::decode_h264_mp4(DST).map_err(|e| anyhow!("{e}"))?;
    let total_ms = t0.elapsed().as_millis();
    let effective_fps = decode.frames as f64 * 1000.0 / total_ms.max(1) as f64;
    let first = first_chunk_ms.unwrap_or(total_ms);
    let steady_ms = total_ms.saturating_sub(first);
    let steady_fps = decode.frames as f64 * 1000.0 / steady_ms.max(1) as f64;

    println!(
        "LIVE_CLIENT {}",
        json!({
            "chunks": chunks,
            "patches": patches,
            "bytes": data.len(),
            "first_chunk_ms": first,
            "transfer_ms": transfer_ms,
            "decode_frames": decode.frames,
            "decode_ms": decode.ms,
            "decode_fps": decode.fps,
            "total_ms": total_ms,
            "effective_fps": effective_fps,
            "steady_ms": steady_ms,
            "steady_fps": steady_fps,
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
    let frames = args
        .iter()
        .position(|a| a == "--frames")
        .and_then(|i| args.get(i + 1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(120usize);
    match role.as_str() {
        "server" => run_server(frames).await,
        "client" => run_client().await,
        other => Err(anyhow!("unknown role {other}")),
    }
}

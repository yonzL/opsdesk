//! 实时 Opus 音频：host 用 ffmpeg RTP 生成/编码，client 用 RTP 解码播放。
//!
//! RTP 只在本机进程间传递，QUIC 上承载 `AudioRed`。

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::UdpSocket;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use opsdesk_proto::{AudioPacket, AudioRed, JitterBuffer, AUDIO_RATE, MAX_RED_PACKETS};

const PT: u8 = 97;
const SSRC: u32 = 0x4f50_5344;
const MAX_DATAGRAM: usize = 2048;

pub struct AudioSource {
    child: Child,
    socket: UdpSocket,
    first_ts: Option<u32>,
    recent: VecDeque<AudioPacket>,
    base_pts_us: Option<u64>,
}

impl AudioSource {
    pub fn spawn(ffmpeg: &str, seconds: u64) -> Result<Self> {
        let socket = UdpSocket::bind("127.0.0.1:0").context("bind audio RTP")?;
        socket
            .set_nonblocking(true)
            .context("audio RTP nonblocking")?;
        let port = socket.local_addr()?.port();
        let dur = format!("{seconds}");
        let url = format!("rtp://127.0.0.1:{port}");
        let child = Command::new(ffmpeg)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-re",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=48000:duration=3600",
                "-t",
                &dur,
                "-ac",
                "2",
                "-c:a",
                "libopus",
                "-b:a",
                "64k",
                "-frame_duration",
                "10",
                "-application",
                "lowdelay",
                "-f",
                "rtp",
                &url,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .with_context(|| format!("spawn audio ffmpeg: {ffmpeg}"))?;
        Ok(Self {
            child,
            socket,
            first_ts: None,
            recent: VecDeque::new(),
            base_pts_us: None,
        })
    }

    /// 等到第一个 RTP 包，丢弃之前积压的包，并把下一包作为时间 0。
    pub fn wait_first(&mut self, timeout: Duration) -> Result<()> {
        let start = Instant::now();
        let mut buf = [0u8; MAX_DATAGRAM];
        loop {
            match self.socket.recv(&mut buf) {
                Ok(n) => {
                    let p = parse_rtp(&buf[..n], &mut self.first_ts)?;
                    self.base_pts_us = Some(p.pts_us);
                    self.recent.clear();
                    return Ok(());
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if start.elapsed() > timeout {
                        bail!("audio source produced no RTP packet within {timeout:?}");
                    }
                    thread::sleep(Duration::from_millis(5));
                }
                Err(e) => return Err(e).context("recv audio RTP"),
            }
        }
    }

    /// 读取当前可用的所有 RTP 包，并为每个新包生成一帧 RED。
    ///
    /// 不能只保留 latest：宿主循环一次可能读到多帧，丢弃中间包会在
    /// 抖动缓冲里制造人为空洞。
    pub fn poll_reds(&mut self) -> Result<Vec<AudioRed>> {
        let mut buf = [0u8; MAX_DATAGRAM];
        let mut batch = Vec::new();
        loop {
            match self.socket.recv(&mut buf) {
                Ok(n) => {
                    let mut p = parse_rtp(&buf[..n], &mut self.first_ts)?;
                    if let Some(base) = self.base_pts_us {
                        p.pts_us = p.pts_us.saturating_sub(base);
                    }
                    batch.push(p);
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(e) => return Err(e).context("recv audio RTP"),
            }
        }
        let mut out = Vec::with_capacity(batch.len());
        for p in batch {
            if self.recent.iter().any(|q| q.seq == p.seq) {
                continue;
            }
            self.recent.push_back(p);
            while self.recent.len() > MAX_RED_PACKETS {
                self.recent.pop_front();
            }
            let packets: Vec<_> = self.recent.iter().rev().cloned().collect();
            out.push(AudioRed::new(packets).map_err(|e| anyhow!("audio RED: {e}"))?);
        }
        Ok(out)
    }

    pub fn finish(mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn parse_rtp(buf: &[u8], first_ts: &mut Option<u32>) -> Result<AudioPacket> {
    if buf.len() < 12 || buf[0] >> 6 != 2 {
        bail!("bad RTP packet");
    }
    let cc = (buf[0] & 0x0f) as usize;
    let mut off = 12 + cc * 4;
    if buf[0] & 0x10 != 0 {
        if off + 4 > buf.len() {
            bail!("RTP extension truncated");
        }
        let words = u16::from_be_bytes([buf[off + 2], buf[off + 3]]) as usize;
        off += 4 + words * 4;
    }
    if off > buf.len() {
        bail!("RTP payload offset");
    }
    let seq = u16::from_be_bytes([buf[2], buf[3]]) as u32;
    let ts = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]);
    let base = *first_ts.get_or_insert(ts);
    let pts_us = (ts.wrapping_sub(base) as u64) * 1_000_000 / AUDIO_RATE as u64;
    Ok(AudioPacket {
        seq,
        pts_us,
        data: buf[off..].to_vec(),
    })
}

fn jitter_delay_us(seq: u32, jitter_ms: u32) -> u64 {
    if jitter_ms == 0 {
        return 0;
    }
    let mut x = seq ^ 0x9e37_79b9;
    x ^= x << 13;
    x ^= x >> 17;
    x ^= x << 5;
    (x as u64 * (jitter_ms as u64 * 1_000 + 1)) / (1u64 << 32)
}

pub struct AudioEngine {
    tx: Option<Sender<AudioRed>>,
    join: thread::JoinHandle<Result<AudioStats>>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct AudioStats {
    pub packets: u64,
    pub played: u64,
    pub dropped: u64,
    pub recovered: u64,
    pub decoded_bytes: u64,
    pub target_ms: u32,
    pub max_jitter_ms: u32,
    pub p95_latency_ms: u32,
}

impl AudioEngine {
    pub fn spawn(ffmpeg: &str, play: bool) -> Result<Self> {
        Self::spawn_with_jitter(ffmpeg, play, 0)
    }

    pub fn spawn_with_jitter(ffmpeg: &str, play: bool, jitter_ms: u32) -> Result<Self> {
        let probe = UdpSocket::bind("127.0.0.1:0")?;
        let port = probe.local_addr()?.port();
        drop(probe);
        let sdp_path = format!("target/realtime-audio-{port}.sdp");
        std::fs::write(
            &sdp_path,
            format!(
                "v=0\n\
                 o=- 0 0 IN IP4 127.0.0.1\n\
                 s=opsdesk\n\
                 c=IN IP4 127.0.0.1\n\
                 t=0 0\n\
                 m=audio {port} RTP/AVP {PT}\n\
                 a=rtpmap:{PT} opus/48000/2\n\
                 a=fmtp:{PT} sprop-stereo=1\n"
            ),
        )?;
        let mut decoder = Command::new(ffmpeg)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-protocol_whitelist",
                "file,udp,rtp",
                "-f",
                "sdp",
                "-i",
                &sdp_path,
                "-flags",
                "low_delay",
                "-f",
                "s16le",
                "-ac",
                "2",
                "-ar",
                "48000",
                "pipe:1",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .with_context(|| format!("spawn audio decoder: {ffmpeg}"))?;
        let stdout = decoder
            .stdout
            .take()
            .ok_or_else(|| anyhow!("audio decoder stdout"))?;
        let (tx, rx) = mpsc::channel::<AudioRed>();
        let send_socket = UdpSocket::bind("127.0.0.1:0")?;
        thread::sleep(Duration::from_millis(250));

        let player_ffmpeg = ffmpeg.to_owned();
        let join = thread::spawn(move || {
            let mut player = if play {
                spawn_player(&player_ffmpeg).ok()
            } else {
                None
            };
            let (player_child, player_stdin) = match player.take() {
                Some((c, s)) => (Some(c), Some(s)),
                None => (None, None),
            };
            let mut stdin = player_stdin;
            let mut reader_thread = None;
            if let Some(mut out) = Some(stdout) {
                reader_thread = Some(thread::spawn(move || {
                    let mut total = 0u64;
                    let mut buf = [0u8; 8192];
                    loop {
                        match out.read(&mut buf) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                total += n as u64;
                                if let Some(dst) = stdin.as_mut() {
                                    let _ = dst.write_all(&buf[..n]);
                                }
                            }
                        }
                    }
                    total
                }));
            }

            let mut jb = JitterBuffer::new(50);
            let mut stats = AudioStats::default();
            let mut latencies = Vec::with_capacity(4096);
            let mut offset_us: Option<i64> = None;
            let start = Instant::now();
            let mut rtp_seq = 0u16;
            let mut first = true;

            let mut deliver = |red: AudioRed, now: u64| {
                if offset_us.is_none() {
                    if let Some(p) = red.packets.first() {
                        offset_us = Some(now as i64 - p.pts_us as i64);
                    }
                }
                stats.recovered += jb.push_red(&red, now) as u64;
                while let Some(p) = jb.pop(now) {
                    let ts = (p.pts_us * AUDIO_RATE as u64 / 1_000_000) as u32;
                    let pkt = make_rtp(rtp_seq, ts, &p.data, first);
                    first = false;
                    rtp_seq = rtp_seq.wrapping_add(1);
                    let _ = send_socket.send_to(&pkt, ("127.0.0.1", port));
                    stats.played += 1;
                    if let Some(off) = offset_us {
                        let popped_us = start.elapsed().as_micros() as u64;
                        let lat = (popped_us as i64 - p.pts_us as i64 - off).max(0);
                        latencies.push(lat as u32);
                    }
                }
            };

            // Simulated network jitter: delay each RED by a deterministic
            // 0..=jitter_ms before handing it to the jitter buffer.  The
            // channel is unbounded so the video receive loop never blocks
            // while this scheduler sleeps.
            let mut pending: Vec<(u64, u64, AudioRed)> = Vec::new();
            let mut order = 0u64;
            let mut disconnected = false;
            while !disconnected || !pending.is_empty() {
                let now = start.elapsed().as_micros() as u64;
                while pending.first().is_some_and(|(due, _, _)| *due <= now) {
                    let (_, _, red) = pending.remove(0);
                    deliver(red, now);
                }
                if disconnected && pending.is_empty() {
                    break;
                }
                let wait_us = pending
                    .first()
                    .map(|(due, _, _)| due.saturating_sub(now).min(20_000))
                    .unwrap_or(20_000)
                    .max(1);
                match rx.recv_timeout(Duration::from_micros(wait_us)) {
                    Ok(red) => {
                        stats.packets += red.packets.len() as u64;
                        let due = now
                            + jitter_delay_us(
                                red.packets.first().map(|p| p.seq).unwrap_or(0),
                                jitter_ms,
                            );
                        pending.push((due, order, red));
                        order += 1;
                        pending.sort_by_key(|(due, order, _)| (*due, *order));
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => {
                        disconnected = true;
                    }
                }
            }
            // 让解码器把已排队的 RTP 包吞掉，再收尾。
            thread::sleep(Duration::from_millis(200));
            stats.dropped = jb.stats().dropped_late;
            stats.target_ms = jb.stats().target_ms;
            stats.max_jitter_ms = jb.stats().max_jitter_ms;
            latencies.sort_unstable();
            if !latencies.is_empty() {
                let idx = (latencies.len() * 95 / 100).min(latencies.len() - 1);
                stats.p95_latency_ms = latencies[idx] / 1000;
            }
            if let Some(mut c) = player_child {
                let _ = c.kill();
                let _ = c.wait();
            }
            if let Some(h) = reader_thread {
                stats.decoded_bytes = h.join().unwrap_or(0);
            }
            let _ = decoder.kill();
            let _ = decoder.wait();
            let _ = std::fs::remove_file(&sdp_path);
            Ok(stats)
        });
        Ok(Self { tx: Some(tx), join })
    }

    pub fn push(&self, red: AudioRed) -> Result<()> {
        self.tx
            .as_ref()
            .ok_or_else(|| anyhow!("audio engine closed"))?
            .send(red)
            .map_err(|_| anyhow!("audio engine thread gone"))
    }

    pub fn finish(mut self) -> Result<AudioStats> {
        self.tx.take();
        self.join
            .join()
            .map_err(|_| anyhow!("audio engine panicked"))?
    }
}

fn spawn_player(ffmpeg: &str) -> Result<(Child, ChildStdin)> {
    let ffplay = std::path::Path::new(ffmpeg)
        .parent()
        .map(|p| {
            p.join(if cfg!(windows) {
                "ffplay.exe"
            } else {
                "ffplay"
            })
        })
        .unwrap_or_else(|| "ffplay".into());
    let mut child = Command::new(&ffplay)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-nodisp",
            "-autoexit",
            "-f",
            "s16le",
            "-ar",
            "48000",
            "-ch_layout",
            "stereo",
            "-i",
            "pipe:0",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .with_context(|| format!("spawn ffplay: {}", ffplay.display()))?;
    let stdin = child.stdin.take().ok_or_else(|| anyhow!("ffplay stdin"))?;
    Ok((child, stdin))
}

fn make_rtp(seq: u16, ts: u32, payload: &[u8], marker: bool) -> Vec<u8> {
    let mut b = Vec::with_capacity(12 + payload.len());
    b.push(0x80);
    b.push(if marker { PT | 0x80 } else { PT });
    b.extend_from_slice(&seq.to_be_bytes());
    b.extend_from_slice(&ts.to_be_bytes());
    b.extend_from_slice(&SSRC.to_be_bytes());
    b.extend_from_slice(payload);
    b
}

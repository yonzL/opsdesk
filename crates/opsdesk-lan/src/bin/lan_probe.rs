//! 真实 LAN 探针：同一程序可作服务端或客户端。
//!
//! 只依赖公开的 `aerlyn_wire` / `aerlyn-*` API，不绕过协议层。
//! 服务端完成握手、视频协商后打印 `SERVER_READY`，并回显收到的帧类型；
//! 客户端完成握手后发 `Ping`，等到 `Pong` 打印 `PONG` 后退出。

use std::io;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use aerlyn_wire::{
    bit_depth, chroma, type_id, ClientConfig as HandshakeClientConfig, Codec, CodecCap,
    CodecConfig, ControlMessage, FileAck, FileChunk, FileChunkZstdPayload, FileEnd,
    FileWindowConfig, MessageIo, Ping, ResumeSnapshot, SelectedCodec, ServerConfig, Session,
    Signer, TicketStore, Verifier, VideoConfig, CH_FILE, CH_VIDEO,
};
use anyhow::{anyhow, bail, Context, Result};
use opsdesk_client_core::{ClientConfig, ClientError, ClientResumeState, ClientSession};
use opsdesk_net::plane_conn::{PlaneConnection, DEFAULT_MULTISTREAM};
use opsdesk_net::reconnect::{run_with_reconnect, ReconnectPolicy};
use opsdesk_net::sync_conn::QuicConnection;
use opsdesk_net::{client_endpoint_with_ca, server_endpoint_from_pem_on, PlaneEvent};
use opsdesk_service::{AdmissionLimiter, FileRecvSink, FileSendStream, HostSession, ServiceConfig};
use tokio::runtime::{Builder, Handle};

enum Transport {
    Single(QuicConnection),
    Multi(PlaneConnection),
}

impl MessageIo for Transport {
    fn recv(&mut self) -> io::Result<Option<Vec<u8>>> {
        match self {
            Self::Single(conn) => conn.recv(),
            Self::Multi(conn) => conn.recv(),
        }
    }

    fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        match self {
            Self::Single(conn) => conn.send(bytes),
            Self::Multi(conn) => conn.send(bytes),
        }
    }

    fn recv_timeout(&mut self, timeout: Duration) -> io::Result<Option<Vec<u8>>> {
        match self {
            Self::Single(conn) => conn.recv_timeout(timeout),
            Self::Multi(conn) => conn.recv_timeout(timeout),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Single(conn) => conn.flush(),
            Self::Multi(conn) => conn.flush(),
        }
    }

    fn close(&mut self) -> io::Result<()> {
        match self {
            Self::Single(conn) => conn.close(),
            Self::Multi(conn) => conn.close(),
        }
    }
}

impl opsdesk_net::Transport for Transport {
    fn last_channel(&self) -> Option<u8> {
        match self {
            Self::Single(conn) => conn.last_channel(),
            Self::Multi(conn) => conn.last_channel(),
        }
    }

    fn supports_async_video(&self) -> bool {
        match self {
            Self::Single(conn) => conn.supports_async_video(),
            Self::Multi(conn) => conn.supports_async_video(),
        }
    }

    fn send_video_batch(&mut self, frames: Vec<Vec<u8>>) -> io::Result<()> {
        match self {
            Self::Single(conn) => conn.send_video_batch(frames),
            Self::Multi(conn) => conn.send_video_batch(frames),
        }
    }

    fn set_stream_priorities(&mut self, priorities: [i32; 8]) -> io::Result<()> {
        match self {
            Self::Single(conn) => conn.set_stream_priorities(priorities),
            Self::Multi(conn) => conn.set_stream_priorities(priorities),
        }
    }

    fn stream_priorities(&self) -> Option<[i32; 8]> {
        match self {
            Self::Single(conn) => conn.stream_priorities(),
            Self::Multi(conn) => conn.stream_priorities(),
        }
    }
}

fn accept_transport(conn: quinn::Connection, handle: Handle, multi: bool) -> io::Result<Transport> {
    if multi {
        PlaneConnection::accept(conn, handle).map(Transport::Multi)
    } else {
        QuicConnection::accept(conn, handle).map(Transport::Single)
    }
}

struct FakeSigner;

impl Signer for FakeSigner {
    fn sign(&self, _transcript: &[u8]) -> Vec<u8> {
        vec![0xAB; 64]
    }
}

struct FakeVerifier;

/// 跨连接保留的恢复状态；票据本身留在共享 `TicketStore`。
struct SavedSession {
    session: Session,
    selected: SelectedCodec,
    snapshot: ResumeSnapshot,
}

impl Verifier for FakeVerifier {
    fn verify(&self, _transcript: &[u8], signature: &[u8]) -> bool {
        signature == [0xAB; 64]
    }
}

fn service_config() -> ServiceConfig {
    ServiceConfig {
        handshake: ServerConfig {
            version: 400,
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
        frame_payload: vec![1, 2, 3],
    }
}

fn client_config() -> ClientConfig {
    ClientConfig {
        handshake: HandshakeClientConfig {
            version: 400,
            public_key: vec![7; 32],
            caps: 0x3,
            caps_required: 0,
            codec_caps: vec![CodecCap::new(Codec::H264)],
            actor_host: "lan-probe".into(),
            expected_host_fp: None,
        },
        video: VideoConfig {
            req_id: 1,
            display: 0,
            codec_pref: vec![Codec::H264.id()],
            max_fps: 60,
            max_kbps: 8_000,
            ..VideoConfig::default()
        },
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn serve_conn(
    conn: quinn::Connection,
    handle: Handle,
    saved: &Arc<Mutex<Option<SavedSession>>>,
    store: &Arc<Mutex<TicketStore>>,
    multi: bool,
) -> Result<()> {
    let transport = accept_transport(conn, handle, multi)?;
    let cfg = service_config();
    let prior = saved.lock().unwrap().take();
    let mut host = match prior {
        Some(previous) => {
            println!(
                "SERVER_RESUME_ATTEMPT session_id={}",
                previous.session.session_id
            );
            let mut tickets = store.lock().unwrap();
            HostSession::resume_or_accept(
                transport,
                previous.session,
                previous.selected,
                previous.snapshot,
                &mut tickets,
                now_ms(),
                [9; 16],
                &cfg,
                &FakeVerifier,
            )
            .map_err(|e| anyhow!("HostSession::resume_or_accept: {e:?}"))?
        }
        None => {
            let mut tickets = store.lock().unwrap();
            HostSession::accept_with_store(
                transport,
                &cfg,
                &FakeVerifier,
                &mut tickets,
                now_ms(),
                [1; 16],
            )
            .map_err(|e| anyhow!("HostSession::accept_with_store: {e:?}"))?
        }
    };
    println!(
        "SERVER_READY session_id={} codec={}",
        host.session.session_id,
        host.selected.codec.id()
    );
    if host.send_video(1, 0, true, &[0u8; 1024]).is_ok() {
        println!("SERVER_VIDEO_SENT frame_id=1 bytes=1024");
    }

    loop {
        match host.recv() {
            Ok(PlaneEvent::Control(msg)) => {
                println!("SERVER_CONTROL {}", control_name(&msg));
            }
            Ok(PlaneEvent::Frame(frame)) => {
                println!(
                    "SERVER_FRAME channel={} type={} bytes={}",
                    frame.channel,
                    frame.type_id,
                    frame.payload.len()
                );
            }
            Err(e) => {
                println!("SERVER_END {e:?}");
                let snapshot = host.io.machine().snapshot();
                *saved.lock().unwrap() = Some(SavedSession {
                    session: host.session,
                    selected: host.selected,
                    snapshot,
                });
                return Ok(());
            }
        }
    }
}

fn serve_file_conn(
    conn: quinn::Connection,
    handle: Handle,
    out_path: &std::path::Path,
    size: u64,
    zstd: bool,
    multi: bool,
    adaptive: bool,
    rtt_ms: u32,
    kbps: u32,
) -> Result<()> {
    let transport = accept_transport(conn, handle, multi)?;
    let mut host = HostSession::accept(transport, &service_config(), &FakeVerifier)
        .map_err(|e| anyhow!("HostSession::accept: {e:?}"))?;
    let config = if adaptive {
        FileWindowConfig::adaptive(size, rtt_ms, kbps)?
    } else {
        FileWindowConfig::with_block(size, 64 << 10, 8)?
    };
    let block = config.block_size;
    let credit = config.credit;
    let mut sink = FileRecvSink::create(out_path, size, block, credit)?;
    println!(
        "SERVER_FILE_READY out={} size={} block={} credit={}",
        out_path.display(),
        size,
        block,
        credit
    );

    let mut chunks = 0u64;
    loop {
        match host.recv() {
            Ok(PlaneEvent::Frame(frame)) if frame.channel == CH_FILE => match frame.type_id {
                type_id::file::FILE_CHUNK if !zstd => {
                    let chunk = FileChunk::decode(&frame.payload)
                        .map_err(|e| anyhow!("FileChunk::decode: {e}"))?;
                    let ack = sink
                        .accept(&chunk)
                        .map_err(|e| anyhow!("file accept: {e}"))?;
                    host.send_file_ack(&ack)
                        .map_err(|e| anyhow!("send_file_ack: {e:?}"))?;
                    chunks += 1;
                }
                type_id::file::FILE_CHUNK_ZSTD if zstd => {
                    let chunk = FileChunkZstdPayload::decode(&frame.payload)
                        .map_err(|e| anyhow!("FileChunkZstdPayload::decode: {e}"))?;
                    let ack = sink
                        .accept_zstd(&chunk)
                        .map_err(|e| anyhow!("file accept_zstd: {e}"))?;
                    host.send_file_ack(&ack)
                        .map_err(|e| anyhow!("send_file_ack: {e:?}"))?;
                    chunks += 1;
                }
                type_id::file::FILE_END => {
                    let end = FileEnd::decode(&frame.payload)
                        .map_err(|e| anyhow!("FileEnd::decode: {e}"))?;
                    sink.finish(end)?;
                    host.send_control(&ControlMessage::Ping(Ping {
                        seq: u32::MAX,
                        ts_ms: 0,
                    }))
                    .map_err(|e| anyhow!("send_file_done_ping: {e:?}"))?;
                    host.flush()
                        .map_err(|e| anyhow!("flush_file_done_ping: {e:?}"))?;
                    println!(
                        "SERVER_FILE_OK chunks={} zstd={} path={}",
                        chunks,
                        zstd,
                        out_path.display()
                    );
                    return Ok(());
                }
                _ => {
                    println!(
                        "SERVER_FILE_SKIP channel={} type={} bytes={} expects_zstd={}",
                        frame.channel,
                        frame.type_id,
                        frame.payload.len(),
                        zstd
                    );
                }
            },
            Ok(PlaneEvent::Control(msg)) => {
                println!("SERVER_FILE_CONTROL {}", control_name(&msg));
            }
            Ok(PlaneEvent::Frame(frame)) => {
                println!(
                    "SERVER_FILE_SKIP channel={} type={} bytes={}",
                    frame.channel,
                    frame.type_id,
                    frame.payload.len()
                );
            }
            Err(e) => {
                println!("SERVER_FILE_END {e:?}");
                return Ok(());
            }
        }
    }
}

fn serve_send_file_conn(
    conn: quinn::Connection,
    handle: Handle,
    source: &std::path::Path,
    zstd: bool,
    level: i32,
    multi: bool,
    adaptive: bool,
    rtt_ms: u32,
    kbps: u32,
) -> Result<()> {
    let transport = accept_transport(conn, handle, multi)?;
    let mut host = HostSession::accept(transport, &service_config(), &FakeVerifier)
        .map_err(|e| anyhow!("HostSession::accept: {e:?}"))?;
    let size = std::fs::metadata(source)
        .with_context(|| format!("stat {}", source.display()))?
        .len();
    let mut stream = if adaptive {
        FileSendStream::open_adaptive(source, rtt_ms, kbps)?
    } else {
        FileSendStream::open(source, 64 << 10, 8)?
    };
    println!(
        "SERVER_SEND_READY path={} size={} zstd={} adaptive={} rtt_ms={} kbps={} block={}",
        source.display(),
        size,
        zstd,
        adaptive,
        rtt_ms,
        kbps,
        stream.window().config().block_size
    );
    let end = if zstd {
        host.send_file_stream_zstd(&mut stream, level)
            .map_err(|e| anyhow!("send_file_stream_zstd: {e:?}"))?
    } else {
        host.send_file_stream(&mut stream)
            .map_err(|e| anyhow!("send_file_stream: {e:?}"))?
    };
    host.flush().map_err(|e| anyhow!("flush_file_end: {e:?}"))?;
    loop {
        match host.recv_timeout(Duration::from_secs(5)) {
            Ok(PlaneEvent::Control(ControlMessage::Ping(ping))) if ping.seq == u32::MAX => break,
            Ok(_) => continue,
            Err(e) => return Err(anyhow!("wait file completion: {e:?}")),
        }
    }
    println!(
        "SERVER_SEND_OK path={} size={} sha256={}",
        source.display(),
        size,
        hex(&end.sha256)
    );
    host.close()
        .map_err(|e| anyhow!("HostSession::close: {e:?}"))?;
    Ok(())
}

fn run_server(args: &[String]) -> Result<()> {
    let bind: SocketAddr = arg_value(args, "--bind")
        .unwrap_or_else(|| "0.0.0.0:9443".into())
        .parse()
        .context("--bind")?;
    let cert = arg_value(args, "--cert").unwrap_or_else(|| "certs/server.crt".into());
    let key = arg_value(args, "--key").unwrap_or_else(|| "certs/server.key".into());
    let out = arg_value(args, "--out").map(std::path::PathBuf::from);
    let source = arg_value(args, "--source").map(std::path::PathBuf::from);
    let size: Option<u64> = match arg_value(args, "--size") {
        Some(s) => Some(s.parse().context("--size")?),
        None => None,
    };
    let zstd = args.iter().any(|a| a == "--zstd");
    let level: i32 = arg_value(args, "--level")
        .unwrap_or_else(|| "3".into())
        .parse()
        .context("--level")?;
    let multi = multi_enabled(args);
    let adaptive_file = !args.iter().any(|a| a == "--fixed-file");
    let file_rtt_ms: u32 = arg_value(args, "--file-rtt-ms")
        .unwrap_or_else(|| "50".into())
        .parse()
        .context("--file-rtt-ms")?;
    let file_kbps: u32 = arg_value(args, "--file-kbps")
        .unwrap_or_else(|| "100000".into())
        .parse()
        .context("--file-kbps")?;
    if out.is_some() != size.is_some() {
        bail!("--out and --size must be used together");
    }
    if out.is_some() && source.is_some() {
        bail!("--out and --source are mutually exclusive");
    }

    let runtime = Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let endpoint = runtime.block_on(async { server_endpoint_from_pem_on(bind, &cert, &key) })?;
    println!(
        "SERVER_LISTEN {} cert={} key={} zstd={} mode={}",
        endpoint.local_addr()?,
        cert,
        key,
        zstd,
        if multi { "multi" } else { "single" }
    );

    let saved = Arc::new(Mutex::new(None::<SavedSession>));
    let store = Arc::new(Mutex::new(TicketStore::new()));
    let admission = AdmissionLimiter::new();
    runtime.block_on(async move {
        loop {
            let incoming = endpoint
                .accept()
                .await
                .ok_or_else(|| anyhow!("endpoint closed"))?;
            let conn = incoming.await.context("accept QUIC connection")?;
            let peer_ip = conn.remote_address().ip();
            let lease = match admission.try_admit(peer_ip, Instant::now()) {
                Ok(lease) => lease,
                Err(e) => {
                    eprintln!("SERVER_ADMISSION_BUSY peer={peer_ip} error={e}");
                    conn.close(0u32.into(), b"unauthenticated quota exceeded");
                    continue;
                }
            };
            let handle = Handle::current();
            let out = out.clone();
            let source = source.clone();
            let saved = Arc::clone(&saved);
            let store = Arc::clone(&store);
            thread::spawn(move || {
                let _lease = lease;
                let result = match (&source, &out, size) {
                    (Some(path), _, _) => serve_send_file_conn(
                        conn,
                        handle,
                        path,
                        zstd,
                        level,
                        multi,
                        adaptive_file,
                        file_rtt_ms,
                        file_kbps,
                    ),
                    (None, Some(path), Some(size)) => serve_file_conn(
                        conn,
                        handle,
                        path,
                        size,
                        zstd,
                        multi,
                        adaptive_file,
                        file_rtt_ms,
                        file_kbps,
                    ),
                    _ => serve_conn(conn, handle, &saved, &store, multi),
                };
                if let Err(e) = result {
                    eprintln!("SERVER_CONN_ERROR {e:#}");
                }
            });
        }
    })
}

fn connect_transport(
    args: &[String],
) -> Result<(tokio::runtime::Runtime, quinn::Endpoint, Transport)> {
    let addr: SocketAddr = arg_value(args, "--addr")
        .unwrap_or_else(|| "127.0.0.1:9443".into())
        .parse()
        .context("--addr")?;
    let ca = arg_value(args, "--ca").unwrap_or_else(|| "certs/ca.crt".into());
    let server_name = arg_value(args, "--server-name").unwrap_or_else(|| "aerlyn.test".into());

    let runtime = Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let (endpoint, conn) = runtime.block_on(async {
        let endpoint = client_endpoint_with_ca(&ca)?;
        let conn = endpoint
            .connect(addr, &server_name)
            .context("connect")?
            .await
            .context("QUIC handshake")?;
        Ok::<_, anyhow::Error>((endpoint, conn))
    })?;
    let multi = multi_enabled(args);
    println!(
        "CLIENT_QUIC remote={} mode={}",
        conn.remote_address(),
        if multi { "multi" } else { "single" }
    );
    let transport = if multi {
        PlaneConnection::open(conn, runtime.handle().clone()).map(Transport::Multi)?
    } else {
        QuicConnection::open(conn, runtime.handle().clone()).map(Transport::Single)?
    };
    Ok((runtime, endpoint, transport))
}

fn connect_client(
    args: &[String],
) -> Result<(
    tokio::runtime::Runtime,
    quinn::Endpoint,
    ClientSession<Transport>,
)> {
    let (runtime, endpoint, transport) = connect_transport(args)?;
    let client = ClientSession::connect(transport, &client_config(), &FakeSigner)
        .map_err(|e| anyhow!("ClientSession::connect: {e:?}"))?;
    println!(
        "CLIENT_READY session_id={} codec={} {}x{}",
        client.session.session_id, client.ready.codec, client.ready.width, client.ready.height
    );
    Ok((runtime, endpoint, client))
}

fn run_probe(args: &[String]) -> Result<()> {
    let (_runtime, _endpoint, client) = connect_client(args)?;
    println!(
        "PROBE version={} session_id={} codec={}",
        client.session.version, client.session.session_id, client.ready.codec
    );
    Ok(())
}

fn ping_session(client: &mut ClientSession<Transport>, started: Instant) -> Result<()> {
    client
        .send_control(&ControlMessage::Ping(Ping {
            seq: 7,
            ts_ms: now_ms(),
        }))
        .map_err(|e| anyhow!("send Ping: {e:?}"))?;

    for _ in 0..16 {
        match client.recv().map_err(|e| anyhow!("recv: {e:?}"))? {
            PlaneEvent::Control(ControlMessage::Pong(pong)) => {
                println!("PONG seq={} rtt_ms={}", pong.seq, pong.rtt_ms);
                return Ok(());
            }
            PlaneEvent::Control(msg) => {
                println!("CLIENT_CONTROL {}", control_name(&msg));
            }
            PlaneEvent::Frame(frame) => {
                if frame.channel == CH_VIDEO && frame.type_id == type_id::video::VIDEO_FRAME {
                    println!(
                        "CLIENT_VIDEO first_video_us={} bytes={}",
                        started.elapsed().as_micros(),
                        frame.payload.len()
                    );
                } else {
                    println!(
                        "CLIENT_FRAME channel={} type={} bytes={}",
                        frame.channel,
                        frame.type_id,
                        frame.payload.len()
                    );
                }
            }
        }
    }
    bail!("no Pong received")
}

fn run_client(args: &[String]) -> Result<()> {
    let attempts: u32 = arg_value(args, "--reconnect")
        .unwrap_or_else(|| "1".into())
        .parse()
        .context("--reconnect")?;
    if attempts == 0 {
        bail!("--reconnect must be >= 1");
    }
    let drop_first = args.iter().any(|a| a == "--drop-first");
    let cfg = client_config();
    let mut resume_state: Option<ClientResumeState> = None;
    let policy = ReconnectPolicy::new(attempts, Duration::from_millis(100), Duration::from_secs(2));
    run_with_reconnect(policy, |attempt| {
        if attempt > 1 {
            println!("CLIENT_RECONNECT_ATTEMPT {attempt}");
        }
        let started = Instant::now();
        let (runtime, endpoint, transport) =
            connect_transport(args).map_err(|e| io::Error::other(format!("{e:#}")))?;
        let mut client = match resume_state.clone() {
            Some(state) => {
                println!(
                    "CLIENT_RESUME_ATTEMPT session_id={}",
                    state.session.session_id
                );
                ClientSession::resume_or_connect_from_state(transport, &cfg, &FakeSigner, state)
                    .map_err(|e| io::Error::other(format!("resume_or_connect: {e:?}")))?
            }
            None => ClientSession::connect(transport, &cfg, &FakeSigner)
                .map_err(|e| io::Error::other(format!("connect: {e:?}")))?,
        };
        println!(
            "CLIENT_READY session_id={} codec={} {}x{}",
            client.session.session_id, client.ready.codec, client.ready.width, client.ready.height
        );
        println!("CLIENT_TIMING ready_us={}", started.elapsed().as_micros());
        let result = ping_session(&mut client, started);
        resume_state = Some(client.resume_state());
        let result = if drop_first && attempt == 1 && result.is_ok() {
            let _ = client.io.close();
            Err(io::Error::other("forced retry after first Pong"))
        } else {
            result.map_err(|e| io::Error::other(format!("{e:#}")))
        };
        drop(client);
        drop(endpoint);
        drop(runtime);
        result
    })
    .map_err(|e| anyhow!("{e}"))?;
    Ok(())
}

fn run_recv_file(args: &[String]) -> Result<()> {
    let out = arg_value(args, "--out")
        .map(std::path::PathBuf::from)
        .ok_or_else(|| anyhow!("--out is required"))?;
    let size: u64 = arg_value(args, "--size")
        .ok_or_else(|| anyhow!("--size is required"))?
        .parse()
        .context("--size")?;
    let block_override = arg_value(args, "--block")
        .map(|value| value.parse::<u32>().context("--block"))
        .transpose()?;
    let adaptive = !args.iter().any(|a| a == "--fixed-file");
    let rtt_ms: u32 = arg_value(args, "--file-rtt-ms")
        .unwrap_or_else(|| "50".into())
        .parse()
        .context("--file-rtt-ms")?;
    let kbps: u32 = arg_value(args, "--file-kbps")
        .unwrap_or_else(|| "100000".into())
        .parse()
        .context("--file-kbps")?;
    let (block, credit) = if let Some(block) = block_override {
        (block, 8)
    } else if adaptive {
        let config = FileWindowConfig::adaptive(size, rtt_ms, kbps)?;
        (config.block_size, config.credit)
    } else {
        (64 << 10, 8)
    };
    let zstd = args.iter().any(|a| a == "--zstd");
    let level: i32 = arg_value(args, "--level")
        .unwrap_or_else(|| "3".into())
        .parse()
        .context("--level")?;
    let (_runtime, _endpoint, mut client) = connect_client(args)?;
    let mut sink = FileRecvSink::create(&out, size, block, credit)?;
    println!(
        "CLIENT_RECV_READY out={} size={} block={} credit={} zstd={} level={}",
        out.display(),
        size,
        block,
        credit,
        zstd,
        level
    );
    let end = if zstd {
        client
            .recv_file_chunks_zstd(|chunk| sink.accept_zstd(chunk).map_err(|e| e.to_string()))
            .map_err(|e| anyhow!("recv_file_chunks_zstd: {e:?}"))?
    } else {
        client
            .recv_file_chunks(|chunk| sink.accept(chunk).map_err(|e| e.to_string()))
            .map_err(|e| anyhow!("recv_file_chunks: {e:?}"))?
    };
    sink.finish(end.clone())?;
    client
        .send_control(&ControlMessage::Ping(Ping {
            seq: u32::MAX,
            ts_ms: 0,
        }))
        .map_err(|e| anyhow!("send_file_completion: {e:?}"))?;
    client
        .flush()
        .map_err(|e| anyhow!("flush_file_completion: {e:?}"))?;
    println!(
        "CLIENT_RECV_OK out={} size={} sha256={}",
        out.display(),
        size,
        hex(&end.sha256)
    );
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn run_send_file(args: &[String]) -> Result<()> {
    let path = arg_value(args, "--path")
        .map(std::path::PathBuf::from)
        .ok_or_else(|| anyhow!("--path is required"))?;
    let block: u32 = arg_value(args, "--block")
        .unwrap_or_else(|| (64 << 10).to_string())
        .parse()
        .context("--block")?;
    let size = std::fs::metadata(&path)
        .with_context(|| format!("stat {}", path.display()))?
        .len();
    let zstd = args.iter().any(|a| a == "--zstd");
    let level: i32 = arg_value(args, "--level")
        .unwrap_or_else(|| "3".into())
        .parse()
        .context("--level")?;
    let adaptive = !args.iter().any(|a| a == "--fixed-file");
    let rtt_ms: u32 = arg_value(args, "--file-rtt-ms")
        .unwrap_or_else(|| "50".into())
        .parse()
        .context("--file-rtt-ms")?;
    let kbps: u32 = arg_value(args, "--file-kbps")
        .unwrap_or_else(|| "100000".into())
        .parse()
        .context("--file-kbps")?;
    let (_runtime, _endpoint, mut client) = connect_client(args)?;
    let mut stream = if adaptive {
        FileSendStream::open_adaptive(&path, rtt_ms, kbps)?
    } else {
        FileSendStream::open(&path, block, 8)?
    };
    let actual_block = stream.window().config().block_size;
    let actual_credit = stream.window().config().credit;
    println!(
        "CLIENT_FILE_START path={} size={} block={} credit={} adaptive={} rtt_ms={} kbps={} zstd={} level={}",
        path.display(),
        size,
        actual_block,
        actual_credit,
        adaptive,
        rtt_ms,
        kbps,
        zstd,
        level
    );

    loop {
        let mut sent = false;
        if zstd {
            while let Some(chunk) = stream.next_chunk_zstd(level)? {
                client
                    .send_file_chunk_zstd(&chunk)
                    .map_err(|e| anyhow!("send_file_chunk_zstd: {e:?}"))?;
                sent = true;
            }
        } else {
            while let Some(chunk) = stream.next_chunk()? {
                client
                    .send_file_chunk(&chunk)
                    .map_err(|e| anyhow!("send_file_chunk: {e:?}"))?;
                sent = true;
            }
        }
        if stream.is_complete() {
            let end = stream.finish()?;
            client
                .send_file_end(&end)
                .map_err(|e| anyhow!("send_file_end: {e:?}"))?;
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if Instant::now() >= deadline {
                    bail!("timed out waiting for file completion");
                }
                match client.recv_timeout(Duration::from_millis(500)) {
                    Ok(PlaneEvent::Control(ControlMessage::Ping(ping))) if ping.seq == u32::MAX => {
                        break;
                    }
                    Ok(_) => continue,
                    Err(ClientError::Io(e)) if e.kind() == io::ErrorKind::WouldBlock => continue,
                    Err(e) => return Err(anyhow!("recv file completion: {e:?}")),
                }
            }
            println!("CLIENT_FILE_OK path={} size={}", path.display(), size);
            return Ok(());
        }
        if sent {
            continue;
        }

        loop {
            match client.recv().map_err(|e| anyhow!("recv file ack: {e:?}"))? {
                PlaneEvent::Frame(frame)
                    if frame.channel == CH_FILE && frame.type_id == type_id::file::FILE_ACK =>
                {
                    let ack = FileAck::decode(&frame.payload)
                        .map_err(|e| anyhow!("FileAck::decode: {e}"))?;
                    stream.on_ack(ack)?;
                    break;
                }
                PlaneEvent::Control(msg) => {
                    println!("CLIENT_FILE_CONTROL {}", control_name(&msg));
                }
                PlaneEvent::Frame(frame) => {
                    println!(
                        "CLIENT_FILE_SKIP channel={} type={} bytes={}",
                        frame.channel,
                        frame.type_id,
                        frame.payload.len()
                    );
                }
            }
        }
    }
}

fn control_name(msg: &ControlMessage) -> &'static str {
    match msg {
        ControlMessage::Ping(_) => "Ping",
        ControlMessage::Pong(_) => "Pong",
        ControlMessage::HostStats(_) => "HostStats",
        ControlMessage::VideoReady(_) => "VideoReady",
        ControlMessage::VideoConfig(_) => "VideoConfig",
        _ => "other",
    }
}

fn multi_enabled(args: &[String]) -> bool {
    if args.iter().any(|a| a == "--multistream") {
        return true;
    }
    DEFAULT_MULTISTREAM && !args.iter().any(|a| a == "--single-stream")
}

fn arg_value(args: &[String], name: &str) -> Option<String> {
    args.windows(2)
        .find(|pair| pair[0] == name)
        .map(|pair| pair[1].clone())
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("server") => run_server(&args),
        Some("client") => run_client(&args),
        Some("probe") => run_probe(&args),
        Some("send-file") => run_send_file(&args),
        Some("recv-file") => run_recv_file(&args),
        _ => bail!("usage: lan_probe server|client|probe|send-file|recv-file [--bind ADDR] [--addr ADDR] [--cert FILE] [--key FILE] [--ca FILE] [--out FILE --size N] [--source FILE] [--path FILE] [--block N] [--fixed-file] [--file-rtt-ms N] [--file-kbps N] [--single-stream]"),
    }
}

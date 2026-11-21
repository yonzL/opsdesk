//! 真实 QUIC 上跑完整协议握手/协商，验证 `aerlyn_wire::Connection` 适配层。

use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use aerlyn_wire::{
    bit_depth, chroma, ClientConfig as HandshakeClientConfig, Codec, CodecCap, CodecConfig,
    ControlMessage, InputBatch, InputEvent, Ping, PlaneMessage, Pong, ServerConfig, Signer,
    TicketStore, Verifier, VideoConfig,
};
use opsdesk_client_core::watchdog::{
    run_session_with_watchdog, SessionRunError, WatchdogPolicy, WatchdogSession,
};
use opsdesk_client_core::{ClientConfig, ClientError, ClientResumeState, ClientSession, Heartbeat};
use opsdesk_net::sync_conn::QuicConnection;
use opsdesk_net::{client_endpoint, server_endpoint, DecodedPlaneEvent, TestVerifier};
use opsdesk_service::{HostSession, ServiceConfig};

struct FakeSigner;
impl Signer for FakeSigner {
    fn sign(&self, _transcript: &[u8]) -> Vec<u8> {
        vec![0xAB; 64]
    }
}

struct FakeVerifier;
impl Verifier for FakeVerifier {
    fn verify(&self, _transcript: &[u8], signature: &[u8]) -> bool {
        signature == vec![0xAB; 64]
    }
}

fn configs() -> (ServiceConfig, ClientConfig) {
    let service = ServiceConfig {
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
        frame_id: 100,
        frame_payload: vec![1, 2, 3],
    };
    let client = ClientConfig {
        handshake: HandshakeClientConfig {
            version: 400,
            public_key: vec![7; 32],
            caps: 0x3,
            caps_required: 0,
            codec_caps: vec![CodecCap::new(Codec::H264)],
            actor_host: "quic-client".into(),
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
    };
    (service, client)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn host_and_client_handshake_over_real_quic() {
    let server = server_endpoint().unwrap();
    let addr = server.local_addr().unwrap();
    let client = client_endpoint(TestVerifier::new(true)).unwrap();

    let server_task = tokio::spawn(async move {
        let incoming = server.accept().await.unwrap();
        let conn = incoming.await.unwrap();
        QuicConnection::accept_async(conn).await.unwrap()
    });

    let client_conn = client.connect(addr, "localhost").unwrap().await.unwrap();
    let client_conn = QuicConnection::open_async(client_conn).await.unwrap();

    let (service_cfg, client_cfg) = configs();
    // 先让客户端线程写出 Hello，QUIC 的 bidi 流才会在服务端可见。
    let client_thread =
        thread::spawn(move || ClientSession::connect(client_conn, &client_cfg, &FakeSigner));
    let server_conn = server_task.await.unwrap();
    let server_thread =
        thread::spawn(move || HostSession::accept(server_conn, &service_cfg, &FakeVerifier));

    let host = server_thread.join().unwrap().unwrap();
    let client = client_thread.join().unwrap().unwrap();

    assert_eq!(host.session.session_id, 42);
    assert_eq!(client.ready.codec, Codec::H264.id());
    assert_eq!(client.ready.width, 1920);
    assert_eq!(client.ready.height, 1080);
}

struct ResumeOnceSession {
    inner: Option<ClientSession<QuicConnection>>,
    state: ClientResumeState,
    _endpoint: Option<quinn::Endpoint>,
}

impl WatchdogSession for ResumeOnceSession {
    type Event = DecodedPlaneEvent;
    type State = ClientResumeState;

    fn recv_event(&mut self) -> Result<Self::Event, ClientError> {
        match self.inner.as_mut() {
            Some(session) => session.recv_decoded(),
            None => Err(ClientError::Protocol("simulated cable pull".into())),
        }
    }

    fn resume_state(&self) -> Self::State {
        self.state.clone()
    }
}

struct UdpProxy {
    addr: SocketAddr,
    paused: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    handles: Vec<thread::JoinHandle<()>>,
}

impl UdpProxy {
    fn spawn(server: SocketAddr) -> Self {
        Self::spawn_with(server, 0, 0)
    }

    fn spawn_with(server: SocketAddr, loss_percent: u32, delay_ms: u64) -> Self {
        let front = UdpSocket::bind("127.0.0.1:0").unwrap();
        let back = UdpSocket::bind("127.0.0.1:0").unwrap();
        for socket in [&front, &back] {
            socket
                .set_read_timeout(Some(Duration::from_millis(20)))
                .unwrap();
        }
        let addr = front.local_addr().unwrap();
        let paused = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let client = Arc::new(Mutex::new(None::<SocketAddr>));
        let front_to_server = front.try_clone().unwrap();
        let back_from_server = back.try_clone().unwrap();
        let paused_up = paused.clone();
        let stop_up = stop.clone();
        let client_up = client.clone();
        let up = thread::spawn(move || {
            let mut buf = [0u8; 65535];
            let mut count = 0u32;
            while !stop_up.load(Ordering::SeqCst) {
                match front_to_server.recv_from(&mut buf) {
                    Ok((n, from)) => {
                        *client_up.lock().unwrap() = Some(from);
                        count = count.wrapping_add(1);
                        let lost = loss_percent > 0 && count % 100 < loss_percent;
                        if !paused_up.load(Ordering::SeqCst) && !lost {
                            if delay_ms > 0 {
                                thread::sleep(Duration::from_millis(delay_ms));
                            }
                            let _ = back_from_server.send_to(&buf[..n], server);
                        }
                    }
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            || e.kind() == std::io::ErrorKind::TimedOut => {}
                    Err(_) => break,
                }
            }
        });
        let front_to_client = front.try_clone().unwrap();
        let back_listener = back.try_clone().unwrap();
        let paused_down = paused.clone();
        let stop_down = stop.clone();
        let client_down = client.clone();
        let down = thread::spawn(move || {
            let mut buf = [0u8; 65535];
            let mut count = 0u32;
            while !stop_down.load(Ordering::SeqCst) {
                match back_listener.recv_from(&mut buf) {
                    Ok((n, _)) => {
                        count = count.wrapping_add(1);
                        let lost = loss_percent > 0 && count % 100 < loss_percent;
                        if !paused_down.load(Ordering::SeqCst) && !lost {
                            if delay_ms > 0 {
                                thread::sleep(Duration::from_millis(delay_ms));
                            }
                            if let Some(client) = *client_down.lock().unwrap() {
                                let _ = front_to_client.send_to(&buf[..n], client);
                            }
                        }
                    }
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            || e.kind() == std::io::ErrorKind::TimedOut => {}
                    Err(_) => break,
                }
            }
        });
        Self {
            addr,
            paused,
            stop,
            handles: vec![up, down],
        }
    }

    fn pause(&self) {
        self.paused.store(true, Ordering::SeqCst);
    }

    fn resume(&self) {
        self.paused.store(false, Ordering::SeqCst);
    }
}

impl Drop for UdpProxy {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        for handle in self.handles.drain(..) {
            let _ = handle.join();
        }
    }
}

fn wait_for_ping(client: &mut ClientSession<QuicConnection>, seq: u32, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        match client.recv_decoded() {
            Ok(DecodedPlaneEvent::Control(ControlMessage::Ping(ping))) if ping.seq == seq => {
                return true;
            }
            Ok(_) => {}
            Err(_) => return false,
        }
    }
    false
}

#[test]
fn quic_survives_two_second_udp_blackout() {
    let (service_cfg, client_cfg) = configs();
    let (addr_tx, addr_rx) = mpsc::channel();
    let (first_ping_tx, first_ping_rx) = mpsc::channel();
    let (resume_tx, resume_rx) = mpsc::channel();
    let server_thread = thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let server = rt.block_on(async { server_endpoint() }).unwrap();
        addr_tx.send(server.local_addr().unwrap()).unwrap();
        let handle = rt.handle().clone();
        let incoming = handle.block_on(server.accept()).unwrap();
        let conn = handle.block_on(async move { incoming.await }).unwrap();
        let q = QuicConnection::accept(conn, handle).unwrap();
        let mut host = HostSession::accept(q, &service_cfg, &FakeVerifier).unwrap();
        host.send_control(&ControlMessage::Ping(Ping { seq: 1, ts_ms: 0 }))
            .unwrap();
        first_ping_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        resume_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        host.send_control(&ControlMessage::Ping(Ping { seq: 2, ts_ms: 0 }))
            .unwrap();
        thread::sleep(Duration::from_millis(500));
    });

    let server_addr = addr_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let proxy = UdpProxy::spawn(server_addr);
    let client_rt = tokio::runtime::Runtime::new().unwrap();
    let endpoint = client_rt
        .block_on(async { client_endpoint(TestVerifier::new(true)) })
        .unwrap();
    let conn = client_rt
        .block_on(async { endpoint.connect(proxy.addr, "localhost").unwrap().await })
        .unwrap();
    let q = QuicConnection::open(conn, client_rt.handle().clone()).unwrap();
    let mut client = ClientSession::connect(q, &client_cfg, &FakeSigner).unwrap();
    assert!(wait_for_ping(&mut client, 1, Duration::from_secs(5)));
    client
        .send_control(&ControlMessage::Pong(Pong {
            seq: 1,
            ts_ms: 0,
            rtt_ms: 0,
        }))
        .unwrap();
    first_ping_tx.send(()).unwrap();

    proxy.pause();
    thread::sleep(Duration::from_secs(2));
    proxy.resume();
    resume_tx.send(()).unwrap();

    assert!(wait_for_ping(&mut client, 2, Duration::from_secs(8)));
    client
        .send_control(&ControlMessage::Pong(Pong {
            seq: 2,
            ts_ms: 0,
            rtt_ms: 0,
        }))
        .unwrap();
    server_thread.join().unwrap();
}

#[test]
#[ignore = "15 s heartbeat blackhole regression"]
fn heartbeat_detects_15s_udp_blackhole() {
    let (service_cfg, client_cfg) = configs();
    let (addr_tx, addr_rx) = mpsc::channel();
    let (stop_tx, stop_rx) = mpsc::channel();
    let server_thread = thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let server = rt.block_on(async { server_endpoint() }).unwrap();
        addr_tx.send(server.local_addr().unwrap()).unwrap();
        let handle = rt.handle().clone();
        let incoming = handle.block_on(server.accept()).unwrap();
        let conn = handle.block_on(async move { incoming.await }).unwrap();
        let q = QuicConnection::accept(conn, handle).unwrap();
        let _host = HostSession::accept(q, &service_cfg, &FakeVerifier).unwrap();
        let _ = stop_rx.recv_timeout(Duration::from_secs(25));
    });

    let server_addr = addr_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let proxy = UdpProxy::spawn(server_addr);
    let client_rt = tokio::runtime::Runtime::new().unwrap();
    let endpoint = client_rt
        .block_on(async { client_endpoint(TestVerifier::new(true)) })
        .unwrap();
    let conn = client_rt
        .block_on(async { endpoint.connect(proxy.addr, "localhost").unwrap().await })
        .unwrap();
    let q = QuicConnection::open(conn, client_rt.handle().clone()).unwrap();
    let mut client = ClientSession::connect(q, &client_cfg, &FakeSigner).unwrap();

    let start = Instant::now();
    let mut heartbeat = Heartbeat::new(5_000, 3);
    proxy.pause();
    assert_eq!(client.heartbeat_poll(&mut heartbeat, 0).unwrap(), Some(1));
    let mut detected_at = None;
    while start.elapsed() < Duration::from_secs(16) {
        thread::sleep(Duration::from_millis(250));
        let now = start.elapsed().as_millis() as u64;
        match client.heartbeat_poll(&mut heartbeat, now) {
            Ok(_) => {}
            Err(ClientError::Protocol(message)) => {
                assert!(message.contains("heartbeat timeout"), "{message}");
                detected_at = Some(start.elapsed());
                break;
            }
            Err(other) => panic!("expected heartbeat timeout, got {other:?}"),
        }
    }
    let detected_at = detected_at.expect("heartbeat did not detect blackhole");
    assert!(
        detected_at <= Duration::from_millis(15_500),
        "detected too late: {detected_at:?}"
    );
    assert_eq!(heartbeat.detection_bound_ms(), 15_000);
    let _ = stop_tx.send(());
    server_thread.join().unwrap();
}

#[test]
fn quic_tolerates_two_percent_loss_and_40ms_rtt() {
    let (service_cfg, client_cfg) = configs();
    let (addr_tx, addr_rx) = mpsc::channel();
    let server_thread = thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let server = rt.block_on(async { server_endpoint() }).unwrap();
        addr_tx.send(server.local_addr().unwrap()).unwrap();
        let handle = rt.handle().clone();
        let incoming = handle.block_on(server.accept()).unwrap();
        let conn = handle.block_on(async move { incoming.await }).unwrap();
        let q = QuicConnection::accept(conn, handle).unwrap();
        let mut host = HostSession::accept(q, &service_cfg, &FakeVerifier).unwrap();
        loop {
            match host.recv_decoded().unwrap() {
                DecodedPlaneEvent::Plane(PlaneMessage::Input(batch)) if batch.seq == 1 => break,
                _ => {}
            }
        }
        host.send_control(&ControlMessage::Ping(Ping { seq: 7, ts_ms: 0 }))
            .unwrap();
        for i in 1..=30 {
            host.send_video(i, i as u64 * 16_666, true, &[0u8; 1024])
                .unwrap();
            thread::sleep(Duration::from_millis(10));
        }
        thread::sleep(Duration::from_millis(500));
    });

    let server_addr = addr_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let proxy = UdpProxy::spawn_with(server_addr, 2, 20);
    let client_rt = tokio::runtime::Runtime::new().unwrap();
    let endpoint = client_rt
        .block_on(async { client_endpoint(TestVerifier::new(true)) })
        .unwrap();
    let conn = client_rt
        .block_on(async { endpoint.connect(proxy.addr, "localhost").unwrap().await })
        .unwrap();
    let q = QuicConnection::open(conn, client_rt.handle().clone()).unwrap();
    let mut client = ClientSession::connect(q, &client_cfg, &FakeSigner).unwrap();

    let start = Instant::now();
    client
        .send_input(&InputBatch {
            seq: 1,
            ts_us: 0,
            monitor: 0,
            events: vec![InputEvent::Move { x: 10, y: 20 }],
        })
        .unwrap();

    let mut frames = 0;
    let mut ping_rtt = None;
    let deadline = start + Duration::from_secs(3);
    while Instant::now() < deadline && (frames < 30 || ping_rtt.is_none()) {
        match client.recv_decoded() {
            Ok(DecodedPlaneEvent::Plane(PlaneMessage::VideoFrame { .. })) => frames += 1,
            Ok(DecodedPlaneEvent::Control(ControlMessage::Ping(ping))) if ping.seq == 7 => {
                ping_rtt = Some(start.elapsed());
                client
                    .send_control(&ControlMessage::Pong(Pong {
                        seq: 7,
                        ts_ms: 0,
                        rtt_ms: 0,
                    }))
                    .unwrap();
            }
            Ok(_) => {}
            Err(e) => panic!("lossy session failed: {e:?}"),
        }
    }
    assert_eq!(frames, 30, "video frames must recover under 2% loss");
    let rtt = ping_rtt.expect("ping must return under 2% loss");
    eprintln!(
        "loss=2% rtt_target=40ms input_rtt={}ms video_frames={frames}",
        rtt.as_millis()
    );
    assert!(
        rtt >= Duration::from_millis(20),
        "injected RTT did not materialize: {rtt:?}"
    );
    assert!(
        rtt < Duration::from_millis(500),
        "input/control round trip too slow: {rtt:?}"
    );
    server_thread.join().unwrap();
}

#[test]
fn watchdog_resumes_real_quic_after_two_second_outage() {
    let (service_cfg, client_cfg) = configs();
    let resumed = Arc::new(AtomicBool::new(false));
    let resumed_server = resumed.clone();
    let (first_done_tx, first_done_rx) = mpsc::channel();
    let (addr_tx, addr_rx) = mpsc::channel();

    let server_thread = thread::spawn(move || {
        let server_rt = tokio::runtime::Runtime::new().unwrap();
        let server = server_rt.block_on(async { server_endpoint() }).unwrap();
        addr_tx.send(server.local_addr().unwrap()).unwrap();
        let server_handle = server_rt.handle().clone();
        let incoming = server_handle.block_on(server.accept()).unwrap();
        let conn = server_handle
            .block_on(async move { incoming.await })
            .unwrap();
        let q = QuicConnection::accept(conn, server_handle.clone()).unwrap();
        let mut store = TicketStore::new();
        let mut host = HostSession::accept_with_store(
            q,
            &service_cfg,
            &FakeVerifier,
            &mut store,
            1_000,
            [1; 16],
        )
        .unwrap();
        host.send_control(&ControlMessage::Ping(Ping { seq: 1, ts_ms: 0 }))
            .unwrap();
        first_done_rx.recv_timeout(Duration::from_secs(5)).unwrap();

        let snapshot = host.io.machine().snapshot();
        let selected = host.selected.clone();
        let session = host.session.clone();
        host.io.close().ok();
        drop(host);

        let incoming = server_handle.block_on(server.accept()).unwrap();
        let conn = server_handle
            .block_on(async move { incoming.await })
            .unwrap();
        let q = QuicConnection::accept(conn, server_handle.clone()).unwrap();
        let mut host = HostSession::resume_with_store(
            q, session, selected, snapshot, &mut store, 2_000, [2; 16],
        )
        .unwrap();
        resumed_server.store(true, Ordering::SeqCst);
        host.send_control(&ControlMessage::Ping(Ping { seq: 2, ts_ms: 0 }))
            .unwrap();
        thread::sleep(Duration::from_millis(300));
    });

    let addr = addr_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let client_rt = tokio::runtime::Runtime::new().unwrap();
    let first_endpoint = client_rt
        .block_on(async { client_endpoint(TestVerifier::new(true)) })
        .unwrap();
    let first_conn = client_rt
        .block_on(async { first_endpoint.connect(addr, "localhost").unwrap().await })
        .unwrap();
    let first_q = QuicConnection::open(first_conn, client_rt.handle().clone()).unwrap();
    let mut first = ClientSession::connect(first_q, &client_cfg, &FakeSigner).unwrap();
    let state = first.resume_state();
    first.io.close().ok();
    drop(first);
    first_done_tx.send(()).unwrap();

    let started = Instant::now();
    let connect_handle = client_rt.handle().clone();
    let connect_cfg = client_cfg;
    let result = run_session_with_watchdog(
        WatchdogPolicy::new(1, Duration::from_millis(10), Duration::from_millis(10)),
        ResumeOnceSession {
            inner: None,
            state,
            _endpoint: None,
        },
        move |state| {
            thread::sleep(Duration::from_secs(2));
            let endpoint = connect_handle
                .block_on(async { client_endpoint(TestVerifier::new(true)) })
                .map_err(|e| ClientError::Io(std::io::Error::other(e.to_string())))?;
            let conn = connect_handle
                .block_on(async { endpoint.connect(addr, "localhost").unwrap().await })
                .map_err(|e| ClientError::Io(std::io::Error::other(e.to_string())))?;
            let q = QuicConnection::open(conn, connect_handle.clone()).map_err(ClientError::Io)?;
            let session = ClientSession::resume_or_connect_from_state(
                q,
                &connect_cfg,
                &FakeSigner,
                state.clone(),
            )?;
            Ok(ResumeOnceSession {
                inner: Some(session),
                state: state.clone(),
                _endpoint: Some(endpoint),
            })
        },
        |session, event| {
            let DecodedPlaneEvent::Control(ControlMessage::Ping(ping)) = event else {
                return Err(ClientError::Protocol("expected Ping after resume".into()));
            };
            let inner = session
                .inner
                .as_mut()
                .ok_or_else(|| ClientError::Protocol("no resumed session".into()))?;
            inner.send_control(&ControlMessage::Pong(Pong {
                seq: ping.seq,
                ts_ms: ping.ts_ms,
                rtt_ms: 0,
            }))?;
            Err(ClientError::Protocol("test done".into()))
        },
    );
    assert!(matches!(result, Err(SessionRunError::Handler(_))));
    assert!(resumed.load(Ordering::SeqCst));
    assert!(started.elapsed() >= Duration::from_secs(2));
    server_thread.join().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn untrusted_certificate_is_rejected() {
    let server = server_endpoint().unwrap();
    let addr = server.local_addr().unwrap();
    let accept = tokio::spawn(async move {
        let _ = server.accept().await;
    });
    let client = client_endpoint(TestVerifier::new(false)).unwrap();
    let result = tokio::time::timeout(
        Duration::from_secs(3),
        client.connect(addr, "localhost").unwrap(),
    )
    .await;
    assert!(matches!(result, Ok(Err(_)) | Err(_)));
    accept.abort();
}

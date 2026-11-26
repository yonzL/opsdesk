//! 被控端独立进程的接线测试：真 ed25519 签名 + 指纹绑定 + 角色裁决。
//!
//! 与 `crates/opsdesk-service/tests/quic_host_runtime.rs` 的区别：那边用假签名器
//! 验"协议能跑"，这边用真密钥验"**谁的钥匙能进来、以什么角色进来**"。
//! 后者才是部署时真正会拦人的那一层（K1–K3）。

use std::net::SocketAddr;
use std::path::PathBuf;

use aerlyn_wire::session::Role;
use aerlyn_wire::{
    client_handshake, ClientConfig as HandshakeClientConfig, Codec, CodecCap, ControlMessage,
    FileList, Signer,
};
use opsdesk_host_core::FakeHost;
use opsdesk_host_app::{bind, serve_conn_with, Roles};
use opsdesk_identity::KeyPair;
use opsdesk_net::plane_conn::PlaneConnection;
use opsdesk_net::{client_endpoint, DecodedPlaneEvent, PlaneIo, TestVerifier};

/// 把 ed25519 密钥接成协议侧的签名器。
struct IdentitySigner(KeyPair);

impl Signer for IdentitySigner {
    fn sign(&self, transcript: &[u8]) -> Vec<u8> {
        self.0.sign(transcript).to_vec()
    }
}

fn client_config(key: &KeyPair) -> HandshakeClientConfig {
    HandshakeClientConfig {
        version: 400,
        public_key: key.public_bytes().to_vec(),
        caps: u64::MAX,
        caps_required: 0,
        codec_caps: vec![CodecCap::new(Codec::Raw)],
        actor_host: "opsdesk-host-test".into(),
        expected_host_fp: None,
    }
}

/// 起服务端，返回监听地址与 host 侧任务的句柄。
fn spawn_host(
    rt: &tokio::runtime::Runtime,
    roles: Roles,
) -> (SocketAddr, tokio::task::JoinHandle<anyhow::Result<()>>) {
    // quinn 的 `Endpoint::server` 需要 tokio 上下文，所以 bind 必须在 runtime 里做
    let (addr, endpoint, cfg) = rt.block_on(async {
        let bound = bind("127.0.0.1:0".parse().unwrap()).expect("bind");
        (
            bound.endpoint.local_addr().unwrap(),
            bound.endpoint,
            std::sync::Arc::new(bound.config),
        )
    });

    let handle = rt.spawn(async move {
        let incoming = endpoint.accept().await.expect("incoming");
        let conn = incoming.await.expect("quic conn");
        let th = tokio::runtime::Handle::current();
        tokio::task::spawn_blocking(move || {
            let backend = FakeHost::new();
            let root: PathBuf = backend.root().to_path_buf();
            serve_conn_with(conn, th, &cfg, &roles, backend, &root).map(|_| ())
        })
        .await
        .expect("join")
    });
    (addr, handle)
}

/// 连上去。endpoint 必须一起返回并保活，否则连接会被动关闭。
fn connect(rt: &tokio::runtime::Runtime, addr: SocketAddr) -> (quinn::Endpoint, quinn::Connection) {
    rt.block_on(async {
        let ep = client_endpoint(TestVerifier::new(true)).unwrap();
        let conn = ep.connect(addr, "opsdesk.local").unwrap().await.unwrap();
        (ep, conn)
    })
}

fn first_control(io: &mut PlaneIo<PlaneConnection>) -> ControlMessage {
    loop {
        match io.recv_decoded().expect("recv") {
            DecodedPlaneEvent::Control(m) => return m,
            DecodedPlaneEvent::Plane(_) => continue,
        }
    }
}

/// 收尾：先关客户端端点让服务端读到 EOF，再 abort 宿主任务。
///
/// 两个坑：`JoinHandle` 被丢弃不会取消任务；`spawn_blocking` 里的任务**不可取消**，
/// 而 `Runtime` 的析构会一直等它退出。`shutdown_timeout` 是唯一能保证测试不吊死
/// 的收尾方式（超时后阻塞线程被 detach，进程退出时一起回收）。
fn finish(
    rt: tokio::runtime::Runtime,
    host: tokio::task::JoinHandle<anyhow::Result<()>>,
    cep: quinn::Endpoint,
) {
    cep.close(0u32.into(), b"done");
    host.abort();
    rt.shutdown_timeout(std::time::Duration::from_millis(300));
}

#[test]
fn bound_control_key_gets_a_display_list_and_file_listing() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();

    let key = KeyPair::generate();
    let roles = Roles {
        control: vec![key.fingerprint()],
        monitor: Vec::new(),
    };
    let (addr, host) = spawn_host(&rt, roles);
    let (cep, conn) = connect(&rt, addr);

    let ch = rt.handle().clone();
    let outcome = rt.block_on(async {
        tokio::task::spawn_blocking(move || -> Result<(usize, u32), String> {
            let mut plane = PlaneConnection::open(conn, ch).map_err(|e| e.to_string())?;
            let signer = IdentitySigner(key);
            client_handshake(&mut plane, &client_config(&signer.0), &signer)
                .map_err(|e| format!("{e:?}"))?;
            let mut io = PlaneIo::new(plane, opsdesk_proto_side_client(), Role::Control);
            // DisplayList 是 require_streaming：不先进 Streaming 就会报 WrongState
            io.machine_mut()
                .begin_local_video(&aerlyn_wire::VideoConfig::default());

            // host 建会话后主动推 DisplayList（客户端没有"请求刷新"这条消息）
            let first = first_control(&mut io);
            let screens = match first {
                ControlMessage::DisplayList(l) => l.displays.len(),
                other => return Err(format!("expected DisplayList, got {other:?}")),
            };

            io.send_control(&ControlMessage::FileList(FileList {
                task_id: 7,
                dir: String::new(),
                offset: 0,
                limit: 50,
                show_hidden: false,
            }))
            .map_err(|e| e.to_string())?;
            let listing = first_control(&mut io);
            match listing {
                ControlMessage::FileListing(l) => {
                    assert_eq!(l.task_id, 7);
                    Ok((screens, l.total))
                }
                other => Err(format!("expected FileListing, got {other:?}")),
            }
        })
        .await
        .expect("join")
    });

    let (screens, total) = outcome.expect("client session");
    assert_eq!(screens, 2, "FakeHost 有两块屏");
    assert_eq!(total, 3, "FakeHost 根目录有 sub/a.txt/b.bin");
    finish(rt, host, cep);
}

#[test]
fn unbonded_key_is_refused() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();

    // 服务端绑的是别人的指纹
    let other = KeyPair::generate();
    let roles = Roles {
        control: vec![other.fingerprint()],
        monitor: Vec::new(),
    };
    let (addr, host) = spawn_host(&rt, roles);
    let (cep, conn) = connect(&rt, addr);

    let key = KeyPair::generate();
    let ch = rt.handle().clone();
    let result = rt.block_on(async {
        tokio::task::spawn_blocking(move || -> Result<u16, String> {
            let mut plane = PlaneConnection::open(conn, ch).map_err(|e| e.to_string())?;
            let signer = IdentitySigner(key);
            // `client_handshake` 是乐观的：Auth 发出去就返回 Ok，服务端的裁决要到
            // 下一条消息才看得到（Bye{SignatureInvalid} 由服务端补发）。
            client_handshake(&mut plane, &client_config(&signer.0), &signer)
                .map_err(|e| format!("{e:?}"))?;
            let mut io = PlaneIo::new(plane, opsdesk_proto_side_client(), Role::Control);
            io.machine_mut()
                .begin_local_video(&aerlyn_wire::VideoConfig::default());
            match first_control(&mut io) {
                ControlMessage::Bye(b) => Ok(b.code),
                other => Err(format!("expected Bye, got {other:?}")),
            }
        })
        .await
        .expect("join")
    });

    assert_eq!(
        result.expect("unbound key must be cut off"),
        aerlyn_wire::ErrorCode::SignatureInvalid.code(),
        "未绑定的公钥必须收到 SignatureInvalid"
    );
    finish(rt, host, cep);
}

#[test]
fn monitor_key_is_admitted() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();

    let key = KeyPair::generate();
    let roles = Roles {
        control: vec![KeyPair::generate().fingerprint()],
        monitor: vec![key.fingerprint()],
    };
    let (addr, host) = spawn_host(&rt, roles);
    let (cep, conn) = connect(&rt, addr);

    let ch = rt.handle().clone();
    let result = rt.block_on(async {
        tokio::task::spawn_blocking(move || -> Result<usize, String> {
            let mut plane = PlaneConnection::open(conn, ch).map_err(|e| e.to_string())?;
            let signer = IdentitySigner(key);
            client_handshake(&mut plane, &client_config(&signer.0), &signer)
                .map_err(|e| format!("{e:?}"))?;
            // 监视角色同样能看画面，所以显示器列表照发
            let mut io = PlaneIo::new(plane, opsdesk_proto_side_client(), Role::Monitor);
            io.machine_mut()
                .begin_local_video(&aerlyn_wire::VideoConfig::default());
            match first_control(&mut io) {
                ControlMessage::DisplayList(l) => Ok(l.displays.len()),
                other => Err(format!("expected DisplayList, got {other:?}")),
            }
        })
        .await
        .expect("join")
    });

    assert_eq!(result.expect("monitor session"), 2);
    finish(rt, host, cep);
}

/// 客户端侧的 `Side`：`aerlyn_wire::Side::Client`。
fn opsdesk_proto_side_client() -> aerlyn_wire::Side {
    aerlyn_wire::Side::Client
}

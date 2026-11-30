//! 被控端权威审计：监视角色发写请求，被控端要拒，并且**在它自己那侧**留下证据。
//!
//! 守的是 `docs/known-issues.md` 第 3 条——审计原来只在控制端，由被审计方自己写，
//! 连不上或被拒的情况记不全。这条测试证明被控端会把"谁、什么角色、想做什么、结果"
//! 写进 `<exe>\audit\audit-YYYY-MM-DD.log`，一行一条 JSON。
//!
//! 走真 QUIC：握手 → 组一个 `Role::Monitor` 的运行时 → 客户端发 `FileOffer`（写类请求）
//! → 被控端回 `PolicyDenied` → 关掉后读审计文件。

#![cfg(windows)]

use aerlyn_wire::session::Role;
use aerlyn_wire::{
    client_handshake, ClientConfig as HandshakeClientConfig, Codec, CodecCap, ControlMessage,
    FileOffer, ServerConfig, Side, Signer, Verifier,
};
use opsdesk_host::FakeHost;
use opsdesk_net::plane_conn::PlaneConnection;
use opsdesk_net::{client_endpoint, server_endpoint, PlaneIo, TestVerifier};
use opsdesk_service::audit::{Audit, Record};
use opsdesk_service::runtime::{serve_loop, HostRuntime};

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

fn server_config() -> ServerConfig {
    ServerConfig {
        version: 400,
        host_fp: vec![9; 32],
        nonce: vec![1; 32],
        caps: 0x3,
        session_id: 9201,
        token: vec![3; 32],
        resume_ticket: None,
    }
}

fn client_config() -> HandshakeClientConfig {
    HandshakeClientConfig {
        version: 400,
        public_key: vec![7; 32],
        caps: 0x3,
        caps_required: 0,
        codec_caps: vec![CodecCap::new(Codec::H264)],
        actor_host: "quic-audit-client".into(),
        expected_host_fp: None,
    }
}

fn read_records(dir: &std::path::Path) -> Vec<Record> {
    let path = dir.join(Audit::file_name(&opsdesk_service::audit::today()));
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    text.lines()
        .filter_map(|l| serde_json::from_str::<Record>(l).ok())
        .collect()
}

#[test]
fn a_monitor_write_attempt_is_denied_and_audited_on_the_host() {
    let dir = std::env::temp_dir().join(format!("opsdesk-audit-it-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let audit = std::sync::Arc::new(std::sync::Mutex::new(
        Audit::open(&dir).expect("审计目录"),
    ));
    let dir_for_read = dir.clone();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();

    rt.block_on(async {
        let server = server_endpoint().unwrap();
        let addr = server.local_addr().unwrap();
        let client_ep = client_endpoint(TestVerifier::new(true)).unwrap();

        let accept = tokio::spawn(async move { server.accept().await.unwrap().await.unwrap() });
        let client_conn = client_ep.connect(addr, "localhost").unwrap().await.unwrap();
        let server_conn = accept.await.unwrap();

        let handle = tokio::runtime::Handle::current();
        // 被控端：监视角色 + 审计。`serve_loop` 会一直转到对端断开。
        let host = tokio::task::spawn_blocking(move || -> Result<(), String> {
            let mut plane = PlaneConnection::accept(server_conn, handle).map_err(|e| e.to_string())?;
            // 握手必须由我们自己做——`serve_session` 里那一步在这里没有替我们跑。
            aerlyn_wire::server_handshake(&mut plane, &server_config(), &FakeVerifier)
                .map_err(|e| format!("{e:?}"))?;
            let backend = FakeHost::new();
            let root = backend.root().to_path_buf();
            let io = PlaneIo::new(plane, Side::Host, Role::Monitor);
            let mut runtime = HostRuntime::new(io, backend, root)
                .with_role(Role::Monitor)
                .with_peer("127.0.0.1:5555", "SHA256:test-fp")
                .with_audit(audit);
            runtime.note(
                "session.open",
                "session 9201",
                "ok",
                "监视（只读）",
            );
            runtime.push_display_list().map_err(|e| format!("{e:?}"))?;
            serve_loop(&mut runtime).map_err(|e| format!("{e:?}"))
        });

        let ch = tokio::runtime::Handle::current();
        let client = tokio::task::spawn_blocking(move || -> Result<String, String> {
            let mut plane = PlaneConnection::open(client_conn, ch).map_err(|e| e.to_string())?;
            client_handshake(&mut plane, &client_config(), &FakeSigner)
                .map_err(|e| format!("{e:?}"))?;
            let mut io = PlaneIo::new(plane, Side::Client, Role::Control);
            // 裸 PlaneIo 停在 Init 态，会以 `Protocol("expected Challenge")` 拒掉业务消息。
            // 按正常客户端流程先把状态机推到视频态（握手的四条消息由 PlaneConnection 内部的
            // 机器处理，这里只需要显式声明进入视频阶段）。
            let cfg = aerlyn_wire::VideoConfig {
                req_id: 1,
                display: 1,
                codec_pref: vec![Codec::H264.id()],
                max_fps: 30,
                max_kbps: 4_000,
                active: true,
                ..aerlyn_wire::VideoConfig::default()
            };
            io.machine_mut().begin_local_video(&cfg);

            // 写类请求：上传一个文件。监视角色不该被允许。
            io.send_control(&ControlMessage::FileOffer(FileOffer {
                task_id: 77,
                dir: ".".into(),
                name: "denied.txt".into(),
                size: 1,
                sha256: vec![0; 32],
                block_size: 1 << 20,
                credit: 8,
                block_sha_root: Vec::new(),
                mtime_ms: 0,
                conflict: 0,
                compress: false,
                resume: false,
                extensions: Vec::new(),
            }))
            .map_err(|e| e.to_string())?;

            let mut guard = 0;
            let mut seen = String::new();
            while guard < 200 {
                guard += 1;
                match io.recv_decoded() {
                    Ok(opsdesk_net::DecodedPlaneEvent::Control(ControlMessage::Error(e))) => {
                        seen = format!("{e:?}");
                        break;
                    }
                    Ok(_) => {}
                    Err(e) => return Err(format!("等拒绝时出错：{e}")),
                }
            }
            if seen.is_empty() {
                return Err("没有收到 Error：监视角色的写请求必须被拒".into());
            }
            Ok(seen)
        });

        let client_res = client.await.expect("client task");
        let host_res = host.await.expect("host task");
        // 客户端先拿到拒绝，被控端随后因对端断开而结束。
        let refused = client_res.expect("客户端必须收到拒绝");
        // `PolicyDenied` 在协议里的编号是 4（`error.rs`：PathInvalid 才是 33）。
        assert!(
            refused.contains("code: 4,") || refused.to_lowercase().contains("policy"),
            "拒绝原因应该是 PolicyDenied(4)，实际是 {refused}"
        );
        // 被控端结束方式是 `Err(ShuttingDown)` 或 Ok，取决于对端怎么关；两者都不算测试失败。
        let _ = host_res;
    });

    let records = read_records(&dir_for_read);
    assert!(!records.is_empty(), "被控端必须留下审计记录");
    let open = records
        .iter()
        .find(|r| r.action == "session.open")
        .expect("必须有 session.open");
    assert_eq!(open.role, "monitor");
    assert_eq!(open.peer, "127.0.0.1:5555");
    assert_eq!(open.key_fp, "SHA256:test-fp");

    let denied = records
        .iter()
        .find(|r| r.result == "denied")
        .expect("监视角色的写请求必须记成 denied");
    assert_eq!(denied.action, "file.upload");
    assert_eq!(denied.role, "monitor");
    assert!(
        denied.note.contains("只读"),
        "拒绝原因要写清楚，实际是 {:?}",
        denied.note
    );

    let _ = std::fs::remove_dir_all(&dir);
}

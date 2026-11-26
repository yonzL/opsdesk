//! 角色探测：控制端怎么知道这台机器给它的是控制权还是只读。
//!
//! 协议里 `Role` 不上线，`Welcome` 也没有这个字段。客户端在会话就绪后发一条
//! `FileList`——它是写类请求，会被角色的写闸门拦——回 `FileListing` 就是控制权，
//! 回 `Error{code = PolicyDenied}` 就是只读。两个角色各走一遍。

#![cfg(windows)]

use aerlyn_wire::session::Role;
use aerlyn_wire::{
    client_handshake, ClientConfig as HandshakeClientConfig, Codec, CodecCap, ControlMessage,
    FileList, ServerConfig, Side, Signer, Verifier,
};
use opsdesk_host::FakeHost;
use opsdesk_net::plane_conn::PlaneConnection;
use opsdesk_net::{client_endpoint, server_endpoint, PlaneIo, TestVerifier};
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
        session_id: 9301,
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
        actor_host: "quic-role-probe".into(),
        expected_host_fp: None,
    }
}

/// 起一对真 QUIC 端点，被控端用 `role` 跑，客户端发一次探测，返回"被批准了没有"。
fn probe(role: Role) -> bool {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();

    rt.block_on(async move {
        let server = server_endpoint().unwrap();
        let addr = server.local_addr().unwrap();
        let client_ep = client_endpoint(TestVerifier::new(true)).unwrap();

        let accept = tokio::spawn(async move { server.accept().await.unwrap().await.unwrap() });
        let client_conn = client_ep.connect(addr, "localhost").unwrap().await.unwrap();
        let server_conn = accept.await.unwrap();

        let handle = tokio::runtime::Handle::current();
        let host = tokio::task::spawn_blocking(move || -> Result<(), String> {
            let mut plane = PlaneConnection::accept(server_conn, handle).map_err(|e| e.to_string())?;
            aerlyn_wire::server_handshake(&mut plane, &server_config(), &FakeVerifier)
                .map_err(|e| format!("{e:?}"))?;
            let backend = FakeHost::new();
            let root = backend.root().to_path_buf();
            let io = PlaneIo::new(plane, Side::Host, role);
            let mut runtime = HostRuntime::new(io, backend, root).with_role(role);
            runtime.push_display_list().map_err(|e| format!("{e:?}"))?;
            serve_loop(&mut runtime).map_err(|e| format!("{e:?}"))
        });

        let ch = tokio::runtime::Handle::current();
        let client = tokio::task::spawn_blocking(move || -> Result<bool, String> {
            let mut plane = PlaneConnection::open(client_conn, ch).map_err(|e| e.to_string())?;
            client_handshake(&mut plane, &client_config(), &FakeSigner)
                .map_err(|e| format!("{e:?}"))?;
            let mut io = PlaneIo::new(plane, Side::Client, Role::Control);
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

            io.send_control(&ControlMessage::FileList(FileList {
                task_id: 0xFFFF_FFF0,
                dir: String::new(),
                offset: 0,
                limit: 1,
                show_hidden: false,
            }))
            .map_err(|e| e.to_string())?;

            let mut guard = 0;
            while guard < 200 {
                guard += 1;
                match io.recv_decoded() {
                    Ok(opsdesk_net::DecodedPlaneEvent::Control(ControlMessage::FileListing(l)))
                        if l.task_id == 0xFFFF_FFF0 =>
                    {
                        return Ok(true)
                    }
                    Ok(opsdesk_net::DecodedPlaneEvent::Control(ControlMessage::Error(e)))
                        if e.req_id == 0xFFFF_FFF0 =>
                    {
                        return Ok(false)
                    }
                    Ok(_) => {}
                    Err(e) => return Err(format!("等应答时出错：{e}")),
                }
            }
            Err("200 条消息内没有应答".into())
        });

        let client_res = client.await.expect("client task");
        let _ = host.await.expect("host task");
        client_res.expect("探测必须拿到应答")
    })
}

#[test]
fn a_control_key_gets_the_listing_back() {
    assert!(probe(Role::Control), "控制角色的探测应当拿到 FileListing");
}

#[test]
fn a_monitor_key_gets_policy_denied() {
    assert!(!probe(Role::Monitor), "监视角色的探测应当被拒绝");
}

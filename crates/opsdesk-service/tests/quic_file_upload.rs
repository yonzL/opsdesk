//! 真 QUIC 上的文件上传：`FileOffer` → 4 个 `FILE_CHUNK` → `FILE_END` → 落盘。
//!
//! 为什么单独一个文件：`full_plane_with_fake.rs` 用 `MemoryConnection`，它只有一条
//! 字节队列、没有 `PlaneIo` 要的平面流路由，`send_frame(CH_FILE, …)` 发出去的帧在
//! 回环里读不回来（那个用例因此被 `#[ignore]`）。这里换成真 `PlaneConnection` 的
//! 八条流，才是 `--push` 该走的路径。
//!
//! 断言三层：客户端收到 `FileDone{ok:true}`、host 侧临时目录里真有这个文件、
//! 文件内容逐字节等于发出去的。

use aerlyn_wire::channel::CH_FILE;
use aerlyn_wire::plane::type_id::file::{FILE_CHUNK, FILE_END};
use aerlyn_wire::payload::FileChunk;
use aerlyn_wire::session::Role;
use aerlyn_wire::{
    client_handshake, ClientConfig as HandshakeClientConfig, Codec, CodecCap, ControlMessage,
    FileDone, FileEnd, FileOffer, ServerConfig, Side, Signer, Verifier, VideoConfig,
};
use opsdesk_host::FakeHost;
use opsdesk_net::plane_conn::PlaneConnection;
use opsdesk_net::{client_endpoint, server_endpoint, DecodedPlaneEvent, PlaneIo, TestVerifier};
use opsdesk_service::runtime::serve_session;
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::OnceLock;

static ROOT: OnceLock<PathBuf> = OnceLock::new();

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
        session_id: 4242,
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
        actor_host: "quic-upload".into(),
        expected_host_fp: None,
    }
}

fn recv_control(io: &mut PlaneIo<PlaneConnection>) -> Result<ControlMessage, String> {
    loop {
        match io.recv_decoded().map_err(|e| e.to_string())? {
            DecodedPlaneEvent::Control(m) => return Ok(m),
            DecodedPlaneEvent::Plane(_) => continue,
        }
    }
}

/// 读平面帧直到等到 ch3 的 `FILE_ACK`，返回 `received_upto`。
fn recv_file_ack(io: &mut PlaneIo<PlaneConnection>) -> Result<u64, String> {
    loop {
        match io.recv_decoded().map_err(|e| e.to_string())? {
            DecodedPlaneEvent::Plane(aerlyn_wire::PlaneMessage::FileAck(ack)) => {
                return Ok(u64::from(ack.received_upto))
            }
            DecodedPlaneEvent::Plane(_) => continue,
            DecodedPlaneEvent::Control(_) => continue,
        }
    }
}

#[test]
fn quic_upload_lands_on_disk() {
    const SIZE: usize = 4096;
    const BLOCK: usize = 1024;

    let payload: Vec<u8> = (0..SIZE).map(|i| (i * 7 % 251) as u8).collect();
    let digest: [u8; 32] = Sha256::digest(&payload).into();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();

    let result = rt.block_on(async {
        let server = server_endpoint().unwrap();
        let addr = server.local_addr().unwrap();
        let client_ep = client_endpoint(TestVerifier::new(true)).unwrap();

        let accept = tokio::spawn(async move { server.accept().await.unwrap().await.unwrap() });
        let client_conn = client_ep.connect(addr, "localhost").unwrap().await.unwrap();
        let server_conn = accept.await.unwrap();

        let handle = tokio::runtime::Handle::current();
        let host = tokio::task::spawn_blocking(move || {
            let plane = PlaneConnection::accept(server_conn, handle)?;
            let backend = FakeHost::new();
            // TempDir 由 backend 持有；serve_session 还在跑时路径一直有效。
            let root = backend.root().to_path_buf();
            let _ = ROOT.set(root.clone());
            serve_session(plane, &server_config(), &FakeVerifier, backend, root)
        });

        let ch = tokio::runtime::Handle::current();
        let client = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, String> {
            let mut plane = PlaneConnection::open(client_conn, ch).map_err(|e| e.to_string())?;
            let _session = client_handshake(&mut plane, &client_config(), &FakeSigner)
                .map_err(|e| format!("{e:?}"))?;
            let mut io = PlaneIo::new(plane, Side::Client, Role::Control);
            // 客户端进 Streaming 的唯一入口；否则多数控制消息会被状态机拒。
            io.machine_mut().begin_local_video(&VideoConfig {
                req_id: 1,
                display: 1,
                codec_pref: vec![Codec::H264.id()],
                max_fps: 60,
                max_kbps: 8_000,
                ..VideoConfig::default()
            });

            // 建会话时 host 会主动推一次 DisplayList，先吃掉。
            let _ = recv_control(&mut io)?;

            // 1) 提议上传
            io.send_control(&ControlMessage::FileOffer(FileOffer {
                task_id: 5,
                dir: String::new(),
                name: "up.bin".into(),
                size: SIZE as u64,
                sha256: digest.to_vec(),
                block_size: BLOCK as u32,
                credit: 8,
                block_sha_root: Vec::new(),
                mtime_ms: 0,
                conflict: 0,
                compress: false,
                resume: false,
                extensions: Vec::new(),
            }))
            .map_err(|e| e.to_string())?;
            match recv_control(&mut io)? {
                ControlMessage::FileAccept(a) => {
                    assert_eq!(a.task_id, 5);
                    assert!(a.error.is_none(), "FileAccept 带错误码 {:?}", a.error);
                }
                other => return Err(format!("期望 FileAccept，得到 {other:?}")),
            }

            // 2) 四块，按协议绝对 offset
            for (i, chunk) in payload.chunks(BLOCK).enumerate() {
                let body = FileChunk {
                    offset: (i * BLOCK) as u64,
                    data: chunk.to_vec(),
                };
                let bytes = body.encode().map_err(|e| format!("{e:?}"))?;
                io.send_frame(CH_FILE, FILE_CHUNK, 0, &bytes)
                    .map_err(|e| e.to_string())?;
                let acked = recv_file_ack(&mut io)?;
                assert_eq!(acked as usize, SIZE.min((i + 1) * BLOCK), "第 {i} 块 ack 不符");
            }

            // 3) 收尾：整文件摘要
            io.send_frame(CH_FILE, FILE_END, 0, &FileEnd { sha256: digest }.encode())
                .map_err(|e| e.to_string())?;
            match recv_control(&mut io)? {
                ControlMessage::FileDone(FileDone { task_id, ok, size, error_code }) => {
                    assert_eq!(task_id, 5);
                    assert!(ok, "FileDone 不成功：error={error_code:?}");
                    assert_eq!(size, SIZE as u64);
                }
                other => return Err(format!("期望 FileDone，得到 {other:?}")),
            }
            Ok(payload)
        });

        client.await.unwrap()
    });

    let root = ROOT.get().expect("host 应已写入 root");
    match result {
        Err(e) => panic!("上传失败：{e}"),
        Ok(sent) => {
            let path = root.join("up.bin");
            let on_disk = std::fs::read(&path).unwrap_or_else(|e| panic!("{:?} 读不出：{e}", path));
            assert_eq!(on_disk.len(), sent.len(), "落盘长度不符");
            assert_eq!(on_disk, sent, "落盘内容与发送内容不一致");
        }
    }
}

/// 列远端目录：`FileList` → `FileListing`。这是两栏传输窗右栏的数据来源。
#[test]
fn quic_list_dir_reports_fake_host_root() {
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
        let host = tokio::task::spawn_blocking(move || {
            let plane = PlaneConnection::accept(server_conn, handle)?;
            let backend = FakeHost::new();
            let root = backend.root().to_path_buf();
            serve_session(plane, &server_config(), &FakeVerifier, backend, root)
        });

        let ch = tokio::runtime::Handle::current();
        let client = tokio::task::spawn_blocking(move || -> Result<Vec<String>, String> {
            let mut plane = PlaneConnection::open(client_conn, ch).map_err(|e| e.to_string())?;
            let _session = client_handshake(&mut plane, &client_config(), &FakeSigner)
                .map_err(|e| format!("{e:?}"))?;
            let mut io = PlaneIo::new(plane, Side::Client, Role::Control);
            io.machine_mut().begin_local_video(&VideoConfig {
                req_id: 1,
                display: 1,
                codec_pref: vec![Codec::H264.id()],
                max_fps: 60,
                max_kbps: 8_000,
                ..VideoConfig::default()
            });
            let _ = recv_control(&mut io)?; // DisplayList

            io.send_control(&ControlMessage::FileList(aerlyn_wire::FileList {
                task_id: 9,
                dir: String::new(),
                offset: 0,
                limit: 50,
                show_hidden: false,
            }))
            .map_err(|e| e.to_string())?;

            loop {
                match recv_control(&mut io)? {
                    ControlMessage::FileListing(list) if list.task_id == 9 => {
                        return Ok(list.entries.into_iter().map(|e| e.name).collect())
                    }
                    ControlMessage::Error(e) => return Err(format!("host 拒绝：code={}", e.code)),
                    _ => continue,
                }
            }
        })
        .await
        .unwrap();

        // FakeHost 的根预置了 a.txt / b.bin / sub
        let names = client.expect("列目录应当成功");
        assert!(names.contains(&"a.txt".to_string()), "缺 a.txt: {names:?}");
        assert!(names.contains(&"b.bin".to_string()), "缺 b.bin: {names:?}");
        assert!(names.contains(&"sub".to_string()), "缺 sub: {names:?}");

        let _ = host.await;
    });
}

/// 目录类请求的往返：`FileMkdir` / `FileRename` / `FileDelete` → `Ok{req_id}`。
/// 两栏窗的「新建目录 / 重命名 / 删除」三个按钮走的就是这条路径。
#[test]
fn quic_mkdir_rename_delete_roundtrip() {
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
        let host = tokio::task::spawn_blocking(move || {
            let plane = PlaneConnection::accept(server_conn, handle)?;
            let backend = FakeHost::new();
            let root = backend.root().to_path_buf();
            serve_session(plane, &server_config(), &FakeVerifier, backend, root)
        });

        let ch = tokio::runtime::Handle::current();
        let client = tokio::task::spawn_blocking(move || -> Result<Vec<String>, String> {
            let mut plane = PlaneConnection::open(client_conn, ch).map_err(|e| e.to_string())?;
            let _session = client_handshake(&mut plane, &client_config(), &FakeSigner)
                .map_err(|e| format!("{e:?}"))?;
            let mut io = PlaneIo::new(plane, Side::Client, Role::Control);
            io.machine_mut().begin_local_video(&VideoConfig {
                req_id: 1,
                display: 1,
                codec_pref: vec![Codec::H264.id()],
                max_fps: 60,
                max_kbps: 8_000,
                ..VideoConfig::default()
            });
            let _ = recv_control(&mut io)?; // DisplayList

            // 三个请求串行发、串行等 Ok
            let mut req = |io: &mut PlaneIo<PlaneConnection>, id: u32, msg: ControlMessage| -> Result<(), String> {
                io.send_control(&msg).map_err(|e| e.to_string())?;
                loop {
                    match recv_control(io)? {
                        ControlMessage::Ok(ok) if ok.req_id == id => return Ok(()),
                        ControlMessage::Error(e) => {
                            return Err(format!("被控端拒绝：code={}", e.code))
                        }
                        _ => continue,
                    }
                }
            };

            req(
                &mut io,
                21,
                ControlMessage::FileMkdir(aerlyn_wire::FileMkdir {
                    req_id: 21,
                    dir: "newdir".into(),
                }),
            )?;
            req(
                &mut io,
                22,
                ControlMessage::FileRename(aerlyn_wire::FileRename {
                    req_id: 22,
                    dir: String::new(),
                    from: "a.txt".into(),
                    to: "a2.txt".into(),
                }),
            )?;
            req(
                &mut io,
                23,
                ControlMessage::FileDelete(aerlyn_wire::FileDelete {
                    req_id: 23,
                    dir: String::new(),
                    name: "a2.txt".into(),
                    recycle: false,
                }),
            )?;

            // 收尾列一次目录，确认 newdir 在、a.txt/a2.txt 都不在了
            io.send_control(&ControlMessage::FileList(aerlyn_wire::FileList {
                task_id: 24,
                dir: String::new(),
                offset: 0,
                limit: 50,
                show_hidden: false,
            }))
            .map_err(|e| e.to_string())?;
            loop {
                match recv_control(&mut io)? {
                    ControlMessage::FileListing(list) if list.task_id == 24 => {
                        return Ok(list.entries.into_iter().map(|e| e.name).collect())
                    }
                    ControlMessage::Error(e) => return Err(format!("列目录失败：code={}", e.code)),
                    _ => continue,
                }
            }
        })
        .await
        .unwrap();

        let names = client.expect("目录操作应当全部成功");
        assert!(names.contains(&"newdir".to_string()), "缺 newdir: {names:?}");
        assert!(!names.contains(&"a.txt".to_string()), "a.txt 应已改名: {names:?}");
        assert!(!names.contains(&"a2.txt".to_string()), "a2.txt 应已删除: {names:?}");

        let _ = host.await;
    });
}

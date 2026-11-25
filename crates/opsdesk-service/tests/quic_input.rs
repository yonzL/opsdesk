//! 输入平面：控制端的键鼠要真的落到被控端。
//!
//! 守的是 M3 的判据——"点开始菜单能开、记事本打 `opsdesk 测试` 逐字正确"。
//! 在这之前 `HostRuntime::on_plane` 的 `_ => Ok(())` 把 `InputBatch` 静默丢弃，
//! 整条链看起来连上了、画面也在动，但键鼠一次都没落地。
//!
//! 这里用 `FakeHost` 的 `input_sink()` 断言"注入了什么"：真 QUIC 跑一遍
//! 移动 → 按键 → 中文文本，逐条比对。

#![cfg(windows)]

use aerlyn_wire::data::{InputBatch, InputEvent as WireEvent};
use aerlyn_wire::session::Role;
use aerlyn_wire::{
    client_handshake, ClientConfig as HandshakeClientConfig, Codec, CodecCap,
    ServerConfig, Side, Signer, Verifier, VideoConfig,
};
use opsdesk_host::{FakeHost, InputEvent as HostEvent};
use opsdesk_net::plane_conn::PlaneConnection;
use opsdesk_net::{client_endpoint, server_endpoint, PlaneIo, TestVerifier};
use opsdesk_service::runtime::serve_session;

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
        actor_host: "quic-input-client".into(),
        expected_host_fp: None,
    }
}

fn batch(seq: u32, events: Vec<WireEvent>) -> InputBatch {
    InputBatch {
        seq,
        ts_us: seq as u64 * 1000,
        monitor: 1,
        events,
    }
}

/// M3 的判据文本：中英混排，中文必须逐字到达。
const TYPED: &str = "opsdesk 测试";

#[test]
fn keyboard_and_mouse_reach_the_backend() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();

    rt.block_on(async {
        let server = server_endpoint().unwrap();
        let addr = server.local_addr().unwrap();
        let client_ep = client_endpoint(TestVerifier::new(true)).unwrap();

        // backend 会被 serve_session 吃掉，先拿旁路句柄。
        let backend = FakeHost::new();
        let sink = backend.input_sink();

        let accept = tokio::spawn(async move { server.accept().await.unwrap().await.unwrap() });
        let client_conn = client_ep.connect(addr, "localhost").unwrap().await.unwrap();
        let server_conn = accept.await.unwrap();

        let handle = tokio::runtime::Handle::current();
        let host = tokio::task::spawn_blocking(move || {
            let plane = PlaneConnection::accept(server_conn, handle)?;
            let root = backend.root().to_path_buf();
            serve_session(plane, &server_config(), &FakeVerifier, backend, root)
        });

        let ch = tokio::runtime::Handle::current();
        let client = tokio::task::spawn_blocking(move || -> Result<(), String> {
            let mut plane = PlaneConnection::open(client_conn, ch).map_err(|e| e.to_string())?;
            client_handshake(&mut plane, &client_config(), &FakeSigner)
                .map_err(|e| format!("{e:?}"))?;
            let mut io = PlaneIo::new(plane, Side::Client, Role::Control);

            // 握手后 host 会主动推 DisplayList；机器停在 Ready 态会判它 WrongState。
            let cfg = VideoConfig {
                req_id: 1,
                display: 1,
                codec_pref: vec![Codec::H264.id()],
                max_fps: 30,
                max_kbps: 4_000,
                active: true,
                ..VideoConfig::default()
            };
            io.machine_mut().begin_local_video(&cfg);

            // ① 移动 + 左键按下抬起
            let mut b = batch(
                1,
                vec![
                    WireEvent::Move { x: 400, y: 300 },
                    WireEvent::Button {
                        button: 0,
                        down: true,
                        x: 400,
                        y: 300,
                    },
                    WireEvent::Button {
                        button: 0,
                        down: false,
                        x: 400,
                        y: 300,
                    },
                ],
            );
            io.send_frame(
                aerlyn_wire::channel::CH_INPUT,
                aerlyn_wire::plane::type_id::input::INPUT_BATCH,
                0,
                &b.encode().map_err(|e| format!("{e:?}"))?,
            )
            .map_err(|e| e.to_string())?;

            // ② 按键 A 的按下与抬起（vk=0x41）
            b = batch(
                2,
                vec![
                    WireEvent::Key {
                        vk: 0x41,
                        scan: 0,
                        chr: 0,
                        mods: 0,
                        down: true,
                    },
                    WireEvent::Key {
                        vk: 0x41,
                        scan: 0,
                        chr: 0,
                        mods: 0,
                        down: false,
                    },
                ],
            );
            io.send_frame(
                aerlyn_wire::channel::CH_INPUT,
                aerlyn_wire::plane::type_id::input::INPUT_BATCH,
                0,
                &b.encode().map_err(|e| format!("{e:?}"))?,
            )
            .map_err(|e| e.to_string())?;

            // ③ 文本：中文必须一字不差
            b = batch(
                3,
                vec![WireEvent::Text {
                    text: TYPED.to_string(),
                }],
            );
            io.send_frame(
                aerlyn_wire::channel::CH_INPUT,
                aerlyn_wire::plane::type_id::input::INPUT_BATCH,
                0,
                &b.encode().map_err(|e| format!("{e:?}"))?,
            )
            .map_err(|e| e.to_string())?;

            // 三批已经发到 QUIC 流里，等 host 读走并注入。
            //
            // 这里不能靠 `recv_decoded()` 计数：没开视频流时 host 不会主动推
            // 任何东西，读第一次就会永久阻塞（之前就是这么挂到 60 秒超时的）。
            std::thread::sleep(std::time::Duration::from_millis(800));
            Ok(())
        });

        let client_result = client.await.unwrap();
        if let Err(e) = &client_result {
            eprintln!("client: {e}");
        }
        assert!(client_result.is_ok(), "client failed: {client_result:?}");

        // 客户端收完就退出（连接随之关闭），但 host 可能还在跑；两侧都等一下。
        let _ = host.await;

        let got = sink.events();
        eprintln!("injected: {} 条", got.len());

        // —— 断言：移动与按键 ——
        let has_move = got
            .iter()
            .any(|e| matches!(e, HostEvent::Move { x: 400, y: 300 }));
        assert!(has_move, "没收到 Move{{400,300}}，实际：{got:?}");

        let buttons: Vec<bool> = got
            .iter()
            .filter_map(|e| match e {
                HostEvent::Button { down, .. } => Some(*down),
                _ => None,
            })
            .collect();
        assert_eq!(buttons, vec![true, false], "左键按下/抬起缺失");

        let keys: Vec<(u16, bool)> = got
            .iter()
            .filter_map(|e| match e {
                HostEvent::Key { vk, down } => Some((*vk, *down)),
                _ => None,
            })
            .collect();
        assert_eq!(keys, vec![(0x41, true), (0x41, false)], "按键缺失或顺序错");

        // —— 断言：文本逐字 ——
        let text: Option<String> = got.iter().find_map(|e| match e {
            HostEvent::Text { utf16 } => Some(String::from_utf16_lossy(utf16)),
            _ => None,
        });
        let text = text.expect("没收到任何 Text 事件");
        assert_eq!(text, TYPED, "文本不一致");

        eprintln!("input: {} 条事件全部落地，文本「{text}」逐字一致", got.len());
    });
}

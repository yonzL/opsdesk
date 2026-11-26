//! 剪贴板自动同步：被控端本地剪贴板一变，内容自己流到控制端。
//!
//! 守的是"不要按钮"这条承诺。上游两端（RustDesk、FreeRDP）都是系统通知驱动的：
//! 本机剪贴板变化 → 自动发 offer → 对端接受 → 分块送 → 结束。这里用 `FakeHost`
//! 的手动置位模拟"被控端有人复制了东西"，把整条链在真 QUIC 上走一遍，并验证
//! 同一份内容不会重复推（否则两端会来回弹）。

#![cfg(windows)]

use std::time::Duration;

use aerlyn_wire::session::Role;
use aerlyn_wire::{
    client_handshake, ClientConfig as HandshakeClientConfig, Codec, CodecCap, ControlMessage,
    PlaneMessage, ServerConfig, Side, Signer, Verifier, VideoConfig,
};
use opsdesk_host::FakeHost;
use opsdesk_net::plane_conn::PlaneConnection;
use opsdesk_net::{client_endpoint, server_endpoint, DecodedPlaneEvent, PlaneIo, TestVerifier};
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
        actor_host: "quic-autosync-client".into(),
        expected_host_fp: None,
    }
}

/// 被控端"复制"的文本：中英混排，故意跨过 64 KiB 的块边界。
fn text() -> String {
    let mut s = String::from("opsDesk 剪贴板自动同步 / clipboard autosync\n");
    while s.len() < 150 * 1024 {
        s.push_str("0123456789abcdef");
    }
    s
}

#[test]
fn a_local_copy_reaches_the_client_without_a_button() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();

    let want = text();
    let expect_len = want.len();

    rt.block_on(async {
        let server = server_endpoint().unwrap();
        let addr = server.local_addr().unwrap();
        let client_ep = client_endpoint(TestVerifier::new(true)).unwrap();

        let accept = tokio::spawn(async move { server.accept().await.unwrap().await.unwrap() });
        let client_conn = client_ep.connect(addr, "localhost").unwrap().await.unwrap();
        let server_conn = accept.await.unwrap();

        // 被控端的"系统剪贴板变化"由测试手动触发；`serve_session` 会把 backend
        // 吃掉，所以先在生成它的地方取旁路句柄（不要在异步任务里阻塞等 channel，
        // 那会把执行器线程占住）。
        let backend = FakeHost::new();
        let sink = backend.clipboard_sink();
        let root = backend.root().to_path_buf();
        let handle = tokio::runtime::Handle::current();
        let host = tokio::task::spawn_blocking(move || {
            let plane = PlaneConnection::accept(server_conn, handle)?;
            serve_session(plane, &server_config(), &FakeVerifier, backend, root)
        });

        let ch = tokio::runtime::Handle::current();
        let client = tokio::task::spawn_blocking(move || -> Result<usize, String> {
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

            // 不发任何请求：先让被控端"复制"一段文本，然后就应该自己收到 offer。
            sink.set_text(&text());

            let mut seq = None;
            let mut guard = 0;
            while seq.is_none() {
                guard += 1;
                if guard > 400 {
                    return Err("等不到被控端自己发来的 ClipOffer".into());
                }
                match io.recv_decoded() {
                    Ok(DecodedPlaneEvent::Control(ControlMessage::ClipOffer(offer))) => {
                        assert_eq!(offer.owner, 2, "下行 offer 的 owner 必须是 2（host）");
                        let item = offer
                            .items
                            .iter()
                            .find(|i| i.format == 0)
                            .ok_or("offer 里没有文本格式")?;
                        if item.size as usize != expect_len {
                            return Err(format!(
                                "offer 报 {} 字节，实际应为 {expect_len}",
                                item.size
                            ));
                        }
                        seq = Some(offer.seq);
                    }
                    Ok(_) => {}
                    Err(e) => return Err(format!("收 offer 出错：{e}")),
                }
            }
            let seq = seq.expect("seq");
            io.send_control(&ControlMessage::ClipAccept(aerlyn_wire::ClipAccept {
                seq,
                formats: vec![0],
                credit: 4,
            }))
            .map_err(|e| e.to_string())?;

            let mut got: Vec<u8> = Vec::new();
            let mut done = false;
            let mut guard = 0;
            while !done {
                guard += 1;
                if guard > 4000 {
                    return Err(format!("只收到 {} / {expect_len} 字节就超时", got.len()));
                }
                match io.recv_decoded() {
                    Ok(DecodedPlaneEvent::Plane(PlaneMessage::ClipData(clip))) => {
                        if clip.header.seq != seq {
                            continue;
                        }
                        assert_eq!(
                            clip.header.offset as usize,
                            got.len(),
                            "块必须按序到达，否则拼接会错位"
                        );
                        got.extend_from_slice(&clip.data);
                        // 被控端按 ack 续发；不回就会一直等。
                        let ack = aerlyn_wire::ClipAck {
                            seq,
                            received_upto: got.len() as u32,
                            credit: 4,
                        };
                        let body = ack.encode();
                        io.send_frame(
                            aerlyn_wire::channel::CH_CLIPBOARD,
                            aerlyn_wire::plane::type_id::clipboard::CLIP_ACK,
                            0,
                            &body,
                        )
                        .map_err(|e| e.to_string())?;
                    }
                    Ok(DecodedPlaneEvent::Control(ControlMessage::ClipDone(d))) => {
                        if d.seq == seq {
                            done = true;
                        }
                    }
                    Ok(_) => {}
                    Err(e) => return Err(format!("收数据出错：{e}")),
                }
            }
            assert_eq!(got, want.as_bytes(), "收到的内容必须与复制的一模一样");

            // 同一份内容再"复制"一次：不该再收到 offer（否则两端来回弹）。
            sink.set_text(&text());
            for _ in 0..200 {
                match io.recv_timeout(Duration::from_millis(10)) {
                    Ok(_) => {
                        // 除了帧与统计之外，任何控制消息都算"重复推送"。
                        if let Ok(DecodedPlaneEvent::Control(ControlMessage::ClipOffer(_))) =
                            io.recv_decoded()
                        {
                            return Err("相同内容不该再次 offer".into());
                        }
                    }
                    Err(_) => {}
                }
            }
            Ok(got.len())
        });

        let sent = client.await.unwrap().expect("客户端侧断言通过");
        assert_eq!(sent, expect_len);
        // 服务端会因为对端关闭而结束；这里只关心它没有 panic。
        let _ = tokio::time::timeout(Duration::from_secs(5), host).await;
    });
}

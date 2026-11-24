//! 剪贴板下行：被控端复制的东西，控制端能直接粘贴。
//!
//! 守的是第三节的承诺——`ClipPull` 之后被控端要真的把内容分块送过来，
//! 而不是只回一个 offer 就没了。整条链在真 QUIC 上走一遍：
//! `ClipPull` → `ClipOffer{owner:2}` → `ClipAccept` → `ClipData`×n → `ClipDone`。

#![cfg(windows)]

use aerlyn_wire::session::Role;
use aerlyn_wire::{
    client_handshake, ClientConfig as HandshakeClientConfig, Codec, CodecCap, ControlMessage,
    PlaneMessage, ServerConfig, Side, Signer, Verifier, VideoConfig,
};
use opsdesk_host::{ClipFormat, ClipPayload, FakeHost, HostBackend};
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
        session_id: 9101,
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
        actor_host: "quic-clipboard-client".into(),
        expected_host_fp: None,
    }
}

/// 被控端"剪贴板里"放一段文本：中英混排，故意跨过 64 KiB 的块边界。
fn payload() -> Vec<u8> {
    let mut text = String::from("opsDesk 剪贴板下行 / clipboard downlink\n");
    while text.len() < 200 * 1024 {
        text.push_str("0123456789abcdef");
    }
    text.into_bytes()
}

#[test]
fn clipboard_travels_from_host_to_client() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();

    let want = payload();
    let expect_len = want.len();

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
            let mut backend = FakeHost::new();
            // serve 会把 backend 吃掉，所以先塞内容进去。
            backend
                .clipboard_set(&ClipPayload {
                    format: ClipFormat::Text,
                    bytes: want.clone(),
                })
                .expect("FakeHost 塞剪贴板不该失败");
            let root = backend.root().to_path_buf();
            serve_session(plane, &server_config(), &FakeVerifier, backend, root)
        });

        let ch = tokio::runtime::Handle::current();
        let client = tokio::task::spawn_blocking(move || -> Result<usize, String> {
            let want = payload();
            let mut plane = PlaneConnection::open(client_conn, ch).map_err(|e| e.to_string())?;
            client_handshake(&mut plane, &client_config(), &FakeSigner)
                .map_err(|e| format!("{e:?}"))?;
            let mut io = PlaneIo::new(plane, Side::Client, Role::Control);
            // 握手后 host 会主动推 DisplayList；机器停在 Ready 态会判它 WrongState。
            // 这里按正常客户端流程先把机器推进到视频态，再谈剪贴板。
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

            // 要一份被控端剪贴板。
            io.send_control(&ControlMessage::ClipPull(aerlyn_wire::ClipPull {}))
                .map_err(|e| e.to_string())?;

            // 等 offer：必须是被控端发起的，owner == 2。
            let mut seq = None;
            let mut guard = 0;
            while seq.is_none() {
                guard += 1;
                if guard > 200 {
                    return Err("等不到 ClipOffer".into());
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
            let seq = seq.unwrap();
            io.send_control(&ControlMessage::ClipAccept(aerlyn_wire::ClipAccept {
                seq,
                formats: vec![0],
                credit: 4,
            }))
            .map_err(|e| e.to_string())?;

            // 收数据块，拼到 done 为止。
            let mut got: Vec<u8> = Vec::new();
            let mut done = false;
            let mut guard = 0;
            while !done {
                guard += 1;
                if guard > 2000 {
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
                        // 被控端按 ack 续发下一块；不回 ack 它会一直等，测试就挂住。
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
                    Err(e) => return Err(format!("收数据块出错：{e}")),
                }
            }

            if got != want {
                return Err(format!(
                    "内容不一致：收到 {} 字节，应为 {}（可能首个不等处在 {:?}）",
                    got.len(),
                    want.len(),
                    got.iter().zip(&want).position(|(a, b)| a != b)
                ));
            }
            Ok(got.len())
        });

        let host_joined = host.await.unwrap();
        let client_result = client.await.unwrap();
        if let Err(e) = &client_result {
            eprintln!("client: {e}");
        }
        if let Err(e) = &host_joined {
            eprintln!("host: {e:?}");
        }
        assert!(client_result.is_ok(), "client failed: {client_result:?}");
        if let Ok(n) = client_result {
            eprintln!("clipboard: 被控端到控制端 {n} 字节，逐块校验一致");
        }
    });
}

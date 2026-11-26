//! 剪贴板上行：控制端复制的东西，被控端能直接粘贴。
//!
//! 守的是「本机复制 → 推给被控端」这条链：`ClipOffer{owner:1}` →
//! `ClipAccept`（host 回）→ `ClipData`×n → `ClipAck` → `ClipDone`。
//! 与下行那条测试成对，一个方向一个文件，失败时能一眼看出是哪一头。

#![cfg(windows)]

use aerlyn_wire::session::Role;
use aerlyn_wire::{
    client_handshake, ClientConfig as HandshakeClientConfig, Codec, CodecCap, ControlMessage,
    PlaneMessage, ServerConfig, Side, Signer, Verifier, VideoConfig,
};
use opsdesk_host::{ClipFormat, FakeHost};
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
        actor_host: "quic-clip-uplink-client".into(),
        expected_host_fp: None,
    }
}

/// 控制端"剪贴板里"的文本：中英混排，跨过 64 KiB 块边界。
fn text() -> Vec<u8> {
    let mut s = String::from("opsDesk 剪贴板上行 / clipboard uplink\n");
    while s.len() < 150 * 1024 {
        s.push_str("0123456789abcdef");
    }
    s.into_bytes()
}

#[test]
fn clipboard_travels_from_client_to_host() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();

    let want = text();
    let total = want.len();
    let expect_len = total;

    rt.block_on(async {
        let server = server_endpoint().unwrap();
        let addr = server.local_addr().unwrap();
        let client_ep = client_endpoint(TestVerifier::new(true)).unwrap();

        let accept = tokio::spawn(async move { server.accept().await.unwrap().await.unwrap() });
        let client_conn = client_ep.connect(addr, "localhost").unwrap().await.unwrap();
        let server_conn = accept.await.unwrap();

        // 句柄要在 backend 被 serve 拿走之前取到。
        let probe = FakeHost::new();
        let sink = probe.clipboard_sink();

        let handle = tokio::runtime::Handle::current();
        let host = tokio::task::spawn_blocking(move || {
            let plane = PlaneConnection::accept(server_conn, handle)?;
            let root = probe.root().to_path_buf();
            serve_session(plane, &server_config(), &FakeVerifier, probe, root)
        });

        let ch = tokio::runtime::Handle::current();
        let client = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, String> {
            let mut plane = PlaneConnection::open(client_conn, ch).map_err(|e| e.to_string())?;
            client_handshake(&mut plane, &client_config(), &FakeSigner)
                .map_err(|e| format!("{e:?}"))?;
            let mut io = PlaneIo::new(plane, Side::Client, Role::Control);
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

            // 第一跳：控制端声明"我有剪贴板内容"，owner == 1。
            let seq = 7u32;
            let offer = aerlyn_wire::ClipOffer {
                seq,
                owner: 1,
                items: vec![aerlyn_wire::ClipItem {
                    format: 0,
                    size: total as u32,
                    sha256_prefix: Vec::new(),
                }],
            };
            // offer 必须让状态机也看到：它记下"我发过 seq=7"，否则对端回的
            // ClipAccept 会被判成越界（ClipSequenceMismatch）。`ClientSession`
            // 的 send_control 会自动做这一步，裸 `PlaneIo` 要自己来。
            io.machine_mut()
                .handle(&ControlMessage::ClipOffer(offer.clone()))
                .map_err(|e| format!("状态机拒绝 offer：{e:?}"))?;
            io.send_control(&ControlMessage::ClipOffer(offer))
                .map_err(|e| e.to_string())?;

            // 第二跳：被控端必须回 ClipAccept，否则没人收块。
            let mut accepted = false;
            let mut guard = 0;
            while !accepted {
                guard += 1;
                if guard > 200 {
                    return Err("等不到 ClipAccept".into());
                }
                match io.recv_decoded() {
                    Ok(DecodedPlaneEvent::Control(ControlMessage::ClipAccept(acc))) => {
                        assert_eq!(acc.seq, seq, "accept 的 seq 必须对上 offer");
                        assert!(
                            acc.formats.contains(&0),
                            "accept 里必须包含文本格式，实际 {:?}",
                            acc.formats
                        );
                        assert!(acc.credit > 0, "没有额度就没法发块");
                        accepted = true;
                    }
                    Ok(_) => {}
                    Err(e) => return Err(format!("收 accept 出错：{e}")),
                }
            }

            // 第三跳：按额度分块送，每块等一条 ClipAck。
            //
            // 第一块必须**先发**：被控端拿到 offer 后只是准备好接收，它不会主动
            // 索要内容，等 ack 再发就是死锁。
            const CHUNK: usize = 64 << 10;
            let mut sent = 0usize;
            if total > 0 {
                let end = CHUNK.min(total);
                let clip = aerlyn_wire::ClipData {
                    header: aerlyn_wire::ClipDataHeader {
                        seq,
                        format: 0,
                        offset: 0,
                    },
                    data: want[0..end].to_vec(),
                };
                let body = clip.encode().map_err(|e| format!("{e:?}"))?;
                io.send_frame(
                    aerlyn_wire::channel::CH_CLIPBOARD,
                    aerlyn_wire::plane::type_id::clipboard::CLIP_DATA,
                    0,
                    &body,
                )
                .map_err(|e| e.to_string())?;
                sent = end;
            }
            let mut done = false;
            let mut guard = 0;
            while !done {
                guard += 1;
                if guard > 2000 {
                    return Err(format!("发到 {sent} / {total} 就超时"));
                }
                match io.recv_decoded() {
                    Ok(DecodedPlaneEvent::Plane(PlaneMessage::ClipAck(ack))) => {
                        assert_eq!(ack.seq, seq, "ack 的 seq 必须对上");
                        if ack.received_upto as usize != sent {
                            return Err(format!(
                                "ack 报收 {} 字节，实际发出 {sent}",
                                ack.received_upto
                            ));
                        }
                        if sent >= total {
                            continue;
                        }
                        let end = (sent + CHUNK).min(total);
                        let clip = aerlyn_wire::ClipData {
                            header: aerlyn_wire::ClipDataHeader {
                                seq,
                                format: 0,
                                offset: sent as u32,
                            },
                            data: want[sent..end].to_vec(),
                        };
                        let body = clip.encode().map_err(|e| format!("{e:?}"))?;
                        io.send_frame(
                            aerlyn_wire::channel::CH_CLIPBOARD,
                            aerlyn_wire::plane::type_id::clipboard::CLIP_DATA,
                            0,
                            &body,
                        )
                        .map_err(|e| e.to_string())?;
                        sent = end;
                    }
                    Ok(DecodedPlaneEvent::Control(ControlMessage::ClipDone(_))) => {
                        done = true;
                    }
                    Ok(_) => {}
                    Err(e) => return Err(format!("收 ack 出错：{e}")),
                }
            }

            if sent != total {
                return Err(format!("结束前只发了 {sent} / {total} 字节"));
            }
            Ok(want)
        });

        let sent_bytes = client.await.unwrap().expect("client 侧失败");
        let _ = host.await.unwrap();

        let got = sink.get().expect("被控端剪贴板应该被写入了");
        assert_eq!(got.format, ClipFormat::Text);
        assert_eq!(got.bytes.len(), expect_len, "字节数必须一致");
        if got.bytes != sent_bytes {
            let at = got
                .bytes
                .iter()
                .zip(sent_bytes.iter())
                .position(|(a, b)| a != b)
                .unwrap_or(0);
            panic!("内容不一致，第 {at} 个字节起不同");
        }
        println!(
            "clip-uplink: 控制端到被控端 {} 字节，落到被控端剪贴板的文本逐字节一致",
            got.bytes.len()
        );
    });
}

//! 能力位声明：两端在握手时到底把哪些位置 1。
//!
//! `opsdesk_net::CAPS` 是唯一来源，`Hello.caps`（控制端）与 `Welcome.caps`
//! （被控端）都用它。这里跑一次真 QUIC 握手，确认线上看到的就是这份位图，
//! 并且它只包含我们真的实现了的功能——虚报会让对端发来我们处理不了的消息。

#![cfg(windows)]

use aerlyn_wire::caps;
use aerlyn_wire::{
    client_handshake, ClientConfig as HandshakeClientConfig, Codec, CodecCap, ServerConfig, Signer,
    Verifier,
};
use opsdesk_net::plane_conn::PlaneConnection;
use opsdesk_net::{client_endpoint, server_endpoint, TestVerifier};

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
        caps: opsdesk_net::CAPS,
        session_id: 9401,
        token: vec![3; 32],
        resume_ticket: None,
    }
}

fn client_config() -> HandshakeClientConfig {
    HandshakeClientConfig {
        version: 400,
        public_key: vec![7; 32],
        caps: opsdesk_net::CAPS,
        caps_required: 0,
        codec_caps: vec![CodecCap::new(Codec::H264)],
        actor_host: "quic-caps".into(),
        expected_host_fp: None,
    }
}

#[test]
fn declared_caps_reach_both_sides_of_a_real_handshake() {
    let declared = opsdesk_net::CAPS;

    // 只声明实现过的位：多一位就是对端会照发的谎。
    let expected = caps::VIDEO_H264
        | caps::VIDEO_RAW
        | caps::FEATURE_TEXT_INPUT
        | caps::FEATURE_FILE_BROWSER;
    assert_eq!(declared, expected, "CAPS 变了就要同步改这条断言并更新文档");

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();

    let (host_side_caps, client_side_caps) = rt.block_on(async move {
        let server = server_endpoint().unwrap();
        let addr = server.local_addr().unwrap();
        let client_ep = client_endpoint(TestVerifier::new(true)).unwrap();

        let accept = tokio::spawn(async move { server.accept().await.unwrap().await.unwrap() });
        let client_conn = client_ep.connect(addr, "localhost").unwrap().await.unwrap();
        let server_conn = accept.await.unwrap();

        let host = tokio::task::spawn_blocking(move || {
            let h = tokio::runtime::Handle::current();
            let mut plane = PlaneConnection::accept(server_conn, h).unwrap();
            let session =
                aerlyn_wire::server_handshake(&mut plane, &server_config(), &FakeVerifier).unwrap();
            // `Session.caps` 是双方协商后的交集；客户端与我们都声明同一份位图。
            session.caps
        });

        let client = tokio::task::spawn_blocking(move || {
            let h = tokio::runtime::Handle::current();
            let mut plane = PlaneConnection::open(client_conn, h).unwrap();
            client_handshake(&mut plane, &client_config(), &FakeSigner).unwrap().caps
        });

        (host.await.unwrap(), client.await.unwrap())
    });

    assert_eq!(host_side_caps, declared, "被控端看到的协商结果");
    assert_eq!(client_side_caps, declared, "控制端看到的协商结果");
}

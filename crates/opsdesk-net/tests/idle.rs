//! R1：90 s 空闲保活回归。
//!
//! 默认测试不跑这 95 s 等待；发布前用：
//! `cargo test -p opsdesk-net --test idle --offline -- --ignored --nocapture`

use std::time::Duration;

use opsdesk_net::{client_endpoint, server_endpoint, TestVerifier};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "90 s idle keep-alive regression"]
async fn idle_90s_keeps_connection_alive() {
    let server = server_endpoint().unwrap();
    let addr = server.local_addr().unwrap();

    let server_task = tokio::spawn(async move {
        let incoming = server.accept().await.unwrap();
        let conn = incoming.await.unwrap();
        let (mut send, mut recv) = conn.accept_bi().await.unwrap();
        let data = recv.read_to_end(64).await.unwrap();
        send.write_all(&data).await.unwrap();
        send.finish().unwrap();
        // 保持连接直到客户端断言完成。
        conn.closed().await;
    });

    let client = client_endpoint(TestVerifier::new(true)).unwrap();
    let conn = client.connect(addr, "localhost").unwrap().await.unwrap();

    // keep_alive = 15 s，idle = 90 s；等待超过 idle 窗口。
    tokio::time::sleep(Duration::from_secs(95)).await;

    let (mut send, mut recv) = conn.open_bi().await.unwrap();
    send.write_all(b"aerlyn-r1-alive").await.unwrap();
    send.finish().unwrap();
    let echo = recv.read_to_end(64).await.unwrap();
    assert_eq!(echo, b"aerlyn-r1-alive");

    server_task.abort();
}

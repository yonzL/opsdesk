//! 未认证阶段（建面 + 握手）必须有截止时间。
//!
//! 判据：一个只完成 QUIC 握手、不开流也不发 `Hello` 的对端，被控端要在预算内**关掉
//! 连接并退出服务线程**，而不是把它按在 `accept_bi()`/`recv()` 上。攻击面很直接：
//! `accept_loop` 每个连接一个 blocking 线程，没有上限时十几条这种连接就能把工控机
//! 拖到无法服务。
//!
//! 预算用 `OPSDESK_HANDSHAKE_DEADLINE_MS` 压到 300 ms；这个二进制里只有这一条用例，
//! 进程级环境变量不会影响别的测试。

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use opsdesk_host_core::FakeHost;
use opsdesk_host_app::{bind, serve_conn_with, Roles};
use opsdesk_net::{client_endpoint, TestVerifier};

#[test]
fn a_connection_that_never_sends_hello_is_closed_within_the_budget() {
    std::env::set_var("OPSDESK_HANDSHAKE_DEADLINE_MS", "300");
    let rt = tokio::runtime::Runtime::new().expect("runtime");

    let (addr, endpoint, cfg) = rt.block_on(async {
        let bound = bind("127.0.0.1:0".parse().unwrap()).expect("bind");
        (
            bound.endpoint.local_addr().unwrap(),
            bound.endpoint,
            std::sync::Arc::new(bound.config),
        )
    });

    let host = rt.spawn(async move {
        let incoming = endpoint.accept().await.expect("incoming");
        let conn = incoming.await.expect("quic conn");
        let th = tokio::runtime::Handle::current();
        tokio::task::spawn_blocking(move || {
            let backend = FakeHost::new();
            let root: PathBuf = backend.root().to_path_buf();
            serve_conn_with(conn, th, &cfg, &Roles::default(), backend, &root)
        })
        .await
        .expect("join")
    });

    // 客户端只做 QUIC 握手，然后什么都不发：既不开流，也不发 Hello。
    let (_ep, _conn) = rt.block_on(async {
        let ep = client_endpoint(TestVerifier::new(true)).unwrap();
        let conn = ep
            .connect(addr, "opsdesk.local")
            .unwrap()
            .await
            .expect("quic connect");
        (ep, conn)
    });

    let started = Instant::now();
    let outcome = rt
        .block_on(async { tokio::time::timeout(Duration::from_secs(5), host).await })
        .expect("服务线程必须在预算内退出，而不是被钉住")
        .expect("join");
    assert!(
        outcome.is_err(),
        "没有 Hello 的连接不该被当成正常会话：{outcome:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "退出用了 {:?}",
        started.elapsed()
    );
}

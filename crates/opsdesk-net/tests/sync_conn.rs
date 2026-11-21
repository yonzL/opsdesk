use std::thread;

use aerlyn_wire::MessageIo;
use opsdesk_net::sync_conn::QuicConnection;
use opsdesk_net::Transport;
use opsdesk_net::{client_endpoint, server_endpoint, TestVerifier};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn quic_connection_roundtrips_odp4_messages() {
    let server = server_endpoint().unwrap();
    let addr = server.local_addr().unwrap();
    let client = client_endpoint(TestVerifier::new(true)).unwrap();

    let server_task = tokio::spawn(async move {
        let incoming = server.accept().await.unwrap();
        let conn = incoming.await.unwrap();
        QuicConnection::accept_async(conn).await.unwrap()
    });

    let client_conn = client.connect(addr, "localhost").unwrap().await.unwrap();
    let mut client = QuicConnection::open_async(client_conn).await.unwrap();

    // QUIC 的 bidi 流要等第一次写入才在对端可见；先写一条消息再等 accept。
    let mut client = thread::spawn(move || {
        client.send(b"hello over quic").unwrap();
        client
    })
    .join()
    .unwrap();
    let mut server = server_task.await.unwrap();

    let (mut client, mut server) = thread::spawn(move || {
        assert_eq!(
            server.recv().unwrap().as_deref(),
            Some(&b"hello over quic"[..])
        );

        server.send(b"reply").unwrap();
        assert_eq!(client.recv().unwrap().as_deref(), Some(&b"reply"[..]));
        (client, server)
    })
    .join()
    .unwrap();

    thread::spawn(move || {
        server.close().unwrap();
        let _ = client.recv();
    })
    .join()
    .unwrap();
}

use opsdesk_net::{client_endpoint, server_endpoint, TestVerifier};
use bytes::Bytes;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn quic_datagram_roundtrip_uses_optimized_transport() {
    let server = server_endpoint().unwrap();
    let addr = server.local_addr().unwrap();
    let payload = vec![0x5Au8; 1000];
    let expected = payload.clone();

    let server_task = tokio::spawn(async move {
        let incoming = server.accept().await.unwrap();
        let conn = incoming.await.unwrap();
        let got = conn.read_datagram().await.unwrap();
        assert_eq!(got.as_ref(), expected.as_slice());
    });

    let client = client_endpoint(TestVerifier::new(true)).unwrap();
    let conn = client.connect(addr, "localhost").unwrap().await.unwrap();
    conn.send_datagram(Bytes::from(payload)).unwrap();
    server_task.await.unwrap();
}

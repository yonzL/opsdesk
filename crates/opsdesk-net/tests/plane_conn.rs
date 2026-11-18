use std::collections::BTreeSet;
use std::thread;

use opsdesk_net::plane_conn::PlaneConnection;
use opsdesk_net::{client_endpoint, server_endpoint, TestVerifier};
use opsdesk_proto::Connection;
use tokio::runtime::Runtime;

#[test]
fn plane_connection_routes_channels_over_eight_streams() {
    let rt = Runtime::new().unwrap();
    let _guard = rt.enter();
    let server = server_endpoint().unwrap();
    let addr = server.local_addr().unwrap();
    let client = client_endpoint(TestVerifier::new(true)).unwrap();
    drop(_guard);

    let server_task = rt.spawn(async move {
        let incoming = server.accept().await.unwrap();
        incoming.await.unwrap()
    });
    let client_conn =
        rt.block_on(async { client.connect(addr, "localhost").unwrap().await.unwrap() });
    let server_conn = rt.block_on(server_task).unwrap();
    let handle = rt.handle().clone();

    let server_thread = {
        let handle = handle.clone();
        thread::spawn(move || PlaneConnection::accept(server_conn, handle))
    };
    let client_thread = thread::spawn(move || PlaneConnection::open(client_conn, handle));

    let mut client = client_thread.join().unwrap().unwrap();
    let mut server = server_thread.join().unwrap().unwrap();

    // 服务端主动开流，客户端接受；两个方向都改走新流。
    server.open_extra(2).unwrap();
    assert_eq!(client.accept_extra().unwrap(), 2);
    client.send(&[2, 21, 22]).unwrap();
    assert_eq!(server.recv().unwrap().unwrap(), vec![2, 21, 22]);

    client.open_extra(1).unwrap();
    assert_eq!(server.accept_extra().unwrap(), 1);
    server.send(&[1, 11, 12]).unwrap();
    assert_eq!(client.recv().unwrap().unwrap(), vec![1, 11, 12]);

    assert_eq!(client.priorities(), [100, 90, 50, 10, 60, 40, 30, 20]);
    assert_eq!(server.priorities(), [100, 90, 50, 10, 60, 40, 30, 20]);

    client.set_priority(3, 95).unwrap();
    assert_eq!(client.priorities()[3], 95);
    client.set_priorities([10, 9, 8, 7, 6, 5, 4, 3]).unwrap();
    assert_eq!(client.priorities(), [10, 9, 8, 7, 6, 5, 4, 3]);
    assert_eq!(
        client.set_priority(8, 0).unwrap_err().kind(),
        std::io::ErrorKind::InvalidInput
    );

    // 不同 channel 走不同 bidi 流；首字节就是 odpa 的 channel。
    client.send(&[3, 0, 1, 0, 0, 0, 2, 0xAA, 0xBB]).unwrap();
    client.send(&[5, 0, 1, 0, 0, 0, 1, 0xCC]).unwrap();
    client.send(&[1, 0, 1, 0, 0, 0, 1, 0xDD]).unwrap();

    let mut channels = BTreeSet::new();
    for _ in 0..3 {
        let msg = server.recv().unwrap().unwrap();
        channels.insert(msg[0]);
        match msg[0] {
            1 => assert_eq!(&msg[7..], &[0xDD]),
            3 => assert_eq!(&msg[7..], &[0xAA, 0xBB]),
            5 => assert_eq!(&msg[7..], &[0xCC]),
            other => panic!("unexpected channel {other}"),
        }
    }
    assert_eq!(channels.into_iter().collect::<Vec<_>>(), vec![1, 3, 5]);

    server.send(&[2, 0, 1, 0, 0, 0, 1, 0xEE]).unwrap();
    let reply = client.recv().unwrap().unwrap();
    assert_eq!(reply, vec![2, 0, 1, 0, 0, 0, 1, 0xEE]);

    client.close().unwrap();
    assert!(server.recv().unwrap().is_none());
    server.close().unwrap();
}

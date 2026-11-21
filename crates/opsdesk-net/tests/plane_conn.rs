use std::collections::BTreeSet;
use std::thread;

use aerlyn_wire::MessageIo;
use opsdesk_net::plane_conn::PlaneConnection;
use opsdesk_net::Transport;
use opsdesk_net::{client_endpoint, server_endpoint, TestVerifier};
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

    let timed_out = client
        .recv_timeout(std::time::Duration::from_millis(1))
        .unwrap_err();
    assert_eq!(timed_out.kind(), std::io::ErrorKind::WouldBlock);

    // 服务端主动开流，客户端接受；两个方向都改走新流。
    server.open_extra(2).unwrap();
    assert_eq!(client.accept_extra().unwrap(), 2);
    client.send(&[2, 21, 22]).unwrap();
    assert_eq!(server.recv().unwrap().unwrap(), vec![2, 21, 22]);
    assert_eq!(server.last_channel(), Some(2));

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
    client
        .set_stream_priorities([1, 2, 3, 4, 5, 6, 7, 8])
        .unwrap();
    assert_eq!(client.stream_priorities(), Some([1, 2, 3, 4, 5, 6, 7, 8]));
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

#[test]
fn concurrent_file_does_not_block_video_or_input() {
    use std::time::{Duration, Instant};

    fn p95(mut samples: Vec<Duration>) -> Duration {
        samples.sort();
        let idx = (samples.len() * 95 / 100).min(samples.len().saturating_sub(1));
        samples[idx]
    }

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
        thread::spawn(move || {
            let mut server = PlaneConnection::accept(server_conn, handle).unwrap();
            let mut file_bytes = 0usize;
            for _ in 0..400 {
                let msg = server.recv().unwrap().unwrap();
                match msg[0] {
                    3 => file_bytes += msg.len(),
                    1 | 2 => server.send(&msg).unwrap(),
                    other => panic!("unexpected channel {other}"),
                }
            }
            // 让最后一批 echo 先被客户端读走，再关闭连接；否则 close
            // 可能抢在 QUIC 流 flush 前，客户端看到 EOF。
            thread::sleep(Duration::from_millis(100));
            server.close().unwrap();
            file_bytes
        })
    };
    let client_thread = thread::spawn(move || PlaneConnection::open(client_conn, handle));
    let mut client = client_thread.join().unwrap().unwrap();

    let mut video_baseline = Vec::new();
    for i in 0..100u32 {
        let mut frame = vec![2, 0, 0, 0, i as u8];
        frame.extend_from_slice(&vec![0xAB; 1 << 10]);
        let start = Instant::now();
        client.send(&frame).unwrap();
        let echo = client.recv().unwrap().unwrap();
        assert_eq!(echo[0], 2);
        video_baseline.push(start.elapsed());
    }
    let baseline_p95 = p95(video_baseline);

    let mut video_loaded = Vec::new();
    let mut input_loaded = Vec::new();
    for i in 0..100u32 {
        let mut file = vec![3, 0, 0, 0, i as u8];
        file.extend_from_slice(&vec![0xCD; 64 << 10]);
        client.send(&file).unwrap();

        let input = vec![1, 0, 0, 0, i as u8];
        let input_start = Instant::now();
        client.send(&input).unwrap();

        let mut video = vec![2, 0, 0, 0, i as u8];
        video.extend_from_slice(&vec![0xEF; 1 << 10]);
        let video_start = Instant::now();
        client.send(&video).unwrap();

        let mut got_input = false;
        let mut got_video = false;
        while !(got_input && got_video) {
            let echo = client.recv().unwrap().unwrap();
            match echo[0] {
                1 => {
                    got_input = true;
                    input_loaded.push(input_start.elapsed());
                }
                2 => {
                    got_video = true;
                    video_loaded.push(video_start.elapsed());
                }
                other => panic!("unexpected echo channel {other}"),
            }
        }
    }

    let loaded_p95 = p95(video_loaded);
    let input_p95 = p95(input_loaded);
    let delta = loaded_p95.saturating_sub(baseline_p95);
    eprintln!(
        "R2_CONCURRENCY video_base_p95={baseline_p95:?} video_loaded_p95={loaded_p95:?} delta={delta:?} input_p95={input_p95:?}"
    );
    assert!(
        delta < Duration::from_millis(10),
        "video p95 delta {delta:?}"
    );
    assert!(
        input_p95 < Duration::from_millis(5),
        "input p95 {input_p95:?}"
    );
    let file_bytes = server_thread.join().unwrap();
    assert_eq!(file_bytes, 100 * (5 + (64 << 10)));

    client.close().unwrap();
}

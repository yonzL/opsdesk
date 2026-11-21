//! 常驻 host/client 会话：协商后同一条连接上交换 control 与数据平面。

use std::collections::BTreeMap;
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use aerlyn_wire::{
    bit_depth, chroma,
    data::{ClipAck, InputBatch, InputEvent},
    pair,
    payload::{ClipData, FileChunk},
    plane::{type_id, AudioFmt, CursorReset},
    AdjustReason, ClientConfig as HandshakeClientConfig, Codec, CodecCap, CodecConfig,
    ControlMessage, DecodeError, FileAck, FileBitmap, FileEnd, FileResumeHint, FrameAck, HostStats,
    InputStatus, MediaHeader, NetReport, Ping, PlaneMessage, Rect, RequestKeyframe, Resume,
    ResumeSnapshot, ResumeTicket, SelectedCodec, ServerConfig, Signer, SliceNack, SliceRecovery,
    StreamEnd, StreamHello, TicketError, TicketStore, Verifier, VideoConfig,
    VideoDatagramReassembler, VideoReady, VideoReassembler, CH_CLIPBOARD, CH_FEEDBACK, CH_FILE,
    CH_INPUT, CH_VIDEO,
};
use opsdesk_client_core::{ClientConfig, ClientSession};
use opsdesk_codec::{EncoderConfig, FfmpegEncoder, Frame, VideoEncoder};
use opsdesk_net::{DecodedPlaneEvent, PlaneEvent};
use opsdesk_service::{
    decode_raw_rects, BroadcastHost, DecodeAction, FileRecvSink, FileSendStream,
    FileSparseRecvSink, FileSparseSendStream, HostSession, ServiceConfig,
};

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

fn configs() -> (ServiceConfig, ClientConfig) {
    let server_cfg = ServerConfig {
        version: 400,
        host_fp: vec![9; 32],
        nonce: vec![1; 32],
        caps: 0x3,
        session_id: 42,
        token: vec![3; 32],
        resume_ticket: None,
    };
    let service = ServiceConfig {
        handshake: server_cfg,
        host_caps: vec![CodecCap::new(Codec::H264)],
        codec_configs: vec![CodecConfig {
            display: 0,
            codec: Codec::H264.id(),
            profile: 2,
            level: 51,
            chroma: chroma::I420,
            bit_depth: bit_depth::EIGHT,
            extradata: vec![0, 0, 0, 1, 0x67, 0x64, 0x00, 0x1f],
        }],
        frame_id: 100,
        frame_payload: vec![1, 2, 3],
    };
    let client = ClientConfig {
        handshake: HandshakeClientConfig {
            version: 400,
            public_key: vec![7; 32],
            caps: 0x3,
            caps_required: 0,
            codec_caps: vec![CodecCap::new(Codec::H264)],
            actor_host: "client".into(),
            expected_host_fp: None,
        },
        video: VideoConfig {
            req_id: 1,
            display: 0,
            codec_pref: vec![Codec::H264.id()],
            max_fps: 60,
            max_kbps: 8_000,
            ..VideoConfig::default()
        },
    };
    (service, client)
}

fn multi_codec_configs() -> (ServiceConfig, ClientConfig) {
    let (mut service, mut client) = configs();
    let codecs = [Codec::H264, Codec::H265, Codec::Av1];
    service.host_caps = codecs.iter().copied().map(CodecCap::new).collect();
    service.codec_configs = codecs
        .iter()
        .map(|codec| CodecConfig {
            display: 0,
            codec: codec.id(),
            profile: 0,
            level: 0,
            chroma: chroma::I420,
            bit_depth: bit_depth::EIGHT,
            extradata: Vec::new(),
        })
        .collect();
    client.handshake.codec_caps = service.host_caps.clone();
    client.video.codec_pref = codecs.iter().map(|codec| codec.id()).collect();
    (service, client)
}

#[test]
fn host_and_client_exchange_file_and_clipboard_after_one_negotiation() {
    let (client_conn, server_conn) = pair();
    let (service_cfg, client_cfg) = configs();

    let server = thread::spawn(move || {
        let mut host = HostSession::accept(server_conn, &service_cfg, &FakeVerifier).unwrap();
        assert_eq!(host.selected.codec, Codec::H264);
        host.send_stream_hello(&StreamHello {
            channel: 1,
            display: 0,
            codec: Codec::H264.id(),
            profile: 2,
            chroma: chroma::I420,
            width: 1920,
            height: 1080,
            fps: 60,
            kbps: 8_000,
        })
        .unwrap();
        assert_eq!(host.send_next_video(1, true, &[4, 5, 6]).unwrap(), 1);

        // 客户端先发输入与剪贴板；host 收到后回文件块与 HostStats。
        match host.recv().unwrap() {
            PlaneEvent::Frame(frame) => {
                assert_eq!(frame.channel, CH_INPUT);
                assert_eq!(frame.type_id, type_id::input::INPUT_BATCH);
                let input = InputBatch::decode(&frame.payload).unwrap();
                assert_eq!(input.events, vec![InputEvent::Move { x: 1, y: 2 }]);
                assert_eq!(host.io.machine().last_input_seq, Some(1));
            }
            PlaneEvent::Control(_) => panic!("expected input frame"),
        }
        match host.recv().unwrap() {
            PlaneEvent::Frame(frame) => {
                assert_eq!(frame.channel, CH_CLIPBOARD);
                assert_eq!(frame.type_id, type_id::clipboard::CLIP_DATA);
                let clip = ClipData::decode(&frame.payload).unwrap();
                assert_eq!(clip.data, b"hello");
            }
            PlaneEvent::Control(_) => panic!("expected clipboard frame"),
        }

        let chunk = FileChunk {
            offset: 0,
            data: b"file-body".to_vec(),
        };
        host.send_file_chunk(&chunk).unwrap();
        host.send_file_end(&FileEnd { sha256: [0x5A; 32] }).unwrap();
        host.send_control(&ControlMessage::HostStats(HostStats {
            max_fps: 60,
            actual_fps: 59,
            accepted_max_kbps: 8_000,
            capture_ms: 1,
            encode_ms: 2,
            drop_frames: 0,
            codec: Codec::H264.id(),
        }))
        .unwrap();
        host.send_stream_end(&StreamEnd { reason: 1 }).unwrap();
    });

    let mut client = ClientSession::connect(client_conn, &client_cfg, &FakeSigner).unwrap();
    assert_eq!(client.ready.codec, Codec::H264.id());
    match client.recv().unwrap() {
        PlaneEvent::Frame(frame) => {
            assert_eq!(frame.channel, CH_VIDEO);
            assert_eq!(frame.type_id, type_id::video::STREAM_HELLO);
            assert_eq!(StreamHello::decode(&frame.payload).unwrap().width, 1920);
        }
        PlaneEvent::Control(_) => panic!("expected stream hello"),
    }
    match client.recv().unwrap() {
        PlaneEvent::Frame(frame) => {
            assert_eq!(frame.channel, CH_VIDEO);
            assert_eq!(frame.type_id, type_id::video::VIDEO_FRAME);
            let header = MediaHeader::decode(&frame.payload).unwrap();
            assert_eq!(header.frame_id, 1);
            assert!(header.key());
        }
        PlaneEvent::Control(_) => panic!("expected video frame"),
    }
    assert_eq!(client.io.machine().last_frame_id, 1);

    client
        .send_input(&InputBatch {
            seq: 1,
            ts_us: 1_000,
            monitor: 0,
            events: vec![InputEvent::Move { x: 1, y: 2 }],
        })
        .unwrap();
    assert_eq!(client.io.machine().last_input_seq, Some(1));
    let clip = ClipData {
        header: aerlyn_wire::data::ClipDataHeader {
            seq: 7,
            format: 1,
            offset: 0,
        },
        data: b"hello".to_vec(),
    };
    client.send_clip(&clip).unwrap();

    let file = client.recv().unwrap();
    let file_end = client.recv().unwrap();
    let stats = client.recv().unwrap();
    let stream_end = client.recv().unwrap();
    match file {
        PlaneEvent::Frame(frame) => {
            assert_eq!(frame.channel, CH_FILE);
            assert_eq!(
                FileChunk::decode(&frame.payload).unwrap().data,
                b"file-body"
            );
        }
        PlaneEvent::Control(_) => panic!("expected file frame"),
    }
    match file_end {
        PlaneEvent::Frame(frame) => {
            assert_eq!(frame.type_id, type_id::file::FILE_END);
            assert_eq!(FileEnd::decode(&frame.payload).unwrap().sha256, [0x5A; 32]);
        }
        PlaneEvent::Control(_) => panic!("expected file end"),
    }
    match stats {
        PlaneEvent::Control(ControlMessage::HostStats(stats)) => {
            assert_eq!(stats.actual_fps, 59);
        }
        _ => panic!("expected HostStats"),
    }
    match stream_end {
        PlaneEvent::Frame(frame) => {
            assert_eq!(frame.type_id, type_id::video::STREAM_END);
            assert_eq!(StreamEnd::decode(&frame.payload).unwrap().reason, 1);
        }
        PlaneEvent::Control(_) => panic!("expected stream end"),
    }

    server.join().unwrap();
}

#[test]
fn file_resume_hint_crosses_the_session_api() {
    let (client_conn, server_conn) = pair();
    let (service_cfg, client_cfg) = configs();

    let server = thread::spawn(move || {
        let mut host = HostSession::accept(server_conn, &service_cfg, &FakeVerifier).unwrap();
        match host.recv().unwrap() {
            PlaneEvent::Frame(frame) => {
                assert_eq!(frame.channel, CH_FILE);
                assert_eq!(frame.type_id, type_id::file::FILE_RESUME_HINT);
                FileResumeHint::decode(&frame.payload).unwrap()
            }
            PlaneEvent::Control(_) => panic!("expected file resume hint"),
        }
    });

    let mut client = ClientSession::connect(client_conn, &client_cfg, &FakeSigner).unwrap();
    let hint = FileResumeHint {
        task_id: 17,
        resume_offset: 3 << 20,
    };
    client.send_file_resume_hint(&hint).unwrap();
    assert_eq!(server.join().unwrap(), hint);
}

#[test]
fn resume_constructors_continue_frame_and_input_sequences() {
    let (client_conn, mut server_conn) = pair();
    let (mut service_cfg, client_cfg) = configs();
    service_cfg.handshake.resume_ticket = Some(ResumeTicket {
        id: 1,
        nonce: [2; 16],
        exp_ms: 10_000,
    });

    let server = thread::spawn(move || {
        let session =
            aerlyn_wire::server_handshake(&mut server_conn, &service_cfg.handshake, &FakeVerifier)
                .unwrap();
        (session, server_conn)
    });
    let mut client_conn = client_conn;
    let client_session =
        aerlyn_wire::client_handshake(&mut client_conn, &client_cfg.handshake, &FakeSigner)
            .unwrap();
    let (server_session, _server_conn) = server.join().unwrap();
    assert_eq!(client_session.resume_ticket.unwrap().id, 1);

    let ready = VideoReady {
        req_id: 1,
        display: 0,
        codec: Codec::H264.id(),
        profile: 2,
        level: 51,
        chroma: chroma::I420,
        bit_depth: bit_depth::EIGHT,
        width: 1920,
        height: 1080,
        max_fps: 60,
        max_kbps: 8_000,
        hw: false,
    };
    let codec_config = CodecConfig {
        display: 0,
        codec: Codec::H264.id(),
        profile: 2,
        level: 51,
        chroma: chroma::I420,
        bit_depth: bit_depth::EIGHT,
        extradata: vec![0, 0, 0, 1, 0x67, 0x64, 0x00, 0x1f],
    };

    let (client_conn, server_conn) = pair();
    let server = thread::spawn(move || {
        let snapshot = ResumeSnapshot {
            last_frame_id: 5,
            last_input_seq: Some(3),
            files: BTreeMap::new(),
            clip_seq: None,
            audio: false,
            video: None,
        };
        let selected = SelectedCodec {
            codec: Codec::H264,
            profile_bit: 1 << 2,
            chroma: chroma::I420,
            bit_depth: bit_depth::EIGHT,
            host_hw: false,
            client_hw: false,
            max_fps: 60,
            max_kbps: 8_000,
        };
        let mut host = HostSession::resume(
            server_conn,
            server_session,
            selected,
            snapshot,
            1_000,
            Some(ResumeTicket {
                id: 2,
                nonce: [3; 16],
                exp_ms: 11_000,
            }),
        )
        .unwrap();
        assert_eq!(host.io.machine().last_frame_id, 5);
        assert_eq!(host.io.machine().last_input_seq, Some(3));
        assert_eq!(host.send_next_video(10, true, &[9]).unwrap(), 6);
        match host.recv().unwrap() {
            PlaneEvent::Frame(frame) => {
                assert_eq!(frame.channel, CH_INPUT);
                let input = InputBatch::decode(&frame.payload).unwrap();
                assert_eq!(input.seq, 4);
                assert_eq!(host.io.machine().last_input_seq, Some(4));
            }
            PlaneEvent::Control(_) => panic!("expected input frame"),
        }
    });

    let mut client =
        ClientSession::resume(client_conn, &client_session, 5, 3, ready, codec_config).unwrap();
    assert_eq!(client.ready.codec, Codec::H264.id());
    assert_eq!(client.io.machine().last_frame_id, 5);
    assert_eq!(client.io.machine().last_input_seq, Some(3));
    match client.recv().unwrap() {
        PlaneEvent::Frame(frame) => {
            assert_eq!(frame.channel, CH_VIDEO);
            let header = MediaHeader::decode(&frame.payload).unwrap();
            assert_eq!(header.frame_id, 6);
        }
        PlaneEvent::Control(_) => panic!("expected video frame"),
    }
    assert_eq!(
        client
            .send_next_input(2_000, 0, vec![InputEvent::Move { x: 3, y: 4 }])
            .unwrap(),
        4
    );
    let state = client.resume_state();
    assert_eq!(state.last_frame_id, 6);
    assert_eq!(state.last_input_seq, 4);
    assert_eq!(state.session.resume_ticket.unwrap().id, 2);
    server.join().unwrap();
}

#[test]
fn resume_with_ticket_store_rotates_and_consumes_old_ticket() {
    let (client_conn, mut server_conn) = pair();
    let (mut service_cfg, client_cfg) = configs();
    let mut store = TicketStore::new();
    let first = store.issue(42, 0, [2; 16]);
    service_cfg.handshake.resume_ticket = Some(first);

    let server = thread::spawn(move || {
        let session =
            aerlyn_wire::server_handshake(&mut server_conn, &service_cfg.handshake, &FakeVerifier)
                .unwrap();
        (session, server_conn)
    });
    let mut client_conn = client_conn;
    let client_session =
        aerlyn_wire::client_handshake(&mut client_conn, &client_cfg.handshake, &FakeSigner)
            .unwrap();
    let (server_session, _server_conn) = server.join().unwrap();
    assert_eq!(client_session.resume_ticket.unwrap().id, 1);

    let ready = VideoReady {
        req_id: 1,
        display: 0,
        codec: Codec::H264.id(),
        profile: 2,
        level: 51,
        chroma: chroma::I420,
        bit_depth: bit_depth::EIGHT,
        width: 1920,
        height: 1080,
        max_fps: 60,
        max_kbps: 8_000,
        hw: false,
    };
    let codec_config = CodecConfig {
        display: 0,
        codec: Codec::H264.id(),
        profile: 2,
        level: 51,
        chroma: chroma::I420,
        bit_depth: bit_depth::EIGHT,
        extradata: vec![0, 0, 0, 1, 0x67, 0x64, 0x00, 0x1f],
    };

    let (client_conn, server_conn) = pair();
    let server = thread::spawn(move || {
        let snapshot = ResumeSnapshot {
            last_frame_id: 5,
            last_input_seq: Some(3),
            files: BTreeMap::new(),
            clip_seq: None,
            audio: false,
            video: None,
        };
        let selected = SelectedCodec {
            codec: Codec::H264,
            profile_bit: 1 << 2,
            chroma: chroma::I420,
            bit_depth: bit_depth::EIGHT,
            host_hw: false,
            client_hw: false,
            max_fps: 60,
            max_kbps: 8_000,
        };
        let mut host = HostSession::resume_with_store(
            server_conn,
            server_session,
            selected,
            snapshot,
            &mut store,
            1_000,
            [3; 16],
        )
        .unwrap();
        assert_eq!(host.session.resume_ticket.unwrap().id, 2);
        assert_eq!(host.send_next_video(10, true, &[9]).unwrap(), 6);
        match host.recv().unwrap() {
            PlaneEvent::Frame(frame) => {
                let input = InputBatch::decode(&frame.payload).unwrap();
                assert_eq!(input.seq, 4);
            }
            PlaneEvent::Control(_) => panic!("expected input frame"),
        }
        store
    });

    let mut client =
        ClientSession::resume(client_conn, &client_session, 5, 3, ready, codec_config).unwrap();
    assert_eq!(client.session.resume_ticket.unwrap().id, 2);
    match client.recv().unwrap() {
        PlaneEvent::Frame(frame) => {
            let header = MediaHeader::decode(&frame.payload).unwrap();
            assert_eq!(header.frame_id, 6);
        }
        PlaneEvent::Control(_) => panic!("expected video frame"),
    }
    assert_eq!(
        client
            .send_next_input(2_000, 0, vec![InputEvent::Move { x: 3, y: 4 }])
            .unwrap(),
        4
    );
    let mut store = server.join().unwrap();
    assert_eq!(store.len(), 2);
    let replay = store.redeem(
        42,
        &Resume {
            ticket_id: 1,
            nonce: [2; 16],
            last_frame_id: 5,
            last_input_seq: 3,
        },
        1_200,
        [4; 16],
    );
    assert_eq!(replay, Err(TicketError::AlreadyUsed));
}

#[test]
fn accept_with_store_issues_initial_ticket() {
    let (client_conn, server_conn) = pair();
    let (service_cfg, client_cfg) = configs();
    let mut store = TicketStore::new();

    let server = thread::spawn(move || {
        let host = HostSession::accept_with_store(
            server_conn,
            &service_cfg,
            &FakeVerifier,
            &mut store,
            0,
            [2; 16],
        )
        .unwrap();
        assert_eq!(host.session.resume_ticket.unwrap().id, 1);
        (store, host.session)
    });

    let client = ClientSession::connect(client_conn, &client_cfg, &FakeSigner).unwrap();
    assert_eq!(client.session.resume_ticket.unwrap().id, 1);
    let (store, host_session) = server.join().unwrap();
    assert_eq!(store.len(), 1);
    assert_eq!(host_session.session_id, 42);
}

fn temp_file(tag: &str) -> std::path::PathBuf {
    let n = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "aerlyn-full-plane-{tag}-{}-{n}.bin",
        std::process::id()
    ))
}

#[test]
fn file_stream_roundtrip_over_host_session() {
    let (client_conn, server_conn) = pair();
    let (service_cfg, client_cfg) = configs();
    let src = temp_file("src");
    let dst = temp_file("dst");
    let data: Vec<u8> = (0..300 * 1024 + 7).map(|i| (i * 13 + 5) as u8).collect();
    fs::write(&src, &data).unwrap();

    let server_src = src.clone();
    let server = thread::spawn(move || {
        let mut host = HostSession::accept(server_conn, &service_cfg, &FakeVerifier).unwrap();
        let mut send = FileSendStream::open(&server_src, 64 << 10, 4).unwrap();
        host.send_file_stream(&mut send).unwrap();
    });

    let mut client = ClientSession::connect(client_conn, &client_cfg, &FakeSigner).unwrap();
    let mut sink = FileRecvSink::create(&dst, data.len() as u64, 64 << 10, 4).unwrap();
    let end = client
        .recv_file_chunks(|chunk| sink.accept(chunk).map_err(|e| e.to_string()))
        .unwrap();
    sink.finish(end).unwrap();

    server.join().unwrap();
    assert_eq!(fs::read(&dst).unwrap(), data);
    let _ = fs::remove_file(src);
    let _ = fs::remove_file(dst);
}

#[test]
fn sparse_file_stream_roundtrip_over_host_session() {
    let (client_conn, server_conn) = pair();
    let (service_cfg, client_cfg) = configs();
    let src = temp_file("sparse-src");
    let dst = temp_file("sparse-dst");
    let block = 64usize << 10;
    let credit = 4;
    let data: Vec<u8> = (0..5 * 64 * 1024 + 123)
        .map(|i| (i * 29 + 11) as u8)
        .collect();
    let block_count = ((data.len() + block - 1) / block) as u32;
    fs::write(&src, &data).unwrap();

    let mut acked = FileBitmap::new(block_count).unwrap();
    acked.set(1).unwrap();
    acked.set(3).unwrap();

    let server_src = src.clone();
    let server = thread::spawn(move || {
        let mut host = HostSession::accept(server_conn, &service_cfg, &FakeVerifier).unwrap();
        let mut send = FileSparseSendStream::new(&server_src, block as u32, credit, acked).unwrap();
        host.send_file_stream_sparse(&mut send).unwrap();
    });

    let mut client = ClientSession::connect(client_conn, &client_cfg, &FakeSigner).unwrap();
    let mut sink = FileSparseRecvSink::create(
        &dst,
        data.len() as u64,
        block as u32,
        credit,
        FileBitmap::new(block_count).unwrap(),
    )
    .unwrap();
    for index in [1usize, 3] {
        let start = index * block;
        let end = (start + block).min(data.len());
        sink.accept(&FileChunk {
            offset: start as u64,
            data: data[start..end].to_vec(),
        })
        .unwrap();
    }
    let end = client
        .recv_file_chunks_sparse(|chunk| sink.accept(chunk).map_err(|e| e.to_string()))
        .unwrap();
    sink.finish(end).unwrap();

    server.join().unwrap();
    assert_eq!(fs::read(&dst).unwrap(), data);
    let _ = fs::remove_file(src);
    let _ = fs::remove_file(dst);
}

#[test]
fn resume_hint_drives_prefix_resume_over_host_session() {
    let (client_conn, server_conn) = pair();
    let (service_cfg, client_cfg) = configs();
    let src = temp_file("resume-src");
    let dst = temp_file("resume-dst");
    let block = 64 << 10;
    let credit = 4;
    let data: Vec<u8> = (0..5 * 64 * 1024 + 123)
        .map(|i| (i * 17 + 9) as u8)
        .collect();
    let size = data.len() as u64;
    fs::write(&src, &data).unwrap();

    // 先落两个块，detach 保留预分配临时文件，模拟断线后的本地半成品。
    let mut partial = FileRecvSink::create(&dst, size, block, credit).unwrap();
    let mut seed = FileSendStream::open(&src, block, credit).unwrap();
    for _ in 0..2 {
        let chunk = seed.next_chunk().unwrap().unwrap();
        partial.accept(&chunk).unwrap();
    }
    let part = partial.detach();
    let offset = 2 * u64::from(block);

    let server_src = src.clone();
    let server = thread::spawn(move || {
        let mut host = HostSession::accept(server_conn, &service_cfg, &FakeVerifier).unwrap();
        match host.recv().unwrap() {
            PlaneEvent::Frame(frame)
                if frame.channel == CH_FILE && frame.type_id == type_id::file::FILE_RESUME_HINT =>
            {
                let hint = FileResumeHint::decode(&frame.payload).unwrap();
                assert_eq!(hint.resume_offset, offset);
                host.send_file_stream_from(&server_src, block, credit, hint.resume_offset)
                    .unwrap();
            }
            _ => panic!("expected FileResumeHint"),
        }
    });

    let mut client = ClientSession::connect(client_conn, &client_cfg, &FakeSigner).unwrap();
    client
        .send_file_resume_hint(&FileResumeHint {
            task_id: 7,
            resume_offset: offset,
        })
        .unwrap();
    let mut sink = FileRecvSink::resume(&dst, &part, size, block, credit, offset).unwrap();
    let end = client
        .recv_file_chunks(|chunk| sink.accept(chunk).map_err(|e| e.to_string()))
        .unwrap();
    sink.finish(end).unwrap();

    server.join().unwrap();
    assert_eq!(fs::read(&dst).unwrap(), data);
    let _ = fs::remove_file(src);
    let _ = fs::remove_file(dst);
}

#[test]
fn zstd_file_stream_roundtrip_over_host_session() {
    let (client_conn, server_conn) = pair();
    let (service_cfg, client_cfg) = configs();
    let src = temp_file("zstd-src");
    let dst = temp_file("zstd-dst");
    let data = vec![b'Z'; 256 * 1024];
    fs::write(&src, &data).unwrap();

    let server_src = src.clone();
    let server = thread::spawn(move || {
        let mut host = HostSession::accept(server_conn, &service_cfg, &FakeVerifier).unwrap();
        let mut send = FileSendStream::open(&server_src, 64 << 10, 4).unwrap();
        host.send_file_stream_zstd(&mut send, 3).unwrap();
    });

    let mut client = ClientSession::connect(client_conn, &client_cfg, &FakeSigner).unwrap();
    let mut sink = FileRecvSink::create(&dst, data.len() as u64, 64 << 10, 4).unwrap();
    let end = client
        .recv_file_chunks_zstd(|payload| {
            assert!(payload.data.len() < payload.header.uncompressed_len as usize);
            sink.accept_zstd(payload).map_err(|e| e.to_string())
        })
        .unwrap();
    sink.finish(end).unwrap();

    server.join().unwrap();
    assert_eq!(fs::read(&dst).unwrap(), data);
    let _ = fs::remove_file(src);
    let _ = fs::remove_file(dst);
}

#[test]
fn host_recv_file_chunks_drives_client_sender() {
    let (client_conn, server_conn) = pair();
    let (service_cfg, client_cfg) = configs();
    let src = temp_file("host-recv-src");
    let dst = temp_file("host-recv-dst");
    let data: Vec<u8> = (0..200 * 1024 + 11).map(|i| (i * 7 + 3) as u8).collect();
    fs::write(&src, &data).unwrap();

    let client_src = src.clone();
    let client = thread::spawn(move || {
        let mut client = ClientSession::connect(client_conn, &client_cfg, &FakeSigner).unwrap();
        let mut send = FileSendStream::open(&client_src, 64 << 10, 4).unwrap();
        loop {
            while let Some(chunk) = send.next_chunk().unwrap() {
                client.send_file_chunk(&chunk).unwrap();
            }
            if send.is_complete() {
                let end = send.finish().unwrap();
                client.send_file_end(&end).unwrap();
                break;
            }
            loop {
                if let PlaneEvent::Frame(frame) = client.recv().unwrap() {
                    if frame.channel == CH_FILE && frame.type_id == type_id::file::FILE_ACK {
                        let ack = FileAck::decode(&frame.payload).unwrap();
                        send.on_ack(ack).unwrap();
                        break;
                    }
                }
            }
        }
    });

    let mut host = HostSession::accept(server_conn, &service_cfg, &FakeVerifier).unwrap();
    let mut sink = FileRecvSink::create(&dst, data.len() as u64, 64 << 10, 4).unwrap();
    let end = host
        .recv_file_chunks(|chunk| sink.accept(chunk).map_err(|e| e.to_string()))
        .unwrap();
    sink.finish(end).unwrap();

    client.join().unwrap();
    assert_eq!(fs::read(&dst).unwrap(), data);
    let _ = fs::remove_file(src);
    let _ = fs::remove_file(dst);
}

#[test]
fn host_recv_file_chunks_zstd_drives_client_sender() {
    let (client_conn, server_conn) = pair();
    let (service_cfg, client_cfg) = configs();
    let src = temp_file("host-recv-zstd-src");
    let dst = temp_file("host-recv-zstd-dst");
    let data = vec![b'Q'; 192 * 1024];
    fs::write(&src, &data).unwrap();

    let client_src = src.clone();
    let client = thread::spawn(move || {
        let mut client = ClientSession::connect(client_conn, &client_cfg, &FakeSigner).unwrap();
        let mut send = FileSendStream::open(&client_src, 64 << 10, 4).unwrap();
        loop {
            while let Some(chunk) = send.next_chunk_zstd(3).unwrap() {
                client.send_file_chunk_zstd(&chunk).unwrap();
            }
            if send.is_complete() {
                let end = send.finish().unwrap();
                client.send_file_end(&end).unwrap();
                break;
            }
            loop {
                if let PlaneEvent::Frame(frame) = client.recv().unwrap() {
                    if frame.channel == CH_FILE && frame.type_id == type_id::file::FILE_ACK {
                        let ack = FileAck::decode(&frame.payload).unwrap();
                        send.on_ack(ack).unwrap();
                        break;
                    }
                }
            }
        }
    });

    let mut host = HostSession::accept(server_conn, &service_cfg, &FakeVerifier).unwrap();
    let mut sink = FileRecvSink::create(&dst, data.len() as u64, 64 << 10, 4).unwrap();
    let end = host
        .recv_file_chunks_zstd(|payload| sink.accept_zstd(payload).map_err(|e| e.to_string()))
        .unwrap();
    sink.finish(end).unwrap();

    client.join().unwrap();
    assert_eq!(fs::read(&dst).unwrap(), data);
    let _ = fs::remove_file(src);
    let _ = fs::remove_file(dst);
}

#[test]
fn client_stream_lifecycle_and_feedback_typed_api() {
    let (client_conn, server_conn) = pair();
    let (service_cfg, client_cfg) = configs();

    let hello = StreamHello {
        channel: 1,
        display: 0,
        codec: Codec::H264.id(),
        profile: 100,
        chroma: chroma::I420,
        width: 1920,
        height: 1080,
        fps: 60,
        kbps: 12_000,
    };
    let report = NetReport {
        rtt_us: 1_500,
        loss_ppm: 2_000,
        recv_bps: 24_000_000,
        queue_ms: 8,
    };
    let nack = SliceNack {
        frame_id: 44,
        missing_bitmap: 0x8000_0000_0000_0001,
        ..Default::default()
    };
    let nack_for_server = nack.clone();
    let stats = HostStats {
        max_fps: 60,
        actual_fps: 59,
        accepted_max_kbps: 12_000,
        capture_ms: 3,
        encode_ms: 4,
        drop_frames: 0,
        codec: Codec::H264.id(),
    };
    let input_status = InputStatus {
        seq: 17,
        code: 0,
        injected: 16,
        failed: 1,
    };
    let keyframe = RequestKeyframe {
        display: 0,
        reason: 1,
    };

    let server = thread::spawn(move || {
        let mut host = HostSession::accept(server_conn, &service_cfg, &FakeVerifier).unwrap();
        let mut frames = Vec::new();
        while frames.len() < 3 {
            match host.recv().unwrap() {
                PlaneEvent::Frame(frame) => frames.push(frame),
                PlaneEvent::Control(_) => {}
            }
        }
        assert_eq!(frames[0].channel, CH_VIDEO);
        assert_eq!(frames[0].type_id, type_id::video::STREAM_HELLO);
        assert_eq!(StreamHello::decode(&frames[0].payload).unwrap(), hello);

        assert_eq!(frames[1].channel, CH_FEEDBACK);
        assert_eq!(frames[1].type_id, type_id::feedback::NET_REPORT);
        assert_eq!(NetReport::decode(&frames[1].payload).unwrap(), report);

        assert_eq!(frames[2].channel, CH_FEEDBACK);
        assert_eq!(frames[2].type_id, type_id::feedback::SLICE_NACK);
        assert_eq!(
            SliceNack::decode(&frames[2].payload).unwrap(),
            nack_for_server
        );

        host.send_host_stats(&stats).unwrap();
        host.send_input_status(&input_status).unwrap();
        let request = loop {
            match host.recv().unwrap() {
                PlaneEvent::Control(ControlMessage::RequestKeyframe(req)) => break req,
                PlaneEvent::Control(_) => {}
                PlaneEvent::Frame(_) => panic!("expected RequestKeyframe control"),
            }
        };
        assert_eq!(request, keyframe);
        host.send_stream_end(&StreamEnd { reason: 3 }).unwrap();
    });

    let mut client = ClientSession::connect(client_conn, &client_cfg, &FakeSigner).unwrap();
    client.send_stream_hello(&hello).unwrap();
    client.send_net_report(&report).unwrap();
    client.send_slice_nack(&nack).unwrap();

    match client.recv().unwrap() {
        PlaneEvent::Control(ControlMessage::HostStats(got)) => assert_eq!(got, stats),
        other => panic!("expected HostStats, got {other:?}"),
    }
    match client.recv().unwrap() {
        PlaneEvent::Control(ControlMessage::InputStatus(got)) => assert_eq!(got, input_status),
        other => panic!("expected InputStatus, got {other:?}"),
    }
    client.request_keyframe(&keyframe).unwrap();

    match client.recv().unwrap() {
        PlaneEvent::Frame(frame) => {
            assert_eq!(frame.channel, CH_VIDEO);
            assert_eq!(frame.type_id, type_id::video::STREAM_END);
            assert_eq!(
                StreamEnd::decode(&frame.payload).unwrap(),
                StreamEnd { reason: 3 }
            );
        }
        PlaneEvent::Control(_) => panic!("expected StreamEnd"),
    }
    server.join().unwrap();
}

#[test]
fn six_plane_typed_helpers_roundtrip() {
    let (client_conn, server_conn) = pair();
    let (service_cfg, client_cfg) = configs();

    let clip_ack = ClipAck {
        seq: 9,
        received_upto: 4096,
        credit: 4,
    };
    let cursor_reset = CursorReset { generation: 7 };
    let audio_fmt = AudioFmt {
        codec: 1,
        rate: 48_000,
        channels: 2,
        frame_ms: 20,
    };

    let server = thread::spawn(move || {
        let mut host = HostSession::accept(server_conn, &service_cfg, &FakeVerifier).unwrap();
        host.send_clip_ack(&clip_ack).unwrap();
        host.send_cursor_reset(&cursor_reset).unwrap();
        host.send_audio_fmt(&audio_fmt).unwrap();

        match host.recv_decoded().unwrap() {
            DecodedPlaneEvent::Plane(PlaneMessage::ClipAck(ack)) => {
                assert_eq!(ack, clip_ack);
            }
            other => panic!("expected decoded clipboard ack, got {other:?}"),
        }
    });

    let mut client = ClientSession::connect(client_conn, &client_cfg, &FakeSigner).unwrap();
    match client.recv_decoded().unwrap() {
        DecodedPlaneEvent::Plane(PlaneMessage::ClipAck(ack)) => assert_eq!(ack, clip_ack),
        other => panic!("expected decoded clipboard ack, got {other:?}"),
    }
    match client.recv_decoded().unwrap() {
        DecodedPlaneEvent::Plane(PlaneMessage::CursorReset(reset)) => {
            assert_eq!(reset, cursor_reset)
        }
        other => panic!("expected decoded cursor reset, got {other:?}"),
    }
    match client.recv_decoded().unwrap() {
        DecodedPlaneEvent::Plane(PlaneMessage::AudioFmt(fmt)) => assert_eq!(fmt, audio_fmt),
        other => panic!("expected decoded audio fmt, got {other:?}"),
    }
    client.send_clip_ack(&clip_ack).unwrap();
    server.join().unwrap();
}

#[test]
fn raw_fallback_negotiates_and_streams_over_session() {
    let (client_conn, server_conn) = pair();
    let (mut service_cfg, mut client_cfg) = configs();
    service_cfg.host_caps = vec![CodecCap::new(Codec::Raw)];
    client_cfg.handshake.codec_caps = vec![CodecCap::new(Codec::Raw)];
    client_cfg.video.codec_pref.clear();

    let server = thread::spawn(move || {
        let mut host = HostSession::accept(server_conn, &service_cfg, &FakeVerifier).unwrap();
        assert_eq!(host.selected.codec, Codec::Raw);
        assert_eq!(host.selected.chroma, chroma::BGRA);
        assert_eq!(host.selected.max_fps, 5);
        host.send_next_video(0, true, &[0u8; 64]).unwrap();
    });

    let mut client = ClientSession::connect(client_conn, &client_cfg, &FakeSigner).unwrap();
    assert_eq!(client.ready.codec, Codec::Raw.id());
    assert_eq!(client.ready.chroma, chroma::BGRA);
    assert_eq!(client.ready.max_fps, 5);

    match client.recv().unwrap() {
        PlaneEvent::Frame(frame) => {
            assert_eq!(frame.channel, CH_VIDEO);
            let header = MediaHeader::decode(&frame.payload).unwrap();
            assert_eq!(header.codec(), Some(Codec::Raw));
            assert!(header.key());
            assert_eq!(&frame.payload[36..], &[0u8; 64]);
        }
        PlaneEvent::Control(_) => panic!("expected RAW video frame"),
    }
    server.join().unwrap();
}

#[test]
fn resume_denied_falls_back_to_full_hello_on_same_connection() {
    let (mut client_conn, mut server_conn) = pair();
    let (mut service_cfg, client_cfg) = configs();
    let mut store = TicketStore::new();
    let first = store.issue(42, 0, [2; 16]);
    service_cfg.handshake.resume_ticket = Some(first);
    let initial_handshake = service_cfg.handshake.clone();

    let server = thread::spawn(move || {
        let session =
            aerlyn_wire::server_handshake(&mut server_conn, &initial_handshake, &FakeVerifier)
                .unwrap();
        (session, server_conn)
    });
    let client_session =
        aerlyn_wire::client_handshake(&mut client_conn, &client_cfg.handshake, &FakeSigner)
            .unwrap();
    let (server_session, server_conn) = server.join().unwrap();
    assert_eq!(client_session.resume_ticket.unwrap().id, 1);

    let ready = VideoReady {
        req_id: 1,
        display: 0,
        codec: Codec::H264.id(),
        profile: 2,
        level: 51,
        chroma: chroma::I420,
        bit_depth: bit_depth::EIGHT,
        width: 1920,
        height: 1080,
        max_fps: 60,
        max_kbps: 8_000,
        hw: false,
    };
    let codec_config = CodecConfig {
        display: 0,
        codec: Codec::H264.id(),
        profile: 2,
        level: 51,
        chroma: chroma::I420,
        bit_depth: bit_depth::EIGHT,
        extradata: vec![0, 0, 0, 1, 0x67, 0x64, 0x00, 0x1f],
    };

    let mut bad = client_session.clone();
    bad.resume_ticket.as_mut().unwrap().nonce = [9; 16];

    let server = thread::spawn(move || {
        let snapshot = ResumeSnapshot {
            last_frame_id: 5,
            last_input_seq: Some(3),
            files: BTreeMap::new(),
            clip_seq: None,
            audio: false,
            video: None,
        };
        let selected = SelectedCodec {
            codec: Codec::H264,
            profile_bit: 1 << 2,
            chroma: chroma::I420,
            bit_depth: bit_depth::EIGHT,
            host_hw: false,
            client_hw: false,
            max_fps: 60,
            max_kbps: 8_000,
        };
        let mut host = HostSession::resume_or_accept(
            server_conn,
            server_session,
            selected,
            snapshot,
            &mut store,
            1_000,
            [3; 16],
            &service_cfg,
            &FakeVerifier,
        )
        .unwrap();
        assert_eq!(host.send_next_video(10, true, &[1, 2, 3]).unwrap(), 1);
    });

    let mut client = ClientSession::resume_or_connect(
        client_conn,
        &client_cfg,
        &FakeSigner,
        &bad,
        0,
        0,
        ready,
        codec_config,
    )
    .unwrap();
    assert_eq!(client.ready.codec, Codec::H264.id());
    match client.recv().unwrap() {
        PlaneEvent::Frame(frame) => {
            assert_eq!(frame.channel, CH_VIDEO);
            let header = MediaHeader::decode(&frame.payload).unwrap();
            assert_eq!(header.frame_id, 1);
        }
        PlaneEvent::Control(_) => panic!("expected video frame"),
    }
    server.join().unwrap();
}

#[test]
fn focus_loss_updates_actual_fps_and_throttles_video() {
    let (client_conn, server_conn) = pair();
    let (service_cfg, client_cfg) = configs();

    let server = thread::spawn(move || {
        let mut host = HostSession::accept(server_conn, &service_cfg, &FakeVerifier).unwrap();
        assert_eq!(host.notify_focus(false, 1).unwrap(), 10);
        host.send_video(1, 0, true, &[1]).unwrap();
        host.send_video(2, 16_666, false, &[2]).unwrap();
        host.send_video(3, 33_332, false, &[3]).unwrap();
        host.send_control(&ControlMessage::Ping(Ping { seq: 1, ts_ms: 0 }))
            .unwrap();

        assert_eq!(host.notify_focus(true, 1).unwrap(), 60);
        host.send_video(4, 100_000, false, &[4]).unwrap();
        host.send_video(5, 116_666, false, &[5]).unwrap();
        host.send_video(6, 133_332, false, &[6]).unwrap();
        host.send_control(&ControlMessage::Ping(Ping { seq: 2, ts_ms: 0 }))
            .unwrap();
        loop {
            match host.recv().unwrap() {
                PlaneEvent::Control(ControlMessage::Pong(pong)) if pong.seq == 2 => break,
                _ => {}
            }
        }
    });

    let mut client = ClientSession::connect(client_conn, &client_cfg, &FakeSigner).unwrap();
    let started = Instant::now();
    let adjusted = loop {
        match client.recv().unwrap() {
            PlaneEvent::Control(ControlMessage::VideoAdjusted(adjusted)) => break adjusted,
            other => panic!("expected focus VideoAdjusted, got {other:?}"),
        }
    };
    assert_eq!(adjusted.display, 1);
    assert_eq!(adjusted.max_fps, 60);
    assert_eq!(adjusted.actual_fps, 10);
    assert!(started.elapsed() < Duration::from_millis(200));

    let mut throttled = Vec::new();
    loop {
        match client.recv().unwrap() {
            PlaneEvent::Frame(frame) => {
                throttled.push(MediaHeader::decode(&frame.payload).unwrap().frame_id)
            }
            PlaneEvent::Control(ControlMessage::Ping(Ping { seq: 1, .. })) => break,
            PlaneEvent::Control(ControlMessage::VideoAdjusted(_)) => {}
            other => panic!("unexpected frame while unfocused: {other:?}"),
        }
    }
    assert_eq!(throttled, vec![1]);

    let restored = loop {
        match client.recv().unwrap() {
            PlaneEvent::Control(ControlMessage::VideoAdjusted(adjusted)) => break adjusted,
            other => panic!("expected focus restore, got {other:?}"),
        }
    };
    assert_eq!(restored.actual_fps, 60);

    let mut restored_ids = Vec::new();
    loop {
        match client.recv().unwrap() {
            PlaneEvent::Frame(frame) => {
                restored_ids.push(MediaHeader::decode(&frame.payload).unwrap().frame_id)
            }
            PlaneEvent::Control(ControlMessage::Ping(Ping { seq: 2, .. })) => break,
            other => panic!("unexpected frame after focus restore: {other:?}"),
        }
    }
    assert_eq!(restored_ids, vec![4, 5, 6]);
    server.join().unwrap();
}

#[test]
fn codec_switches_mid_stream_with_continuous_frame_ids() {
    let (client_conn, server_conn) = pair();
    let (mut service_cfg, mut client_cfg) = configs();
    service_cfg.host_caps = vec![CodecCap::new(Codec::H264), CodecCap::new(Codec::H265)];
    service_cfg.codec_configs.push(CodecConfig {
        display: 0,
        codec: Codec::H265.id(),
        profile: 1,
        level: 120,
        chroma: chroma::I420,
        bit_depth: bit_depth::EIGHT,
        extradata: vec![0, 0, 0, 1, 0x40, 0x01],
    });
    client_cfg.handshake.codec_caps = vec![CodecCap::new(Codec::H264), CodecCap::new(Codec::H265)];
    client_cfg.video.codec_pref = vec![Codec::H264.id(), Codec::H265.id()];
    let video = client_cfg.video.clone();
    let switch_start = Arc::new(Mutex::new(None));
    let switch_signal = Arc::clone(&switch_start);

    let server = thread::spawn(move || {
        let mut host = HostSession::accept(server_conn, &service_cfg, &FakeVerifier).unwrap();
        assert_eq!(host.selected.codec, Codec::H264);
        host.send_stream_hello(&StreamHello {
            channel: 0,
            display: 0,
            codec: Codec::H264.id(),
            profile: 2,
            chroma: chroma::I420,
            width: 1920,
            height: 1080,
            fps: 60,
            kbps: 8_000,
        })
        .unwrap();
        for frame_id in 1..=5u32 {
            assert_eq!(
                host.send_next_video(0, true, &[frame_id as u8; 3]).unwrap(),
                frame_id
            );
        }

        let started = Instant::now();
        *switch_signal.lock().unwrap() = Some(started);
        let selected = host
            .switch_codec(&video, &service_cfg, Codec::H265)
            .unwrap();
        let switch_ms = started.elapsed().as_millis();
        assert_eq!(selected.codec, Codec::H265);
        assert!(host.needs_keyframe());
        assert_eq!(host.send_next_video(0, true, &[4, 5, 6]).unwrap(), 6);
        switch_ms
    });

    let mut client = ClientSession::connect(client_conn, &client_cfg, &FakeSigner).unwrap();
    let session_id = client.session.session_id;

    // 旧流的 StreamHello + 1..=5 帧。
    match client.recv().unwrap() {
        PlaneEvent::Frame(frame) => {
            assert_eq!(frame.type_id, type_id::video::STREAM_HELLO);
            let hello = StreamHello::decode(&frame.payload).unwrap();
            assert_eq!(hello.codec, Codec::H264.id());
        }
        PlaneEvent::Control(_) => panic!("expected initial StreamHello"),
    }
    for frame_id in 1..=5u32 {
        match client.recv().unwrap() {
            PlaneEvent::Frame(frame) => {
                let header = MediaHeader::decode(&frame.payload).unwrap();
                assert_eq!(header.frame_id, frame_id);
                assert_eq!(header.codec(), Some(Codec::H264));
            }
            PlaneEvent::Control(_) => panic!("expected initial video frame"),
        }
    }

    let mut saw_end = false;
    let mut saw_ready = false;
    let mut saw_config = false;
    let mut saw_hello = false;
    let mut saw_key = false;
    for _ in 0..12 {
        match client.recv().unwrap() {
            PlaneEvent::Control(ControlMessage::VideoReady(ready)) => {
                assert_eq!(ready.codec, Codec::H265.id());
                saw_ready = true;
            }
            PlaneEvent::Control(ControlMessage::CodecConfig(config)) => {
                assert_eq!(config.codec, Codec::H265.id());
                saw_config = true;
            }
            PlaneEvent::Frame(frame)
                if frame.channel == CH_VIDEO && frame.type_id == type_id::video::STREAM_END =>
            {
                let end = StreamEnd::decode(&frame.payload).unwrap();
                assert_eq!(end.reason, StreamEnd::CODEC_SWITCH);
                saw_end = true;
            }
            PlaneEvent::Frame(frame)
                if frame.channel == CH_VIDEO && frame.type_id == type_id::video::STREAM_HELLO =>
            {
                let hello = StreamHello::decode(&frame.payload).unwrap();
                assert_eq!(hello.codec, Codec::H265.id());
                saw_hello = true;
            }
            PlaneEvent::Frame(frame) if frame.channel == CH_VIDEO => {
                let header = MediaHeader::decode(&frame.payload).unwrap();
                assert_eq!(header.codec(), Some(Codec::H265));
                assert_eq!(header.frame_id, 6);
                assert!(header.key());
                saw_key = true;
            }
            _ => {}
        }
        if saw_key {
            break;
        }
    }

    assert_eq!(client.session.session_id, session_id);
    assert!(saw_end && saw_ready && saw_config && saw_hello && saw_key);
    let started = switch_start.lock().unwrap().unwrap();
    assert!(started.elapsed() < Duration::from_millis(300));
    assert!(server.join().unwrap() < 300);
}

#[test]
fn decode_errors_request_keyframe_then_fall_back_within_same_session() {
    let (client_conn, server_conn) = pair();
    let (service_cfg, client_cfg) = multi_codec_configs();
    let video = client_cfg.video.clone();
    let host_cfg = service_cfg.clone();

    let server = thread::spawn(move || {
        let mut host = HostSession::accept(server_conn, &host_cfg, &FakeVerifier).unwrap();
        assert_eq!(host.selected.codec, Codec::H264);
        for (index, now_ms) in [1_000u64, 2_000, 3_000].into_iter().enumerate() {
            let event = host.recv().unwrap();
            let PlaneEvent::Control(ControlMessage::DecodeError(err)) = event else {
                panic!("expected DecodeError, got {event:?}");
            };
            let action = host
                .handle_decode_error(&err, &video, &host_cfg, now_ms)
                .unwrap();
            if index < 2 {
                assert_eq!(action, DecodeAction::Keyframe);
            } else {
                let DecodeAction::Switched(selected) = action else {
                    panic!("expected codec switch, got {action:?}");
                };
                assert_eq!(selected.codec, Codec::H265);
            }
        }
        assert_eq!(host.selected.codec, Codec::H265);
        assert!(host.needs_keyframe());
        assert_eq!(
            host.send_next_video(4_000_000, true, &[9, 9, 9]).unwrap(),
            1
        );
    });

    let mut client = ClientSession::connect(client_conn, &client_cfg, &FakeSigner).unwrap();
    for frame_id in 0..3 {
        client
            .send_control(&ControlMessage::DecodeError(DecodeError {
                display: 0,
                codec: Codec::H264.id(),
                frame_id,
                reason: "inject".into(),
            }))
            .unwrap();
    }

    let mut ready = None;
    let mut config = None;
    let mut frame_seen = false;
    while !frame_seen {
        match client.recv().unwrap() {
            PlaneEvent::Control(ControlMessage::VideoReady(v)) => ready = Some(v),
            PlaneEvent::Control(ControlMessage::CodecConfig(c)) => config = Some(c),
            PlaneEvent::Frame(frame) => {
                assert_eq!(frame.channel, CH_VIDEO);
                let header = MediaHeader::decode(&frame.payload).unwrap();
                assert_eq!(header.codec(), Some(Codec::H265));
                assert_eq!(header.frame_id, 1);
                assert!(header.key());
                frame_seen = true;
            }
            _ => {}
        }
    }
    assert_eq!(ready.unwrap().codec, Codec::H265.id());
    assert_eq!(config.unwrap().codec, Codec::H265.id());
    server.join().unwrap();
}

#[test]
fn decode_errors_exhaust_all_codecs_and_close_the_session() {
    let (client_conn, server_conn) = pair();
    let (service_cfg, client_cfg) = configs();
    let video = client_cfg.video.clone();
    let host_cfg = service_cfg.clone();

    let server = thread::spawn(move || {
        let mut host = HostSession::accept(server_conn, &host_cfg, &FakeVerifier).unwrap();
        for now_ms in [1_000u64, 2_000, 3_000] {
            let event = host.recv().unwrap();
            let PlaneEvent::Control(ControlMessage::DecodeError(err)) = event else {
                panic!("expected DecodeError, got {event:?}");
            };
            let action = host
                .handle_decode_error(&err, &video, &host_cfg, now_ms)
                .unwrap();
            if now_ms < 3_000 {
                assert_eq!(action, DecodeAction::Keyframe);
            } else {
                assert_eq!(action, DecodeAction::Exhausted);
            }
        }
    });

    let mut client = ClientSession::connect(client_conn, &client_cfg, &FakeSigner).unwrap();
    for frame_id in 0..3 {
        client
            .send_control(&ControlMessage::DecodeError(DecodeError {
                display: 0,
                codec: Codec::H264.id(),
                frame_id,
                reason: "inject".into(),
            }))
            .unwrap();
    }

    let mut error_code = None;
    let mut bye_code = None;
    for _ in 0..5 {
        match client.recv() {
            Ok(PlaneEvent::Control(ControlMessage::Error(e))) => error_code = Some(e.code),
            Ok(PlaneEvent::Control(ControlMessage::Bye(b))) => {
                bye_code = Some(b.code);
                break;
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }
    assert_eq!(error_code, Some(50));
    assert_eq!(bye_code, Some(50));
    server.join().unwrap();
}

#[test]
fn max_fps_pauses_and_resumes_with_keyframe() {
    let (client_conn, server_conn) = pair();
    let (service_cfg, client_cfg) = configs();

    let server = thread::spawn(move || {
        let mut host = HostSession::accept(server_conn, &service_cfg, &FakeVerifier).unwrap();
        assert_eq!(host.max_fps(), 60);

        let video30 = loop {
            match host.recv().unwrap() {
                PlaneEvent::Control(ControlMessage::VideoConfig(video)) => break video,
                _ => {}
            }
        };
        assert_eq!(host.apply_video_config(&video30).unwrap().max_fps, 30);

        // 30 fps: pts 0/16.666/34.000 ms；中间一帧应按上限丢弃。
        host.send_video(10, 0, true, &[1]).unwrap();
        host.send_video(11, 16_666, false, &[2]).unwrap();
        host.send_video(12, 34_000, false, &[3]).unwrap();
        host.send_control(&ControlMessage::Ping(Ping { seq: 1, ts_ms: 0 }))
            .unwrap();

        let video0 = loop {
            match host.recv().unwrap() {
                PlaneEvent::Control(ControlMessage::VideoConfig(video)) => break video,
                _ => {}
            }
        };
        assert_eq!(host.apply_video_config(&video0).unwrap().max_fps, 0);
        assert!(host.is_paused());
        host.send_video(13, 50_000, false, &[4]).unwrap();
        host.send_control(&ControlMessage::Ping(Ping { seq: 2, ts_ms: 0 }))
            .unwrap();

        let video60 = loop {
            match host.recv().unwrap() {
                PlaneEvent::Control(ControlMessage::VideoConfig(video)) => break video,
                _ => {}
            }
        };
        assert_eq!(host.apply_video_config(&video60).unwrap().max_fps, 60);
        assert!(host.needs_keyframe());
        assert!(matches!(
            host.send_video(14, 60_000, false, &[5]),
            Err(opsdesk_service::ServiceError::Protocol(_))
        ));
        host.send_video(15, 60_000, true, &[6]).unwrap();
        host.send_control(&ControlMessage::Ping(Ping { seq: 3, ts_ms: 0 }))
            .unwrap();
        // 等客户端确认收到恢复帧，避免内存连接在发送队列排空前被 drop。
        // 客户端读 Ping 3 时会自动回 Pong 3，先消费它。
        loop {
            match host.recv().unwrap() {
                PlaneEvent::Control(ControlMessage::Ping(Ping { seq: 4, .. })) => break,
                PlaneEvent::Control(ControlMessage::Pong(_)) => {}
                other => panic!("expected pong or client ack ping, got {other:?}"),
            }
        }
    });

    let mut client = ClientSession::connect(client_conn, &client_cfg, &FakeSigner).unwrap();

    client
        .send_control(&ControlMessage::VideoConfig(VideoConfig {
            req_id: 2,
            max_fps: 30,
            ..VideoConfig::default()
        }))
        .unwrap();
    match client.recv().unwrap() {
        PlaneEvent::Control(ControlMessage::VideoReady(ready)) => {
            assert_eq!(ready.max_fps, 30)
        }
        other => panic!("expected VideoReady 30, got {other:?}"),
    }

    let mut ids = Vec::new();
    loop {
        match client.recv().unwrap() {
            PlaneEvent::Frame(frame) => {
                let header = MediaHeader::decode(&frame.payload).unwrap();
                ids.push(header.frame_id);
            }
            PlaneEvent::Control(ControlMessage::Ping(Ping { seq: 1, ts_ms: 0 })) => break,
            other => panic!("unexpected frame while 30fps: {other:?}"),
        }
    }
    assert_eq!(ids, vec![10, 12]);

    client
        .send_control(&ControlMessage::VideoConfig(VideoConfig {
            req_id: 3,
            max_fps: 0,
            ..VideoConfig::default()
        }))
        .unwrap();
    match client.recv().unwrap() {
        PlaneEvent::Control(ControlMessage::VideoReady(ready)) => {
            assert_eq!(ready.max_fps, 0)
        }
        other => panic!("expected paused VideoReady, got {other:?}"),
    }
    loop {
        match client.recv().unwrap() {
            PlaneEvent::Control(ControlMessage::Ping(Ping { seq: 2, ts_ms: 0 })) => break,
            PlaneEvent::Frame(_) => panic!("paused session must not send video"),
            _ => {}
        }
    }

    client
        .send_control(&ControlMessage::VideoConfig(VideoConfig {
            req_id: 4,
            max_fps: 60,
            ..VideoConfig::default()
        }))
        .unwrap();
    match client.recv().unwrap() {
        PlaneEvent::Control(ControlMessage::VideoReady(ready)) => {
            assert_eq!(ready.max_fps, 60)
        }
        other => panic!("expected resumed VideoReady, got {other:?}"),
    }
    let mut resumed = None;
    loop {
        match client.recv().unwrap() {
            PlaneEvent::Frame(frame) => {
                let header = MediaHeader::decode(&frame.payload).unwrap();
                resumed = Some((header.frame_id, header.key()));
            }
            PlaneEvent::Control(ControlMessage::Ping(Ping { seq: 3, ts_ms: 0 })) => break,
            other => panic!("unexpected resumed frame: {other:?}"),
        }
    }
    assert_eq!(resumed, Some((15, true)));
    client
        .send_control(&ControlMessage::Ping(Ping { seq: 4, ts_ms: 0 }))
        .unwrap();
    server.join().unwrap();
}

#[test]
fn channel_hello_requires_session_token() {
    let (client_conn, server_conn) = pair();
    let (service_cfg, client_cfg) = configs();
    let server = thread::spawn(move || {
        let mut host = HostSession::accept(server_conn, &service_cfg, &FakeVerifier).unwrap();
        for _ in 0..2 {
            host.recv().unwrap();
        }
        host
    });
    let mut client = ClientSession::connect(client_conn, &client_cfg, &FakeSigner).unwrap();
    let session_id = 42;

    client
        .send_control(&ControlMessage::ChannelHello(aerlyn_wire::ChannelHello {
            channel: 3,
            session_id,
            token: vec![9; 32],
        }))
        .unwrap();
    let reply = loop {
        match client.recv().unwrap() {
            PlaneEvent::Control(msg) => break msg,
            PlaneEvent::Frame(_) => {}
        }
    };
    assert!(matches!(
        reply,
        ControlMessage::Rejected(r) if r.code == aerlyn_wire::ErrorCode::TokenInvalid.code()
    ));

    client
        .send_control(&ControlMessage::ChannelHello(aerlyn_wire::ChannelHello {
            channel: 3,
            session_id,
            token: vec![3; 32],
        }))
        .unwrap();
    let reply = loop {
        match client.recv().unwrap() {
            PlaneEvent::Control(msg) => break msg,
            PlaneEvent::Frame(_) => {}
        }
    };
    assert!(matches!(
        reply,
        ControlMessage::ChannelWelcome(w) if w.channel == 3
    ));
    server.join().unwrap();
}

#[test]
fn all_codecs_failing_falls_back_to_raw_dirty_rects() {
    let (client_conn, server_conn) = pair();
    let (mut service_cfg, mut client_cfg) = configs();
    let caps: Vec<CodecCap> = Codec::PERFORMANCE
        .iter()
        .copied()
        .chain(std::iter::once(Codec::Raw))
        .map(CodecCap::new)
        .collect();
    service_cfg.host_caps = caps.clone();
    client_cfg.handshake.codec_caps = caps;
    client_cfg.video.codec_pref = Codec::PERFORMANCE.iter().map(|c| c.id()).collect();
    let video = client_cfg.video.clone();

    let width = 4u16;
    let height = 4u16;
    let mut bgra = Vec::new();
    for y in 0..height {
        for x in 0..width {
            bgra.extend_from_slice(&[x as u8, y as u8, (x * 7 + y * 13) as u8, 0xff]);
        }
    }
    let rects = [Rect::new(1, 1, 2, 2), Rect::new(0, 3, 4, 1)];

    let server_bgra = bgra.clone();
    let server = thread::spawn(move || {
        let mut host = HostSession::accept(server_conn, &service_cfg, &FakeVerifier).unwrap();
        assert_eq!(host.selected.codec, Codec::H264);
        for codec in Codec::PERFORMANCE {
            for _ in 0..3 {
                host.decode_failures.record(codec.id(), 1_000);
            }
        }
        let action = host
            .handle_decode_error(
                &DecodeError {
                    display: 0,
                    codec: Codec::H264.id(),
                    frame_id: 1,
                    reason: "all performance codecs failed".into(),
                },
                &video,
                &service_cfg,
                2_000,
            )
            .unwrap();
        let DecodeAction::Switched(selected) = action else {
            panic!("expected RAW fallback, got {action:?}");
        };
        assert_eq!(selected.codec, Codec::Raw);
        assert_eq!(selected.chroma, chroma::BGRA);
        assert!(selected.max_fps <= 5);
        host.send_raw_frame(1, 1_000_000, width, height, &server_bgra, &rects)
            .unwrap();
        loop {
            match host.recv().unwrap() {
                PlaneEvent::Control(ControlMessage::Ping(Ping { seq: 9, .. })) => break,
                PlaneEvent::Frame(_) => {}
                _ => {}
            }
        }
    });

    let mut client = ClientSession::connect(client_conn, &client_cfg, &FakeSigner).unwrap();
    let frame = loop {
        match client.recv().unwrap() {
            PlaneEvent::Frame(frame) if frame.channel == CH_VIDEO => break frame,
            PlaneEvent::Control(_) => {}
            PlaneEvent::Frame(other) => panic!("unexpected frame channel {}", other.channel),
        }
    };
    let header = MediaHeader::decode(&frame.payload).unwrap();
    assert_eq!(header.codec(), Some(Codec::Raw));
    assert!(header.key());
    assert_eq!(header.rects, rects);
    let parts = decode_raw_rects(&header.rects, &frame.payload[header.hdr_len()..]).unwrap();
    assert_eq!(parts.len(), 2);
    for part in &parts {
        for y in 0..part.rect.h as usize {
            let row = part.rect.w as usize * 4;
            let src = (part.rect.y as usize + y) * width as usize * 4 + part.rect.x as usize * 4;
            assert_eq!(&part.pixels[y * row..(y + 1) * row], &bgra[src..src + row]);
        }
    }
    client
        .send_control(&ControlMessage::Ping(Ping { seq: 9, ts_ms: 0 }))
        .unwrap();
    server.join().unwrap();
}

#[test]
fn large_video_frame_fragments_and_reassembles_over_session() {
    let (client_conn, server_conn) = pair();
    let (service_cfg, client_cfg) = configs();
    let payload = vec![0xA7; 600 * 1024 + 9];
    let expected = payload.clone();

    let server = thread::spawn(move || {
        let mut host = HostSession::accept(server_conn, &service_cfg, &FakeVerifier).unwrap();
        host.send_video(77, 123_456, true, &expected).unwrap();
        // 等客户端确认已收完整帧，避免内存连接先被 drop。
        // 客户端默认恢复路径会在分片未齐时先发 SliceNack，跳过这些反馈帧。
        let mut saw_nack = false;
        loop {
            match host.recv().unwrap() {
                PlaneEvent::Frame(f) if f.channel == CH_FEEDBACK => {
                    assert_eq!(f.type_id, type_id::feedback::SLICE_NACK);
                    saw_nack = true;
                    continue;
                }
                PlaneEvent::Control(ControlMessage::Ping(p)) => {
                    assert_eq!(p.seq, 31);
                    break;
                }
                other => panic!("expected ping, got {other:?}"),
            }
        }
        assert!(
            saw_nack,
            "default recovery path must NACK incomplete fragments"
        );
    });

    let mut client = ClientSession::connect(client_conn, &client_cfg, &FakeSigner).unwrap();
    let mut reassembler = VideoReassembler::new();
    let frame = client
        .recv_video_frame(&mut reassembler)
        .unwrap()
        .expect("complete frame");
    assert_eq!(frame.header.frame_id, 77);
    assert!(frame.header.key());
    assert_eq!(frame.payload, payload);
    client
        .send_control(&ControlMessage::Ping(Ping { seq: 31, ts_ms: 0 }))
        .unwrap();
    server.join().unwrap();
}

#[test]
fn media_in_flight_window_drops_and_resumes_after_ack() {
    let (client_conn, server_conn) = pair();
    let (service_cfg, client_cfg) = configs();

    let server = thread::spawn(move || {
        let mut host = HostSession::accept(server_conn, &service_cfg, &FakeVerifier).unwrap();
        host.set_media_base_rtt_ms(0); // 8 Mbps -> 64 KiB 下限窗口
        assert_eq!(
            host.media_in_flight.as_ref().unwrap().window_bytes(),
            64 << 10
        );

        host.send_video(1, 0, true, &vec![0u8; 60 << 10]).unwrap();
        assert_eq!(host.media_in_flight.as_ref().unwrap().pending_frames(), 1);

        // 在途 60 KiB，窗口只剩 4 KiB；10 KiB 被丢弃并要求下一帧 KEY。
        host.send_video(2, 20_000, false, &vec![0u8; 10 << 10])
            .unwrap();
        assert_eq!(host.media_in_flight.as_ref().unwrap().pending_frames(), 1);
        assert_eq!(host.media_in_flight.as_ref().unwrap().dropped_frames(), 1);
        assert!(host.force_keyframe);

        loop {
            match host.recv().unwrap() {
                PlaneEvent::Frame(frame)
                    if frame.channel == CH_FEEDBACK
                        && frame.type_id == type_id::feedback::FRAME_ACK =>
                {
                    let ack = FrameAck::decode(&frame.payload).unwrap();
                    assert_eq!(ack.ack_frame_id, 1);
                    assert_eq!(host.media_in_flight.as_ref().unwrap().pending_frames(), 0);
                    host.send_video(3, 2_000, true, &vec![0u8; 4 << 10])
                        .unwrap();
                    assert_eq!(host.media_in_flight.as_ref().unwrap().pending_frames(), 1);
                }
                PlaneEvent::Control(ControlMessage::Ping(p)) => {
                    assert_eq!(p.seq, 32);
                    break;
                }
                other => panic!("unexpected event: {other:?}"),
            }
        }
    });

    let mut client = ClientSession::connect(client_conn, &client_cfg, &FakeSigner).unwrap();
    client
        .send_ack(&FrameAck {
            ack_frame_id: 1,
            recv_ts_us: 0,
            decode_done_us: 0,
            queue_depth: 0,
            dropped: 1,
        })
        .unwrap();
    client
        .send_control(&ControlMessage::Ping(Ping { seq: 32, ts_ms: 0 }))
        .unwrap();
    server.join().unwrap();
}

#[test]
fn net_reports_drive_abr_and_keyframe() {
    let (client_conn, server_conn) = pair();
    let (service_cfg, client_cfg) = configs();

    let server = thread::spawn(move || {
        let mut host = HostSession::accept(server_conn, &service_cfg, &FakeVerifier).unwrap();
        host.enable_abr(8_000);
        for _ in 0..5 {
            host.recv().unwrap();
        }
        assert_eq!(host.abr_target_kbps(), 4_800);
        assert_eq!(host.selected.max_kbps, 4_800);
        assert!(host.force_keyframe);
        host.send_control(&ControlMessage::Ping(Ping { seq: 77, ts_ms: 0 }))
            .unwrap();
        loop {
            match host.recv().unwrap() {
                PlaneEvent::Control(ControlMessage::Ping(p)) if p.seq == 78 => break,
                _ => {}
            }
        }
    });

    let mut client = ClientSession::connect(client_conn, &client_cfg, &FakeSigner).unwrap();
    for _ in 0..5 {
        client
            .send_frame(
                CH_FEEDBACK,
                type_id::feedback::NET_REPORT,
                0,
                &NetReport {
                    rtt_us: 40_000,
                    loss_ppm: 0,
                    recv_bps: 0,
                    queue_ms: 300,
                }
                .encode(),
            )
            .unwrap();
    }

    let mut adjusted = false;
    loop {
        match client.recv().unwrap() {
            PlaneEvent::Control(ControlMessage::VideoAdjusted(a)) => {
                assert_eq!(a.reason, AdjustReason::Congestion);
                adjusted = true;
            }
            PlaneEvent::Control(ControlMessage::Ping(p)) if p.seq == 77 => {
                client
                    .send_control(&ControlMessage::Ping(Ping { seq: 78, ts_ms: 0 }))
                    .unwrap();
                break;
            }
            _ => {}
        }
    }
    assert!(adjusted);
    server.join().unwrap();
}

#[test]
fn slice_nack_and_request_keyframe_force_next_key() {
    let (service_cfg, client_cfg) = configs();
    let (server_conn, client_conn) = pair();

    let server = thread::spawn(move || {
        let mut host = HostSession::accept(server_conn, &service_cfg, &FakeVerifier).unwrap();

        let _nack = host.recv().unwrap();
        assert!(host.force_keyframe);
        assert!(host.send_video(1, 0, false, &[1, 2, 3]).is_err());
        host.send_video(2, 0, true, &[1, 2, 3]).unwrap();

        let _request = host.recv().unwrap();
        assert!(host.force_keyframe);
        assert!(host.send_video(3, 0, false, &[1, 2, 3]).is_err());
        host.send_video(4, 0, true, &[1, 2, 3]).unwrap();
        host.send_stream_end(&StreamEnd { reason: 0 }).unwrap();
    });

    let mut client = ClientSession::connect(client_conn, &client_cfg, &FakeSigner).unwrap();
    let mut recovery = SliceRecovery::new();
    let nack = client
        .observe_slice_recovery(&mut recovery, 1, 0b10, 1_000)
        .unwrap()
        .unwrap();
    assert_eq!(nack.frame_id, 1);
    assert_eq!(nack.missing_bitmap, 0b10);
    assert!(client
        .poll_slice_recovery(&mut recovery, 1_019)
        .unwrap()
        .is_none());
    let request = client
        .poll_slice_recovery(&mut recovery, 1_020)
        .unwrap()
        .unwrap();
    assert_eq!(request.reason, 1);
    assert!(client
        .poll_slice_recovery(&mut recovery, 1_021)
        .unwrap()
        .is_none());

    let mut keys = Vec::new();
    while keys.len() < 2 {
        if let PlaneEvent::Frame(frame) = client.recv().unwrap() {
            if frame.channel == CH_VIDEO {
                let header = MediaHeader::decode(&frame.payload).unwrap();
                if header.key() {
                    keys.push(header.frame_id);
                }
            }
        }
    }
    assert_eq!(keys, vec![2, 4]);
    server.join().unwrap();
}

#[test]
fn video_datagram_roundtrips_after_negotiation() {
    let (client_conn, server_conn) = pair();
    let (service_cfg, client_cfg) = configs();
    let payload: Vec<u8> = (0..2_500).map(|i| (i % 251) as u8).collect();
    let sent = payload.clone();

    let server = thread::spawn(move || {
        let mut host = HostSession::accept(server_conn, &service_cfg, &FakeVerifier).unwrap();
        host.send_video_datagram(77, 123_000, true, Codec::H264, &sent)
            .unwrap();
    });

    let mut client = ClientSession::connect(client_conn, &client_cfg, &FakeSigner).unwrap();
    let mut reassembler = VideoDatagramReassembler::new();
    let deadline = Instant::now() + Duration::from_secs(2);
    let frame = loop {
        if let Some(frame) = client.recv_video_datagram(&mut reassembler).unwrap() {
            break frame;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for video datagram"
        );
        thread::sleep(Duration::from_millis(1));
    };
    assert_eq!(frame.frame_id, 77);
    assert!(frame.key);
    assert_eq!(frame.pts_us, 123_000);
    assert_eq!(frame.codec, Codec::H264.id());
    assert_eq!(frame.payload, payload);
    server.join().unwrap();
}

#[test]
fn broadcast_ignores_background_codec_mismatch() {
    let (service_cfg, client_h264) = multi_codec_configs();
    let (_, mut client_h265) = multi_codec_configs();
    client_h265.video.codec_pref = vec![Codec::H265.id()];

    let mut server_handles = Vec::new();
    let mut clients = Vec::new();
    for client_cfg in [client_h264, client_h265] {
        let (client_conn, server_conn) = pair();
        let cfg = service_cfg.clone();
        server_handles.push(thread::spawn(move || {
            HostSession::accept(server_conn, &cfg, &FakeVerifier).unwrap()
        }));
        clients.push(ClientSession::connect(client_conn, &client_cfg, &FakeSigner).unwrap());
    }

    let sessions: Vec<_> = server_handles
        .into_iter()
        .map(|handle| handle.join().unwrap())
        .collect();
    let mut broadcast = BroadcastHost::new(sessions);
    let sent = broadcast
        .broadcast_video(1, 1_000, true, 0, |_plan| Ok(vec![0x42; 4_096]))
        .unwrap();
    // The second viewer is background and H265-encoded; the foreground H264
    // frame is still broadcast instead of being rejected by the background codec.
    assert_eq!(sent, 1);
    drop(clients);
}

#[test]
fn broadcast_host_encodes_once_for_two_viewers() {
    let (service_cfg, client_cfg) = configs();
    let mut server_handles = Vec::new();
    let mut clients = Vec::new();

    for _ in 0..2 {
        let (client_conn, server_conn) = pair();
        let cfg = service_cfg.clone();
        server_handles.push(thread::spawn(move || {
            HostSession::accept(server_conn, &cfg, &FakeVerifier).unwrap()
        }));
        clients.push(ClientSession::connect(client_conn, &client_cfg, &FakeSigner).unwrap());
    }

    let sessions: Vec<_> = server_handles
        .into_iter()
        .map(|handle| handle.join().unwrap())
        .collect();
    let mut broadcast = BroadcastHost::new(sessions);
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_in_encoder = Arc::clone(&calls);

    let sent = broadcast
        .broadcast_video(1, 1_000, true, 0, move |_plan| {
            calls_in_encoder.fetch_add(1, Ordering::SeqCst);
            Ok(vec![0x42; 4_096])
        })
        .unwrap();

    assert_eq!(sent, 2);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    drop(clients);
}

#[test]
fn broadcast_host_four_viewers_share_one_encoder() {
    let (service_cfg, client_cfg) = configs();
    let mut server_handles = Vec::new();
    let mut clients = Vec::new();
    for _ in 0..4 {
        let (client_conn, server_conn) = pair();
        let cfg = service_cfg.clone();
        server_handles.push(thread::spawn(move || {
            HostSession::accept(server_conn, &cfg, &FakeVerifier).unwrap()
        }));
        clients.push(ClientSession::connect(client_conn, &client_cfg, &FakeSigner).unwrap());
    }
    let sessions: Vec<_> = server_handles
        .into_iter()
        .map(|handle| handle.join().unwrap())
        .collect();
    let mut broadcast = BroadcastHost::new(sessions);
    // 基准只测编码/分发，不让在途窗口在无 ack 的测试里反压发送。
    for session in broadcast.sessions_mut() {
        session.media_in_flight = None;
    }

    // R9 真实编码器基线：先把 120 帧 1080p 实际编成 H.264，再用该码流做 4 viewer 分发。
    let encoded_path = "target/r9_four_viewer.h264.mkv";
    let _ = fs::remove_file(encoded_path);
    let ffmpeg = std::env::var("FFMPEG").unwrap_or_else(|_| "ffmpeg".to_string());
    let mut payloads: Vec<Vec<u8>> = Vec::new();
    match FfmpegEncoder::new(
        &ffmpeg,
        EncoderConfig::new(Codec::H264, 1920, 1080, 60, 8_000),
        encoded_path,
    ) {
        Ok(mut encoder) => {
            let width = 1920usize;
            let height = 1080usize;
            let stride = width * 4;
            let mut bgra = vec![0u8; stride * height];
            for y in 0..height {
                for x in 0..width {
                    let off = y * stride + x * 4;
                    bgra[off] = (x % 256) as u8;
                    bgra[off + 1] = (y % 256) as u8;
                    bgra[off + 2] = 128;
                    bgra[off + 3] = 255;
                }
            }
            let enc_start = Instant::now();
            for i in 0..120u64 {
                let frame = Frame::new_bgra(1920, 1080, stride, i * 16_667, bgra.clone()).unwrap();
                encoder.encode(&frame).expect("encode");
            }
            let report = encoder.finish().expect("finish");
            eprintln!(
                "R9_ENCODER frames={} wall_ms={} fps={:.1} cpu_pct={:.1} bytes={}",
                report.frames, report.wall_ms, report.fps, report.cpu_pct, report.bytes
            );
            eprintln!(
                "R9_ENCODER_DRIVER wall_ms={} fps={:.1}",
                enc_start.elapsed().as_millis(),
                120.0 / enc_start.elapsed().as_secs_f64()
            );
            let encoded = fs::read(encoded_path).expect("read encoded");
            payloads = (0..120)
                .map(|i| {
                    let start = encoded.len() * i / 120;
                    let end = encoded.len() * (i + 1) / 120;
                    encoded[start..end].to_vec()
                })
                .collect();
        }
        Err(err) => eprintln!("R9_ENCODER_SKIP {err}"),
    }

    let calls = Arc::new(AtomicUsize::new(0));
    let calls_in_encoder = Arc::clone(&calls);
    let frames = 120u32;
    let mut total_sent = 0usize;
    let start = Instant::now();
    for i in 0..frames {
        total_sent += broadcast
            .broadcast_video(
                i,
                u64::from(i) * 16_667,
                i % 10 == 0,
                u64::from(i) * 16_667,
                |_plan| {
                    calls_in_encoder.fetch_add(1, Ordering::SeqCst);
                    Ok(payloads
                        .get(i as usize)
                        .cloned()
                        .unwrap_or_else(|| vec![0x5a; 4_096]))
                },
            )
            .unwrap();
    }
    let elapsed = start.elapsed();
    let fps = f64::from(frames) / elapsed.as_secs_f64();
    eprintln!(
        "R9_4VIEWERS frames={frames} sent={total_sent} elapsed_ms={:.1} fps={fps:.1} encode_calls={}",
        elapsed.as_secs_f64() * 1000.0,
        calls.load(Ordering::SeqCst)
    );
    for id in 0..4 {
        if let Some(viewer) = broadcast.viewers().get(id) {
            eprintln!(
                "R9_VIEWER id={} active={} frames_sent={} skipped={}",
                id, viewer.config.active, viewer.frames_sent, viewer.frames_skipped
            );
        }
    }
    assert!(total_sent > 0);
    assert!(fps > 30.0, "4-viewer broadcast fps {fps:.1}");
    drop(clients);
}

//! A-3：一条平面回环 + `FakeHost`，跑通控制往返。
//!
//! 用 `MemoryConnection` 而不是真 QUIC：M0 要验的是"协议消息 → backend 调用 → 回复消息"
//! 这条链，传输细节由 `opsdesk-net` 自己的测试覆盖。真实 QUIC loopback 在 M1 接上
//! `serve()` 之后跑（`tests/multistream_session.rs` 已有同一套骨架）。
//!
//! 客户端侧也套 `PlaneIo`，与真实客户端同形。为此 `PlaneIo` 补记了本端发起的
//! `task_id`（协议库的状态机只登记入站请求那一半），回包不会再被误判成
//! `UnknownTask`——见 `crates/opsdesk-net/src/plane_io.rs` 的 `outbound_tasks`。

use aerlyn_wire::{
    ClipPull, ControlMessage, ErrorCode, FileGet, FileList, FileOffer, Ping, Pong, Screenshot, Side,
};
use opsdesk_host::{ClipFormat, ClipPayload, FakeHost, HostBackend};
use opsdesk_net::{DecodedPlaneEvent, PlaneIo};
use opsdesk_service::runtime::HostRuntime;

struct Harness {
    client: PlaneIo<aerlyn_wire::memory::MemoryConnection>,
    rt: HostRuntime<aerlyn_wire::memory::MemoryConnection, FakeHost>,
}

impl Harness {
    fn new() -> Self {
        Self::with_role(aerlyn_wire::Role::Control)
    }

    fn with_role(role: aerlyn_wire::Role) -> Self {
        let (client_conn, host_conn) = aerlyn_wire::memory::pair();
        let host_io = PlaneIo::new(host_conn, Side::Host, role);
        let client = PlaneIo::new(client_conn, Side::Client, aerlyn_wire::Role::Control);
        let backend = FakeHost::new();
        let root = backend.root().to_path_buf();
        Self {
            client,
            rt: HostRuntime::new(host_io, backend, root).with_role(role),
        }
    }

    /// 客户端读一条 control（跳过二进制帧）。
    fn client_recv(&mut self) -> ControlMessage {
        loop {
            match self.client.recv_decoded().expect("client recv") {
                DecodedPlaneEvent::Control(m) => return m,
                DecodedPlaneEvent::Plane(_) => continue,
            }
        }
    }

    /// host 读一条 control（跳过二进制帧）。
    fn host_recv(&mut self) -> ControlMessage {
        loop {
            match self.rt.io.recv_decoded().expect("host recv") {
                DecodedPlaneEvent::Control(m) => return m,
                DecodedPlaneEvent::Plane(_) => continue,
            }
        }
    }

    /// 发一条请求，让 host 处理，返回 host 的第一条回复。
    fn call(&mut self, req: ControlMessage) -> ControlMessage {
        self.client.send_control(&req).expect("client send");
        let msg = self.host_recv();
        self.rt.on_control(msg).expect("host dispatch");
        self.client_recv()
    }
}

#[test]
fn outbound_task_ledger_absorbs_the_reply() {
    // 没有补记时，客户端收到 `FileListing` 会被状态机判成 `UnknownTask` 并断链。
    // 这条用例锁住"发送方补记 + 容忍 + 终态释放"三步。
    let mut h = Harness::new();
    match h.call(ControlMessage::FileList(FileList {
        task_id: 9,
        dir: String::new(),
        offset: 0,
        limit: 10,
        show_hidden: false,
    })) {
        ControlMessage::FileListing(l) => assert_eq!(l.task_id, 9),
        other => panic!("expected FileListing, got {other:?}"),
    }
    assert!(h.client.outbound_tasks().contains(&9), "发送时补记");
    assert_eq!(h.client.tolerated_outbound_tasks(), 1, "回包被容忍一次");
    assert!(h.client.release_task(9), "终态释放");
    assert!(!h.client.outbound_tasks().contains(&9));
    assert!(!h.client.release_task(9), "重复释放返回 false");
}

#[test]
fn display_list_reports_both_screens() {
    // `DisplayList` 是 host→client 单向，且收方状态机要求 Streaming。
    // 客户端进 Streaming 的唯一入口是 `begin_local_video`（host 侧收到
    // `VideoConfig` 时由状态机自己调）——真实客户端在发起观看时也这么做
    // （`opsdesk-client-core` 开流前调同一个方法）。这一步不能省。
    let mut h = Harness::new();
    h.client
        .machine_mut()
        .begin_local_video(&aerlyn_wire::VideoConfig {
            req_id: 0,
            display: 1,
            codec_pref: Vec::new(),
            max_fps: 60,
            max_kbps: 8000,
            active: true,
            priority: 0,
            scale: 100,
            quality: 0,
            quality_mode: 0,
            chroma_pref: 0,
            bit_depth_pref: 0,
            extensions: Vec::new(),
        });

    h.rt.push_display_list().expect("push display list");
    match h.client_recv() {
        ControlMessage::DisplayList(l) => {
            assert_eq!(l.displays.len(), 2, "FakeHost 有 2 块屏");
            let primary: Vec<_> = l.displays.iter().filter(|d| d.primary).collect();
            assert_eq!(primary.len(), 1, "有且只有 1 块 primary");
            assert_eq!(primary[0].w, 1024);
            assert_eq!(primary[0].scale, 100);
            let second = l.displays.iter().find(|d| !d.primary).expect("second");
            assert_eq!(second.scale, 150, "第二块屏 150%");
            assert!(second.name.starts_with("\\\\.\\DISPLAY"));
        }
        other => panic!("expected DisplayList, got {other:?}"),
    }
}

#[test]
fn file_list_reports_root_entries_dir_first() {
    let mut h = Harness::new();
    match h.call(ControlMessage::FileList(FileList {
        task_id: 7,
        dir: String::new(),
        offset: 0,
        limit: 100,
        show_hidden: false,
    })) {
        ControlMessage::FileListing(l) => {
            assert_eq!(l.task_id, 7);
            assert_eq!(l.total, 3, "a.txt / b.bin / sub");
            assert!(l.entries[0].is_dir, "目录排在最前");
            assert_eq!(l.entries[0].name, "sub");
            assert_eq!(l.next_offset, 3);
            let names: Vec<&str> = l.entries.iter().map(|e| e.name.as_str()).collect();
            assert_eq!(names, vec!["sub", "a.txt", "b.bin"]);
        }
        other => panic!("expected FileListing, got {other:?}"),
    }
}

#[test]
fn file_get_returns_real_digest() {
    let mut h = Harness::new();
    match h.call(ControlMessage::FileGet(FileGet {
        task_id: 9,
        dir: String::new(),
        name: "a.txt".into(),
        offset: 0,
    })) {
        ControlMessage::FileMeta(m) => {
            assert_eq!(m.task_id, 9);
            assert_eq!(m.size, 1024);
            assert_eq!(m.sha256.len(), 32, "A-6：必须真算 SHA-256");
            let expect = {
                use sha2::{Digest, Sha256};
                Sha256::digest(vec![b'a'; 1024]).to_vec()
            };
            assert_eq!(m.sha256, expect, "digest 必须与文件内容一致");
            assert!(m.block_size >= 64 * 1024);
        }
        other => panic!("expected FileMeta, got {other:?}"),
    }
}

#[test]
fn file_get_on_directory_is_rejected() {
    let mut h = Harness::new();
    match h.call(ControlMessage::FileGet(FileGet {
        task_id: 10,
        dir: String::new(),
        name: "sub".into(),
        offset: 0,
    })) {
        ControlMessage::Error(e) => assert_eq!(e.code, 33, "PathInvalid"),
        other => panic!("expected Error, got {other:?}"),
    }
}

#[test]
fn file_offer_is_accepted_and_tracked() {
    let mut h = Harness::new();
    match h.call(ControlMessage::FileOffer(FileOffer {
        task_id: 11,
        dir: String::new(),
        name: "c.txt".into(),
        size: 10,
        sha256: Vec::new(),
        block_size: 1 << 20,
        credit: 8,
        block_sha_root: Vec::new(),
        mtime_ms: 0,
        conflict: 0,
        compress: false,
        resume: false,
        extensions: Vec::new(),
    })) {
        ControlMessage::FileAccept(a) => {
            assert_eq!(a.task_id, 11);
            assert!(a.error.is_none());
            assert_eq!(a.resume_offset, 0);
        }
        other => panic!("expected FileAccept, got {other:?}"),
    }
    assert!(
        h.rt.tasks.contains_key(&11),
        "受理后必须登记任务，供后续 FILE_CHUNK 定位"
    );
    assert!(h.rt.tasks[&11].uploading, "FileOffer 是上传方向");
}

#[test]
fn screenshot_writes_local_file_and_reports_path() {
    let mut h = Harness::new();
    match h.call(ControlMessage::Screenshot(Screenshot {
        display: 1,
        format: 0,
    })) {
        ControlMessage::Saved(s) => {
            let p = std::path::Path::new(&s.path);
            assert!(p.is_file(), "截图必须真的落盘：{}", s.path);
            assert_eq!(std::fs::metadata(p).unwrap().len(), 8);
            assert!(s.path.ends_with(".png"));
        }
        other => panic!("expected Saved, got {other:?}"),
    }
}

#[test]
fn clip_pull_is_ignored_because_the_host_pushes() {
    // 被控端现在主动推（会话建立时一次、本机剪贴板每次变化再推一次），
    // `ClipPull` 若也回一条 `ClipOffer` 就会抢 `clip_seq`：客户端接受先到的那条，
    // 后一条的 `ClipAccept` 会被状态机判 `ClipSequenceMismatch` 并断连。
    let mut h = Harness::new();
    h.rt.backend
        .clipboard_set(&ClipPayload {
            format: ClipFormat::Text,
            bytes: b"hello".to_vec(),
        })
        .expect("seed clipboard");
    h.rt.on_control(ControlMessage::ClipPull(ClipPull {}))
        .expect("pull must not fail");
    assert_eq!(h.rt.clip_seq, 0, "拉取不应消耗 offer 序号");
    match h.client.recv_timeout(std::time::Duration::from_millis(50)) {
        Err(_) => {}
        Ok(ev) => panic!("拉取不该有应答，收到的却是 {ev:?}"),
    }
}

#[test]
fn clip_pull_on_empty_clipboard_stays_silent() {
    // `ClipOffer::validate` 禁止空 items，所以空剪贴板没有合法应答。
    // host 侧选择静默，客户端按超时处理（产品口径：取不到就显示 `--`）。
    let mut h = Harness::new();
    h.rt.on_control(ControlMessage::ClipPull(ClipPull {}))
        .expect("empty clipboard is not an error");
    assert_eq!(h.rt.clip_seq, 0, "没有发出 offer 就不该消耗序号");
}

#[test]
fn ping_is_answered_with_matching_seq() {
    let mut h = Harness::new();
    match h.call(ControlMessage::Ping(Ping {
        seq: 42,
        ts_ms: 1_234,
    })) {
        ControlMessage::Pong(p) => {
            assert_eq!(p.seq, 42);
            assert_eq!(p.ts_ms, 1_234);
        }
        other => panic!("expected Pong, got {other:?}"),
    }
}

#[test]
fn unknown_control_breaks_only_after_eight_in_a_row() {
    let mut h = Harness::new();
    let unknown = || ControlMessage::Unknown {
        type_name: "FutureThing".into(),
        raw: serde_json::Value::Null,
    };
    for i in 0..7 {
        h.rt.on_control(unknown())
            .unwrap_or_else(|e| panic!("第 {i} 条未知消息不该断链：{e:?}"));
    }
    let err = h.rt.on_control(unknown()).expect_err("第 8 条必须断");
    assert_eq!(err, ErrorCode::ProtocolError);
}

#[test]
fn known_message_resets_unknown_streak() {
    let mut h = Harness::new();
    for _ in 0..7 {
        h.rt.on_control(ControlMessage::Unknown {
            type_name: "FutureThing".into(),
            raw: serde_json::Value::Null,
        })
        .expect("still under threshold");
    }
    h.rt.on_control(ControlMessage::Pong(Pong {
        seq: 1,
        ts_ms: 0,
        rtt_ms: 0,
    }))
    .expect("pong ok");
    assert_eq!(h.rt.unknown_controls, 0, "已知消息把连击清零");
    for _ in 0..7 {
        h.rt.on_control(ControlMessage::Unknown {
            type_name: "FutureThing".into(),
            raw: serde_json::Value::Null,
        })
        .expect("counter restarted");
    }
}

/// 监视会话（monitor 公钥）只能看：写类请求一律 `PolicyDenied`。
///
/// 这条是产品规则（`docs/security.md` K2/K3）而不是协议规则——协议只约束方向，
/// 所以必须在被控端自己拦，否则客户端改一行代码就能拿到写权限。
#[test]
fn monitor_role_is_denied_every_write_request() {
    let mut h = Harness::with_role(aerlyn_wire::Role::Monitor);

    let cases: Vec<(ControlMessage, u32)> = vec![
        (
            ControlMessage::FileList(FileList {
                task_id: 31,
                dir: String::new(),
                offset: 0,
                limit: 10,
                show_hidden: false,
            }),
            31,
        ),
        (
            ControlMessage::FileGet(FileGet {
                task_id: 32,
                dir: String::new(),
                name: "a.txt".into(),
                offset: 0,
            }),
            32,
        ),
        (
            ControlMessage::Screenshot(Screenshot {
                display: 1,
                format: 1,
            }),
            0,
        ),
        (
            ControlMessage::SendCad(aerlyn_wire::SendCad { display: 1 }),
            0,
        ),
    ];

    for (msg, req_id) in cases {
        h.rt.on_control(msg).expect("deny should not break the link");
        match h.client_recv() {
            ControlMessage::Error(e) => {
                assert_eq!(e.code, ErrorCode::PolicyDenied.code(), "req_id={req_id}");
                assert_eq!(e.req_id, req_id);
            }
            other => panic!("expected PolicyDenied, got {other:?}"),
        }
    }

    // 只读/心跳类照旧放行：监视会话也要能看画面。
    h.rt.on_control(ControlMessage::Ping(Ping { seq: 9, ts_ms: 1 }))
        .expect("ping ok");
    match h.client_recv() {
        ControlMessage::Pong(p) => assert_eq!(p.seq, 9),
        other => panic!("expected Pong, got {other:?}"),
    }
    // 注：这条用例到 Ping 就停。`PolicyDenied` 是 class=Fatal 级的错误码，
    // 客户端状态机收到它会把会话置 `Closing`，之后 `DisplayList` 这类
    // `require_streaming` 的消息一律收不到。这个行为本身是个产品约束：
    // **越权尝试会让整条会话被关掉**，所以客户端不能拿"故意越权"当角色探测手段。
}

// 收块路径（`on_file_chunk` / `on_file_end`）的端到端用例在 `tests/quic_file_upload.rs`。
// `MemoryConnection` 没有平面流路由，`send_frame(CH_FILE, …)` 在回环里读不回来，
// 所以这类用例必须走真 QUIC；这里不再放一条会挂死的副本。

/// 监视会话的数据面也必须是只读：输入、剪贴板、上传块一律丢弃。
///
/// 控制面的 `PolicyDenied` 会把会话推到关闭态，而平面消息没有回包通道，所以这里
/// 断言的是"后端一次都没被调用 + 会话还活着"，而不是"回了一个错误码"。
#[test]
fn monitor_cannot_write_on_the_data_plane() {
    use aerlyn_wire::data::{ClipDataHeader, InputBatch, InputEvent};
    use aerlyn_wire::payload::{ClipData, FileChunk};
    use aerlyn_wire::plane::FileEnd;
    use aerlyn_wire::plane_message::PlaneMessage;
    use opsdesk_service::runtime::{ClipIncoming, FileIncoming};

    let mut h = Harness::with_role(aerlyn_wire::Role::Monitor);

    h.rt.on_plane(PlaneMessage::Input(InputBatch {
        seq: 1,
        ts_us: 0,
        monitor: 0,
        events: vec![InputEvent::Move { x: 5, y: 6 }],
    }))
    .expect("monitor input is dropped, not an error");
    assert!(
        h.rt.backend.injected_events().is_empty(),
        "监视会话不能注入键鼠"
    );

    // 先把"正在接收"的前置状态造出来，否则 `on_clip_data` / `on_file_chunk`
    // 在 `clip_in` / `file_in` 为 None 时本来就什么也不干，断言会假绿。
    h.rt.clip_in = Some(ClipIncoming {
        seq: 1,
        format: 0,
        expect: 6,
        buf: Vec::new(),
    });
    h.rt.on_plane(PlaneMessage::ClipData(ClipData {
        header: ClipDataHeader {
            seq: 1,
            format: 0,
            offset: 0,
        },
        data: b"secret".to_vec(),
    }))
    .expect("clipboard push is dropped");
    assert!(
        h.rt.backend.clipboard_sink().get().is_none(),
        "监视会话不能往被控端剪贴板写"
    );
    assert!(
        h.rt.clip_in.as_ref().is_some_and(|c| c.buf.is_empty()),
        "监视会话的剪贴板块不应被接收进缓冲"
    );

    h.rt.file_in = Some(FileIncoming {
        task_id: 7,
        dir: String::new(),
        name: "a.txt".into(),
        size: 3,
        expect_sha: Vec::new(),
        received: 0,
    });
    h.rt.on_plane(PlaneMessage::FileChunk(FileChunk {
        offset: 0,
        data: vec![1, 2, 3],
    }))
    .expect("upload chunk is dropped");
    h.rt.on_plane(PlaneMessage::FileEnd(FileEnd { sha256: [0u8; 32] }))
        .expect("file end is dropped");
    assert!(
        h.rt.file_in.as_ref().is_some_and(|f| f.received == 0),
        "监视会话的块不能写进上传缓冲"
    );
    assert!(h.rt.tasks.is_empty(), "监视会话的上传不能登记任务");

    // 读侧照旧：监视会话仍然能心跳、能看画面。
    h.rt.on_control(ControlMessage::Ping(Ping { seq: 3, ts_ms: 1 }))
        .expect("ping ok");
    match h.client_recv() {
        ControlMessage::Pong(p) => assert_eq!(p.seq, 3),
        other => panic!("expected Pong, got {other:?}"),
    }
}

/// 升级包只有走完上传（`FILE_END` 验过摘要）才写 `.approved`；
/// `find_upgrade` 认这个标记，缺了就不认（见 `tests/upgrade_scan.rs`）。
#[test]
fn file_end_on_the_upgrade_package_writes_the_authorization_marker() {
    use aerlyn_wire::payload::FileChunk;
    use aerlyn_wire::plane::FileEnd;
    use aerlyn_wire::plane_message::PlaneMessage;

    let mut h = Harness::new();
    let root = h.rt.root.clone();
    let payload = b"MZ pretend upgrade".to_vec();
    let len = payload.len() as u64;
    let offer = ControlMessage::FileOffer(FileOffer {
        task_id: 21,
        dir: "upgrade".into(),
        name: "opsdesk-host.exe".into(),
        size: len,
        sha256: Vec::new(),
        block_size: 1 << 20,
        credit: 8,
        block_sha_root: Vec::new(),
        mtime_ms: 0,
        conflict: 0,
        compress: false,
        resume: false,
        extensions: Vec::new(),
    });
    match h.call(offer) {
        ControlMessage::FileAccept(_) => {}
        other => panic!("expected FileAccept, got {other:?}"),
    }
    h.rt.on_plane(PlaneMessage::FileChunk(FileChunk {
        offset: 0,
        data: payload,
    }))
    .expect("chunk");
    h.rt.on_plane(PlaneMessage::FileEnd(FileEnd { sha256: [0u8; 32] }))
        .expect("end");

    let marker = root.join("upgrade").join(".approved");
    assert!(marker.is_file(), "FILE_END 之后必须写授权标记");
    let text = std::fs::read_to_string(&marker).expect("read marker");
    let mark: serde_json::Value = serde_json::from_str(&text).expect("marker json");
    assert_eq!(mark["size"].as_u64(), Some(len));
    assert_eq!(mark["sha256"].as_str().map(str::len), Some(64));
    let exe = root.join("upgrade").join("opsdesk-host.exe");
    assert_eq!(
        opsdesk_service::runtime::find_upgrade(&root),
        Some(exe),
        "带标记、大小一致的包才认"
    );
}

/// 会话不能自己上传 `.approved`，否则等于自签一张“已授权”证明。
#[test]
fn a_session_cannot_upload_the_authorization_marker() {
    let mut h = Harness::new();
    let offer = ControlMessage::FileOffer(FileOffer {
        task_id: 22,
        dir: "upgrade".into(),
        name: ".approved".into(),
        size: 32,
        sha256: Vec::new(),
        block_size: 1 << 20,
        credit: 8,
        block_sha_root: Vec::new(),
        mtime_ms: 0,
        conflict: 0,
        compress: false,
        resume: false,
        extensions: Vec::new(),
    });
    match h.call(offer) {
        ControlMessage::Error(e) => assert_eq!(
            e.code,
            ErrorCode::PathInvalid.code(),
            "保留名必须按路径非法拒掉"
        ),
        other => panic!("expected PathInvalid, got {other:?}"),
    }
}

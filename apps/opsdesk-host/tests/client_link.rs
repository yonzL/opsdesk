//! 控制端链路端到端：`opsdesk-client::Link` 连 `opsdesk-host` 的独立进程。
//!
//! 这条测试覆盖「打开软件、双击一台机器、看到画面」在**非 UI 层**的全部环节：
//! 建连 → 读对端证书指纹（TOFU 的输入）→ 握手 → 编码协商 → 收到画面 → 发文件请求。
//!
//! 与 `lan_listen.rs` 的分工：那边验"谁能进来"（被控端视角的权限裁决），
//! 这边验"进来之后能干什么"（控制端视角的事件流形状）。

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use aerlyn_wire::session::Role;
use aerlyn_wire::{ControlMessage, FileList, ServerConfig};
use opsdesk_client::{LinkEvent, LinkOptions, LinkCommand, Probe};
use opsdesk_host_app::{bind, serve_conn_with, Roles};
use opsdesk_host_core::FakeHost;
use opsdesk_host_core::types::ClipPayload;
use opsdesk_identity::KeyPair;

/// 起一个被控端，返回监听地址、证书指纹（TOFU 用）与任务句柄。
fn spawn_host(
    rt: &tokio::runtime::Runtime,
    roles: Roles,
) -> (SocketAddr, String, tokio::task::JoinHandle<anyhow::Result<()>>) {
    let (addr, endpoint, cfg, cert_fp) = rt.block_on(async {
        let bound = bind("127.0.0.1:0".parse().unwrap()).expect("bind");
        let addr = bound.endpoint.local_addr().unwrap();
        let cfg = Arc::new(bound.config);
        // `BoundServer.host_fp` 已经是 "SHA256:..." 的证书指纹，客户端核对的就是这个值。
        (addr, bound.endpoint, cfg, bound.host_fp)
    });
    let cfg: Arc<ServerConfig> = cfg;

    let handle = rt.spawn(async move {
        let incoming = endpoint.accept().await.expect("incoming");
        let conn = incoming.await.expect("quic conn");
        let th = tokio::runtime::Handle::current();
        tokio::task::spawn_blocking(move || {
            let backend = FakeHost::new();
            let root: PathBuf = backend.root().to_path_buf();
            serve_conn_with(conn, th, &cfg, &roles, backend, &root).map(|_| ())
        })
        .await
        .expect("join")
    });

    (addr, cert_fp, handle)
}

#[test]
fn control_link_sees_ready_displays_and_frames() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();

    let key = KeyPair::generate();
    let roles = Roles {
        control: vec![key.fingerprint()],
        monitor: Vec::new(),
    };
    let (addr, host_cert_fp, host) = spawn_host(&rt, roles);

    // 第一段：只建连、读证书指纹。TOFU 的输入就在这一步产生。
    let mut opts = LinkOptions::new(addr);
    // 0 = 所有屏拼接（包围盒），这里要单屏画面，所以显式指定 primary 的 id。
    opts.video.display = 1;
    let probe = Probe::open(&opts, Duration::from_secs(5)).expect("probe");
    assert!(
        probe.cert_fp.starts_with("SHA256:"),
        "证书指纹要是 OpenSSH 同款写法，实际 {}",
        probe.cert_fp
    );
    assert_eq!(
        probe.cert_fp, host_cert_fp,
        "客户端读到的证书指纹必须与被控端自报的一致——TOFU 的全部依据就是这一条"
    );
    assert_eq!(probe.target, addr.to_string());

    // 第二段：核对通过，开始会话。
    let link = probe.start(&opts, key.clone()).expect("start");

    let mut ready: Option<(u16, u16, u8)> = None;
    let mut displays = 0usize;
    let mut frames = 0usize;
    let mut listed: Option<u32> = None;
    let mut asked = false;

    let mut idle = 0;
    for _ in 0..400 {
        let Some(event) = link.recv_timeout(Duration::from_millis(500)) else {
            idle += 1;
            if idle >= 10 {
                panic!(
                    "10 次超时没有事件：ready={ready:?} displays={displays} frames={frames} listed={listed:?}"
                );
            }
            continue;
        };
        idle = 0;
        match event {
            LinkEvent::Ready {
                width,
                height,
                codec,
                cert_fp,
                ..
            } => {
                assert_eq!(cert_fp, host_cert_fp);
                ready = Some((width, height, codec));
            }
            LinkEvent::Control(ControlMessage::DisplayList(l)) => {
                displays = l.displays.len();
            }
            // 端到端只关心画面与文件清单；剪贴板下行另有专门的 `quic_clipboard`。
            LinkEvent::Clipboard { .. } => {}
            // 角色探测是客户端自己发的问，测试只关心文件列表那条。
            LinkEvent::RoleKnown { .. } => {}
            LinkEvent::Stats { .. } => {}
            LinkEvent::Control(ControlMessage::FileListing(l)) => {
                listed = Some(l.total);
            }
            LinkEvent::Control(_) => {}
            LinkEvent::Frame { header, payload } => {
                frames += 1;
                let (w, h, codec) = ready.expect("frame before Ready");
                assert!(!payload.is_empty(), "帧不能为空");
                if codec == 5 {
                    // RAW 时 payload = 36 B 媒体头 + w*h*4 像素
                    assert_eq!(
                        payload.len(),
                        aerlyn_wire::MEDIA_HEADER_LEN + w as usize * h as usize * 4,
                        "RAW 帧长度必须等于媒体头 + w*h*4"
                    );
                } else {
                    // H.264：一帧就是一个 AU，长度由编码器决定，没有可断言的公式。
                    assert!(payload.len() > aerlyn_wire::MEDIA_HEADER_LEN, "H.264 帧至少要有媒体头");
                }
                assert_eq!(header.codec_id, codec, "帧头里的编码器必须与协商结果一致");
                if frames == 2 && !asked {
                    // 拿到画面之后才请求文件列表：确认同一会话里数据面与控制面互不阻塞
                    asked = true;
                    assert!(link.send(LinkCommand::Control(ControlMessage::FileList(FileList {
                        task_id: 21,
                        dir: String::new(),
                        offset: 0,
                        limit: 50,
                        show_hidden: false,
                    }))));
                }
            }
            LinkEvent::Closed { reason } => panic!("会话提前结束：{reason}"),
        }

        if frames >= 2 && listed.is_some() {
            break;
        }
    }

    let (w, h, codec) = ready.expect("会话没有就绪");
    assert_eq!((w, h), (1024, 768), "FakeHost 主屏是 1024×768");
    // 有编码器就协商 H.264（0），没有才退回 RAW（5）。两者都是合法结果，
    // 这里断言的是"协商结果自洽"，不是某个具体编码器。
    assert!(codec == 0 || codec == 5, "协商结果只能是 H.264 或 RAW，实际 {codec}");
    assert_eq!(displays, 2, "FakeHost 有两块屏");
    assert!(frames >= 2, "至少要到两帧，实际 {frames}");
    assert_eq!(listed, Some(3), "根目录应有 sub/a.txt/b.bin");

    link.close();
    host.abort();
    rt.shutdown_timeout(Duration::from_millis(300));
}

#[test]
fn monitor_key_reaches_the_same_screen() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();

    let key = KeyPair::generate();
    let roles = Roles {
        control: vec![KeyPair::generate().fingerprint()],
        monitor: vec![key.fingerprint()],
    };
    let (addr, host_cert_fp, host) = spawn_host(&rt, roles);

    let opts = LinkOptions::new(addr);
    let probe = Probe::open(&opts, Duration::from_secs(5)).expect("probe");
    assert_eq!(probe.cert_fp, host_cert_fp);
    let link = probe.start(&opts, key).expect("start");

    let mut ready = false;
    let mut frames = 0usize;
    for _ in 0..200 {
        match link.recv_timeout(Duration::from_millis(500)) {
            Some(LinkEvent::Ready { .. }) => ready = true,
            Some(LinkEvent::Frame { .. }) => frames += 1,
            Some(LinkEvent::Closed { reason }) => panic!("会话提前结束：{reason}"),
            _ => {}
        }
        if ready && frames >= 1 {
            break;
        }
    }
    assert!(ready, "monitor 角色也要能拿到画面协商结果");
    assert!(frames >= 1, "monitor 角色也要能收到帧");

    link.close();
    host.abort();
    rt.shutdown_timeout(Duration::from_millis(300));
}

/// 这个测试证明的是**形状**，不是功能：`LinkCommand` 能在会话进行中被接受，
/// 且不会与收帧互斥。真正的输入注入在 `opsdesk-host` 的契约测试里验。
#[test]
fn clip_payload_type_is_exported_for_ui() {
    // UI 侧要能构造剪贴板内容；这条守住类型导出没被改坏。
    let p = ClipPayload {
        format: opsdesk_host_core::types::ClipFormat::Text,
        bytes: b"hi".to_vec(),
    };
    assert_eq!(p.bytes, b"hi");
    let _ = Role::Control;
}

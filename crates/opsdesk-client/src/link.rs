//! 一条活的会话：后台线程持有阻塞式协议栈，前台拿到事件流与命令通道。
//!
//! 形状是刻意选的。`opsdesk-client-core` 提供的是正确的同步实现（`recv()`、`recv_timeout()`），
//! 但 UI 线程不能在里面等。这里把它翻成两条件变量：**事件往里送，命令往外发**，
//! UI 只做 `try_recv()`，从不阻塞。
//!
//! 两段式连接：
//!
//! 1. [`Probe`] —— 建 QUIC 连接、读出对端 TLS 证书指纹，**不开始会话**。
//!    这一步的存在是为了让 TOFU 有地方落地：UI 拿到指纹、查 `known_hosts`、
//!    必要时弹 SSH 风格确认框，全程不需要阻塞任何线程。
//! 2. [`Probe::start`] —— 指纹核对通过后才开平面、跑握手、要画面。
//!
//! 为什么不让 `connect()` 一把做完：那样"要不要信任这台机器"就只能在连接线程里问，
//! 而连接线程不能弹窗、UI 线程不能等它——两边都会卡死。

use std::net::SocketAddr;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;

use aerlyn_wire::media::MediaHeader;
use aerlyn_wire::{FrameAck, InputBatch};

use aerlyn_wire::{ClientConfig as HandshakeClientConfig, ControlMessage, Signer, VideoConfig};

/// 线格式版本（Aerlyn Wire 1.x 恒为 400）。
const PROTO_VERSION: u16 = 400;
use opsdesk_client_core::{ClientError, ClientSession};
use opsdesk_identity::KeyPair;
use opsdesk_net::plane_conn::PlaneConnection;
use opsdesk_net::{PlaneEvent, TestVerifier};
use quinn::Endpoint;

/// 建连参数。
#[derive(Debug, Clone)]
pub struct LinkOptions {
    /// 被控端地址（`ip:port`）。
    pub addr: SocketAddr,
    /// 证书里的名字。自签证书固定用这个，不参与 TOFU 判定（判定看指纹）。
    pub server_name: String,
    /// 期望的画面参数。`codec_pref` 里放 `[5, 0]` 表示优先 RAW、其次 H.264。
    pub video: VideoConfig,
    /// 能力位（caps）。
    pub caps: u64,
}

impl LinkOptions {
    /// 默认参数：优先 H.264，兜底 RAW。
    ///
    /// 顺序按"能跑通"排，不按"最好看"排——当前 host 只有 RAW 编码器，
    /// 先把它放前面会让链路通，但一旦 MFT 落地就要反过来。所以这里按协议推荐顺序，
    /// 让 host 自己按 `supports()` 过滤。
    pub fn new(addr: SocketAddr) -> Self {
        let mut video = VideoConfig::default();
        // 暂时只请求 RAW（5）。
        //
        // H.264 上行已打通（82 fps / 4.3 Mbps），但本机 MFT 解码器不 DRAIN 就不
        // 出帧、DRAIN 之后只出首帧，UI 侧拿不到连续画面。先用 RAW 保证"看得见"，
        // 解编码器的问题在 docs/68 §19 里挂着。
        video.codec_pref = vec![0, 5];
        // `VideoConfig::default()` 是 `active: false`（协议里的"不要画面"），
        // 客户端连接的唯一目的是要画面，必须显式打开；否则 host 会按"停止会话"
        // 处理，客户端就永远等不到 VideoReady。
        video.active = true;
        // 默认按 60 fps 请求：H.264 一帧 30–50 KB，60 fps 也只有 2–3 Mbps，
        // 千兆局域网撑得住。真正的节流在 host 的 `is_due` 与"像素没变就跳过"
        // 两处，不在这个数字上。
        //
        // 早先这里写 30，实测端到端就被钉在 30–34 fps，看上去像编码慢，
        // 实际是调度上限——分段耗时早就算出 14–18 ms（55–70 fps 的余量）。
        if video.max_fps == 0 {
            video.max_fps = 60;
        }
        Self {
            addr,
            server_name: "opsdesk.local".into(),
            video,
            caps: opsdesk_net::CAPS,
        }
    }
}

/// 连接阶段能出的错。全部是人类可读的，因为要显示在 UI 上。
#[derive(Debug)]
pub enum ConnectError {
    /// 传输层建不起来（端口不通、TLS 失败、超时）。
    Transport(String),
    /// 对端没有出示证书。
    NoCertificate,
    /// 握手（应用层 ed25519）被拒。
    Handshake(String),
    /// 会话开始了但协商失败（例如 host 不支持任何请求的编码）。
    Session(String),
    /// 内部线程没起来。
    Thread(String),
}

impl std::fmt::Display for ConnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConnectError::Transport(e) => write!(f, "连接失败：{e}"),
            ConnectError::NoCertificate => write!(f, "对端没有出示证书"),
            ConnectError::Handshake(e) => write!(f, "认证失败：{e}"),
            ConnectError::Session(e) => write!(f, "会话启动失败：{e}"),
            ConnectError::Thread(e) => write!(f, "内部错误：{e}"),
        }
    }
}

impl std::error::Error for ConnectError {}

/// 建连成功、尚未开始会话的连接。
///
/// 持有 tokio runtime 与 QUIC 连接；`start()` 之后所有权移交给后台线程。
pub struct Probe {
    rt: Option<tokio::runtime::Runtime>,
    endpoint: Endpoint,
    conn: quinn::Connection,
    /// 对端 TLS 证书 DER 的 `SHA256:` 指纹。TOFU 核对的就是它。
    pub cert_fp: String,
    /// 用作 `known_hosts` 的键（`ip:port`）。
    pub target: String,
}

impl Probe {
    /// 直接建一条可用的 `ClientSession`，不进事件流。
    ///
    /// 给"只传文件、不要画面"的调用方（`--push`、两栏传输）用：`Probe::start`
    /// 返回的 `Link` 是给 UI 的帧/命令双通道，套上它反而拿不到 `send_file_stream`。
    /// 返回的结构体持有 runtime，丢掉它连接就断。
    pub fn into_session(
        mut self,
        opts: &LinkOptions,
        key: &KeyPair,
    ) -> Result<DirectSession, ConnectError> {
        let rt = self
            .rt
            .take()
            .ok_or_else(|| ConnectError::Thread("probe 的 runtime 已被 take".into()))?;
        let conn = self.conn.clone();
        let signer = KeySigner(key.clone());
        let cfg = opsdesk_client_core::ClientConfig {
            handshake: HandshakeClientConfig {
                version: PROTO_VERSION,
                public_key: signer.0.public_bytes().to_vec(),
                caps: opts.caps,
                caps_required: 0,
                codec_caps: Vec::new(),
                actor_host: String::new(),
                expected_host_fp: None,
            },
            video: opts.video.clone(),
        };
        // 这两个调用内部自带 `sync_conn`（会自己 `Runtime::new().block_on`），
        // 所以**不能**包在 `rt.block_on` 里，否则报 "Cannot start a runtime from
        // within a runtime"。只用 `rt.handle()` 给它们 spawn 读线程。
        let handle = rt.handle().clone();
        let guard = setup_guard(&conn);
        let plane = PlaneConnection::open(conn, handle)
            .map_err(|e| ConnectError::Transport(e.to_string()))?;
        let session = ClientSession::connect(plane, &cfg, &signer)
            .map_err(|e| ConnectError::Session(format!("{e:?}")))?;
        guard.disarm();
        Ok(DirectSession {
            _rt: rt,
            session,
            cert_fp: self.cert_fp.clone(),
            target: self.target.clone(),
        })
    }

    /// 建 QUIC 连接并读出对端证书指纹。不会跑应用层握手。
    pub fn open(opts: &LinkOptions, timeout: Duration) -> Result<Self, ConnectError> {
        opsdesk_net::install_crypto();

        // 用多线程 runtime：`PlaneConnection` 的同步 API 依赖 worker 持续驱动 I/O，
        // current_thread 只在 `block_on` 期间驱动，之后静止会卡住收发。
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|e| ConnectError::Thread(e.to_string()))?;

        // endpoint 与 connect 都必须在 tokio 上下文里建，否则 quinn 返回 "no async runtime found"。
        let (endpoint, conn) = rt.block_on(async {
            let endpoint = opsdesk_net::client_endpoint(TestVerifier::new(true))
                .map_err(|e| ConnectError::Transport(e.to_string()))?;
            let connecting = endpoint
                .connect(opts.addr, &opts.server_name)
                .map_err(|e| ConnectError::Transport(e.to_string()))?;
            let conn = tokio::time::timeout(timeout, connecting)
                .await
                .map_err(|_| {
                    ConnectError::Transport(format!("{} 秒内未完成连接", timeout.as_secs()))
                })?
                .map_err(|e| ConnectError::Transport(e.to_string()))?;
            Ok::<_, ConnectError>((endpoint, conn))
        })?;

        let cert_fp = peer_cert_fingerprint(&conn).ok_or(ConnectError::NoCertificate)?;

        Ok(Self {
            rt: Some(rt),
            endpoint,
            conn,
            cert_fp,
            target: opts.addr.to_string(),
        })
    }

    /// 开始会话：开平面、跑握手、请求画面。
    ///
    /// 立刻返回 `Link`；`Ready`/`Failed` 通过事件流送达。这样调用方（UI）不会被
    /// 握手与首帧协商卡住。
    pub fn start(mut self, opts: &LinkOptions, key: KeyPair) -> Result<Link, ConnectError> {
        let rt = self.rt.take().ok_or_else(|| ConnectError::Thread("probe reused".into()))?;
        let handle = rt.handle().clone();
        let conn = self.conn;
        let endpoint = self.endpoint;
        let opts = opts.clone();
        let cert_fp = self.cert_fp.clone();
        let target = self.target.clone();

        let (evt_tx, evt_rx) = mpsc::channel();
        let (cmd_tx, cmd_rx) = mpsc::channel();

        let join = thread::Builder::new()
            .name(format!("link-{target}"))
            .spawn(move || {
                run_session(rt, handle, endpoint, conn, opts, key, cert_fp, evt_tx, cmd_rx);
            })
            .map_err(|e| ConnectError::Thread(e.to_string()))?;

        Ok(Link {
            cmd_tx,
            evt_rx,
            join: Some(join),
        })
    }
}

/// 角色探针用的 task_id。取一个高位值，正常业务不会用到。
const ROLE_PROBE_TASK: u32 = 0xFFFF_FFF0;

/// 事件流里能出现的东西。
#[derive(Debug)]
pub enum LinkEvent {
    /// 会话就绪（握手 + 编码协商都过了）。
    Ready {
        session_id: u64,
        width: u16,
        height: u16,
        codec: u8,
        /// 被控端的编码器是不是硬件实现（`VideoReady.hw`，由 host 端按
        /// `MFT_FRIENDLY_NAME_Attribute` 判，不是枚举标志反推）。
        hw: bool,
        /// `CodecConfig.extradata`（H.264 是 Annex B 的 SPS+PPS；RAW 为空）。
        ///
        /// 必须在这里带出来：`ClientSession::connect` 会等 `VideoReady` **和**
        /// `CodecConfig` 两条都到才返回，之后它们都不会再出现在事件流里。
        extradata: Vec<u8>,
        /// 对端 TLS 证书指纹，供 UI 显示。
        cert_fp: String,
    },
    /// 一帧画面。`payload` 已按 `header.codec_id` 编码，RAW 时就是 BGRA 原始像素。
    Frame {
        header: MediaHeader,
        payload: Vec<u8>,
    },
    /// 被控端剪贴板的新内容（下行完整收齐之后才发）。
    ///
    /// 这条链在后台线程里走完：host `ClipOffer` → 我们 `ClipAccept` →
    /// host 分块 `ClipData` ＋ 我们 `ClipAck` → 收齐。UI 只需要把 `bytes`
    /// 按 `format` 写进本机剪贴板，不必懂协议。
    Clipboard {
        format: u16,
        bytes: Vec<u8>,
    },
    /// 被控端告诉我们这次会话拿到的是哪种服务。
    ///
    /// 协议里 `Role` 不上线、`Welcome` 也没有这个字段，所以只能问一次：
    /// 发一条 `FileList`（写类请求，会被角色闸门拦），回 `FileListing`
    /// 就是控制权，回 `Error{code = PolicyDenied}` 就是只读。
    RoleKnown { can_write: bool },
    /// 被控端自报的发送情况（`HostStats`，每秒一条）。
    ///
    /// 和"我们收到了多少帧"配着看才有意义：`actual_fps` 是被控端自己数的
    /// 发出速率，`Frame` 的到达速率是链路 + 解码的结果。两个数对不上时，
    /// 差值就是网络或解码丢掉的，不是编码器没干活。
    Stats {
        actual_fps: u16,
        drop_frames: u32,
        capture_ms: u16,
        encode_ms: u16,
    },
    /// 其它控制消息（显示器列表、文件列表、错误……）。
    Control(ControlMessage),
    /// 会话结束。之后不会再有事件。
    Closed { reason: String },
}

/// 发给后台线程的命令。
#[derive(Debug)]
pub enum LinkCommand {
    /// 发一条控制消息。
    Control(ControlMessage),
    /// 发一批输入事件。
    Input(InputBatch),
    /// 把本机剪贴板推给被控端（上行）。`format` 用协议里的编号，0 是文本。
    Clipboard { format: u16, bytes: Vec<u8> },
    /// 主动关闭。
    Close,
}

/// 一个可用的会话，但不带事件流：给"只传文件"的调用方直接用 `ClientSession`。
///
/// 必须持着 `_rt`：`PlaneIo` 的读线程挂在这个 runtime 上，runtime 一析构连接就断。
pub struct DirectSession {
    _rt: tokio::runtime::Runtime,
    pub session: opsdesk_client_core::ClientSession<PlaneConnection>,
    pub cert_fp: String,
    pub target: String,
}

impl DirectSession {
    /// 把本地文件推到对端的 `dir/name`。进度回调收到累计字节数。
    pub fn upload_file(
        &mut self,
        path: impl AsRef<std::path::Path>,
        dir: &str,
        name: &str,
        task_id: u32,
        block_size: u32,
        credit: u16,
    ) -> Result<aerlyn_wire::FileEnd, String> {
        self.session
            .send_file_stream(path, dir, name, task_id, block_size, credit)
            .map_err(|e| format!("{e:?}"))
    }
    /// 列远端目录。`dir` 用空串表示被控端收件根。
    ///
    /// 控制面请求/应答是同步的：发 `FileList`，然后一直 `recv` 到同 `task_id`
    /// 的 `FileListing`（中途的 `Ping`/统计类消息直接跳过）。
    pub fn list_dir(
        &mut self,
        task_id: u32,
        dir: &str,
        offset: u32,
        limit: u32,
        show_hidden: bool,
    ) -> Result<aerlyn_wire::FileListing, String> {
        self.session
            .send_control(&ControlMessage::FileList(aerlyn_wire::FileList {
                task_id,
                dir: dir.to_owned(),
                offset,
                limit,
                show_hidden,
            }))
            .map_err(|e| format!("{e:?}"))?;
        loop {
            match self.session.recv().map_err(|e| format!("{e:?}"))? {
                PlaneEvent::Control(ControlMessage::FileListing(list))
                    if list.task_id == task_id =>
                {
                    return Ok(list)
                }
                PlaneEvent::Control(ControlMessage::Error(err)) => {
                    return Err(format!("被控端拒绝列目录：code={}", err.code))
                }
                // 其它消息（Ping/HostStats/视频帧）与本次请求无关，丢掉继续等
                _ => continue,
            }
        }
    }

    /// 取远端一个文件到本地。返回的 `FileEnd` 带整文件摘要，调用方自己比对。
    pub fn download(
        &mut self,
        task_id: u32,
        dir: &str,
        name: &str,
        offset: u64,
        local_path: impl AsRef<std::path::Path>,
    ) -> Result<aerlyn_wire::FileEnd, String> {
        self.session
            .download_file(task_id, dir, name, offset, local_path)
            .map_err(|e| format!("{e:?}"))
    }

    /// 列远端目录，返回 UI 需要的 `(名字, 是否目录)`。
    ///
    /// 两栏窗的右栏从 `WireClient::list` 换成这个时，`FileEntry` 的其余字段
    /// （size/mtime/attrs）暂时丢掉——UI 现在不显示它们。
    pub fn list_entries(
        &mut self,
        task_id: u32,
        dir: &str,
    ) -> Result<Vec<(String, bool, u64)>, String> {
        let listing = self.list_dir(task_id, dir, 0, 500, false)?;
        Ok(listing
            .entries
            .into_iter()
            .map(|e| (e.name, e.is_dir, e.size))
            .collect())
    }

    /// 本连接是不是控制角色。
    ///
    /// Aerlyn Wire 1.0.0 没有「告诉客户端你是什么角色」的消息（见 docs/68 §16.4），
    /// 被拒的写请求会直接回 `Error`。所以这里恒为真：能打开两栏窗的只可能是
    /// 控制端，而监视端发写请求会被 `PolicyDenied` 打回来，界面上会显示错误。
    pub fn role_control(&self) -> bool {
        true
    }

    /// 在远端建目录。
    pub fn mkdir(&mut self, req_id: u32, dir: &str) -> Result<(), String> {
        self.request(
            req_id,
            ControlMessage::FileMkdir(aerlyn_wire::FileMkdir {
                req_id,
                dir: dir.to_owned(),
            }),
            "建目录",
        )
    }

    /// 删远端一个条目。`recycle` 为真时优先走回收站。
    pub fn delete(
        &mut self,
        req_id: u32,
        dir: &str,
        name: &str,
        recycle: bool,
    ) -> Result<(), String> {
        self.request(
            req_id,
            ControlMessage::FileDelete(aerlyn_wire::FileDelete {
                req_id,
                dir: dir.to_owned(),
                name: name.to_owned(),
                recycle,
            }),
            "删除",
        )
    }

    /// 重命名远端条目。
    pub fn rename(
        &mut self,
        req_id: u32,
        dir: &str,
        from: &str,
        to: &str,
    ) -> Result<(), String> {
        self.request(
            req_id,
            ControlMessage::FileRename(aerlyn_wire::FileRename {
                req_id,
                dir: dir.to_owned(),
                from: from.to_owned(),
                to: to.to_owned(),
            }),
            "重命名",
        )
    }

    /// 目录类请求的公共形状：发一条带 `req_id` 的请求，等 `Ok{req_id}` 或 `Error`。
    ///
    /// 与 `list_dir` 同理：中途无关消息直接跳过。`Error` 一定是本次请求的
    /// 结果吗？不是——但控制面上同时只有一个在途目录请求（UI 是串行的），
    /// 拿第一条 `Error` 当结果比无限等下去更有用。
    fn request(&mut self, req_id: u32, msg: ControlMessage, what: &str) -> Result<(), String> {
        self.session
            .send_control(&msg)
            .map_err(|e| format!("{e:?}"))?;
        loop {
            match self.session.recv().map_err(|e| format!("{e:?}"))? {
                PlaneEvent::Control(ControlMessage::Ok(ok)) if ok.req_id == req_id => return Ok(()),
                PlaneEvent::Control(ControlMessage::Error(err)) => {
                    return Err(format!("被控端拒绝{what}：code={}", err.code))
                }
                _ => continue,
            }
        }
    }
}

/// 一条活着的会话。`Drop` 会关线程（不做优雅关闭，避免 UI 退出时卡住）。
pub struct Link {
    cmd_tx: Sender<LinkCommand>,
    evt_rx: Receiver<LinkEvent>,
    join: Option<thread::JoinHandle<()>>,
}

impl Link {
    /// 非阻塞收一个事件。
    pub fn try_recv(&self) -> Option<LinkEvent> {
        self.evt_rx.try_recv().ok()
    }

    /// 等一个事件，最多等 `timeout`。
    pub fn recv_timeout(&self, timeout: Duration) -> Option<LinkEvent> {
        self.evt_rx.recv_timeout(timeout).ok()
    }

    /// 发命令。线程已退出时返回 `false`。
    pub fn send(&self, cmd: LinkCommand) -> bool {
        self.cmd_tx.send(cmd).is_ok()
    }

    /// 主动请求关闭并等线程退出。
    pub fn close(mut self) {
        let _ = self.cmd_tx.send(LinkCommand::Close);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(LinkCommand::Close);
        // 不 join：UI 正在退出时等线程会让关窗变慢。线程收到 Close 会自己走完。
        if let Some(join) = self.join.take() {
            drop(join);
        }
    }
}

/// 把对端证书 DER 算成 `SHA256:` 指纹。
fn peer_cert_fingerprint(conn: &quinn::Connection) -> Option<String> {
    let identity = conn.peer_identity()?;
    let certs = identity.downcast::<Vec<rustls_pki_types::CertificateDer<'static>>>().ok()?;
    let leaf = certs.first()?;
    Some(opsdesk_identity::fingerprint_of_bytes(leaf.as_ref()))
}

/// 会话建立（建面 + 应用层握手 + 等 `VideoReady`/`CodecConfig`）的截止时间。
///
/// 传输层没有读超时：建面在等 8 条流、握手在等对端消息、`connect` 还在等协商结果，
/// 任何一步卡住都会让会话窗永远转圈。到点直接关 QUIC 连接，`connect` 会以错误返回，
/// 调用方把 `LinkEvent::Closed` 送出去。
const SESSION_SETUP_BUDGET: Duration = Duration::from_secs(10);

fn setup_guard(conn: &quinn::Connection) -> opsdesk_net::DeadlineGuard {
    let conn = conn.clone();
    opsdesk_net::DeadlineGuard::start(SESSION_SETUP_BUDGET, move || {
        log::warn!("会话建立超过 {:?}，关闭连接", SESSION_SETUP_BUDGET);
        conn.close(0u32.into(), b"session setup timeout");
    })
}

/// 后台线程主体：握手、要画面、然后进事件循环。
#[allow(clippy::too_many_arguments)]
fn run_session(
    _rt: tokio::runtime::Runtime,
    handle: tokio::runtime::Handle,
    _endpoint: Endpoint,
    conn: quinn::Connection,
    opts: LinkOptions,
    key: KeyPair,
    cert_fp: String,
    evt_tx: Sender<LinkEvent>,
    cmd_rx: Receiver<LinkCommand>,
) {
    let signer = KeySigner(key);
    let cfg = opsdesk_client_core::ClientConfig {
        handshake: HandshakeClientConfig {
            version: PROTO_VERSION,
            public_key: signer.0.public_bytes().to_vec(),
            caps: opts.caps,
            caps_required: 0,
            codec_caps: Vec::new(),
            actor_host: String::new(),
            expected_host_fp: None,
        },
        video: opts.video.clone(),
    };

    let guard = setup_guard(&conn);
    let plane = match PlaneConnection::open(conn, handle) {
        Ok(p) => p,
        Err(e) => {
            let _ = evt_tx.send(LinkEvent::Closed {
                reason: format!("开平面失败：{e}"),
            });
            return;
        }
    };

    let mut session = match ClientSession::connect(plane, &cfg, &signer) {
        Ok(s) => s,
        Err(e) => {
            let _ = evt_tx.send(LinkEvent::Closed {
                reason: describe_session_error(&e),
            });
            return;
        }
    };
    guard.disarm();

    let _ = evt_tx.send(LinkEvent::Ready {
        session_id: session.session.session_id,
        width: session.ready.width,
        height: session.ready.height,
        codec: session.ready.codec,
        hw: session.ready.hw,
        extradata: session.codec_config.extradata.clone(),
        cert_fp,
    });

    // 握手不带角色，问一次才知道这次拿到的是控制还是只读。
    let probe = aerlyn_wire::FileList {
        task_id: ROLE_PROBE_TASK,
        dir: String::new(),
        offset: 0,
        limit: 1,
        show_hidden: false,
    };
    if let Err(e) = session.send_control(&ControlMessage::FileList(probe)) {
        log::warn!("角色探测发送失败：{e:?}");
    }

    // 事件循环：先收命令（不阻塞），再用剩余时间收网络。16 ms 大致是 60 Hz。
    let slice = Duration::from_millis(16);
    // 剪贴板下行的接收状态：(seq, format, 期望字节数, 已收字节)。
    let mut clip_in: Option<(u32, u16, usize, Vec<u8>)> = None;
    // 剪贴板上行：`ClipOffer` 发出去之后等 `ClipAccept`，再按 credit 分块送。
    // 状态是 (seq, format, 全部字节, 已发字节, 已确认字节, 对方给的在途额度)。
    let mut clip_up: Option<(u32, u16, Vec<u8>, usize, usize, usize)> = None;
    let mut clip_up_seq: u32 = 0;
    // 只含移动的批次合并成"最新位置"，最多 8 ms 发一次；点击、滚轮、键盘立即发。
    // airHand 就是这么分的（`input.ts` 的 `MOVE_INTERVAL_MS = 8`，`enqueue(events, urgent)`
    // 里键盘与点击永远 urgent），目的是让"手在动"不占用"手在点"的带宽与排队时间。
    let mut pending_move: Option<(aerlyn_wire::InputBatch, std::time::Instant)> = None;
    const MOVE_INTERVAL: Duration = Duration::from_millis(8);
/// 超过这个时间的待发输入就算过期：丢掉它并补一次"释放所有按键"。
///
/// 正常是 2 秒。`OPSDESK_STALE_INPUT_MS` 只为验证这条路径而存在：设成 0 时
/// 每一帧 move 都算过期，被控端 `inject.step` 里应当只看到按键释放、看不到
/// move。
fn stale_input() -> Duration {
    use std::sync::OnceLock;
    static CACHED: OnceLock<Duration> = OnceLock::new();
    *CACHED.get_or_init(|| {
        std::env::var("OPSDESK_STALE_INPUT_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .map(Duration::from_millis)
            .unwrap_or(Duration::from_secs(2))
    })
}
    loop {
        while let Ok(cmd) = cmd_rx.try_recv() {
            match cmd {
                LinkCommand::Close => {
                    let _ = session.close();
                    let _ = evt_tx.send(LinkEvent::Closed {
                        reason: "已关闭".into(),
                    });
                    return;
                }
                LinkCommand::Control(msg) => {
                    if let Err(e) = session.send_control(&msg) {
                        let _ = evt_tx.send(LinkEvent::Closed {
                            reason: format!("发送失败：{e:?}"),
                        });
                        return;
                    }
                }
                LinkCommand::Input(batch) => {
                    let move_only = !batch.events.is_empty()
                        && batch.events.iter().all(|e| {
                            matches!(
                                e,
                                aerlyn_wire::data::InputEvent::Move { .. }
                                    | aerlyn_wire::data::InputEvent::MoveRel { .. }
                            )
                        });
                    if move_only {
                        // 覆盖而不是排队：只要最新的位置，旧的没有保留价值。
                        pending_move = Some((batch, std::time::Instant::now()));
                    } else {
                        // 点击/键盘之前先把待发的移动清掉，保证落点是最新的光标位置。
                        if let Some((pending, _)) = pending_move.take() {
                            let _ = session.send_input(&pending);
                        }
                        if let Err(e) = session.send_input(&batch) {
                            let _ = evt_tx.send(LinkEvent::Closed {
                                reason: format!("输入发送失败：{e:?}"),
                            });
                            return;
                        }
                    }
                }
                LinkCommand::Clipboard { format, bytes } => {
                    let seq = clip_up_seq.wrapping_add(1);
                    clip_up_seq = seq;
                    let item = aerlyn_wire::ClipItem {
                        format,
                        size: bytes.len() as u32,
                        sha256_prefix: Vec::new(),
                    };
                    let offer = aerlyn_wire::ClipOffer {
                        seq,
                        owner: 1,
                        items: vec![item],
                    };
                    // 状态机也要看到这条 offer：它记下"我发过 seq"，否则对端回的
                    // `ClipAccept` 会被判越界（`ClipSequenceMismatch`）——下行那次
                    // 就是漏了这一步。`ClientSession::send_control` 不会替我们做。
                    if let Err(e) = session
                        .io
                        .machine_mut()
                        .handle(&ControlMessage::ClipOffer(offer.clone()))
                    {
                        log::warn!("剪贴板上行：状态机拒绝 offer {e:?}");
                    }
                    if let Err(e) = session.send_control(&ControlMessage::ClipOffer(offer)) {
                        let _ = evt_tx.send(LinkEvent::Closed {
                            reason: format!("剪贴板上行：offer 发送失败 {e:?}"),
                        });
                        return;
                    }
                    log::info!("剪贴板上行：发出 offer seq={seq} bytes={}", bytes.len());
                    // 已确认字节从 0 起，额度 0 也要先建状态——accept 到了才开始送。
                    clip_up = Some((seq, format, bytes, 0, 0, 0));
                }
            }
        }
        let move_age = pending_move.as_ref().map(|(_, at)| at.elapsed());
        if let Some(age) = move_age {
            if age >= MOVE_INTERVAL {
                if let Some((batch, _)) = pending_move.take() {
                    // 过期就不再补发：两秒前的位置现在发出去只会把光标拽回去。
                    // 照 airHand 的做法改成补一次"释放所有按键"，避免卡住时把
                    // 某个 down 留在被控端（粘键）。
                    if age >= stale_input() {
                        let release = aerlyn_wire::InputBatch {
                            seq: batch.seq,
                            ts_us: batch.ts_us,
                            monitor: batch.monitor,
                            events: (0..3)
                                .map(|button| aerlyn_wire::data::InputEvent::Button {
                                    button,
                                    down: false,
                                    x: 0,
                                    y: 0,
                                })
                                .collect(),
                        };
                        let _ = session.send_input(&release);
                    } else {
                        let _ = session.send_input(&batch);
                    }
                }
            }
        }

        match session.recv_timeout(slice) {
            Ok(PlaneEvent::Control(msg)) => {
                // 剪贴板下行第一跳：host 送来 offer（owner == 2），我们接受并开始收块。
                // 剪贴板上行第二跳：对端接受了我们的 offer，开始按额度送块。
                if let ControlMessage::ClipAccept(acc) = &msg {
                    if let Some((seq, _format, _bytes, _sent, _acked, credit)) = clip_up.as_mut() {
                        if *seq == acc.seq {
                            *credit = acc.credit as usize;
                            clip_up_pump(&mut session, &mut clip_up, &evt_tx);
                        }
                    }
                }
                if let ControlMessage::ClipDone(done) = &msg {
                    if let Some((seq, ..)) = clip_up.as_ref() {
                        if *seq == done.seq {
                            log::info!("剪贴板上行：对端确认完成 seq={}", done.seq);
                            clip_up = None;
                        }
                    }
                }
                if let ControlMessage::ClipOffer(offer) = &msg {
                    if offer.owner == 2 {
                        if let Some(item) = offer.items.iter().find(|i| i.size > 0) {
                            let bits = (offer.seq, item.format, item.size as usize, Vec::new());
                            clip_in = Some(bits);
                            let accept = aerlyn_wire::ClipAccept {
                                seq: offer.seq,
                                formats: vec![item.format],
                                credit: 4,
                            };
                            let _ = session.send_control(&ControlMessage::ClipAccept(accept));
                            log::info!(
                                "剪贴板下行：接受 offer seq={} format={} bytes={}",
                                offer.seq,
                                item.format,
                                item.size
                            );
                        }
                    }
                }
                match &msg {
                    ControlMessage::FileListing(list) if list.task_id == ROLE_PROBE_TASK => {
                        log::info!("角色探测：被控端判定为控制（可写）");
                        if evt_tx.send(LinkEvent::RoleKnown { can_write: true }).is_err() {
                            return;
                        }
                    }
                    ControlMessage::Error(err) if err.req_id == ROLE_PROBE_TASK => {
                        log::info!("角色探测：被控端判定为监视（只读），code={}", err.code);
                        if evt_tx.send(LinkEvent::RoleKnown { can_write: false }).is_err() {
                            return;
                        }
                    }
                    // 被控端每秒自报一次发送情况。它是"编码器有没有在干活"的
                    // 唯一权威口径，我们自己数的只有到达帧。
                    ControlMessage::HostStats(stats) => {
                        if evt_tx
                            .send(LinkEvent::Stats {
                                actual_fps: stats.actual_fps,
                                drop_frames: stats.drop_frames,
                                capture_ms: stats.capture_ms,
                                encode_ms: stats.encode_ms,
                            })
                            .is_err()
                        {
                            return;
                        }
                    }
                    _ => {}
                }
                if evt_tx.send(LinkEvent::Control(msg)).is_err() {
                    return; // 接收端没了
                }
            }
            Ok(PlaneEvent::Frame(frame)) => {
                // ch7 的剪贴板块：不落进视频解码，先在这里消化掉。
                if frame.channel == aerlyn_wire::channel::CH_CLIPBOARD {
                    if let Ok(aerlyn_wire::plane_message::PlaneMessage::ClipAck(ack)) =
                        aerlyn_wire::plane_message::PlaneMessage::decode(&frame)
                    {
                        if let Some((seq, _format, _bytes, _sent, acked, _credit)) = clip_up.as_mut()
                        {
                            if *seq == ack.seq {
                                *acked = ack.received_upto as usize;
                                clip_up_pump(&mut session, &mut clip_up, &evt_tx);
                            }
                        }
                        continue;
                    }
                    if let Ok(aerlyn_wire::plane_message::PlaneMessage::ClipData(clip)) =
                        aerlyn_wire::plane_message::PlaneMessage::decode(&frame)
                    {
                        if let Some((seq, format, expect, buf)) = clip_in.as_mut() {
                            let contiguous =
                                clip.header.offset as usize == buf.len();
                            if *seq == clip.header.seq && *format == clip.header.format && contiguous
                            {
                                buf.extend_from_slice(&clip.data);
                                if buf.len() >= *expect {
                                    let bytes = std::mem::take(buf);
                                    let fmt = *format;
                                    clip_in = None;
                                    if evt_tx
                                        .send(LinkEvent::Clipboard {
                                            format: fmt,
                                            bytes,
                                        })
                                        .is_err()
                                    {
                                        return;
                                    }
                                } else {
                                    let ack = aerlyn_wire::ClipAck {
                                        seq: *seq,
                                        received_upto: buf.len() as u32,
                                        credit: 4,
                                    };
                                    let _ = session.send_clip_ack(&ack);
                                }
                            }
                        }
                        continue;
                    }
                }
                if let Ok(header) = MediaHeader::decode(&frame.payload) {
                    // 协议义务：客户端必须持续回 ack，否则 host 的在途窗口会耗尽。
                    let ack = FrameAck {
                        ack_frame_id: header.frame_id,
                        recv_ts_us: aerlyn_wire::timeouts::unix_ms() * 1_000,
                        decode_done_us: 0,
                        queue_depth: 0,
                        dropped: 0,
                    };
                    let _ = session.send_ack(&ack);
                    if evt_tx
                        .send(LinkEvent::Frame {
                            header,
                            payload: frame.payload,
                        })
                        .is_err()
                    {
                        return;
                    }
                }
            }
            Err(ClientError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(e) => {
                let _ = evt_tx.send(LinkEvent::Closed {
                    reason: describe_session_error(&e),
                });
                return;
            }
        }
    }
}

/// 把协议错误翻成一句给人看的话。
fn describe_session_error(e: &ClientError) -> String {
    match e {
        ClientError::Io(io) if io.kind() == std::io::ErrorKind::UnexpectedEof => "对端关闭了连接".into(),
        ClientError::Io(io) => format!("连接中断：{io}"),
        ClientError::Handshake(h) => format!("认证失败：{h:?}"),
        ClientError::Protocol(p) => format!("协议错误：{p}"),
        other => format!("{other:?}"),
    }
}

/// 把 ed25519 密钥接成协议侧的签名器。
struct KeySigner(KeyPair);

impl Signer for KeySigner {
    fn sign(&self, transcript: &[u8]) -> Vec<u8> {
        self.0.sign(transcript).to_vec()
    }
}

/// 按额度把上行的剪贴板内容分块送出去。
///
/// 协议 §9 的流控是 credit：对端在 `ClipAccept`/`ClipAck` 里给出还能收几块。
/// 这里保守地按"已发 − 已确认 < credit"判断，一次只推进一块，然后等下一张
/// `ClipAck` —— 剪贴板不是吞吐热点，稳比快重要。
fn clip_up_pump(
    session: &mut ClientSession<PlaneConnection>,
    state: &mut Option<(u32, u16, Vec<u8>, usize, usize, usize)>,
    evt_tx: &std::sync::mpsc::Sender<LinkEvent>,
) {
    const CLIP_CHUNK: usize = 64 << 10;
    let Some((seq, format, bytes, sent, acked, credit)) = state.as_mut() else {
        return;
    };
    if *credit == 0 || *sent >= bytes.len() || *sent - *acked >= *credit {
        return;
    }
    let end = (*sent + CLIP_CHUNK).min(bytes.len());
    let chunk = aerlyn_wire::ClipData {
        header: aerlyn_wire::ClipDataHeader {
            seq: *seq,
            format: *format,
            offset: *sent as u32,
        },
        data: bytes[*sent..end].to_vec(),
    };
    if let Err(e) = session.send_clip(&chunk) {
        let _ = evt_tx.send(LinkEvent::Closed {
            reason: format!("剪贴板上行：发送块失败 {e:?}"),
        });
        *state = None;
        return;
    }
    *sent = end;
}

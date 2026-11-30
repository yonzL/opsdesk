//! `HostRuntime`：协议执行层。
//!
//! 这是两层边界的上面一层：把 53 条控制消息 **穷尽 match** 成 [`HostBackend`] 调用，
//! 再把结果编码成回复消息。这里不认识任何 Win32 类型；backend 不认识任何 wire 类型。
//!
//! 与 `HostSession` 的分工：`HostSession` 管握手与视频协商（后续逐步并入），
//! `HostRuntime` 管"收到一条控制消息该干什么"。它不强加线程模型——调用方决定
//! 在哪个线程 `recv()`、在哪个线程跑 `on_control()`。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use aerlyn_wire::{
    channel::CH_VIDEO, media::MediaHeader, plane::type_id, AdjustReason, ClipItem, ClipOffer,
    Codec, ControlMessage, DisplayInfo, DisplayList, ErrorCode, ErrorInfo, ErrorReply, FileAccept,
    FileDelete, FileEntry as WireFileEntry, FileListing, FileMkdir, FileMeta, FileOffer, FileRename,
    HostStats,
    OkReply, Ping, PlanePriorities, Pong, Role, Saved, Screenshot, SessionInfo as WireSessionInfo,
    VideoAdjusted, VideoConfig,
};
use opsdesk_host::{
    ClipPayload, DisplaySelector, FileEntry as HostFileEntry, HostBackend, HostError, ShotFormat,
};
use opsdesk_net::{DecodedPlaneEvent, PlaneEvent, PlaneIo, Transport};

use crate::audit::{Audit, Record as AuditRecord};
use crate::video::{self, VideoSession};
use crate::ServiceError;

/// 没有推流会话时，`serve_loop` 一轮最多等这么久再检查一次时钟。
const IDLE_TICK: Duration = Duration::from_millis(200);

/// 多久看一次收件目录里有没有升级包。
const UPGRADE_SCAN: Duration = Duration::from_secs(2);

/// 静止画面最长多久补发一帧。客户端只在"收到帧却解不出图"时才认为参考链断了，
/// 所以这里放松到 2 秒——静止 10 秒的编码调用因此不超过 5 次。
const STILL_RESEND: Duration = Duration::from_millis(2000);

/// 安全桌面（锁屏 / 登录界面 / UAC）上静止帧的重发间隔。
///
/// 那几张画面天然是静止的，2 秒补一帧会让人以为"连上了但没反应"；
/// 250 ms 足以看见光标的每次移动与输入回显，而编码一帧只要 8–28 ms。
const SECURE_STILL_RESEND: Duration = Duration::from_millis(250);

/// 协议允许的单条 `FileList.limit` 上限。
const FILE_LIST_LIMIT_MAX: u32 = 2000;

/// 下载/浏览用的默认块大小（协议 §8 的 1 MiB）。
const DEFAULT_FILE_BLOCK: u32 = 1024 * 1024;

/// 连续多少条未知控制消息才断链（协议 §12 的口径，`machine.rs` 里此前写成无限）。
const MAX_CONSECUTIVE_UNKNOWN: u32 = 8;

/// 客户端正在推上来的剪贴板内容。
#[derive(Clone, Debug)]
pub struct ClipIncoming {
    pub seq: u32,
    pub format: u16,
    pub expect: usize,
    pub buf: Vec<u8>,
}

/// host 正在往外送的一份剪贴板内容。
///
/// 与 `ClipIncoming` 对称：offer 建单，`ClipData` 分块发，`ClipAck` 推着走，
/// 发完最后一块再发 `ClipDone`。客户端能不能粘贴，取决于这条链有没有走完。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipOutgoing {
    pub seq: u32,
    pub format: u16,
    pub bytes: Vec<u8>,
    /// 已经发出去多少字节（`ClipAck::received_upto` 会把它往回拨）。
    pub sent: usize,
}

/// 一个进行中的文件任务。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileTask {
    pub dir: String,
    pub name: String,
    pub size: u64,
    /// true = 客户端推上来，false = 客户端在下载
    pub uploading: bool,
}

/// 一次进行中的上传（`FileOffer` 起、`FILE_END` 止）。
pub struct FileIncoming {
    pub task_id: u32,
    pub dir: String,
    pub name: String,
    pub size: u64,
    /// `FileOffer.sha256`（32 B；全 0 表示对端不要求校验）
    pub expect_sha: Vec<u8>,
    /// 已收到的最远字节位置（用于回 `FILE_ACK` 的 `received_upto`）
    pub received: u64,
}

/// 协议执行层。
pub struct HostRuntime<C: Transport, B: HostBackend> {
    /// 平面 IO（控制消息、帧、数据报都从这里走）。
    pub io: PlaneIo<C>,
    /// 执行器。M0 用 `FakeHost`，M2 之后换成 Win32 实现。
    pub backend: B,
    /// 被控端文件根目录：客户端给的相对路径都相对它解析。
    pub root: PathBuf,
    /// 进行中的文件任务。
    pub tasks: HashMap<u32, FileTask>,
    /// 连续未识别控制消息计数；到阈值才断链。
    pub unknown_controls: u32,
    /// 剪贴板 offer 的序号。
    pub clip_seq: u32,
    /// 客户端正在推上来的剪贴板（`ClipOffer` 建立，`ClipData` 累积，写完清空）。
    pub clip_in: Option<ClipIncoming>,
    /// host 正在推给控制端的剪贴板（`ClipPull` → `ClipOffer` → `ClipAccept` 建立）。
    pub clip_out: Option<ClipOutgoing>,
    /// 客户端正在推上来的文件（`FileOffer` 建立，`FILE_END` 收尾清空）。
    pub file_in: Option<FileIncoming>,
    /// 进行中的推流会话（`VideoConfig.active == true` 建立，`VideoStop` 清除）。
    pub video: Option<VideoSession>,
    /// H.264 编码器。跟 `video` 同生命周期，但单独持有——换编码要重建它，
    /// 而 `VideoSession` 只是统计与节奏。
    #[cfg(windows)]
    pub encoder: Option<super::encoder_worker::EncoderWorker>,
    /// `CodecConfig.extradata`（SPS+PPS，Annex B）。第一帧编出来才有。
    pub extradata: Vec<u8>,
    /// 当前编码器是不是厂商硬编。`VideoReady.hw` 直接用它，HUD 也就跟着真了。
    pub encoder_hw: bool,
    /// 建会话时预热编码出的那一个 AU（含 IDR）。按协议顺序它必须排在
    /// `VideoReady` / `CodecConfig` 之后，所以先存着，下一次 tick 发出去。
    #[cfg(windows)]
    pub pending_au: Vec<opsdesk_media::stream::AccessUnit>,
    /// 这一次推流有没有发过 KEY 帧。协议要求会话第一帧是 IDR；编码线程落后时
    /// 有可能先取回 P 帧，在首个 KEY 发出去之前把非 KEY 的一律压住。
    pub first_key_sent: bool,
    /// 上一格缩放后的像素，用来判"画面没变"。静止时跳过编码器，
    /// 单是被控端的 CPU 就从每帧 14–28 ms 降到 0。
    pub still_prev: Option<Vec<u8>>,
    /// 上一帧真正发出去的时刻。静止帧不是永远不发——每秒至少补一帧，
    /// 否则客户端会把"没收到帧"当成参考链断了。
    pub still_last_sent: Option<Instant>,
    /// 收件目录里发现了 `upgrade/upgrade.bat`：攒着等应用层来取。
    pub pending_upgrade: Option<PathBuf>,
    /// 下一次扫收件目录的时刻（每 `UPGRADE_SCAN` 一次）。
    pub upgrade_next_check: Instant,
    /// 速率窗口的起点。每秒把"实际推了多少帧"打一次日志：判据看这个数，
    /// 不看探针的 fps（探针只数到达的 AU，网络与对端调度都会影响它）。
    /// 本机剪贴板内容的哈希：上一次"推出去"或"写进来"的内容。用来去重——
    /// 把远端内容写进本机剪贴板同样会触发系统通知，那一次必须忽略，否则两端互相回推。
    pub last_local_clip: Option<u64>,
    pub rate_start: Instant,
    /// 本窗口内已发出的帧数。
    pub rate_sent: u32,
    /// 本窗口内主动丢掉的帧数（编码槽满、静止帧、抓屏失败）。
    pub rate_skipped: u32,
    /// 上一帧的抓屏与编码耗时（毫秒），随 `HostStats` 发给控制端。
    pub last_capture_ms: u16,
    pub last_encode_ms: u16,
    /// 本次会话协商到的码率上限（`VideoConfig.max_kbps`），只用于 `HostStats`。
    pub video_kbps: u32,
    /// 建立这次会话时，输入桌面是否安全桌面（Winlogon/锁屏/UAC）。
    pub video_secure: bool,
    /// 建立会话时用的那份配置，用来在桌面切换后原样再来一次协商。
    pub video_cfg: Option<aerlyn_wire::VideoConfig>,
    /// 客户端发过 `RequestKeyframe`：下一次编码前重置编码器，强制出 IDR。
    pub force_idr: bool,
    /// 被控端权威审计。`None` 表示不记（测试与前台调试默认不落地）。
    ///
    /// 进程内共享一个写入器：每个会话各自 open 一个句柄会让两个句柄同时滚动、
    /// 把对方正在写的文件改名或删掉（见 `audit` 模块文档）。
    pub audit: Option<Arc<Mutex<Audit>>>,
    /// 对端地址 `ip:port`。只有 `serve_conn` 知道，测试里是空串。
    pub peer: String,
    /// 本次会话的控制公钥指纹。同样是 `serve_conn` 填的。
    pub key_fp: String,
    /// 这个会话记过 `input.first` 没有——输入事件一秒几十条，只记第一条。
    pub input_logged: bool,
    /// 这个会话记过“监视角色拒绝输入”没有——同样是为了不把审计冲掉。
    pub denied_input_logged: bool,
    /// 这条会话按公钥换来的角色。
    ///
    /// 协议只约束**方向**（`machine::direction_allowed`），不约束角色；
    /// 「监视只能看」这条是产品规则（`docs/security.md` K2/K3），必须在被控端
    /// 自己拦，不能指望客户端不发。
    pub role: Role,
}

/// 收件目录里待应用的新版本的相对目录。
pub const UPGRADE_DIR: &str = "upgrade";
/// 升级包文件名。
pub const UPGRADE_EXE: &str = "opsdesk-host.exe";
/// 授权标记：只有走完控制会话上传（`FILE_END` 验过 SHA-256）才会写。
pub const UPGRADE_MARKER: &str = ".approved";

/// 升级包的授权标记内容。
///
/// 它把“一个文件落在 `inbox\upgrade\`”和“一个**认证过的控制会话**把它传完了”
/// 两件事绑在一起：`find_upgrade` 没有它就什么都不认。手工拷进来、或本地别的
/// 工具丢进来的同名 exe 因此不会被执行。
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct UpgradeMark {
    /// 升级包整文件 SHA-256（hex）
    pub sha256: String,
    /// 字节数（`find_upgrade` 先比这个，省得每两秒哈希 5 MB）
    pub size: u64,
    /// 推包那个会话的控制公钥指纹
    pub key_fp: String,
    /// 本地时间（`YYYY-MM-DDTHH:MM:SS`）
    pub ts: String,
}

/// `dir` 是不是升级目录（容忍 `\` / `/`、`./` 与前后的分隔符）。
pub fn is_upgrade_dir(dir: &str) -> bool {
    let mut d = dir.replace('/', "\\");
    while let Some(rest) = d.strip_prefix(".\\") {
        d = rest.to_string();
    }
    d.trim_matches('\\').eq_ignore_ascii_case(UPGRADE_DIR)
}

/// 这次上传是不是升级包本身。
fn is_upgrade_package(dir: &str, name: &str) -> bool {
    name.eq_ignore_ascii_case(UPGRADE_EXE) && is_upgrade_dir(dir)
}

/// 收件目录里有没有**已经授权**的待应用新版本。
///
/// 只看 `inbox/upgrade/opsdesk-host.exe` + `inbox/upgrade/.approved`：路径是控制端
/// 推送时定死的，不让被控端从别处捡可执行文件；标记是“这个包由认证过的控制会话
/// 传完并校验过”的证据，缺了它一律不认（`docs/design/decisions.md` §7.5）。
///
/// 这里只比大小，不算摘要：巡检两秒一次，哈希留给真正要执行前的
/// `launch_apply_upgrade`。
pub fn find_upgrade(root: &std::path::Path) -> Option<PathBuf> {
    let dir = root.join(UPGRADE_DIR);
    let exe = dir.join(UPGRADE_EXE);
    let marker = dir.join(UPGRADE_MARKER);
    if !exe.is_file() || !marker.is_file() {
        log::debug!("升级包或授权标记不完整，不认：{}", exe.display());
        return None;
    }
    let mark: UpgradeMark = match std::fs::read_to_string(&marker)
        .map_err(|e| e.to_string())
        .and_then(|t| serde_json::from_str(&t).map_err(|e| e.to_string()))
    {
        Ok(m) => m,
        Err(e) => {
            log::warn!("授权标记读不了（{e}），不认这个升级包");
            return None;
        }
    };
    let size = std::fs::metadata(&exe).map(|m| m.len()).unwrap_or(0);
    if mark.size != size {
        log::warn!("升级包大小变了（标记 {}，实际 {size}），不认", mark.size);
        return None;
    }
    Some(exe)
}

/// 升级包最小体积：host exe 是 5 MB 级别，`MZ` 头 + 64 KiB 下限足够把文本、
/// 脚本和截断文件挡在外面。
pub const MIN_UPGRADE_BYTES: u64 = 64 * 1024;

/// 真要执行前的最后一道门：PE 头、大小、以及授权标记里的摘要。
///
/// **不执行它来预检**：未知二进制不能先跑一遍。校验通过返回标记（里面带着推包
/// 那个会话的公钥指纹，供调用方记日志）。
pub fn check_upgrade_package(exe: &std::path::Path) -> Result<UpgradeMark, String> {
    use std::io::Read as _;
    let meta = std::fs::metadata(exe).map_err(|e| format!("读不到升级包：{e}"))?;
    if meta.len() < MIN_UPGRADE_BYTES {
        return Err(format!("只有 {} 字节，不像 PE", meta.len()));
    }
    let mut head = [0u8; 2];
    std::fs::File::open(exe)
        .and_then(|mut f| f.read_exact(&mut head))
        .map_err(|e| format!("读文件头失败：{e}"))?;
    if &head != b"MZ" {
        return Err("没有 MZ 头，不是 Windows 可执行文件".into());
    }
    let dir = exe.parent().ok_or("升级包没有父目录")?;
    let text = std::fs::read_to_string(dir.join(UPGRADE_MARKER))
        .map_err(|e| format!("读不到授权标记：{e}"))?;
    let mark: UpgradeMark =
        serde_json::from_str(&text).map_err(|e| format!("授权标记解析失败：{e}"))?;
    let (size, digest) =
        opsdesk_host::fs::hash_file(exe).map_err(|e| format!("哈希升级包失败：{e}"))?;
    if size != mark.size {
        return Err(format!("大小不符（标记 {}，实际 {size}）", mark.size));
    }
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    if hex != mark.sha256 {
        return Err("摘要与授权标记不符".into());
    }
    Ok(mark)
}

impl<C: Transport, B: HostBackend> HostRuntime<C, B> {
    /// 组装运行时。
    pub fn new(io: PlaneIo<C>, backend: B, root: impl Into<PathBuf>) -> Self {
        Self {
            io,
            backend,
            root: root.into(),
            tasks: HashMap::new(),
            unknown_controls: 0,
            clip_seq: 0,
            clip_in: None,
            clip_out: None,
            file_in: None,
            video: None,
            #[cfg(windows)]
            encoder: None,
            extradata: Vec::new(),
            encoder_hw: false,
            #[cfg(windows)]
            pending_au: Vec::new(),
            first_key_sent: false,
            still_prev: None,
            still_last_sent: None,
            pending_upgrade: None,
            upgrade_next_check: Instant::now(),
            last_local_clip: None,
            rate_start: Instant::now(),
            rate_sent: 0,
            last_capture_ms: 0,
            last_encode_ms: 0,
            video_kbps: 0,
            video_secure: false,
            video_cfg: None,
            rate_skipped: 0,
            force_idr: false,
            audit: None,
            peer: String::new(),
            key_fp: String::new(),
            input_logged: false,
            denied_input_logged: false,
            role: Role::Control,
        }
    }

    /// 指定角色（监视会话只读）。
    pub fn with_role(mut self, role: Role) -> Self {
        self.role = role;
        self
    }

    /// 挂上审计写入器。写不进去时由 [`Audit::record`] 自己 `warn`，不影响会话。
    ///
    /// 传入的是**进程内共享**的那一个（`Arc`），不是每个会话一份。
    pub fn with_audit(mut self, audit: Arc<Mutex<Audit>>) -> Self {
        self.audit = Some(audit);
        self
    }

    /// 记录对端身份（地址 + 公钥指纹）。会话开始时由 `serve_conn` 调。
    pub fn with_peer(mut self, peer: impl Into<String>, key_fp: impl Into<String>) -> Self {
        self.peer = peer.into();
        self.key_fp = key_fp.into();
        self
    }

    /// 记一条审计。`role` 由运行时自己填，调用方只关心动作、目标与结果。
    ///
    /// 公开是为了让应用层也能记会话级的行（`session.open` / `session.close`）——
    /// 那两条发生在 `HostRuntime` 之外。
    pub fn note(&mut self, action: &str, target: impl AsRef<str>, result: &str, note: &str) {
        let Some(audit) = self.audit.as_ref() else {
            return;
        };
        let role = if self.role.can_write() {
            "control"
        } else {
            "monitor"
        };
        let rec = AuditRecord {
            ts: crate::audit::now_stamp(),
            peer: self.peer.clone(),
            key_fp: self.key_fp.clone(),
            role: role.to_string(),
            action: action.to_string(),
            target: target.as_ref().to_string(),
            result: result.to_string(),
            note: note.to_string(),
        };
        match audit.lock() {
            Ok(mut a) => a.record(&rec),
            // 锁中毒说明上一个写者 panic 了；审计不能反过来把会话搞挂。
            Err(_) => log::warn!("审计锁中毒，这一条不记：{action}"),
        }
    }

    /// 文件根目录。
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 把一条控制消息发出去。
    fn reply(&mut self, msg: ControlMessage) -> Result<(), ErrorCode> {
        self.io.send_control(&msg).map_err(|_| ErrorCode::SessionGone)
    }

    /// 回一条错误（请求型消息用，带 `req_id`）。
    fn reply_error(&mut self, req_id: u32, err: &HostError) -> Result<(), ErrorCode> {
        let code = ErrorCode::from_code(err.code()).unwrap_or(ErrorCode::Unspecified);
        let info = ErrorInfo::new(code);
        self.reply(ControlMessage::Error(ErrorReply::from_info(req_id, &info)))
    }

    /// 直接按协议错误码回一条 `Error`。
    fn reply_code(&mut self, req_id: u32, code: ErrorCode) -> Result<(), ErrorCode> {
        let info = ErrorInfo::new(code);
        self.reply(ControlMessage::Error(ErrorReply::from_info(req_id, &info)))
    }

    /// 收到一条平面消息（二进制负载：帧、文件块、剪贴板数据……）。
    ///
    /// 角色闸门与控制面同一口径：监视会话只能看，写类平面消息在这里直接丢弃并审计。
    /// 不能在各自的 `on_*` 里各写一遍——新加一种平面消息时很容易漏。
    pub fn on_plane(&mut self, msg: aerlyn_wire::plane_message::PlaneMessage) -> Result<(), ErrorCode> {
        use aerlyn_wire::plane_message::PlaneMessage;
        if !self.role.can_write() {
            if let Some(action) = data_plane_write_name(&msg) {
                // 输入一秒几十条：只记第一条。逐条写会把 8 MiB 的审计滚掉一代，
                // 连带抹掉其它会话的 file.* 记录（`audit.rs` 的口径：不记每个输入事件）。
                let input = matches!(msg, PlaneMessage::Input(_));
                if input && self.denied_input_logged {
                    log::debug!("监视会话丢弃输入批次");
                } else {
                    if input {
                        self.denied_input_logged = true;
                    }
                    log::info!("监视会话拒绝数据面写请求：{action}");
                    self.note(action, "", "denied", "监视角色只读");
                }
                return Ok(());
            }
        }
        match msg {
            PlaneMessage::FileChunk(chunk) => return self.on_file_chunk(chunk),
            PlaneMessage::FileEnd(end) => return self.on_file_end(&end),
            PlaneMessage::ClipData(clip) => return self.on_clip_data(clip),
            PlaneMessage::ClipAck(ack) => return self.on_clip_ack(&ack),
            PlaneMessage::Input(batch) => {
                if !self.input_logged && !batch.events.is_empty() {
                    self.input_logged = true;
                    self.note("input.first", format!("display={}", batch.monitor), "ok", "");
                }
                return self.on_input(&batch);
            }
            _ => return Ok(()),
        }
    }

    /// ch1 `INPUT_BATCH`：把协议事件翻成 OS 层事件并注入。
    ///
    /// 注入失败**不踢连接**：UIPI 会挡住发往提权窗口的输入，那是正常的
    /// 单条失败；用户还要继续看画面，断线只会更糟。
    fn on_input(&mut self, batch: &aerlyn_wire::data::InputBatch) -> Result<(), ErrorCode> {
        if batch.events.is_empty() {
            return Ok(());
        }
        let events: Vec<opsdesk_host::InputEvent> =
            batch.events.iter().filter_map(translate_input).collect();
        if events.is_empty() {
            return Ok(());
        }
        match self.backend.inject(&events) {
            Ok(injected) => {
                if injected.dropped > 0 {
                    log::debug!(
                        "input: applied={} dropped={}",
                        injected.applied,
                        injected.dropped
                    );
                }
                Ok(())
            }
            Err(e) => {
                log::warn!("input 注入失败：{e}");
                Ok(())
            }
        }
    }

    /// ch3 `FILE_CHUNK`：把块写进暂存文件，回 `FILE_ACK` 让对端继续发。
    fn on_file_chunk(&mut self, chunk: aerlyn_wire::payload::FileChunk) -> Result<(), ErrorCode> {
        let Some(mut inc) = self.file_in.take() else {
            log::debug!("file_chunk: 没有进行中的上传，丢弃");
            return Ok(());
        };
        let root = self.root.clone();
        // 允许乱序（协议里 offset 是绝对的），所以这里不强制连续。
        if let Err(e) = self
            .backend
            .fs_write_block(&root, &inc.dir, &inc.name, chunk.offset, &chunk.data)
        {
            log::warn!("file_chunk 写盘失败：{e}");
            self.file_in = None;
            return self.reply_error(inc.task_id, &e);
        }
        inc.received = inc.received.max(chunk.offset + chunk.data.len() as u64);
        let ack = aerlyn_wire::FileAck {
            received_upto: inc.received,
            credit: 8,
        };
        self.io
            .send_frame(
                aerlyn_wire::channel::CH_FILE,
                aerlyn_wire::plane::type_id::file::FILE_ACK,
                0,
                &ack.encode(),
            )
            .map_err(|_| ErrorCode::SessionGone)?;
        self.file_in = Some(inc);
        Ok(())
    }

    /// ch3 `FILE_END`：整文件 SHA-256 校验 + 落盘，然后回 `FileDone`。
    fn on_file_end(&mut self, end: &aerlyn_wire::plane::FileEnd) -> Result<(), ErrorCode> {
        let Some(inc) = self.file_in.take() else {
            log::debug!("file_end: 没有进行中的上传，丢弃");
            return Ok(());
        };
        let root = self.root.clone();
        let expect = if end.sha256.iter().all(|b| *b == 0) {
            None
        } else {
            Some(end.sha256)
        };
        match self
            .backend
            .fs_finish(&root, &inc.dir, &inc.name, expect)
        {
            Ok(size) => {
                if is_upgrade_package(&inc.dir, &inc.name) {
                    self.confirm_upgrade_package(&inc.name, size);
                }
                self.tasks.remove(&inc.task_id);
                self.reply(ControlMessage::FileDone(aerlyn_wire::FileDone {
                    task_id: inc.task_id,
                    ok: true,
                    size,
                    error_code: None,
                }))
            }
            Err(e) => {
                log::warn!("file_end 校验失败：{e}");
                self.tasks.remove(&inc.task_id);
                self.reply(ControlMessage::FileDone(aerlyn_wire::FileDone {
                    task_id: inc.task_id,
                    ok: false,
                    size: inc.size,
                    error_code: Some(e.code()),
                }))
            }
        }
    }

    /// 升级包传完了：核对摘要、写授权标记、记审计。
    ///
    /// 标记写不进去就不算“已授权”——升级不会触发，但上传本身是成功的，
    /// 所以只记一条 `failed` 审计，不让 `FileDone` 变失败。
    fn confirm_upgrade_package(&mut self, name: &str, size: u64) {
        let root = self.root.clone();
        let exe = root.join(UPGRADE_DIR).join(UPGRADE_EXE);
        let digest = match opsdesk_host::fs::hash_file(&exe) {
            Ok((n, d)) if n == size => d,
            Ok((n, _)) => {
                log::warn!("升级包大小在哈希时变了（{size} → {n}），不授权");
                self.note("upgrade.pushed", name, "failed", "size changed");
                return;
            }
            Err(e) => {
                log::warn!("升级包哈希失败，不授权：{e}");
                self.note("upgrade.pushed", name, "failed", &e.to_string());
                return;
            }
        };
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        let mark = UpgradeMark {
            sha256: hex.clone(),
            size,
            key_fp: self.key_fp.clone(),
            ts: crate::audit::now_stamp(),
        };
        let marker = root.join(UPGRADE_DIR).join(UPGRADE_MARKER);
        let written = serde_json::to_vec_pretty(&mark)
            .map_err(|e| e.to_string())
            .and_then(|body| std::fs::write(&marker, body).map_err(|e| e.to_string()));
        match written {
            Ok(()) => {
                log::warn!(
                    "升级包已授权：{size} B sha256={hex}（推送者 {}）",
                    self.key_fp
                );
                self.note("upgrade.pushed", format!("{size} B"), "ok", &hex);
            }
            Err(e) => {
                log::warn!("写升级授权标记失败：{e}");
                self.note("upgrade.pushed", name, "failed", &e);
            }
        }
    }

    fn on_clip_data(&mut self, clip: aerlyn_wire::ClipData) -> Result<(), ErrorCode> {        let Some(mut inc) = self.clip_in.take() else {
            return Ok(());
        };
        if clip.header.seq != inc.seq || clip.header.format != inc.format {
            log::debug!("clip_data: seq/format mismatch, dropped");
            return Ok(());
        }
        let offset = clip.header.offset as usize;
        if offset != inc.buf.len() {
            log::debug!("clip_data: offset {offset} != {}", inc.buf.len());
            self.clip_in = Some(inc);
            return Ok(());
        }
        inc.buf.extend_from_slice(&clip.data);
        if inc.buf.len() < inc.expect {
            // 还没收齐：回一条 ClipAck 让对端继续发（credit 流控）。
            // 注意 ClipAck 是 ch7 **平面**消息，不是控制消息。
            let ack = aerlyn_wire::ClipAck {
                seq: inc.seq,
                received_upto: inc.buf.len() as u32,
                credit: 4,
            };
            self.io
                .send_frame(
                    aerlyn_wire::channel::CH_CLIPBOARD,
                    aerlyn_wire::plane::type_id::clipboard::CLIP_ACK,
                    0,
                    &ack.encode(),
                )
                .map_err(|_| ErrorCode::SessionGone)?;
            self.clip_in = Some(inc);
            return Ok(());
        }
        // 收齐了：写进被控端剪贴板，再确认
        let payload = ClipPayload {
            format: clip_format_of(inc.format),
            bytes: std::mem::take(&mut inc.buf),
        };
        match self.backend.clipboard_set(&payload) {
            Ok(()) => {
                // 这一次写入会触发本机剪贴板通知；记下哈希，别把它当成"用户复制了
                // 新东西"再推回去——否则两端会来回弹。
                self.last_local_clip = Some(hash64(&payload.bytes));
                self.reply(ControlMessage::ClipDone(aerlyn_wire::ClipDone { seq: inc.seq }))
            }
            Err(e) => self.reply_error(inc.seq, &e),
        }
    }

    /// 收到一条控制消息。**穷尽 53 条**，没有 `_ =>` 兜底。
    ///
    /// A/G/I 三组（18 条）在这里只做记账，不碰 backend；B 组只碰 `capture()`，
    /// 而视频循环不在本函数里（由 `on_tick` 驱动，M2 接入）。
    pub fn on_control(&mut self, msg: ControlMessage) -> Result<(), ErrorCode> {
        // 收到任何已知消息都说明链路还活着，未知计数清零
        if !matches!(msg, ControlMessage::Unknown { .. }) {
            self.unknown_controls = 0;
        }

        // 监视会话（monitor 公钥）只许看：写类请求一律按 PolicyDenied 拒。
        // 放在 match 之前统一拦，比在每个分支里各写一遍更难漏。
        if !self.role.can_write() {
            if let Some(id) = write_request_id(&msg) {
                log::info!("监视会话拒绝写请求：{msg:?}");
                let what = write_request_name(&msg);
                self.note(what, "", "denied", "监视角色只读");
                return self.reply_code(id, ErrorCode::PolicyDenied);
            }
        }

        match msg {
            // —— A 组：握手/连接（12 条）——
            ControlMessage::Ping(Ping { seq, ts_ms }) => {
                return self.reply(ControlMessage::Pong(Pong {
                    seq,
                    ts_ms,
                    rtt_ms: 0,
                }))
            }
            ControlMessage::Pong(_) => return Ok(()),
            ControlMessage::Bye(_) => return Err(ErrorCode::ShuttingDown),
            ControlMessage::Hello(_)
            | ControlMessage::Challenge(_)
            | ControlMessage::Auth(_)
            | ControlMessage::Welcome(_)
            | ControlMessage::Resume(_)
            | ControlMessage::ResumeResult(_)
            | ControlMessage::ChannelHello(_)
            | ControlMessage::ChannelWelcome(_)
            | ControlMessage::Rejected(_) => {
                // 握手消息不该出现在稳态；记账后忽略，不据此断链。
                log::debug!("control: handshake message in steady state, ignored");
                return Ok(());
            }

            // —— C 组：显示（2 条）——
            // `DisplayList`/`DisplayChanged` 在协议里是 **host→client 单向**（`machine.rs`
            // 的 `direction_allowed` 只允许 Client 侧接收）。客户端"请求刷新"没有对应消息，
            // 由 host 在握手完成时与热插拔时主动推。收到说明对端站错侧。
            ControlMessage::DisplayList(_) | ControlMessage::DisplayChanged(_) => {
                log::debug!("control: display list is host→client only, ignored");
                return Ok(());
            }

            // —— D 组：输入（3 条）。M2 接入注入循环后在此转 backend.inject ——
            ControlMessage::InputConfig(_)
            | ControlMessage::InputState(_)
            | ControlMessage::InputStatus(_) => return Ok(()),

            // —— E 组：文件（12 条）——
            ControlMessage::FileList(l) => {
                return self.serve_file_list(l.task_id, &l.dir, l.offset, l.limit, l.show_hidden)
            }
            ControlMessage::FileGet(g) => {
                self.note("file.download", format!("{}/{}", g.dir, g.name), "ok", "");
                return self.serve_file_get(g.task_id, &g.dir, &g.name, g.offset);
            }
            ControlMessage::FileOffer(o) => {
                self.note(
                    "file.upload",
                    format!("{}/{}", o.dir, o.name),
                    "ok",
                    &format!("{} 字节", o.size),
                );
                return self.serve_file_offer(&o);
            }
            ControlMessage::FileCancel(c) => {
                self.tasks.remove(&c.task_id);
                log::debug!("file task {} cancelled: {}", c.task_id, c.reason);
                return Ok(());
            }
            ControlMessage::FileMkdir(m) => {
                self.note("file.mkdir", &m.dir, "ok", "");
                return self.serve_mkdir(&m);
            }
            ControlMessage::FileDelete(d) => {
                self.note("file.delete", format!("{}/{}", d.dir, d.name), "ok", "");
                return self.serve_delete(&d);
            }
            ControlMessage::FileRename(r) => {
                self.note(
                    "file.rename",
                    format!("{}/{} -> {}", r.dir, r.from, r.to),
                    "ok",
                    "",
                );
                return self.serve_rename(&r);
            }
            ControlMessage::FileAccept(_)
            | ControlMessage::FileMeta(_)
            | ControlMessage::FileListing(_)
            | ControlMessage::FileDone(_)
            | ControlMessage::FileError(_) => {
                // 这五条是 host→client 的应答；收到说明对端站错侧。
                log::debug!("control: host-side file reply received from client, ignored");
                return Ok(());
            }

            // —— F 组：剪贴板（4 条）——
            ControlMessage::ClipPull(_) => {
                self.note("clipboard.pull", "host->client", "ok", "");
                return self.serve_clip_pull();
            }
            ControlMessage::ClipOffer(o) => {
                let n: usize = o.items.iter().map(|i| i.size as usize).sum();
                self.note("clipboard.push", "client->host", "ok", &format!("{n} 字节"));
                return self.serve_clip_offer(&o);
            }
            ControlMessage::ClipAccept(a) => return self.serve_clip_accept(a),
            ControlMessage::ClipDone(_) => return Ok(()),

            // —— H 组：桌面/会话（7 条）——
            ControlMessage::Screenshot(s) => {
                self.note("screenshot", format!("display={}", s.display), "ok", "");
                return self.serve_screenshot(&s);
            }
            ControlMessage::SendCad(_) => {
                self.note("sas", "ctrl-alt-del", "ok", "");
                return match self.backend.send_sas() {
                    Ok(()) => self.reply(ControlMessage::Ok(OkReply { req_id: 0 })),
                    Err(e) => self.reply_error(0, &e),
                }
            }
            ControlMessage::SessionInfo(_) => {
                return match self.backend.session_info() {
                    Ok(info) => self.reply(ControlMessage::SessionInfo(WireSessionInfo {
                        session_id: info.session_id as u64,
                        share: 0,
                        control_owner: None,
                        client_name: String::new(),
                    })),
                    Err(e) => self.reply_error(0, &e),
                }
            }
            ControlMessage::Saved(_)
            | ControlMessage::SessionEnded(_)
            | ControlMessage::ControlOwner(_)
            | ControlMessage::ShareRequest(_) => return Ok(()),

            // —— B 组：视频（7 条）。推流循环在 `on_tick`，这里只建立/调参/记账 ——
            ControlMessage::VideoConfig(cfg) => {
                if cfg.active {
                    self.note(
                        "video.start",
                        format!("display={} codec={:?}", cfg.display, cfg.codec_pref),
                        "ok",
                        &format!("{} fps / {} kbps", cfg.max_fps, cfg.max_kbps),
                    );
                } else {
                    self.note("video.stop", "", "ok", "");
                }
                return self.start_video(cfg);
            }
            ControlMessage::VideoStop(_) => {
                self.note("video.stop", "", "ok", "");
                self.video = None;
                return Ok(());
            }
            ControlMessage::RequestKeyframe(rk) => {
                if let Some(v) = self.video.as_mut() {
                    v.make_due_now();
                }
                self.force_idr = true;
                log::info!(
                    "客户端请求关键帧 display={} reason={}",
                    rk.display, rk.reason
                );
                return Ok(());
            }
            ControlMessage::VideoReady(_)
            | ControlMessage::CodecConfig(_)
            | ControlMessage::VideoAdjusted(_)
            | ControlMessage::DecodeError(_) => return Ok(()),

            // —— G 组：音频（2 条）。M6 之前不接采集 ——
            ControlMessage::AudioStart(_) | ControlMessage::AudioStop(_) => return Ok(()),

            // —— I 组：应答与网络（4 条）——
            ControlMessage::Ok(_)
            | ControlMessage::Error(_)
            | ControlMessage::HostStats(_) => return Ok(()),
            ControlMessage::PlanePriorities(p) => {
                self.io
                    .set_stream_priorities(p.priorities)
                    .map_err(|_| ErrorCode::SessionGone)?;
                // 协议要求 ack 回显同一个 req_id
                return self.reply(ControlMessage::PlanePriorities(PlanePriorities {
                    req_id: p.req_id,
                    priorities: p.priorities,
                    ack: true,
                }));
            }

            // —— 1.2.x 新增：被控端只发不接的两条 ——
            // 隐私屏状态由被控端下发（`PrivacyState`），预览订阅由控制端申请；
            // 我们两者都还没实现，收到就按“不支持”回，别静默吞掉。
            ControlMessage::PrivacyState(p) => {
                log::debug!("control: 收到 PrivacyState(revision={})，本端未实现", p.revision);
                return Ok(());
            }
            ControlMessage::PreviewSubscription(sub) => {
                log::info!("control: 拒绝预览订阅 req_id={}", sub.req_id);
                return self.reply_code(sub.req_id, ErrorCode::UnsupportedCapability);
            }

            // —— 未知 type：前向兼容，连续 8 条才断 ——
            ControlMessage::Unknown { type_name, .. } => {
                self.unknown_controls = self.unknown_controls.saturating_add(1);
                log::warn!(
                    "control: unknown type {type_name:?} ({} in a row)",
                    self.unknown_controls
                );
                if self.unknown_controls >= MAX_CONSECUTIVE_UNKNOWN {
                    return Err(ErrorCode::ProtocolError);
                }
                return Ok(());
            }
        }
    }

    /// 主动推一次完整显示器列表。
    ///
    /// `DisplayList` 在协议里是 host→client 单向：握手完成后推一次，热插拔时再推
    /// （`DisplayChanged` 同构）。客户端没有"请求刷新"的消息。
    pub fn push_display_list(&mut self) -> Result<(), ErrorCode> {
        match self.backend.displays() {
            Ok(ds) => {
                let wire: Vec<DisplayInfo> = ds
                    .iter()
                    .map(|d| DisplayInfo {
                        id: d.id,
                        x: d.x,
                        y: d.y,
                        w: d.w,
                        h: d.h,
                        scale: d.scale,
                        primary: d.primary,
                        name: d.name.clone(),
                        // 1.2.x 新增的稳定身份：显示器设备路径的哈希，插拔重排
                        // 之后仍是同一块屏；取不到时 `Display.key` 就是 0（未知）。
                        display_key: d.key,
                    })
                    .collect();
                self.reply(ControlMessage::DisplayList(DisplayList { displays: wire }))
            }
            Err(e) => self.reply_error(0, &e),
        }
    }

    fn serve_file_list(
        &mut self,
        task_id: u32,
        dir: &str,
        offset: u32,
        limit: u32,
        show_hidden: bool,
    ) -> Result<(), ErrorCode> {
        if limit == 0 || limit > FILE_LIST_LIMIT_MAX {
            return self.reply_error(
                task_id,
                &HostError::PathInvalid(format!("limit {limit} out of 1..={FILE_LIST_LIMIT_MAX}")),
            );
        }
        let root = self.root.clone();
        match self
            .backend
            .fs_list(&root, dir, offset, limit as u16, show_hidden)
        {
            Ok((entries, total)) => {
                let wire: Vec<WireFileEntry> = entries.iter().map(to_wire_entry).collect();
                let next = offset.saturating_add(wire.len() as u32);
                self.reply(ControlMessage::FileListing(FileListing {
                    task_id,
                    entries: wire,
                    next_offset: next,
                    total,
                }))
            }
            Err(e) => self.reply_error(task_id, &e),
        }
    }

    fn serve_file_get(
        &mut self,
        task_id: u32,
        dir: &str,
        name: &str,
        offset: u64,
    ) -> Result<(), ErrorCode> {
        let root = self.root.clone();
        let stat = match self.backend.fs_stat(&root, dir, name) {
            Ok(s) => s,
            Err(e) => return self.reply_error(task_id, &e),
        };
        if stat.is_dir {
            return self.reply_error(task_id, &HostError::PathInvalid("is a directory".into()));
        }
        // A-6：`FileMeta.sha256` 必须真算，否则下载方无法校验完整性
        let sha = match hash_via_backend(&self.backend, &root, dir, name, stat.size) {
            Ok(h) => h,
            Err(e) => return self.reply_error(task_id, &e),
        };
        self.tasks.insert(
            task_id,
            FileTask {
                dir: dir.to_string(),
                name: name.to_string(),
                size: stat.size,
                uploading: false,
            },
        );
        self.reply(ControlMessage::FileMeta(FileMeta {
            task_id,
            size: stat.size,
            sha256: sha.to_vec(),
            mtime_ms: stat.mtime_ms,
            block_size: DEFAULT_FILE_BLOCK,
            block_sha256: Vec::new(),
        }))
        .and_then(|()| {
            // `offset` 之后的数据块由文件平面发送（M1 接入 `FileSendStream`）。
            // M0 只把元信息回出去，并在任务表里留下起点，供发送循环继续。
            let _ = offset;
            Ok(())
        })
    }

    fn serve_file_offer(&mut self, o: &FileOffer) -> Result<(), ErrorCode> {
        let root = self.root.clone();
        // 升级目录里的点文件是写给 `confirm_upgrade_package` 的，不能让会话
        // 自己上传（否则就等于自签一张“已授权”证明）。
        if is_upgrade_dir(&o.dir) && o.name.starts_with('.') {
            return self.reply_error(
                o.task_id,
                &HostError::PathInvalid(format!("{}/<name> 是保留名", UPGRADE_DIR)),
            );
        }
        // 先探一次路径合法性；新建文件时"不存在"是正常的，只把 PathInvalid 当失败。
        if let Err(HostError::PathInvalid(msg)) = self.backend.fs_stat(&root, &o.dir, &o.name) {
            return self.reply_error(o.task_id, &HostError::PathInvalid(msg));
        }
        self.tasks.insert(
            o.task_id,
            FileTask {
                dir: o.dir.clone(),
                name: o.name.clone(),
                size: o.size,
                uploading: true,
            },
        );
        // 记下这次上传的期望摘要，`FILE_END` 到了要用它做整文件校验。
        self.file_in = Some(FileIncoming {
            task_id: o.task_id,
            dir: o.dir.clone(),
            name: o.name.clone(),
            size: o.size,
            expect_sha: o.sha256.clone(),
            received: 0,
        });
        self.reply(ControlMessage::FileAccept(FileAccept {
            task_id: o.task_id,
            resume_offset: 0,
            received_bitmap: Vec::new(),
            block_sha256: Vec::new(),
            final_name: None,
            error: None,
            extensions: Vec::new(),
        }))
    }

    fn serve_mkdir(&mut self, m: &FileMkdir) -> Result<(), ErrorCode> {
        let root = self.root.clone();
        match self.backend.fs_mkdir(&root, &m.dir) {
            Ok(()) => self.reply(ControlMessage::Ok(OkReply { req_id: m.req_id })),
            Err(e) => self.reply_error(m.req_id, &e),
        }
    }

    fn serve_delete(&mut self, d: &FileDelete) -> Result<(), ErrorCode> {
        let root = self.root.clone();
        match self.backend.fs_delete(&root, &d.dir, &d.name) {
            Ok(()) => self.reply(ControlMessage::Ok(OkReply { req_id: d.req_id })),
            Err(e) => self.reply_error(d.req_id, &e),
        }
    }

    fn serve_rename(&mut self, r: &FileRename) -> Result<(), ErrorCode> {
        let root = self.root.clone();
        match self.backend.fs_rename(&root, &r.dir, &r.from, &r.to) {
            Ok(()) => self.reply(ControlMessage::Ok(OkReply { req_id: r.req_id })),
            Err(e) => self.reply_error(r.req_id, &e),
        }
    }

    /// 客户端要把自己的剪贴板推到被控端：回 `ClipAccept`，然后在 ch7 上等 `ClipData`。
    ///
    /// 三步是协议定的（§9）：`ClipOffer` → `ClipAccept` → `ClipData`/`ClipAck` → `ClipDone`。
    /// 这里只受理 `owner == 1`（1 = client）的 offer；host 自己的 offer 走 `serve_clip_pull`。
    fn serve_clip_offer(&mut self, offer: &ClipOffer) -> Result<(), ErrorCode> {
        let owner_is_client = offer.owner == 1;
        let item = offer.items.iter().find(|i| i.size > 0);
        let (Some(item), true) = (item, owner_is_client) else {
            log::debug!("clip_offer: ignored (owner={} items={})", offer.owner, offer.items.len());
            return Ok(());
        };
        if item.size as usize > opsdesk_host::MAX_CLIP_BYTES {
            return self.reply_code(offer.seq, ErrorCode::ClipboardTooLarge);
        }
        self.clip_in = Some(ClipIncoming {
            seq: offer.seq,
            format: item.format,
            expect: item.size as usize,
            buf: Vec::with_capacity(item.size as usize),
        });
        self.reply(ControlMessage::ClipAccept(aerlyn_wire::ClipAccept {
            seq: offer.seq,
            formats: vec![item.format],
            credit: 4,
        }))
    }

    /// 控制端接受了我们的 `ClipOffer`（`owner == 2`）：把剪贴板内容分块送过去。
    ///
    /// 协议 §9 的顺序是 `ClipOffer`（host 发）→ `ClipAccept`（client 回）→
    /// `ClipData`（host 发）→ `ClipAck`（client 回）→ … → `ClipDone`（host 发）。
    /// 这条链是"剪贴板下行"的全部——少了它，控制端按粘贴拿到的是自己的旧内容。
    fn serve_clip_accept(&mut self, acc: aerlyn_wire::ClipAccept) -> Result<(), ErrorCode> {
        if acc.seq != self.clip_seq {
            // 不是我们最近发出去的那个 offer（过期或伪造），静默丢弃。
            log::debug!("clip_accept: seq {} != {}", acc.seq, self.clip_seq);
            return Ok(());
        }
        let payload = match self.backend.clipboard_get() {
            Ok(Some(p)) => p,
            Ok(None) => {
                log::debug!("clip_accept: clipboard became empty, nothing to send");
                return Ok(());
            }
            Err(e) => return self.reply_error(acc.seq, &e),
        };
        log::info!(
            "剪贴板下行：开始推送 seq={} format={} bytes={}",
            acc.seq,
            payload.format.code(),
            payload.bytes.len()
        );
        self.clip_out = Some(ClipOutgoing {
            seq: acc.seq,
            format: payload.format.code(),
            bytes: payload.bytes,
            sent: 0,
        });
        self.send_clip_chunk()
    }

    /// 发下一块。块大小取协议上限的四分之一（64 KiB）——够快，又给 `ClipAck` 留出反馈粒度。
    fn send_clip_chunk(&mut self) -> Result<(), ErrorCode> {
        const CHUNK: usize = 64 << 10;
        let Some(out) = self.clip_out.as_ref() else {
            return Ok(());
        };
        let (seq, format, total, sent) = (out.seq, out.format, out.bytes.len(), out.sent);
        if sent >= total {
            self.clip_out = None;
            log::info!("剪贴板下行：完成 seq={seq} bytes={total}");
            return self.reply(ControlMessage::ClipDone(aerlyn_wire::ClipDone { seq }));
        }
        let end = (sent + CHUNK).min(total);
        let payload = aerlyn_wire::ClipData {
            header: aerlyn_wire::ClipDataHeader {
                seq,
                format,
                offset: sent as u32,
            },
            data: out.bytes[sent..end].to_vec(),
        };
        let bytes = payload.encode().map_err(|_| ErrorCode::ProtocolError)?;
        self.io
            .send_frame(
                aerlyn_wire::channel::CH_CLIPBOARD,
                aerlyn_wire::plane::type_id::clipboard::CLIP_DATA,
                0,
                &bytes,
            )
            .map_err(|_| ErrorCode::SessionGone)?;
        if let Some(o) = self.clip_out.as_mut() {
            if o.seq == seq {
                o.sent = end;
            }
        }
        Ok(())
    }

    /// 客户端确认收到了多少：按它的进度续发。
    fn on_clip_ack(&mut self, ack: &aerlyn_wire::ClipAck) -> Result<(), ErrorCode> {
        let Some(out) = self.clip_out.as_ref() else {
            return Ok(());
        };
        if out.seq != ack.seq {
            return Ok(());
        }
        let upto = (ack.received_upto as usize).min(out.bytes.len());
        if let Some(o) = self.clip_out.as_mut() {
            o.sent = upto;
        }
        self.send_clip_chunk()
    }

    /// 把本机剪贴板的当前内容作为 offer 推给控制端（`owner = 2`）。
    ///
    /// 与 `serve_clip_pull` 的区别只在触发方式：那个是控制端问一次答一次，
    /// 这个是本机内容变了主动推。里面维护 `clip_seq` 的写法必须与之一致——
    /// 发送方自己也要在机器里记下 seq，否则对方回的 `ClipAccept` 会被判越界。
    fn offer_local_clip(&mut self, payload: &ClipPayload) -> Result<(), ErrorCode> {
        self.clip_seq = self.clip_seq.wrapping_add(1);
        let offer = ControlMessage::ClipOffer(ClipOffer {
            seq: self.clip_seq,
            owner: 2,
            items: vec![ClipItem {
                format: payload.format.code(),
                size: payload.bytes.len() as u32,
                sha256_prefix: sha256_prefix(&payload.bytes),
            }],
        });
        let _ = self.io.machine_mut().handle(&offer);
        self.reply(offer)
    }

    fn serve_clip_pull(&mut self) -> Result<(), ErrorCode> {
        // 被控端现在主动推：会话建立时推一次、本机剪贴板每次变化再推一次
        // （`offer_local_clip`）。`ClipPull` 于是只剩"我也想要"的语义，真的去
        // 应答会再自增一次 `clip_seq`，与刚发出的那条抢序号——客户端接受先到的
        // 那条，后一条的 `ClipAccept` 就会被状态机判 `ClipSequenceMismatch`
        // 并断连。协议的 `clip_seq` 只能有一个权威来源，这里保持静默。
        log::debug!("clip_pull: 被控端主动推送，忽略拉取请求");
        Ok(())
    }

    fn serve_screenshot(&mut self, s: &Screenshot) -> Result<(), ErrorCode> {
        let sel = selector_from_u8(s.display);
        let format = if s.format == 1 {
            ShotFormat::Jpeg
        } else {
            ShotFormat::Png
        };
        let path = self
            .root
            .join("screenshots")
            .join(format!("shot-{}.{}", now_ms(), format.ext()));
        // host 只抓、只落本机；回传由 M5 决策（docs/68 §4）
        match self.backend.screenshot_to_file(sel, format, &path) {
            Ok(_n) => self.reply(ControlMessage::Saved(Saved {
                path: path.display().to_string(),
            })),
            Err(e) => self.reply_error(0, &e),
        }
    }
}

fn to_wire_entry(e: &HostFileEntry) -> WireFileEntry {
    WireFileEntry {
        name: e.name.clone(),
        is_dir: e.is_dir,
        size: e.size,
        mtime_ms: e.mtime_ms,
        attrs: e.attrs,
    }
}

/// `Screenshot.display` / `VideoStop.display` 的约定：0 = 所有屏，n≥1 = 第 n 块（1 起）。
///
/// 内部 `DisplaySelector::Index` 按 `Display.id` 匹配，而 `Display.id` 本身是 1 基
/// （被控端与 `DisplayList` 回给客户端的是同一批 id），所以这里不减一。
pub fn selector_from_u8(display: u8) -> DisplaySelector {
    match display {
        0 => DisplaySelector::All,
        n => DisplaySelector::Index(n),
    }
}

fn sha256_prefix(bytes: &[u8]) -> Vec<u8> {
    use sha2::{Digest, Sha256};
    let d = Sha256::digest(bytes);
    d[..8].to_vec()
}

/// 一轮推流的结果，供调用方观测（也便于测试断言"确实发出去了"）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TickOutcome {
    /// 没有推流会话，什么也没做。
    Idle,
    /// 有会话但还没到点。
    NotDue,
    /// 成功发出一帧。
    Sent {
        frame_id: u32,
        bytes: usize,
        width: u32,
        height: u32,
    },
    /// 抓屏失败，本格丢弃（会话继续，下个周期再试）。
    Dropped { code: u16 },
    /// 收件目录里出现了升级包：结束这次会话，由应用层拉起脚本并退出。
    Reboot,
}

impl<C: Transport, B: HostBackend> HostRuntime<C, B> {
    /// 收到 `VideoConfig`：建立或替换推流会话。
    ///
    /// 协议顺序是 `VideoConfig` → `VideoReady` → `CodecConfig` → 帧，而 `VideoReady`
    /// 要带**真实尺寸**，所以这里先抓一帧量尺寸（顺便验证这块屏真的抓得到），
    /// 把这一帧丢掉，真正的推流交给 `on_tick`。编码一旦降级要给客户端一个
    /// `VideoAdjusted`，否则客户端会一直以为自己拿到了首选编码。
    fn start_video(&mut self, cfg: VideoConfig) -> Result<(), ErrorCode> {
        if !cfg.active {
            self.video = None;
            self.stop_encoder();
            return Ok(());
        }
        let requested: Vec<Codec> = cfg
            .codec_pref
            .iter()
            .filter_map(|id| Codec::from_id(*id))
            .collect();
        let picked = if requested.is_empty() {
            // 空偏好 = 让被控端挑最好的。有 H.264 就用 H.264：RAW 一帧 7.5 MB，
            // 跨机只有 4.8 fps（docs/68 §18）。
            Some(if video::supports(Codec::H264) {
                Codec::H264
            } else {
                Codec::Raw
            })
        } else {
            requested.iter().copied().find(|c| video::supports(*c))
        };
        let Some(codec) = picked else {
            self.video = None;
            self.stop_encoder();
            let info = ErrorInfo::new(ErrorCode::CodecUnsupported);
            return self.reply(ControlMessage::Error(ErrorReply::from_info(
                cfg.req_id,
                &info,
            )));
        };

        // 会话几何在这里一次定死：安全桌面（登录界面 / 锁屏 / UAC）只有一块屏在工作，
        // 报 `All` 的包围盒会让控制端按错误的尺寸建解码器，帧到了也出不来图。
        let secure = self.backend.input_desktop_secure();
        let display = if secure {
            DisplaySelector::Primary
        } else {
            selector_from_u8(cfg.display)
        };
        self.video_secure = secure;
        self.video_cfg = Some(cfg.clone());
        let frame = match self.backend.capture(display) {
            Ok(f) => f,
            Err(err) => {
                self.video = None;
                self.stop_encoder();
                return self.reply_error(cfg.req_id, &err);
            }
        };
        let (max_w, max_h) = if codec == Codec::H264 {
            video::encode_cap()
        } else {
            (video::RAW_MAX_W, video::RAW_MAX_H)
        };
        let fitted = video::fit(&frame, max_w, max_h);
        // 缩放完这一帧就没人要了，把 7.5 MB 的像素缓冲还给后端复用。
        self.backend.recycle_frame(frame);
        let mut session = VideoSession::new(display, codec, cfg.max_fps);
        session.set_size(fitted.w, fitted.h);

        // 两种编码的 chroma 声明完全不同：
        //  - RAW 用 chroma 位图表达"像素格式"，bit3 = BGRA8；
        //  - H.264 是 bit0 = I420（4:2:0），像素格式由 SPS 决定。
        let (chroma, extradata) = if codec == Codec::H264 {
            let kbps = if cfg.max_kbps == 0 {
                video::H264_DEFAULT_KBPS
            } else {
                cfg.max_kbps
            };
            match self.start_encoder(fitted.w, fitted.h, session.max_fps, kbps, &fitted) {
                Ok(ex) => (1u8, ex),
                Err(e) => {
                    // 编码器起不来就退 RAW，别让整条会话断在编码器上。
                    log::warn!("H.264 编码器建立失败，退 RAW：{e}");
                    session.codec = Codec::Raw;
                    self.stop_encoder();
                    (1u8 << 3, Vec::new())
                }
            }
        } else {
            (1u8 << 3, Vec::new())
        };
        let codec = session.codec;

        self.video_kbps = cfg.max_kbps;
        self.reply(ControlMessage::VideoReady(aerlyn_wire::VideoReady {
            req_id: cfg.req_id,
            display: cfg.display,
            codec: codec.id(),
            profile: 0,
            level: 0,
            chroma,
            bit_depth: 0,
            width: fitted.w as u16,
            height: fitted.h as u16,
            max_fps: session.max_fps,
            max_kbps: cfg.max_kbps,
            hw: self.encoder_hw,
        }))?;
        self.reply(ControlMessage::CodecConfig(aerlyn_wire::CodecConfig {
            display: cfg.display,
            codec: codec.id(),
            profile: 0,
            level: 0,
            chroma,
            bit_depth: 0,
            extradata,
        }))?;

        let downgraded = !requested.is_empty() && requested.first().copied() != Some(codec);
        self.video = Some(session);
        // 客户端在 `ClientSession::connect` 里会把握手后第一条 DisplayList 吃掉（那一步只等
        // VideoReady/CodecConfig，其余消息一律忽略），所以进入画面态之后再推一次，
        // 让事件流里真正拿到屏幕列表。
        self.push_display_list()?;
        if downgraded {
            return self.reply(ControlMessage::VideoAdjusted(VideoAdjusted {
                display: cfg.display,
                max_fps: self.video.as_ref().map(|v| v.max_fps).unwrap_or(cfg.max_fps),
                actual_fps: 0,
                reason: AdjustReason::CodecFallback,
                retry_after_ms: 0,
            }));
        }
        Ok(())
    }

    /// 建立 H.264 编码器，并用当前这一帧预热一次。
    ///
    /// 为什么必须预热：`CodecConfig.extradata` 里的 SPS/PPS 只有编出第一帧才拿得到，
    /// 而协议要求 `VideoReady` → `CodecConfig` → 首帧（KEY）三者的顺序。
    /// 所以这里先把首帧编好暂存到 `pending_au`，下一次 tick 再发。
    #[cfg(windows)]
    fn start_encoder(
        &mut self,
        width: u32,
        height: u32,
        fps: u16,
        kbps: u32,
        frame: &opsdesk_host::Frame,
    ) -> Result<Vec<u8>, String> {
        let spec = super::encoder_worker::StartSpec {
            width,
            height,
            fps: u32::from(fps),
            kbps,
        };
        // 编码器在独立线程里建、预热、再重建一次拿干净的 IDR；主线程只等它回报。
        let worker = super::encoder_worker::EncoderWorker::spawn(spec, &frame.pixels, frame.stride as usize)?;
        self.encoder_hw = worker.is_hardware();
        log::info!(
            "H.264 编码器：{}（{}），编码跑在独立线程",
            worker.encoder_name(),
            if self.encoder_hw { "硬件" } else { "软件" }
        );
        let extradata = worker.extradata().to_vec();
        self.pending_au.clear();
        self.first_key_sent = false;
        self.encoder = Some(worker);
        Ok(extradata)
    }

    fn stop_encoder(&mut self) {
        #[cfg(windows)]
        {
            self.encoder = None;
            self.pending_au.clear();
        }
        self.extradata.clear();
        self.encoder_hw = false;
    }

    /// 发一个访问单元（一个编码帧）到 ch2。
    fn send_video_au(
        &mut self,
        v: &mut VideoSession,
        now: Instant,
        body: &[u8],
        key: bool,
        capture_ms: u32,
    ) -> Result<usize, ServiceError> {
        let mut header = MediaHeader::new(v.codec, v.frame_id, v.pts_us(now));
        header.set_key(key);
        header.capture_ms = capture_ms;
        let mut payload = header
            .encode()
            .map_err(|e| ServiceError::Protocol(format!("media header: {e:?}")))?;
        payload.extend_from_slice(body);
        self.io
            .send_frame(CH_VIDEO, type_id::video::VIDEO_FRAME, 0, &payload)
            .map_err(ServiceError::from)?;
        v.note_sent(now, v.width, v.height);
        Ok(payload.len())
    }

    /// 距离下一帧还有多久；没有会话时给一个宽松的空闲周期。
    pub fn tick_timeout(&self) -> Duration {
        match &self.video {
            None => IDLE_TICK,
            Some(v) => {
                let now = Instant::now();
                let left = v.next_due().saturating_duration_since(now);
                if left.is_zero() {
                    Duration::ZERO
                } else if left > IDLE_TICK {
                    IDLE_TICK
                } else {
                    left
                }
            }
        }
    }

    /// 推流的一格：到点就抓屏、组 36 B 帧头、推 ch2。
    ///
    /// 刻意不在 `on_control` 里做：控制面必须保持"收到就答"的低延迟，
    /// 而抓屏会阻塞几十毫秒，混在一起会把 `Ping`/文件请求一起拖住。
    /// 取走待应用的升级脚本。`on_tick` 返回 `Reboot` 之后由应用层调用。
    pub fn take_upgrade(&mut self) -> Option<PathBuf> {
        self.pending_upgrade.take()
    }

    pub fn on_tick(&mut self) -> Result<TickOutcome, ServiceError> {
        // 桌面在会话中途切换（登录成功后 Winlogon → Default，或反过来锁屏）会让
        // 建立时定下的几何失效：控制端还按旧尺寸解码，帧到了也出不来。这里只做
        // 一件事——发现切换就带着原来的配置重新走一遍协商（重发 VideoReady +
        // CodecConfig，重建编码器），然后让这一拍空转。
        if self.video.is_some() && self.backend.input_desktop_secure() != self.video_secure {
            let switched_to = if self.video_secure { "Default" } else { "Winlogon" };
            log::info!("输入桌面切到 {switched_to}，按新桌面重新协商视频");
            if let Some(cfg) = self.video_cfg.clone() {
                if let Err(e) = self.start_video(cfg) {
                    log::warn!("桌面切换后重新协商失败：{e:?}");
                }
            }
            return Ok(TickOutcome::NotDue);
        }
        let now = Instant::now();
        // 每秒一次的实测帧率。分段表说明"每帧花在哪"，这里说明"每秒真的出了几帧"。
        if now.duration_since(self.rate_start) >= Duration::from_secs(1) {
            let secs = now.duration_since(self.rate_start).as_secs_f32();
            log::info!(
                "video rate: sent={:.1}/s skipped={:.1}/s",
                self.rate_sent as f32 / secs,
                self.rate_skipped as f32 / secs
            );
            // 同一秒把被控端自己数的数发给控制端。控制端数的是"到达的 AU"，
            // 两者一起看才分得清是编码跟不上还是网络/解码跟不上。
            if let Some(v) = self.video.as_ref() {
                let _ = self.io.send_control(&ControlMessage::HostStats(HostStats {
                    max_fps: v.max_fps,
                    actual_fps: (self.rate_sent as f32 / secs).round().min(f32::from(u16::MAX)) as u16,
                    accepted_max_kbps: self.video_kbps,
                    capture_ms: self.last_capture_ms,
                    encode_ms: self.last_encode_ms,
                    drop_frames: self.rate_skipped,
                    codec: if self.encoder.is_some() { 0 } else { 5 },
                }));
            }
            self.rate_start = now;
            self.rate_sent = 0;
            self.rate_skipped = 0;
        }
        // 每两秒看一眼收件目录：`inbox/upgrade/opsdesk-host.exe` 出现就说明控制端
        // 把新版本推过来了。这里只负责发现并请求结束会话——真正拉起它、让本进程
        // 退出的是应用层，因为它才知道怎么在 Windows 上 detach。
        if now >= self.upgrade_next_check {
            self.upgrade_next_check = now + UPGRADE_SCAN;
            if let Some(exe) = find_upgrade(&self.root) {
                log::warn!("收件目录里有新版本，准备升级：{}", exe.display());
                self.pending_upgrade = Some(exe);
                return Ok(TickOutcome::Reboot);
            }
        }
        // 剪贴板自动同步：本机剪贴板一变就把内容推给控制端。上游（RustDesk 的
        // `check_clipboard`、FreeRDP 的 cliprdr）都不靠用户按按钮，而是监听系统的
        // `WM_CLIPBOARDUPDATE`。这里只做"变了 → 发一条 offer"，接受与否在对端。
        // 监视会话也能收：`ui.md` 把"取剪贴板"归为“看”（Ctrl+Shift+V），
        // 而监视角色不能“发”——发的方向由 `ClipOffer` / `ClipData` 控制面与数据面拦。
        // `last_local_clip` 有值之前（会话刚建立）先无条件看一次：控制端连上来时
        // 被控端剪贴板里可能早就有内容，等它"变化"是等不到的。
        let changed = self.backend.clipboard_changed() || self.last_local_clip.is_none();
        if changed {
            if let Ok(Some(payload)) = self.backend.clipboard_get() {
                let h = hash64(&payload.bytes);
                if self.last_local_clip != Some(h) {
                    self.last_local_clip = Some(h);
                    if let Err(code) = self.offer_local_clip(&payload) {
                        log::warn!("剪贴板上行 offer 失败：{code:?}");
                    }
                }
            }
        }

        let Some(mut v) = self.video.take() else {
            return Ok(TickOutcome::Idle);
        };
        if !v.is_due(now) {
            self.video = Some(v);
            return Ok(TickOutcome::NotDue);
        }
        let cap_t0 = Instant::now();
        let frame = match self.backend.capture(v.display) {
            Ok(f) => f,
            // 抓屏实现用 Stalled 表示"这段时间画面没变"，不是失败：和静止帧走同一条
            // 路径跳过，不记丢帧。
            Err(HostError::VideoStalled) => {
                v.note_skipped(now);
                self.rate_skipped += 1;
                self.video = Some(v);
                return Ok(TickOutcome::NotDue);
            }
            Err(err) => {
                let code = err.code();
                v.note_dropped(now);
                self.video = Some(v);
                return Ok(TickOutcome::Dropped { code });
            }
        };
        // `capture_ms` 是抓屏实现自己填的，可能只算了 BitBlt 那一段；
        // 这里再量一次整段墙钟，两者对不上就说明计时口径有漏。
        let cap_wall_ms = cap_t0.elapsed().as_secs_f32() * 1000.0;
        self.last_capture_ms = cap_wall_ms.round().clamp(0.0, f32::from(u16::MAX)) as u16;
        // 16 MiB 的单帧上限是硬约束：超了线上会直接拒收，所以先缩再编
        let (max_w, max_h) = if v.codec == Codec::H264 {
            video::encode_cap()
        } else {
            (video::RAW_MAX_W, video::RAW_MAX_H)
        };
        let fit_t0 = Instant::now();
        let mut fitted = video::fit(&frame, max_w, max_h);
        let fit_ms = fit_t0.elapsed().as_secs_f32() * 1000.0;

        // 画面没变就不编码。判据是缩放后的像素整块相等（memcmp 186 万字节
        // 约 0.2 ms），比编码的 14–28 ms 便宜两个数量级。
        // 静止也不能一直不发：客户端等不到帧会判参考链断，
        // 所以每隔 `STILL_RESEND` 至少补一帧。
        //
        // DXGI 那一路不需要比：抓屏只在"有新的呈现"时返回（没变化直接报
        // `VideoStalled`），所以抓到即变化，省掉一次 7.5 MB 的 memcmp 与一次
        // 同样大小的缓冲维护。GDI（`All`）没有这个信号，只能比像素。
        let arrival = self.backend.arrival_implies_change(v.display);
        let still = !arrival && self.still_prev.as_deref() == Some(fitted.pixels.as_slice());
        if still {
            // 安全桌面静止时补帧要勤得多，见 `SECURE_STILL_RESEND`。
            let resend = if self.video_secure {
                SECURE_STILL_RESEND
            } else {
                STILL_RESEND
            };
            let resend_due = self
                .still_last_sent
                .map_or(false, |t| now.duration_since(t) < resend);
            if resend_due {
                v.note_skipped(now);
                self.rate_skipped += 1;
                self.video = Some(v);
                return Ok(TickOutcome::NotDue);
            }
        }
        // 复用同一块缓冲写回，而不是每帧 `clone()` 一次 7.5 MB：
        // 克隆会走一次分配 + 一次释放，占用堆的同时把 2–3 ms 摊在关键路径上。
        // 抓屏已经保证"抓到即变化"时不必维护这份基准，等于每帧再省 7.5 MB 拷贝。
        if !arrival {
            match self.still_prev.as_mut() {
                Some(prev) if prev.len() == fitted.pixels.len() => {
                    prev.copy_from_slice(&fitted.pixels);
                }
                _ => self.still_prev = Some(fitted.pixels.clone()),
            }
        }
        self.still_last_sent = Some(now);

        if v.codec == Codec::H264 {
            #[cfg(windows)]
            {
                // 客户端说参考链断了：先把编码器重置，这一帧必然出 IDR。
                if self.force_idr {
                    self.force_idr = false;
                    if let Some(enc) = self.encoder.as_ref() {
                        enc.request_idr();
                        log::info!("已按客户端请求重建编码器，下一帧为 IDR");
                    }
                }
                // 先把上一拍编好的帧取回来，再把这一帧投进去。
                let mut aus = std::mem::take(&mut self.pending_au);
                let (mut yuv_ms, mut enc_ms) = (0.0f32, 0.0f32);
                if let Some(enc) = self.encoder.as_ref() {
                    for out in enc.drain() {
                        yuv_ms = out.yuv_ms;
                        enc_ms = out.enc_ms;
                        aus.extend(out.aus);
                    }
                }
                let pts_us = v.pts_us(now);
                let stride = fitted.stride as usize;
                let accepted = match self.encoder.as_ref() {
                    Some(enc) => enc.try_submit(super::encoder_worker::Job {
                        pixels: std::mem::take(&mut fitted.pixels),
                        stride,
                        pts_us,
                    }),
                    None => false,
                };
                // 这一拍还取不到编好的帧（首帧、或编码线程落后一拍）：只推进调度，
                // 不算丢帧，也不发空包。
                if aus.is_empty() {
                    if !accepted {
                        v.note_skipped(now);
                self.rate_skipped += 1;
                    }
                    self.video = Some(v);
                    return Ok(TickOutcome::NotDue);
                }
                let log_this = v.frame_id % 30 == 0;
                let send_t0 = Instant::now();
                let mut last = None;
                for au in aus {
                    if !self.first_key_sent {
                        if !au.key {
                            // 首个 IDR 还没发出去，P 帧没有参考帧可用，压住不浪费带宽。
                            continue;
                        }
                        self.first_key_sent = true;
                    }
                    let bytes = self.send_video_au(&mut v, now, &au.data, au.key, fitted.capture_ms)?;
                    self.rate_sent += 1;
                    last = Some(bytes);
                }
                let send_ms = send_t0.elapsed().as_secs_f32() * 1000.0;
                if log_this {
                    log::info!(
                        "video tick: capture={}ms capwall={:.1}ms fit={:.1}ms yuv={:.1}ms encode={:.1}ms send={:.1}ms size={}x{}",
                        fitted.capture_ms,
                        cap_wall_ms,
                        fit_ms,
                        yuv_ms,
                        enc_ms,
                        send_ms,
                        fitted.w,
                        fitted.h
                    );
                }
                self.last_encode_ms = enc_ms.round().clamp(0.0, f32::from(u16::MAX)) as u16;
                let frame_id = v.frame_id;
                self.video = Some(v);
                return match last {
                    Some(bytes) => Ok(TickOutcome::Sent {
                        frame_id,
                        bytes,
                        width: fitted.w,
                        height: fitted.h,
                    }),
                    None => Ok(TickOutcome::Dropped { code: 50 }),
                };
            }
            #[cfg(not(windows))]
            {
                v.note_dropped(now);
                self.video = Some(v);
                return Ok(TickOutcome::Dropped { code: 50 });
            }
        }

        let Some(pixels) = video::encode_raw(&fitted) else {
            v.note_dropped(now);
            self.video = Some(v);
            return Ok(TickOutcome::Dropped { code: 50 });
        };
        let mut header = MediaHeader::new(v.codec, v.frame_id, v.pts_us(now));
        header.set_key(v.frame_flags() & aerlyn_wire::media::frame_flags::KEY != 0);
        header.capture_ms = fitted.capture_ms;
        let mut payload = header
            .encode()
            .map_err(|e| ServiceError::Protocol(format!("media header: {e:?}")))?;
        payload.extend_from_slice(&pixels);
        if payload.len() > video::MAX_FRAME_LEN {
            v.note_dropped(now);
            self.video = Some(v);
            return Ok(TickOutcome::Dropped { code: 50 });
        }
        self.io
            .send_frame(CH_VIDEO, type_id::video::VIDEO_FRAME, 0, &payload)
            .map_err(ServiceError::from)?;
        self.rate_sent += 1;
        let frame_id = v.note_sent(now, fitted.w, fitted.h);
        let bytes = payload.len();
        let (width, height) = (fitted.w, fitted.h);
        self.video = Some(v);
        Ok(TickOutcome::Sent {
            frame_id,
            bytes,
            width,
            height,
        })
    }
}

/// 经 backend 分块读算出整文件 SHA-256。
///
/// 刻意走 `fs_read_block` 而不是直接读盘：这样 Win32 实现与 `FakeHost` 共用同一条路径，
/// 也顺便保证"读不到就报错"。
pub fn hash_via_backend<B: HostBackend>(
    backend: &B,
    root: &Path,
    dir: &str,
    name: &str,
    size: u64,
) -> Result<[u8; 32], HostError> {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    let mut offset = 0u64;
    let mut guard = 0u32;
    while offset < size {
        let want = std::cmp::min(DEFAULT_FILE_BLOCK as u64, size - offset) as u32;
        let buf = backend.fs_read_block(root, dir, name, offset, want)?;
        if buf.is_empty() {
            break;
        }
        hasher.update(&buf);
        offset = offset.saturating_add(buf.len() as u64);
        guard = guard.saturating_add(1);
        if guard > 1_000_000 {
            return Err(HostError::Io("hash loop guard tripped".into()));
        }
    }
    Ok(hasher.finalize().into())
}

/// 从编码输出里抽出 SPS(7)/PPS(8)，拼成 Annex B 的 `extradata`。
///
/// 客户端拿它初始化解码器；少一个都解不出来。没有 SPS/PPS 时返回空，
/// 由客户端按"缺 extradata"处理（RAW 不需要，H.264 缺了就报 DecoderError）。
#[cfg(windows)]
pub fn extract_extradata(aus: &[opsdesk_media::stream::AccessUnit]) -> Vec<u8> {
    fn start_codes(data: &[u8]) -> Vec<(usize, usize)> {
        // (NAL 起始下标, start code 长度)
        let mut out = Vec::new();
        let mut i = 0;
        while i + 3 <= data.len() {
            if data[i] == 0 && data[i + 1] == 0 {
                if data[i + 2] == 1 {
                    out.push((i + 3, 3));
                    i += 3;
                    continue;
                }
                if i + 4 <= data.len() && data[i + 2] == 0 && data[i + 3] == 1 {
                    out.push((i + 4, 4));
                    i += 4;
                    continue;
                }
            }
            i += 1;
        }
        out
    }

    let mut sps: Option<Vec<u8>> = None;
    let mut pps: Option<Vec<u8>> = None;
    for au in aus {
        let data = &au.data;
        let marks = start_codes(data);
        for (idx, (nal, _)) in marks.iter().enumerate() {
            if *nal >= data.len() {
                continue;
            }
            let end = marks.get(idx + 1).map(|(n, _)| *n - 4).unwrap_or(data.len());
            if end <= *nal {
                continue;
            }
            let nal_type = data[*nal] & 0x1f;
            let body = &data[*nal..end];
            match nal_type {
                7 if sps.is_none() => sps = Some(body.to_vec()),
                8 if pps.is_none() => pps = Some(body.to_vec()),
                _ => {}
            }
        }
        if sps.is_some() && pps.is_some() {
            break;
        }
    }
    let mut out = Vec::new();
    for nal in [sps, pps].into_iter().flatten() {
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(&nal);
    }
    out
}

fn now_ms() -> u64 {    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 便于测试的便捷入口：把 [`HostError`] 转成协议错误码。
pub fn code_of(e: &HostError) -> ErrorCode {
    ErrorCode::from_code(e.code()).unwrap_or(ErrorCode::ProtocolError)
}

/// 协议里的剪贴板格式号 → host 层的格式枚举。
///
/// 0 text / 1 rtf / 2 html / 3 png / 4 dib / 5 files（协议 §9）。
pub fn clip_format_of(code: u16) -> opsdesk_host::ClipFormat {
    use opsdesk_host::ClipFormat;
    match code {
        1 => ClipFormat::Rtf,
        2 => ClipFormat::Html,
        3 => ClipFormat::Png,
        4 => ClipFormat::Dib,
        5 => ClipFormat::Files,
        _ => ClipFormat::Text,
    }
}

/// 这条消息是不是"要动被控端"的请求；是则返回它的请求号（`task_id` 或 `req_id`）。
///
/// 返回 `None` 表示与权限无关（心跳、订阅画面、只读查询、纯应答）。
/// 监视会话（`Role::Monitor`）只放行 `None` 的这一类。
pub fn write_request_id(msg: &ControlMessage) -> Option<u32> {
    match msg {
        // 读目录 / 下载 / 上传 / 取消：都碰文件系统，监视会话不给
        ControlMessage::FileList(m) => Some(m.task_id),
        ControlMessage::FileGet(m) => Some(m.task_id),
        ControlMessage::FileOffer(m) => Some(m.task_id),
        ControlMessage::FileCancel(m) => Some(m.task_id),
        ControlMessage::FileMkdir(m) => Some(m.req_id),
        ControlMessage::FileDelete(m) => Some(m.req_id),
        ControlMessage::FileRename(m) => Some(m.req_id),
        // 截图会落到被控端磁盘；SAS/输入配置会动桌面。协议里这三条没有 req_id，
        // 用 0 回错误（客户端按"非请求类错误"处理）。
        ControlMessage::Screenshot(_) => Some(0),
        ControlMessage::SendCad(_) => Some(0),
        ControlMessage::InputConfig(m) => Some(m.req_id),
        // 往被控端剪贴板写
        ControlMessage::ClipOffer(_) => Some(0),
        _ => None,
    }
}

/// 写请求的动作名，给审计用（与 [`write_request_id`] 一一对应）。
pub fn write_request_name(msg: &ControlMessage) -> &'static str {
    match msg {
        ControlMessage::FileList(_) => "file.list",
        ControlMessage::FileGet(_) => "file.download",
        ControlMessage::FileOffer(_) => "file.upload",
        ControlMessage::FileCancel(_) => "file.cancel",
        ControlMessage::FileMkdir(_) => "file.mkdir",
        ControlMessage::FileDelete(_) => "file.delete",
        ControlMessage::FileRename(_) => "file.rename",
        ControlMessage::Screenshot(_) => "screenshot",
        ControlMessage::SendCad(_) => "sas",
        ControlMessage::InputConfig(_) => "input.config",
        ControlMessage::ClipOffer(_) => "clipboard.push",
        _ => "unknown",
    }
}

/// 数据面写请求的动作名，给审计用（与 [`write_request_name`] 同一套口径）。
///
/// 平面消息没有回包通道，所以监视会话只能丢：丢一条 `InputBatch` 比对端发任何错误
/// 都更有用——服务端已经明确不执行它，会话还能继续看画面。
///
/// 这里对 `PlaneMessage` 穷尽 match、不写 `_`：协议库升级后新增变体时本文件编不过，
/// 强制重新判一次它算不算写。
fn data_plane_write_name(msg: &aerlyn_wire::plane_message::PlaneMessage) -> Option<&'static str> {
    use aerlyn_wire::plane_message::PlaneMessage;
    match msg {
        // 写类：会改被控端状态（注入、写剪贴板、落盘）。
        PlaneMessage::Input(_) => Some("input.batch"),
        PlaneMessage::ClipData(_) => Some("clipboard.push"),
        PlaneMessage::FileChunk(_) => Some("file.chunk"),
        PlaneMessage::FileChunkZstd(_) => Some("file.chunk"),
        PlaneMessage::FileResumeHint(_) => Some("file.resume"),
        PlaneMessage::FileEnd(_) => Some("file.end"),
        // 读类 / 回执 / 流生命周期：监视会话照旧可用。
        PlaneMessage::StreamHello(_)
        | PlaneMessage::StreamEnd(_)
        | PlaneMessage::VideoFrame { .. }
        | PlaneMessage::FileAck(_)
        | PlaneMessage::FileError(_)
        | PlaneMessage::CursorShape(_)
        | PlaneMessage::CursorReset(_)
        | PlaneMessage::CursorPos(_)
        | PlaneMessage::AudioFmt(_)
        | PlaneMessage::AudioFrame(_)
        | PlaneMessage::FrameAck(_)
        | PlaneMessage::NetReport(_)
        | PlaneMessage::SliceNack(_)
        | PlaneMessage::ClipAck(_) => None,
    }
}

/// 把 [`PlaneIo`] 的一轮读取结果喂给运行时。
///
/// 返回 `Ok(true)` 表示处理了一条控制消息；`Ok(false)` 表示这一轮是帧或数据报，
/// 调用方继续循环。
pub fn pump<C: Transport, B: HostBackend>(
    rt: &mut HostRuntime<C, B>,
) -> Result<bool, ServiceError> {
    match rt.io.recv_decoded()? {
        DecodedPlaneEvent::Control(msg) => {
            rt.on_control(msg)
                .map_err(|code| ServiceError::Protocol(format!("{code:?}")))?;
            Ok(true)
        }
        DecodedPlaneEvent::Plane(msg) => {
            rt.on_plane(msg)
                .map_err(|code| ServiceError::Protocol(format!("{code:?}")))?;
            Ok(false)
        }
    }
}

/// 对端正常离开时 `recv` 报的几种 kind；这些不算错误。
fn is_peer_gone(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        std::io::ErrorKind::UnexpectedEof
            | std::io::ErrorKind::ConnectionAborted
            | std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::BrokenPipe
            | std::io::ErrorKind::NotConnected
    )
}

/// 常驻分派：先推流一格，再等控制消息或对端离开。
///
/// 顺序是"先推后等"：`on_tick` 未到点时只花一次时钟比较，到了点就把帧发掉，
/// 然后用剩余时间做一次带超时的读取——这样抓屏不会拖住 `Ping` 和文件请求，
/// 也不会因为有推流会话就把控制面的延迟抬到帧间隔。
pub fn serve_loop<C: Transport, B: HostBackend>(
    rt: &mut HostRuntime<C, B>,
) -> Result<(), ServiceError> {
    loop {
        // 先把手头已经到达的消息处理掉，再去抓屏。抓一帧 55–197 ms（安全桌面
        // 走 GDI），期间到达的 Ping 与输入会白等这一拍，HUD 上就是几百毫秒的
        // RTT。这里只处理**已经排队**的消息，不换通道、不插队，顺序仍是先来先服务。
        for _ in 0..8 {
            match rt.io.recv_timeout(std::time::Duration::from_millis(0)) {
                Ok(PlaneEvent::Control(msg)) => rt
                    .on_control(msg)
                    .map_err(|code| ServiceError::Protocol(format!("{code:?}")))?,
                Ok(PlaneEvent::Frame(frame)) => {
                    if let Ok(msg) = aerlyn_wire::PlaneMessage::decode(&frame) {
                        rt.on_plane(msg)
                            .map_err(|code| ServiceError::Protocol(format!("{code:?}")))?;
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(err) if is_peer_gone(&err) => return Ok(()),
                Err(err) => return Err(err.into()),
            }
        }
        if matches!(rt.on_tick()?, TickOutcome::Reboot) {
            return Ok(());
        }
        let timeout = rt.tick_timeout();
        match rt.io.recv_timeout(timeout) {
            Ok(PlaneEvent::Control(msg)) => rt
                .on_control(msg)
                .map_err(|code| ServiceError::Protocol(format!("{code:?}")))?,
            // 平面帧（ch3 文件块、ch7 剪贴板、ch2 视频）要交给 `on_plane`。
            // 早先这里直接丢弃，表现是 `FileOffer` 答应之后永远收不到块。
            Ok(PlaneEvent::Frame(frame)) => {
                if let Ok(msg) = aerlyn_wire::PlaneMessage::decode(&frame) {
                    rt.on_plane(msg)
                        .map_err(|code| ServiceError::Protocol(format!("{code:?}")))?;
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(err) if is_peer_gone(&err) => return Ok(()),
            Err(err) => return Err(err.into()),
        }
    }
}

/// 从传输层开始跑一个被控端会话：握手 → 建运行时 → 推显示器列表 → 常驻分派。
///
/// 这是 M1 的接缝：`serve()` 走的是 `HostSession`（握手 + 视频协商），这里走
/// `HostRuntime`（53 条控制消息穷尽分派）。两者共用同一套握手，差别在握手之后。
/// 会话令牌会灌进运行时的状态机，后续 `ChannelHello` 才通得过。
pub fn serve_session<C: Transport, B: HostBackend>(
    conn: C,
    cfg: &aerlyn_wire::ServerConfig,
    verifier: &dyn aerlyn_wire::Verifier,
    backend: B,
    root: impl Into<PathBuf>,
) -> Result<(), ServiceError> {
    serve_session_with_audit(conn, cfg, verifier, backend, root, None, "")
}

/// 同上，但把审计挂上（集成测试用；生产的接线在 `apps/opsdesk-host`）。
pub fn serve_session_with_audit<C: Transport, B: HostBackend>(
    mut conn: C,
    cfg: &aerlyn_wire::ServerConfig,
    verifier: &dyn aerlyn_wire::Verifier,
    backend: B,
    root: impl Into<PathBuf>,
    audit: Option<Arc<Mutex<Audit>>>,
    peer: &str,
) -> Result<(), ServiceError> {
    let session = aerlyn_wire::server_handshake(&mut conn, cfg, verifier)?;
    let io = PlaneIo::new(conn, aerlyn_wire::Side::Host, aerlyn_wire::Role::Control);
    let mut rt = HostRuntime::new(io, backend, root).with_peer(peer, "");
    if let Some(audit) = audit {
        rt = rt.with_audit(audit);
    }
    rt.note("session.open", format!("session {}", session.session_id), "ok", "");
    rt.io
        .machine_mut()
        .set_channel_token_at(session.token.clone(), session.token_issued_ms);
    // 会话一建立就把显示器列表推过去：客户端据此渲染屏下拉，
    // 不必再发明一条"请求刷新"的消息（协议里没有）。
    rt.push_display_list()
        .map_err(|code| ServiceError::Protocol(format!("{code:?}")))?;
    serve_loop(&mut rt)
}

/// 协议事件 → OS 层事件。
///
/// 两边不是一一对应：wire 的 `Key` 多带 `scan`/`chr`/`mods`，`Wheel` 多带
/// `pan`——那些字段是给需要原始扫描码的场景留的位置，本实现按虚拟键码注入。
/// `Button` 与 `Touch` 的编号在 wire 里是裸 `u8`，这里做一次显式映射，
/// 越界的编号直接丢弃而不是猜一个默认值。
fn translate_input(ev: &aerlyn_wire::data::InputEvent) -> Option<opsdesk_host::InputEvent> {
    use aerlyn_wire::data::InputEvent as Wire;
    use opsdesk_host::{Button, InputEvent as Host, TouchPhase};

    Some(match ev {
        Wire::Move { x, y } => Host::Move { x: *x, y: *y },
        Wire::MoveRel { dx, dy } => Host::MoveRel { dx: *dx, dy: *dy },
        Wire::Button {
            button,
            down,
            x,
            y,
        } => Host::Button {
            button: match button {
                0 => Button::Left,
                1 => Button::Right,
                2 => Button::Middle,
                3 => Button::X1,
                4 => Button::X2,
                _ => return None,
            },
            down: *down,
            x: *x,
            y: *y,
        },
        Wire::Wheel { delta, x, y, .. } => Host::Wheel {
            delta: *delta,
            x: *x,
            y: *y,
        },
        Wire::Key { vk, down, .. } => Host::Key {
            vk: *vk,
            down: *down,
        },
        Wire::Text { text } => Host::Text {
            utf16: text.encode_utf16().collect(),
        },
        Wire::Touch { id, phase, x, y } => Host::Touch {
            id: *id,
            phase: match phase {
                0 => TouchPhase::Down,
                1 => TouchPhase::Move,
                2 => TouchPhase::Up,
                _ => TouchPhase::Cancel,
            },
            x: *x as i32,
            y: *y as i32,
        },
    })
}

/// 内容哈希：只用来判断"这份剪贴板我处理过没有"，不需要抗碰撞。
fn hash64(bytes: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

//! V3/V4 control 面完整消息集（JSON，ch0）。
//!
//! 这里只定义线上形状与字段范围，不包含会话策略。未知 type 由
//! [`crate::message::ControlMessage`] 保留原始 JSON，不能因为解码失败断连。

use serde::{Deserialize, Serialize};

use crate::error::{ErrorClass, ErrorInfo};
use crate::ext::Extension;

fn yes() -> bool {
    true
}

/// 通用成功答复，`req_id` 原样带回。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OkReply {
    pub req_id: u32,
}

/// 通用错误答复；字段与 V3 `Error` 平铺一致。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorReply {
    pub req_id: u32,
    pub code: u16,
    pub class: u8,
    #[serde(default)]
    pub need: u64,
    #[serde(default)]
    pub retry_after_ms: u32,
}

impl ErrorReply {
    pub fn from_info(req_id: u32, info: &ErrorInfo) -> Self {
        Self {
            req_id,
            code: info.code,
            class: info.class,
            need: info.need,
            retry_after_ms: info.retry_after_ms,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoStop {
    pub display: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestKeyframe {
    pub display: u8,
    #[serde(default)]
    pub reason: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayInfo {
    pub id: u8,
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    #[serde(default = "default_scale")]
    pub scale: u16,
    #[serde(default)]
    pub primary: bool,
    #[serde(default)]
    pub name: String,
}

fn default_scale() -> u16 {
    100
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayList {
    pub displays: Vec<DisplayInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayChanged {
    pub displays: Vec<DisplayInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputConfig {
    pub req_id: u32,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default = "yes")]
    pub keyboard: bool,
    #[serde(default = "yes")]
    pub mouse: bool,
    #[serde(default = "yes")]
    pub touch: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputState {
    #[serde(default)]
    pub mods: u16,
    #[serde(default)]
    pub pressed_keys: Vec<u16>,
    #[serde(default)]
    pub release_all: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputStatus {
    pub seq: u32,
    pub code: u8,
    pub injected: u32,
    pub failed: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileOffer {
    pub task_id: u32,
    pub dir: String,
    pub name: String,
    pub size: u64,
    #[serde(default)]
    pub sha256: Vec<u8>,
    #[serde(default = "default_block_size")]
    pub block_size: u32,
    #[serde(default)]
    pub block_sha_root: Vec<u8>,
    #[serde(default)]
    pub mtime_ms: u64,
    #[serde(default = "default_conflict")]
    pub conflict: u8,
    #[serde(default)]
    pub compress: bool,
    #[serde(default)]
    pub resume: bool,
    /// 扩展块，内容为 `Extensions::encode` 的 TLV 字节；未知 tag 由接收端跳过并计数。
    #[serde(default)]
    pub extensions: Vec<u8>,
}

fn default_block_size() -> u32 {
    1 << 20
}
fn default_conflict() -> u8 {
    1
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileAccept {
    pub task_id: u32,
    #[serde(default)]
    pub resume_offset: u64,
    #[serde(default)]
    pub received_bitmap: Vec<u8>,
    #[serde(default)]
    pub block_sha256: Vec<Vec<u8>>,
    #[serde(default)]
    pub final_name: Option<String>,
    #[serde(default)]
    pub error: Option<u16>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extensions: Vec<Extension>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileMeta {
    pub task_id: u32,
    pub size: u64,
    #[serde(default)]
    pub sha256: Vec<u8>,
    #[serde(default)]
    pub mtime_ms: u64,
    #[serde(default = "default_block_size")]
    pub block_size: u32,
    #[serde(default)]
    pub block_sha256: Vec<Vec<u8>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub mtime_ms: u64,
    #[serde(default)]
    pub attrs: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileListing {
    pub task_id: u32,
    pub entries: Vec<FileEntry>,
    #[serde(default)]
    pub next_offset: u32,
    #[serde(default)]
    pub total: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileDone {
    pub task_id: u32,
    pub ok: bool,
    pub size: u64,
    #[serde(default)]
    pub error_code: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileErrorInfo {
    pub task_id: u32,
    pub code: u16,
    #[serde(default)]
    pub detail: String,
}

/// 客户端请求下载一个已存在文件；`offset` 为续传起点。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileGet {
    pub task_id: u32,
    pub dir: String,
    pub name: String,
    #[serde(default)]
    pub offset: u64,
}

pub const DEFAULT_FILE_LIST_LIMIT: u32 = 500;
pub const MAX_FILE_LIST_LIMIT: u32 = 2_000;

/// 分页列出目录。`task_id` 由请求方生成，服务端在 `FileListing` 中原样回显。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileList {
    pub task_id: u32,
    pub dir: String,
    #[serde(default)]
    pub offset: u32,
    #[serde(default = "default_file_list_limit")]
    pub limit: u32,
    #[serde(default)]
    pub show_hidden: bool,
}

fn default_file_list_limit() -> u32 {
    DEFAULT_FILE_LIST_LIMIT
}

impl FileList {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.limit == 0 || self.limit > MAX_FILE_LIST_LIMIT {
            return Err("FileList.limit must be 1..=2000");
        }
        Ok(())
    }
}

/// 取消一个尚未完成的文件任务；服务端回 `Ok{req_id=task_id}`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileCancel {
    pub task_id: u32,
    #[serde(default)]
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipPull {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipItem {
    pub format: u16,
    pub size: u32,
    #[serde(default)]
    pub sha256_prefix: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipOffer {
    pub seq: u32,
    /// 1 = client，2 = host。
    pub owner: u8,
    pub items: Vec<ClipItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipAccept {
    pub seq: u32,
    pub formats: Vec<u16>,
    pub credit: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipDone {
    pub seq: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioStart {
    pub codec: u8,
    pub rate: u32,
    pub ch: u8,
    pub frame_ms: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioStop {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostStats {
    pub max_fps: u16,
    pub actual_fps: u16,
    pub accepted_max_kbps: u32,
    #[serde(default)]
    pub capture_ms: u16,
    #[serde(default)]
    pub encode_ms: u16,
    #[serde(default)]
    pub drop_frames: u32,
    pub codec: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ping {
    pub seq: u32,
    pub ts_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pong {
    pub seq: u32,
    pub ts_ms: u64,
    #[serde(default)]
    pub rtt_ms: u32,
}

/// 跨端 8 平面发送优先级协商。
///
/// 发起方发 `ack=false`，接收方应用后回同一 `req_id`/`priorities` 的
/// `ack=true`；双方都以最终数组设置本地 QUIC 流权重。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanePriorities {
    pub req_id: u32,
    pub priorities: [i32; 8],
    #[serde(default)]
    pub ack: bool,
}

/// 恢复票；TTL 300 s，单次使用，恢复成功即换新票（V3 §9.3）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumeTicket {
    pub id: u64,
    pub nonce: [u8; 16],
    pub exp_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResumeError {
    TicketMismatch,
    Expired,
}

impl ResumeTicket {
    pub const TTL_MS: u64 = 300_000;

    /// 先比对 id/nonce，再判断过期，避免把“票是否存在”当成时序旁路。
    pub fn validate(&self, resume: &Resume, now_ms: u64) -> Result<(), ResumeError> {
        if self.id != resume.ticket_id || self.nonce != resume.nonce {
            return Err(ResumeError::TicketMismatch);
        }
        if now_ms >= self.exp_ms {
            return Err(ResumeError::Expired);
        }
        Ok(())
    }
}

/// TLS 后首消息二选一中的 `Resume`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resume {
    pub ticket_id: u64,
    pub nonce: [u8; 16],
    #[serde(default)]
    pub last_frame_id: u32,
    #[serde(default)]
    pub last_input_seq: u32,
}

/// `Resume` 的答复；失败时客户端回完整 `Hello`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumeResult {
    pub ok: bool,
    #[serde(default)]
    pub code: u16,
    #[serde(default)]
    pub need: u64,
    #[serde(default)]
    pub ticket: Option<ResumeTicket>,
    #[serde(default)]
    pub session_id: u64,
}

/// client 发起流的通道入学首消息。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelHello {
    pub channel: u8,
    pub session_id: u64,
    #[serde(default)]
    pub token: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelWelcome {
    pub channel: u8,
}

/// 通道入学或策略拒绝；`need` 用于 `NeedsUser` 类错误。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rejected {
    pub code: u16,
    #[serde(default)]
    pub need: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Screenshot {
    pub display: u8,
    /// 0 = PNG，1 = JPEG；保留其它值给后续格式。
    #[serde(default)]
    pub format: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Saved {
    pub path: String,
}

/// Secure Attention Sequence（Ctrl+Alt+Del）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendCad {
    pub display: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileMkdir {
    pub req_id: u32,
    pub dir: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileDelete {
    pub req_id: u32,
    pub dir: String,
    pub name: String,
    #[serde(default)]
    pub recycle: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileRename {
    pub req_id: u32,
    pub dir: String,
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInfo {
    pub session_id: u64,
    /// 0 = 独占，1 = 共享，2 = 抢占。
    #[serde(default)]
    pub share: u8,
    #[serde(default)]
    pub control_owner: Option<u64>,
    #[serde(default)]
    pub client_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionEnded {
    pub code: u16,
    #[serde(default)]
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlOwner {
    pub owner: u64,
    #[serde(default)]
    pub since_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareRequest {
    pub req_id: u32,
    pub share: u8,
}

impl ErrorReply {
    pub fn class(&self) -> Option<ErrorClass> {
        match self.class {
            0 => Some(ErrorClass::RetryableTransport),
            1 => Some(ErrorClass::Retryable),
            2 => Some(ErrorClass::NeedsUser),
            3 => Some(ErrorClass::Fatal),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_reply_is_flat_and_keeps_published_code() {
        let info = ErrorInfo::new(crate::error::ErrorCode::EncoderInitFailed);
        let reply = ErrorReply::from_info(9, &info);
        let json = serde_json::to_string(&reply).unwrap();
        assert!(json.contains("\"code\":53"));
        assert!(json.contains("\"req_id\":9"));
        let back: ErrorReply = serde_json::from_str(&json).unwrap();
        assert_eq!(back, reply);
        assert_eq!(back.class(), Some(ErrorClass::Retryable));
    }

    #[test]
    fn file_offer_defaults_match_v3() {
        let json = r#"{"task_id":1,"dir":"D:/x","name":"a.bin","size":10}"#;
        let offer: FileOffer = serde_json::from_str(json).unwrap();
        assert_eq!(offer.block_size, 1 << 20);
        assert_eq!(offer.conflict, 1);
        assert!(!offer.compress);
        assert!(!offer.resume);
    }

    #[test]
    fn display_roundtrip() {
        let list = DisplayList {
            displays: vec![DisplayInfo {
                id: 0,
                x: 0,
                y: 0,
                w: 1920,
                h: 1080,
                scale: 100,
                primary: true,
                name: "main".into(),
            }],
        };
        let json = serde_json::to_string(&list).unwrap();
        assert_eq!(serde_json::from_str::<DisplayList>(&json).unwrap(), list);
    }

    #[test]
    fn resume_ticket_validation_rejects_mismatch_and_expiry() {
        let ticket = ResumeTicket {
            id: 7,
            nonce: [9; 16],
            exp_ms: 1_000,
        };
        let good = Resume {
            ticket_id: 7,
            nonce: [9; 16],
            last_frame_id: 10,
            last_input_seq: 3,
        };
        assert_eq!(ticket.validate(&good, 999), Ok(()));

        let wrong_nonce = Resume {
            nonce: [8; 16],
            ..good
        };
        assert_eq!(
            ticket.validate(&wrong_nonce, 999),
            Err(ResumeError::TicketMismatch)
        );

        let mut wrong_id = good;
        wrong_id.ticket_id = 8;
        assert_eq!(
            ticket.validate(&wrong_id, 999),
            Err(ResumeError::TicketMismatch)
        );
        assert_eq!(ticket.validate(&good, 1_000), Err(ResumeError::Expired));
    }

    #[test]
    fn file_list_limit_is_bounded() {
        let good = FileList {
            task_id: 1,
            dir: "D:/share".into(),
            offset: 0,
            limit: DEFAULT_FILE_LIST_LIMIT,
            show_hidden: false,
        };
        assert_eq!(good.validate(), Ok(()));
        assert_eq!(
            FileList {
                limit: 0,
                ..good.clone()
            }
            .validate(),
            Err("FileList.limit must be 1..=2000")
        );
        assert_eq!(
            FileList {
                limit: MAX_FILE_LIST_LIMIT + 1,
                ..good
            }
            .validate(),
            Err("FileList.limit must be 1..=2000")
        );
    }

    #[test]
    fn input_status_and_host_stats_roundtrip() {
        let s = InputStatus {
            seq: 7,
            code: 1,
            injected: 15,
            failed: 1,
        };
        assert_eq!(
            serde_json::from_str::<InputStatus>(&serde_json::to_string(&s).unwrap()).unwrap(),
            s
        );
        let h = HostStats {
            max_fps: 60,
            actual_fps: 58,
            accepted_max_kbps: 8_000,
            capture_ms: 2,
            encode_ms: 5,
            drop_frames: 0,
            codec: 4,
        };
        assert_eq!(
            serde_json::from_str::<HostStats>(&serde_json::to_string(&h).unwrap()).unwrap(),
            h
        );
    }
}

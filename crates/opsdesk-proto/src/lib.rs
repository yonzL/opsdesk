//! opsdesk_proto：opsdesk V4 协议地基。service/client 只依赖本 crate，不依赖 UI/OS。
//!
//! 结构参考：
//! - RustDesk `libs/base/protos/message.proto` 的 `SupportedEncoding/Decoding`；
//! - Airhand `airhand-proto/src/session.rs` 的 `QualitySettings`；
//! - Airhand `airhand-proto/src/media.rs` 的 `VideoHeader`（保留未知 codec）。
//!
//! 本 crate 只做纯逻辑（无 IO、无编码器依赖）；真实 QUIC/TCP 由 `opsdesk-net` 实现。

pub mod audio;
pub mod capabilities;
pub mod channel;
pub mod codec;
pub mod control;
pub mod data;
pub mod error;
pub mod ext;
pub mod handshake;
pub mod machine;
pub mod media;
pub mod memory;
pub mod message;
pub mod payload;
pub mod plane;
pub mod plane_io;
pub mod plane_message;
pub mod quality;
pub mod session;
pub mod settings;
pub mod tickets;
pub mod transfer;
pub mod transport;

pub use audio::{
    AudioPacket, AudioRed, JitterBuffer, JitterStats, AUDIO_FRAME_MS, AUDIO_RATE,
    DEFAULT_TARGET_MS, MAX_RED_PACKETS, MAX_RED_PAYLOAD, MAX_TARGET_MS, MIN_TARGET_MS,
};
pub use capabilities::{CodecAbility, PreferCodec, SupportedDecoding, SupportedEncoding};
pub use channel::{
    Frame, CH_AUDIO, CH_CLIPBOARD, CH_CONTROL, CH_CURSOR, CH_FEEDBACK, CH_FILE, CH_INPUT, CH_VIDEO,
    MAX_CONTROL_LEN, MAX_FRAME_LEN,
};
pub use codec::{
    bit_depth, cap_flags, chroma, select_codec, Codec, CodecCap, SelectError, SelectedCodec,
    VideoConstraints,
};
pub use control::*;
pub use data::{
    AudioHeader, ClipAck, ClipDataHeader, CursorPos, FileAck, FileChunkHeader, InputBatch,
    InputError, InputEvent, MAX_INPUT_EVENTS,
};
pub use error::{ErrorClass, ErrorCode, ErrorInfo};
pub use ext::{ExtError, Extension, Extensions, MAX_EXTENSIONS, MAX_EXT_BYTES};
pub use handshake::{
    client_handshake, client_resume, negotiate_version, server_handshake, server_resume,
    server_resume_with_request, server_resume_with_validator, transcript, ClientConfig,
    HandshakeError, ServerConfig, Session, Signer, Verifier,
};
pub use machine::{FileTask, MachineError, ResumeSnapshot, SessionMachine, Side, VideoSession};
pub use media::{
    frame_flags, validate_extradata, ConfigError, FrameError, FrameHeader, MediaError, MediaHeader,
    Rect, FRAME_HEADER_LEN, MAX_RECTS, MEDIA_HEADER_LEN,
};
pub use memory::{pair, MemoryConnection};
pub use message::{
    AdjustReason, Auth, Bye, Challenge, CodecConfig, ControlMessage, DecodeError, FrameAck, Hello,
    MessageError, VideoAdjusted, VideoConfig, VideoReady, Welcome,
};
pub use payload::{
    AudioFrame, ClipData, CursorShape, FileChunk, FileChunkZstdPayload, FileErrorPayload,
    PayloadError, MAX_AUDIO_FRAME, MAX_CLIP_CHUNK, MAX_CURSOR_BYTES, MAX_CURSOR_DIM,
    MAX_FILE_CHUNK, MAX_FILE_ERROR_DETAIL,
};
pub use plane::*;
pub use plane_io::{DecodedPlaneEvent, PlaneEvent, PlaneIo};
pub use plane_message::{PlaneMessage, PlaneMessageError};
pub use quality::QualityMode;
pub use session::{Role, SessionState};
pub use settings::{QualitySettings, VideoPriority};
pub use tickets::{TicketError, TicketStore};
pub use transfer::{
    validate_file_accept, validate_file_offer, ClipRecvBuffer, ClipRecvWindow, ClipSendCursor,
    ClipSendWindow, ClipWindowConfig, FileBitmap, FileRecvBuffer, FileRecvWindow, FileSendCursor,
    FileSendWindow, FileSparseRecvWindow, FileSparseSendWindow, FileWindowConfig, TransferError,
    DEFAULT_CLIP_BLOCK, DEFAULT_CLIP_CREDIT, DEFAULT_FILE_BLOCK, DEFAULT_FILE_CREDIT,
    MAX_CLIP_BYTES, MAX_FILE_BITMAP_BYTES, MAX_FILE_BLOCK, MAX_FILE_BLOCKS, MAX_FILE_BYTES,
    MIN_FILE_BLOCK,
};
pub use transport::Connection;

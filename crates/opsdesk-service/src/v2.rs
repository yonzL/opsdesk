//! v2 兼容握手/控制适配器。
//!
//! v2 的帧、输入、文件平面不在本适配器范围内；这里只把 v2 客户端“连上来”
//! 的握手与 Ping/Pong 固定成可测试契约，避免把 T12 写成一句空话。

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::ServiceConfig;
use opsdesk_proto::channel::{read_control, write_control};
use opsdesk_proto::{Connection, Verifier};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct V2Hello {
    #[serde(default = "one")]
    pub proto_version: u32,
    #[serde(default)]
    pub channel: u8,
    pub public_b64: String,
    pub actor_host: String,
    #[serde(default)]
    pub caps: u64,
}

fn one() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct V2Challenge {
    pub nonce: Vec<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct V2Auth {
    pub sig_b64: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct V2Session {
    pub session_id: u64,
    pub token: Vec<u8>,
    pub caps: u64,
}

#[derive(Debug)]
pub enum V2Error {
    Io(std::io::Error),
    Json(serde_json::Error),
    Protocol(String),
    Auth,
    Base64(base64::DecodeError),
}

impl std::fmt::Display for V2Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "io: {e}"),
            Self::Json(e) => write!(f, "json: {e}"),
            Self::Protocol(s) => write!(f, "protocol: {s}"),
            Self::Auth => write!(f, "v2 auth failed"),
            Self::Base64(e) => write!(f, "base64: {e}"),
        }
    }
}

impl std::error::Error for V2Error {}

impl From<std::io::Error> for V2Error {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<serde_json::Error> for V2Error {
    fn from(e: serde_json::Error) -> Self {
        Self::Json(e)
    }
}

impl From<base64::DecodeError> for V2Error {
    fn from(e: base64::DecodeError) -> Self {
        Self::Base64(e)
    }
}

fn hex4(bytes: &[u8]) -> String {
    bytes.iter().take(4).map(|b| format!("{b:02x}")).collect()
}

/// 读取 v2 Hello → Challenge → Auth，回 v2 `Welcome::Ok`。
///
/// 只接受 control channel（0）与 `proto_version >= 2`；v1 不在此适配器承诺内。
pub fn v2_accept<C: Connection>(
    conn: &mut C,
    cfg: &ServiceConfig,
    verifier: &dyn Verifier,
) -> Result<V2Session, V2Error> {
    let value: Value = read_control(conn)?;
    let hello: V2Hello = serde_json::from_value(value)?;
    if hello.channel != 0 {
        return Err(V2Error::Protocol(format!(
            "v2 Hello channel must be 0, got {}",
            hello.channel
        )));
    }
    if hello.proto_version < 2 {
        return Err(V2Error::Protocol(format!(
            "v2 adapter requires proto_version >= 2, got {}",
            hello.proto_version
        )));
    }

    let challenge = V2Challenge {
        nonce: cfg.handshake.nonce.clone(),
    };
    write_control(conn, &challenge)?;

    let value: Value = read_control(conn)?;
    let auth: V2Auth = serde_json::from_value(value)?;
    let signature = base64::engine::general_purpose::STANDARD.decode(auth.sig_b64.as_bytes())?;
    if !verifier.verify(&challenge.nonce, &signature) {
        return Err(V2Error::Auth);
    }

    let caps = hello.caps & cfg.handshake.caps;
    let ok = json!({
        "Ok": {
            "control": true,
            "proto_version": 2,
            "caps": caps,
            "host_fp_short": hex4(&cfg.handshake.host_fp),
            "session_id": cfg.handshake.session_id,
            "token": cfg.handshake.token,
            "token_ttl_s": 60,
        }
    });
    write_control(conn, &ok)?;

    Ok(V2Session {
        session_id: cfg.handshake.session_id,
        token: cfg.handshake.token.clone(),
        caps,
    })
}

/// v2 `Ping{seq}` → `Pong{seq}`，验证握手后的 control 可继续工作。
pub fn v2_ping<C: Connection>(conn: &mut C, seq: u32) -> Result<u32, V2Error> {
    let value: Value = read_control(conn)?;
    let got = value
        .get("Ping")
        .and_then(Value::as_object)
        .and_then(|p| p.get("seq"))
        .and_then(Value::as_u64)
        .ok_or_else(|| V2Error::Protocol("expected v2 Ping".into()))?;
    if got != seq as u64 {
        return Err(V2Error::Protocol(format!(
            "expected Ping seq {seq}, got {got}"
        )));
    }
    write_control(conn, &json!({"Pong": {"seq": seq}}))?;
    Ok(seq)
}

#[cfg(test)]
mod tests {
    use super::*;
    use opsdesk_proto::channel::{read_control, write_control};
    use opsdesk_proto::memory;
    use opsdesk_proto::{bit_depth, chroma, Codec, CodecCap, CodecConfig, ServerConfig};
    use serde_json::json;

    struct FakeVerifier;
    impl Verifier for FakeVerifier {
        fn verify(&self, transcript: &[u8], signature: &[u8]) -> bool {
            transcript == [7u8; 32] && signature == [0xAB; 64]
        }
    }

    fn cfg() -> ServiceConfig {
        ServiceConfig {
            handshake: ServerConfig {
                version_min: 400,
                version_max: 400,
                host_fp: vec![9; 32],
                nonce: vec![7; 32],
                caps: 0x3,
                session_id: 42,
                token: vec![3; 32],
                resume_ticket: None,
            },
            host_caps: vec![CodecCap::new(Codec::H264)],
            codec_configs: vec![CodecConfig {
                display: 0,
                codec: Codec::H264.id(),
                profile: 2,
                level: 51,
                chroma: chroma::I420,
                bit_depth: bit_depth::EIGHT,
                extradata: vec![],
            }],
            frame_id: 1,
            frame_payload: vec![],
        }
    }

    #[test]
    fn v2_client_handshakes_and_pings_v4_service() {
        let (mut client, mut server) = memory::pair();
        let server_thread = std::thread::spawn(move || {
            let session = v2_accept(&mut server, &cfg(), &FakeVerifier).unwrap();
            assert_eq!(session.session_id, 42);
            assert_eq!(session.caps, 0x3);
            v2_ping(&mut server, 7).unwrap();
        });

        let hello = json!({
            "proto_version": 2,
            "channel": 0,
            "public_b64": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
            "actor_host": "v2-test",
            "caps": 0x3
        });
        write_control(&mut client, &hello).unwrap();
        let challenge: Value = read_control(&mut client).unwrap();
        assert_eq!(challenge["nonce"], json!(vec![7u8; 32]));

        let sig = base64::engine::general_purpose::STANDARD.encode([0xAB; 64]);
        write_control(&mut client, &json!({"sig_b64": sig})).unwrap();
        let welcome: Value = read_control(&mut client).unwrap();
        assert_eq!(welcome["Ok"]["proto_version"], 2);
        assert_eq!(welcome["Ok"]["session_id"], 42);
        assert_eq!(welcome["Ok"]["caps"], 0x3);
        assert_eq!(welcome["Ok"]["token_ttl_s"], 60);

        write_control(&mut client, &json!({"Ping": {"seq": 7}})).unwrap();
        let pong: Value = read_control(&mut client).unwrap();
        assert_eq!(pong["Pong"]["seq"], 7);
        server_thread.join().unwrap();
    }
}

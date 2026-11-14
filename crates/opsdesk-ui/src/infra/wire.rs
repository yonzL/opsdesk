//! 线格式：长度前缀 + JSON 消息。
//!
//! 为什么用 JSON 而不是二进制：这套协议第一版要**看得见、好排查**——
//! 现场抓个包就能读懂，字段加一个也不担心兼容性。性能不是瓶颈
//! （单台链路 0.5–0.8 MB/s，文件块另有分片长度）。
//!
//! 帧格式：`u32 长度（大端） + JSON 字节`。单帧上限 4 MiB，防对端灌大包。

use std::io::{Read, Write};

use serde::{Deserialize, Serialize};

/// 单帧上限：4 MiB（文件块按 256 KiB 分片，留足余量）。
pub const MAX_FRAME: u32 = 4 * 1024 * 1024;

/// 握手第一步：客户端出示**公钥**（不是指纹——指纹由服务端自己算）。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Hello {
    /// 公钥（base64，32 字节）
    pub public_b64: String,
    /// 客户端机器名（审计用）
    pub actor_host: String,
}

/// 握手第二步：服务端发挑战。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Challenge {
    pub nonce: Vec<u8>,
}

/// 握手第三步：客户端对挑战签名。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Auth {
    /// 签名（base64，64 字节）
    pub sig_b64: String,
}

/// 服务端对握手的答复。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum Welcome {
    /// 认证通过；`control=false` 表示这把公钥绑定的是监视角色
    Ok { control: bool },
    /// 认证失败（不认识的公钥）
    UnknownKey,
    /// 目标指纹不符等
    Rejected { reason: String },
}

/// 客户端 → 服务端 的请求。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum Request {
    /// 开始上传一个文件（落盘目录由服务端决定）
    PutStart { name: String, size: u64 },
    /// 上传数据块（`offset` 用于断点续传校验）
    PutChunk { offset: u64, data: Vec<u8> },
    /// 结束并校验
    PutEnd { sha256: String },
    /// 列目录（S5 真链路用）
    List { dir: String },
    /// 探测服务是否在线（探活）
    Ping,
}

/// 服务端 → 客户端 的回应。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum Response {
    /// 通用成功
    Ok,
    /// 操作被拒（权限或状态不允许）
    Denied { reason: String },
    /// 出错
    Error { reason: String },
    /// 上传阶段答复：服务端计算出的已收字节（断点续传从这里继续）
    Accepted { received: u64 },
    /// 校验结果
    Verified { sha256_match: bool },
    /// 目录列表 `(名字, 是否目录, 大小)`
    Listing(Vec<(String, bool, u64)>),
    /// 探活
    Pong,
}

/// 写一帧。
pub fn write_frame<W: Write, T: Serialize>(w: &mut W, msg: &T) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(msg)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    if bytes.len() as u64 > MAX_FRAME as u64 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "帧超过上限",
        ));
    }
    w.write_all(&(bytes.len() as u32).to_be_bytes())?;
    w.write_all(&bytes)?;
    w.flush()
}

/// 读一帧。
pub fn read_frame<R: Read, T: for<'de> Deserialize<'de>>(r: &mut R) -> std::io::Result<T> {
    let mut len_buf = [0u8; 4];
    r.read_exact(&mut len_buf)?;
    let len = u32::from_be_bytes(len_buf);
    if len == 0 || len > MAX_FRAME {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "帧长度非法",
        ));
    }
    let mut buf = vec![0u8; len as usize];
    r.read_exact(&mut buf)?;
    serde_json::from_slice(&buf)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_roundtrip_json() {
        let mut buf = Vec::new();
        write_frame(&mut buf, &Hello {
            public_b64: "AAAA".into(),
            actor_host: "OPS-PC".into(),
        })
        .unwrap();
        let mut rd = buf.as_slice();
        let back: Hello = read_frame(&mut rd).unwrap();
        assert_eq!(back.public_b64, "AAAA");
        assert_eq!(back.actor_host, "OPS-PC");
    }

    #[test]
    fn oversized_frame_is_rejected_on_write() {
        let big = Request::PutChunk {
            offset: 0,
            data: vec![0u8; (MAX_FRAME as usize) + 1],
        };
        let mut buf = Vec::new();
        assert!(write_frame(&mut buf, &big).is_err(), "超上限应拒写");
    }

    #[test]
    fn zero_length_frame_is_rejected_on_read() {
        let mut rd: &[u8] = &[0, 0, 0, 0];
        let r: std::io::Result<Request> = read_frame(&mut rd);
        assert!(r.is_err());
    }

    #[test]
    fn truncated_frame_is_rejected() {
        let mut buf = Vec::new();
        write_frame(&mut buf, &Request::Ping).unwrap();
        buf.truncate(buf.len() - 1);
        let mut rd = buf.as_slice();
        let r: std::io::Result<Request> = read_frame(&mut rd);
        assert!(r.is_err(), "半包必须报错，不能当成功");
    }
}

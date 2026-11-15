//! 线格式：长度前缀 + JSON 消息。
//!
//! 为什么用 JSON 而不是二进制：这套协议第一版要**看得见、好排查**——
//! 现场抓个包就能读懂，字段加一个也不担心兼容性。性能不是瓶颈
//! （单台链路 0.5–0.8 MB/s，文件块另有分片长度）。
//!
//! 帧格式：`u32 长度（大端） + JSON 字节`。单帧上限 32 MiB（见 `MAX_FRAME`），防对端灌大包。

use std::io::{Read, Write};

use serde::{Deserialize, Serialize};

/// 单帧上限：32 MiB。文件块按 64 KiB 分片；放宽到 32 MiB 是因为整屏 JPEG 帧\n/// （2560×1600 q70 约 300 KB，但 4K 或高画质会更大）走的是裸帧通道。
pub const MAX_FRAME: u32 = 32 * 1024 * 1024;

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

/// 一条注入事件。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum InputEvent {
    /// 鼠标移动（屏幕绝对坐标，0–65535 归一化由服务端换算）
    MouseMove { x: i32, y: i32 },
    /// 鼠标按键
    MouseButton { button: u8, down: bool, x: i32, y: i32 },
    /// 滚轮（正数向上）
    Wheel { delta: i32, x: i32, y: i32 },
    /// 键盘（Windows 虚拟键码）
    Key { vk: u16, down: bool },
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
    /// 请求一帧画面（S4）。`monitor`: 0 = 所有屏拼接，n>=1 = 第 n 台显示器
    Frame { monitor: u8 },
    /// 注入键鼠事件（仅控制角色；监视角色会被服务端拒绝）
    Input { ev: InputEvent },
    /// 注入键鼠事件但**不等回应**（高频事件不该同步确认；
    /// 服务端处理完直接继续读下一条，客户端写完立即返回）
    InputFire { ev: InputEvent },
    /// 设置被控端剪贴板文本（仅控制角色）
    SetClipboard { text: String },
    /// 读取被控端剪贴板（两种角色都可，属"看"）
    GetClipboard,
    /// 发送 Ctrl+Alt+Del（仅控制角色）
    SendCad,
    /// 让被控端抓一张图存到自己的 inbox（两种角色都可）
    Screenshot,
    /// 删除远端文件（仅控制角色）
    Delete { name: String },
    /// 重命名远端文件（仅控制角色）
    Rename { from: String, to: String },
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
    /// 剪贴板文本
    Clipboard { text: String },
    /// 已保存到某路径（截图用）
    Saved { path: String },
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

/// 写一帧**图像负载**（不走 JSON：像素数据转 JSON 会膨胀成十几 MB 文本）。
///
/// 格式：`u32 宽 | u32 高 | u32 字节数 | JPEG 数据`
/// （早期版本传原始 BGRA，2560×1600 一帧 16 MB、9.9 fps 要 154 MB/s；
/// JPEG q=70 后同样画面约 200–500 KB，降两个数量级）
pub fn write_frame_pixels<W: Write>(
    w: &mut W,
    width: u32,
    height: u32,
    bgra: &[u8],
) -> std::io::Result<()> {
    w.write_all(&width.to_be_bytes())?;
    w.write_all(&height.to_be_bytes())?;
    w.write_all(&(bgra.len() as u32).to_be_bytes())?;
    w.write_all(bgra)?;
    w.flush()
}

/// 读一帧裸像素。
pub fn read_frame_pixels<R: Read>(r: &mut R) -> std::io::Result<(u32, u32, Vec<u8>)> {
    let mut head = [0u8; 12];
    r.read_exact(&mut head)?;
    let width = u32::from_be_bytes(head[0..4].try_into().unwrap());
    let height = u32::from_be_bytes(head[4..8].try_into().unwrap());
    let len = u32::from_be_bytes(head[8..12].try_into().unwrap());
    // 宽=0 是约定的"错误帧"：负载是 UTF-8 错误文本（抓屏失败时用）
    if width == 0 && height == 0 && len > 0 && len <= MAX_FRAME {
        let mut msg = vec![0u8; len as usize];
        r.read_exact(&mut msg)?;
        return Ok((0, 0, msg));
    }
    // 只做上界与基本校验：JPEG 是变长的，不能再按 w*h*4 比对
    if len == 0 || len > MAX_FRAME || width == 0 || height == 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("帧负载尺寸非法：{width}x{height} 但 {len} 字节"),
        ));
    }
    let mut bgra = vec![0u8; len as usize];
    r.read_exact(&mut bgra)?;
    Ok((width, height, bgra))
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
    fn raw_pixels_roundtrip() {
        let pixels = vec![9u8; 4 * 3 * 4];
        let mut buf = Vec::new();
        write_frame_pixels(&mut buf, 4, 3, &pixels).unwrap();
        let mut rd = buf.as_slice();
        let (w, h, back) = read_frame_pixels(&mut rd).unwrap();
        assert_eq!((w, h), (4, 3));
        assert_eq!(back, pixels);
    }

    #[test]
    fn error_frame_carries_message() {
        let mut buf = Vec::new();
        write_frame_pixels(&mut buf, 0, 0, "没有第 3 台显示器".as_bytes()).unwrap();
        let mut rd = buf.as_slice();
        let (w, h, msg) = read_frame_pixels(&mut rd).unwrap();
        assert_eq!((w, h), (0, 0), "宽高都是 0 表示错误帧");
        assert_eq!(String::from_utf8_lossy(&msg), "没有第 3 台显示器");
    }

    #[test]
    fn raw_pixels_reject_inconsistent_length() {
        let mut buf = Vec::new();
        buf.extend_from_slice(&4u32.to_be_bytes());
        buf.extend_from_slice(&3u32.to_be_bytes());
        buf.extend_from_slice(&999u32.to_be_bytes()); // 长度与宽高不符
        let mut rd = buf.as_slice();
        assert!(read_frame_pixels(&mut rd).is_err());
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

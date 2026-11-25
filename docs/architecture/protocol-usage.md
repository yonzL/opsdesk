---
status: draft
scope: aerlyn-wire
basis: 0.5.0 代码线（工作树；tag 0.5.0 = 2a8c38f）
audience: transport implementer / host/client implementer / second implementation
---

# Aerlyn Wire 使用说明

本文只讲**怎么用 `aerlyn-wire`**。它回答“实现一个 transport、完成握手、发控制消息、发视频/文件/剪贴板/音频”需要哪些类型、按什么顺序调用、哪些错误必须自己处理。

需求与证据见 [`docs/65-aerlyn-wire-requirements-from-code.md`](../archive/65-aerlyn-wire-requirements-from-code.md)；分层见 [`docs/63-aerlyn-wire-layering.md`](protocol-layering.md)。

> `aerlyn-wire` 是 L0/L1 协议引擎：不持有 socket、不启动线程、不依赖编码器/OS、不实现 QUIC/TCP/TLS。
> 真实传输、异步泵、`PlaneIo` 和 `Transport` 在 `opsdesk-net`；HostSession/ClientSession 在 `opsdesk-service`/`opsdesk-client-core`。

## 1. 最小接入顺序

一个 host/client 至少要走完这五步：

1. 实现 `MessageIo`，或使用 `opsdesk-net` 的 `Transport` 适配器；
2. 用 `client_handshake` / `server_handshake` 获得 `Session`；
3. 用 `write_control_msg` / `read_control_msg` 或 `SessionMachine` 处理控制面；
4. 视频走 `select_codec` → `MediaHeader` → `fragment_video`（可靠流）或 `fragment_video_datagram`（DATAGRAM）；
5. 文件/剪贴板/音频用对应窗口与 `payload` 类型，按 `FileOffer.credit`、`FileAck.credit`、`ClipAck.credit` 推进。

## 2. 实现 MessageIo

`MessageIo` 是唯一传输契约：

```rust
use std::io;
use std::time::Duration;
use aerlyn_wire::MessageIo;

struct MyIo { /* socket / quinn::RecvStream / test buffer */ }

impl MessageIo for MyIo {
    fn recv(&mut self) -> io::Result<Option<Vec<u8>>> {
        // 返回一条完整消息；对端正常关闭返回 Ok(None)
        // 半条消息必须返回 UnexpectedEof，不能截断
        todo!()
    }

    fn recv_timeout(&mut self, timeout: Duration) -> io::Result<Option<Vec<u8>>> {
        // 超时返回 WouldBlock；正常关闭返回 Ok(None)
        // 默认实现返回 Unsupported，传输实现应覆盖
        let _ = timeout;
        Err(io::Error::new(io::ErrorKind::Unsupported, "no timeout"))
    }

    fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        // 一次调用只提交一条完整消息；底层自行加长度前缀/分帧
        todo!()
    }

    fn flush(&mut self) -> io::Result<()> {
        // 等待此前的 send 真正写出；默认 Ok
        Ok(())
    }

    fn close(&mut self) -> io::Result<()> {
        todo!()
    }
}
```

硬约束：

- `send` 一次只提交一条消息，`recv` 一次只返回一条消息；
- 字节流实现必须自己做长度前缀/`read_exact`，调用方不得二次分帧；
- 半条消息必须 `UnexpectedEof`；
- `recv_timeout` 超时 `WouldBlock`，关闭 `Ok(None)`；
- 不要在这个层做业务重试/解压/解码。

测试或参考实现可直接用 `aerlyn_wire::memory::pair()` 得到一对 `MemoryConnection`；需要验证随机分帧/合帧时用 `ChoppyConnection`（测试模块提供 `choppy_pair`）。

## 3. 握手

### 3.1 客户端

```rust
use aerlyn_wire::{
    client_handshake, ClientConfig, HandshakeError, Signer,
};

struct MySigner;
impl Signer for MySigner {
    fn sign(&self, transcript: &[u8]) -> Vec<u8> {
        // ed25519 / 其他签名；协议只要求返回签名字节
        todo!()
    }
}

fn connect(io: &mut MyIo, signer: &dyn Signer) -> Result<(), HandshakeError> {
    let cfg = ClientConfig {
        version: 400,
        public_key: vec![0u8; 32],
        caps: 0,
        caps_required: 0,
        codec_caps: vec![],
        actor_host: "client".into(),
        expected_host_fp: None, // Some(32B) 时强制 pin host_fp
    };

    let session = client_handshake(io, &cfg, signer)?;
    assert_eq!(session.version, 400);
    Ok(())
}
```

### 3.2 服务端

```rust
use aerlyn_wire::{server_handshake, ServerConfig, Verifier, Verifier as _};

struct MyVerifier;
impl Verifier for MyVerifier {
    fn verify(&self, transcript: &[u8], signature: &[u8]) -> bool {
        todo!()
    }
}

fn accept(io: &mut MyIo, verifier: &dyn Verifier) -> Result<(), aerlyn_wire::HandshakeError> {
    let cfg = ServerConfig {
        version: 400,
        host_fp: vec![1u8; 32],
        nonce: vec![2u8; 32],
        caps: 0,
        session_id: 42,
        token: vec![3u8; 32],
        resume_ticket: None,
    };
    let session = server_handshake(io, &cfg, verifier)?;
    let _ = session.token;
    Ok(())
}
```

握手顺序是 `Hello → (Challenge + Welcome) → Auth`；服务端在 Auth 通过前不得处理业务消息。`nonce`/`host_fp` 必须 32 B；`caps_required` 必须是 host `caps` 的子集。签名转录固定为：

```text
nonce(32) ‖ u16be alpn_major ‖ u16be version ‖ host_fp(32)
          ‖ u64be caps ‖ u64be caps_required
          ‖ sha256(caps_ext) ‖ public_key
```

`caps_ext`/`Welcome.extensions` 是 TLV；协议库写入 `wire_version=1`、`caps=2`。不要自己拼 JSON 扩展。

### 3.3 恢复

- 服务端签发 `ResumeTicket`（`TicketStore::issue`）；
- 客户端在 TLS 后首条消息发 `Resume`；
- 服务端 `server_resume_with_validator`/`TicketStore::redeem` 原子换票；
- 失败回 `ResumeResult{ok:false}`，调用方改走完整 `Hello`；
- 旧票重放必须失败；失败不能消耗旧票。

## 4. 控制面

### 4.1 收发单条消息

```rust
use aerlyn_wire::{channel, ControlMessage, Ping};

fn ping(io: &mut MyIo) -> std::io::Result<()> {
    channel::write_control_msg(io, &ControlMessage::Ping(Ping { seq: 1, ts_ms: 1_000 }))?;
    match channel::read_control_msg(io)? {
        ControlMessage::Pong(p) => { let _ = (p.seq, p.rtt_ms); }
        other => { let _ = other; }
    }
    Ok(())
}
```

`ControlMessage` 有 53 个已结构化类型。未知 `type` 会保留为 `ControlMessage::Unknown { type_name, raw }`，`to_json` 原样回写；不要因为未知类型断开连接。

### 4.2 常驻会话

需要方向/状态校验时用 `SessionMachine`，不要自己写 match 表：

```rust
use aerlyn_wire::{Role, SessionMachine, Side};

let mut machine = SessionMachine::new(Side::Host, Role::Control);
let replies = machine.handle(&msg)?;
for reply in replies {
    channel::write_control_msg(io, &reply)?;
}
```

`handle` 会拒绝错误方向、重复文件任务、错误 Clip `seq`、非法 ChannelHello；`Unknown` 静默忽略；`Ping` 自动回 `Pong`。业务层仍需处理 `ErrorReply`/`OkReply`/超时。

### 4.3 多平面读取

`channel::read_incoming` 返回：

```rust
pub enum Incoming {
    Control(ControlMessage),
    Frame(Frame),
}
```

`Frame` 已去掉 9 B 帧头；`channel`/`type_id`/`flags`/`payload` 可用。媒体帧的 `payload` 里通常还有 36 B `MediaHeader`。

## 5. 视频

### 5.1 编码协商

```rust
use aerlyn_wire::{select_codec, Codec, CodecCap, VideoConstraints};

let client_caps = vec![CodecCap::new(Codec::H264), CodecCap::new(Codec::Av1)];
let host_caps   = vec![CodecCap::new(Codec::H264), CodecCap::new(Codec::Av1)];
let constraints = VideoConstraints::default();

let selected = select_codec(&[Codec::Av1, Codec::H264], &client_caps, &host_caps, &constraints)?;
println!("{:?} {}x{}@{} kbps", selected.codec, constraints.max_w, constraints.max_h,
         selected.max_kbps);
```

规则：

- 编码 id：H264=0、H265=1、VP8=2、VP9=3、AV1=4、RAW=5；
- 客户端顺序优先；空列表用 `AV1 > H265 > VP9 > H264 > VP8 > RAW`；
- 五种性能编码都不满足时，双方有 RAW 才回 RAW；
- profile 取交集最高位，chroma 优先 I420→I444→I422→BGRA，位深 8→10→12；
- 结果只包含 `codec/profile_bit/chroma/bit_depth/hw/max_fps/max_kbps`，不包含 SPS/PPS。

### 5.2 可靠流：切片与重组

```rust
use aerlyn_wire::{fragment_video, MediaHeader, CH_VIDEO, channel, plane::type_id};

let mut header = MediaHeader::new(selected.codec, frame_id, pts_us);
header.set_key(true);

for (h, part) in fragment_video(&header, &access_unit)? {
    let mut body = h.encode()?;
    body.extend_from_slice(&part);
    channel::write_frame(io, CH_VIDEO, type_id::video::VIDEO_FRAME, 0, &body)?;
}
```

接收：

```rust
use aerlyn_wire::{MediaHeader, VideoReassembler};

let mut reassembler = VideoReassembler::new();
match channel::read_frame(io)? {
    frame if frame.channel == CH_VIDEO && frame.type_id == type_id::video::VIDEO_FRAME => {
        let h = MediaHeader::decode(&frame.payload[..36])?;
        let body = &frame.payload[36..];
        if let Some(done) = reassembler.push(&h, body)? {
            // done.header / done.payload
        }
    }
    _ => {}
}
```

一帧最大 16 MiB、最多 64 片、每片 256 KiB；重组器可同时跟踪 8 帧，允许跨帧乱序，重复片幂等。缺片 20 ms 未补齐时用 `SliceRecovery` 发 `SliceNack`；`SliceNack` 是 12 B + 0–16 个 8 B 扩展字（≤132 B），旧 12 B 仍兼容。

### 5.3 DATAGRAM 与 FEC

DATAGRAM 是**显式 API**，不会自动替代可靠流。1100 B MTU、20 B 头、1080 B 载荷、最多 1024 片：

```rust
use aerlyn_wire::video_datagram::{fragment_video, VideoDatagramReassembler};
use aerlyn_wire::Codec;

let datagrams = fragment_video(frame_id, pts_us, true, Codec::H264, &access_unit)?;
for d in datagrams {
    let mut buf = d.header.encode().to_vec();
    buf.extend_from_slice(&d.payload);
    // transport.send_datagram(buf)
}

let mut reassembler = VideoDatagramReassembler::new();
// reassembler.push(VideoDatagram::decode(buf)?)?
```

需要每组 16 片恢复 1 个丢片时用 `fragment_video_fec(..., 16)`；parity 头 `flags=KEY|PARITY`，`reserved=group_size`。FEC 只保护完整 group，尾组不生成 parity。

## 6. 文件

### 6.1 窗口与 offer

`FileOffer.credit` 是窗口契约；接收端**必须**用 `offer.credit` 建 `FileRecvWindow`，并在 `FileAck.credit` 继续广告同一个值。否则自适应窗口会在首 ACK 后被固定 8 覆盖。

```rust
use aerlyn_wire::{FileWindowConfig, FileSendCursor, FileRecvBuffer};

let config = FileWindowConfig::adaptive(size, rtt_ms, available_kbps)?;
let mut send = FileSendCursor::with_config(&data, config)?;
let mut recv = FileRecvBuffer::new(config);

while let Some(chunk) = send.next_chunk() {
    let bytes = chunk.encode()?;
    // write_frame(io, CH_FILE, type_id::file::FILE_CHUNK, 0, &bytes)
    // 等接收端 FileAck；收到后 send.on_ack(ack)?
}
```

`FileSendCursor` 只是“内存源 + 窗口”的参考实现；真实文件读取、zstd、SHA-256 在 `opsdesk-service` 的 `file_stream.rs`。协议库只保证线格式/长度/窗口。

### 6.2 关键限制

| 项 | 值 |
|---|---|
| 文件大小 | ≤8 GiB |
| 块数 | ≤8192 |
| 块大小 | 64 KiB–4 MiB（4 KiB 对齐） |
| credit | ≥1；默认 8；自适应按 BDP |
| zstd 块 | 12 B 头 + 压缩体；压缩体/未压缩均 ≤4 MiB |
| 结束 | `FileEnd.sha256` 32 B |

## 7. 剪贴板

```rust
use aerlyn_wire::{ClipSendCursor, clip_format};

let mut send = ClipSendCursor::new(seq, clip_format::TEXT, text.as_bytes())?;
while let Some(chunk) = send.next_chunk() {
    let bytes = chunk.encode()?;
    // write_frame(io, CH_CLIPBOARD, type_id::clipboard::CLIP_DATA, 0, &bytes)
}
```

格式固定 `0 TEXT / 1 RTF / 2 HTML / 3 PNG / 4 DIB`；单项 1 B–16 MiB、聚合 ≤64 MiB；未知格式拒绝。`ClipOffer::validate()` 做聚合检查。

## 8. 音频

```rust
use aerlyn_wire::{AudioPacket, JitterBuffer};

let mut jitter = JitterBuffer::new(50);
jitter.push(AudioPacket { seq: 1, pts_us: 0, data: vec![0; 320] }, now_us);
if let Some(pkt) = jitter.pop(now_us) {
    // decode Opus / play
}
```

- 48 kHz、10 ms 帧、2 ch；
- target 20–200 ms，默认 `50 + 2×jitter`，空闲 >5 s 重锚；
- 持续漂移用 `clock_skew_ppm` 估计并从 playout delay 扣除；
- RED 用 `AudioRed::{new,encode,decode}`，最多 3 包/64 KiB。

## 9. 错误、超时与安全

协议库不提供统一 `Error`；按层处理：

| 类型 | 来源 | 处理 |
|---|---|---|
| `HandshakeError` | 握手/恢复 | 版本/签名/指纹/TTL；失败断开或回退 Hello |
| `MessageError` | JSON 控制 | 坏消息断开；`Unknown` 保留 |
| `FragmentError` | 视频分片 | 坏片丢弃；缺片走 `SliceNack`/KEY |
| `PayloadError` | 变长载荷 | 长度/格式错误；不要预分配 |
| `TransferError` | 文件/剪贴板 | 空洞/越界/credit 错误；按任务失败 |
| `SelectError` | 编码协商 | `NoCommonCodec`；检查 RAW/caps |
| `MachineError` | 状态机 | 方向/状态/任务重复；协议错误 |

超时策略见 `timeouts.rs`：连接 3 s、TLS 3 s、Hello/Challenge 2 s、Auth/Welcome 3 s、ChannelHello 1 s、控制请求 5 s、token TTL 60 s。

安全边界：

- 未鉴权握手单条 control ≤128 KiB，必须在 JSON 解析前拒绝；
- `nonce`/`host_fp` 必须 32 B；
- 恢复票一次性、TTL 300 s；
- 未知 control 保留但不能无限累计；未知帧连续 1024 条由上层断开；
- 协议库不做 TLS 证书校验；`MessageIo` 实现必须保证消息边界和连接关闭语义。

## 10. 兼容与限制

- 当前 `aerlyn-wire` 0.5.0，wire `proto_version=400`；0.5.0 tag = `2a8c38f`；
- 0.5.0 线**不做版本协商**；2.0.0 才设计协商；
- 一个 `MessageIo` 只承载一条协议连接；多连接由上层管理；
- `aerlyn-wire` 不提供文件系统/编码器/剪贴板/音频设备/UI/重连循环；
- `PlaneIo` 与异步视频泵不在本 crate；它们属于 `opsdesk-net` 的 `Transport`；
- 1.0.0 已于 2026-11-21 冻结（tag `v1.0.0`）；此后的线格式改动必须先改 `docs/45` 并提升到 2.0.0。

## 11. 最小验收清单

- [ ] `cargo test -p aerlyn-wire --offline` 通过；
- [ ] 自定义 `MessageIo` 通过 `MemoryConnection`/`ChoppyConnection` 的边界测试；
- [ ] 握手成功、版本不等/坏签名/指纹不等失败；
- [ ] `ControlMessage` 未知 type 往返不丢；
- [ ] 可靠视频 64 片重组 + 20 ms `SliceRecovery`；
- [ ] DATAGRAM 1024 片重组 + FEC 每组恢复 1 片；
- [ ] 文件 `FileOffer.credit` 在 ACK 后不被覆盖；
- [ ] 剪贴板聚合 >64 MiB 被拒绝；
- [ ] `tools/check_layering.sh` 为 `LAYERING_OK`。

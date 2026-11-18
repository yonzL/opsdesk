---
type: protocol-comparison
status: draft
date: 2026-11-16
targets:
  - docs/41-protocol-spec-v3.md     # opsdesk V3（draft）
  - RustDesk 1.5.1                  # D:\dev_ai\_upstream\rustdesk
related:
  - docs/40-protocol-review-v2.md
  - docs/lessons/media-and-qos.md
---

# V3 vs RustDesk 1.5.1：帧率控制与协议分层

> **后续**：V3 已改为只做直连、客户端只设 `max_fps` 上限；五方完整对比（含 VNC/RDP/Airhand）见 [`44-v3-vs-rustdesk-vnc-rdp.md`](44-v3-vs-rustdesk-vnc-rdp.md)。
> 问题：V3 要求"帧数客户端可控、激活会话流畅"，RustDesk 也允许客户端设 `custom_fps`。
> 两者差在哪？本文逐条对比，证据全部是本机 RustDesk 1.5.1 源码的 `文件:行`；V3 侧指 `docs/41` 的条款。
> 只读对比，未编译、未改上游。

---

## 0. 结论

1. **RustDesk 的 `custom_fps` 只是"上限提示"，不是"客户端掌控"**：服务端 `VIDEO_QOS` 取**所有观看者 fps 上限的最小值**，再按延迟自适应下调（最低 5 fps），且开了 `video_ack_required` 时会等**所有连接**确认上一帧（最多 3 s）。一个慢观看者能把所有人拖慢。
2. **V3 也采用"客户端只给上限"模型，但把上限写成合同**：`max_fps` 是天花板，实际 fps 由 host 按能力决定（客户端不设下限）；`VideoReady.max_fps` 回执、`HostStats.actual_fps` 报实际，且按会话独立定拍——不会被后台会话或慢观看者拖累。
3. **协议分层上两边取向相反**：RustDesk 是"单流 + protobuf 多消息"，成熟、codec 广、有中继；V3 是"多平面 + 二进制帧头 + QUIC DATAGRAM"，可测、可仲裁、低延迟，但尚未实现。

**一句话**：论"激活会话的帧率可控与流畅"，V3 的设计更硬；论"今天能不能用"，RustDesk 更成熟。

---

## 1. 帧率控制：两条链路

### 1.1 RustDesk：客户端给上限，服务端取全局最小值

```
client UI "custom-fps"
  → OptionMessage.custom_fps（proto:692；client.rs:3586-3601 set_custom_fps）
  → 公网/非直连时封顶 30（client.rs:3378-3395 allow_more）
  → server user_custom_fps（connection.rs:4949-4953；video_qos.rs:417-423）
  → fps_cap() = custom_fps.unwrap_or(30)，再与 auto_adjust_fps 取小，clamp[1,120]（video_qos.rs:271-281）
  → highest_fps() = 所有用户 fps_cap 的 min（video_qos.rs:667-674）
  → adjust_fps() = 所有用户当前 fps 的 min（video_qos.rs:818-836）
  → 每帧发给各连接；若 video_ack_required，等所有连接 ack，最多 3 s（video_service.rs:1009-1021）
```

四个结构性问题：

| # | 问题 | 证据 |
|---|---|---|
| R1 | **慢观看者拖累所有人**：实际 fps 取所有用户当前 fps 的最小值，且上限也取所有用户 `fps_cap` 的最小值 | `video_qos.rs:667-674`、`:818-836` |
| R2 | **ack 屏障**：`video_ack_required` 为真时，一帧要等所有连接确认，最多 3 s | `video_service.rs:1009-1021`；`connection.rs:1080-1084`、`:3953` |
| R3 | **没有每会话/active**：客户端能设 `custom_fps`，但实际 fps 取所有用户当前值的最小值；后台慢观看者会拖累前台 | `video_qos.rs:51-55`、`:667-674`、`:818-836` |
| R4 | **非直连封顶 30 fps**：公网服务器下 `custom_fps > 30` 被截断，只有直连才放开 | `client.rs:3378-3395` |

> 公平地说：RustDesk 的 `custom_fps` 是真实存在的客户端控制（比很多远控强），只是它**不是最终裁决权**。

### 1.2 V3：客户端给上限，host 决定实际

```
client focus change
  → VideoConfig{max_fps, active, priority, max_kbps}
  → host: VideoReady{max_fps, max_kbps}（接受的上限）
  → per-session 定拍；ABR 降 bitrate → 实际 fps（下限由 host 能力决定）
  → host 降帧时发 VideoAdjusted{max_fps, actual_fps, reason}
  → FrameAck 只用于 ABR，不作为下一帧的 barrier
```

V3 的四条硬条款（`docs/41` §11.6）：

| 条款 | 语义 |
|---|---|
| 上限 | 实际 fps ≤ `max_fps`（允许 ±5% 抖动，不允许持续超出） |
| 下限 | 由 host 能力决定；客户端**不设** min，host 不承诺下限 |
| 回执 | `VideoReady.max_fps` 回写接受的上限；`HostStats.actual_fps` 报实际 |
| 激活提示 | 同一 client 只有一个 `active`；host 权重 4:1，非 active 压到 `idle_fps=10 / idle_kbps=2Mbps`，但不保证下限 |

**差异的本质**：RustDesk 的 fps 是"服务端按所有观看者的最小值算出来的一个全局值"；V3 的 fps 是"每个会话各自的 host 实际值，客户端只给上限"。前者在多人观看/多会话时必然牺牲激活会话，后者把每会话拆开。

---

## 2. 逐项对比

| 维度 | RustDesk 1.5.1 | V3（docs/41） | 判定 |
|---|---|---|---|
| 承载 | TCP / WebSocket / WebRTC data channel（`hbb/src/stream.rs:9-14`）；WebRTC 拒绝非可靠通道（`webrtc.rs:741-754`） | QUIC + DATAGRAM + TCP 降级（§4） | **V3**（低延迟/多平面） |
| 消息层 | protobuf `Message` 单流多消息（`message.proto`） | control JSON + 媒体/输入/文件二进制（§8） | 平（RustDesk 热路径更统一，V3 控制面可读） |
| 视频封装 | `VideoFrame` oneof VP9/RGB/YUV/H264/H265/VP8/AV1 + `display`；`EncodedVideoFrames` 可一帧多包（`message.proto:25-36`、`:4-10`） | 36 B 帧头 + 单帧消息 + `rect`/frag（§11.2） | **RustDesk**（时间层/多帧），V3 胜在帧号/ack/rect |
| 编码广度 | VP8/VP9/H264/H265/AV1/RGB/YUV（同上） | JPEG 基线 + H264，H265/VP9/AV1 预留（§11.1） | **RustDesk** |
| 帧率控制 | 客户端 `custom_fps` 上限 + 服务端全局 min + 自适应降（§1.1） | 客户端 `max_fps` 上限 + host 决定实际 + 每会话定拍 + active 提示（§11.6） | **V3** |
| 帧反馈 | `TestDelay` 1 s + 可选 `VideoReceived`；ack 可成屏障 | `FrameAck` 每帧 + `NetReport` + `queue_ms`；ack 只喂 ABR（§11.3/§17） | **V3** |
| 关键帧 | `RefreshVideo` / `bail!("SWITCH")` 重建编码器（`video_service.rs:760-771`） | `RequestKeyframe` 只请求 IDR + intra-refresh（§11.2） | **V3** |
| 输入 | protobuf `KeyEvent/MouseEvent` 同流、无时间戳（`message.proto:197-202`、`:298-315`） | 二进制批量 + DATAGRAM + `seq/ts` + 冗余（§12） | **V3**（丢包下时延） |
| 文件 | 同流 `FileTransfer*`，块号+确认，无 offset（`message.proto:438-500`） | 独立流 + 1 MiB 块 + credit + 块级 digest（§15） | **V3** |
| 多观看者 | fps 取所有用户最小值；ack 等所有连接（§1.1） | active 权重 4:1，非 active 限流（§11.6） | **V3** |
| 会话恢复 | 重连重新登录，复用 `ConnToken`（`client.rs:110-111`、`:3924-3948`） | `ResumeTicket` 300 s + session/conn 解耦（§9.3） | **V3** |
| 版本/能力 | 版本字符串 + `SupportedEncoding`（`message.proto:117-123`） | `proto_version` + caps u64/TLV + `caps_required`（§5/§6） | **V3** |
| 部署面 | rendezvous/relay/WebRTC 全套（`rendezvous.proto`） | carrier/relay 只留字段（§22） | **RustDesk** |
| 成熟度 | 已发布、多平台、硬件编解码 | draft，无实现 | **RustDesk** |

---

## 3. RustDesk 值得 V3 借的三件事

1. **一帧多包 / 时间层**：`EncodedVideoFrames{repeated EncodedVideoFrame}` 允许同一帧携带多层（空间/时间可分级）。V3 已在帧头预留 `layer`（§11.2），但还没定义多层协商与发送规则；借这条时不需要再改帧头，只需加 `layer_count/layer_id` 的配置语义。
2. **可选 ack**：`video_ack_required=false` 时服务端不等确认（`connection.rs:1080-1084`），适合极低 RTT、以延迟优先的场景。V3 已加入 `caps::ACK_OPTIONAL`（每 ≤4 帧一次，§11.3），还缺"按 RTT 自动切换"的策略。
3. **传输与中继生态**：RustDesk 的 rendezvous/relay/WebRTC 已经解决"跨公网怎么连"，V3 只留了 `carrier/relay_id` 字段。真要做"通用"，这层必须补，且要按 RustDesk 的教训把控制面与中继面分开（`rendezvous.proto` 是独立消息层，不污染媒体平面）。

---

## 4. V3 的代价与风险

- **没有实现**：所有"更流畅"的结论都是设计条款，T1–T15 一条没跑。
- **JPEG 基线**：CORE 档只要求 JPEG，若现场不装 H.264，帧率仍会被编码器限制（LDesk 19.5 fps@2.5K 是硬编成绩，不是 JPEG 成绩）。
- **QUIC 部署成本**：现场封 UDP 时走 TCP 降级，按 §4.2 只有 ≤15 fps；"激活会话流畅"在 TCP 模式下不成立。
- **每会话定拍的状态机**：4 会话 × 多屏 × active 切换，host 侧的调度器比 RustDesk 的"全局 fps"复杂，实现错误会直接表现为卡顿/抖动。

---

## 5. 一页结论

- **要"客户端说了算"**：V3 和 RustDesk 都是"客户端上限、服务端决定实际"模型；V3 的差别是把上限写成回执契约、每会话定拍、ack 不做全局屏障；RustDesk 是全局 min-over-users。
- **要"激活会话不被拖累"**：V3 的每会话定拍 + active 权重是结构性优势；RustDesk 的 min-over-users 和 ack 屏障在多观看者场景下必然牺牲激活会话。
- **要"今天就能跑"**：RustDesk 成熟得多；V3 应先借它的"多帧封装 / 可选 ack / 中继分层"三件事，再谈超越。

> 给 V3 的具体修订建议（已写进 §11.6 与 §24 D-V3-21/D-V3-22）：帧头预留 `layer` 字段、增加 `caps::ACK_OPTIONAL`、把 `idle_fps/idle_kbps` 作为 host policy 随 `Welcome` 下发，避免客户端猜。

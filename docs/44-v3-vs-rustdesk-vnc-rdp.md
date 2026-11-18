---
type: protocol-comparison
status: draft
date: 2026-11-16
targets:
  - docs/41-protocol-spec-v3.md      # V3（draft）
  - rustdesk 1.5.1                   # D:\dev_ai\_upstream\rustdesk
  - tightvnc 2.8.90 (RFB)            # D:\dev_ai\_upstream\tightvnc-2.8.90-gpl
  - freerdp 3.33.2 (RDP)             # D:\dev_ai\_upstream\freerdp
  - airhand 0.2.3                    # D:\dev_ai\_upstream\_airhand_x\airhand-main
related:
  - docs/40-protocol-review-v2.md
  - docs/42-v3-vs-rustdesk.md
  - docs/43-rtc-webrtc-assessment.md
---

# V3 vs RustDesk / VNC / RDP / Airhand：取各家所长

> **后续**：V4（五编码 VP8/VP9/H264/H265/AV1）已出，见 [`45-protocol-spec-v4.md`](45-protocol-spec-v4.md)。
> **前提**：V3 只考虑**直连**（客户端直连 host 的 `IP:port`，默认 QUIC + TLS 1.3），不做 relay/NAT 穿透。
> **帧率**：客户端只设 `max_fps` 上限；实际 fps 由 host 按能力决定，客户端不设下限。
> 证据全部来自本机 `_upstream` 源码/文档；每条带 `文件:行`。

---

## 0. 结论

- **V3 的定位**：QUIC 直连 + 帧级可测（`frame_id/pts/ack`）+ 每会话独立定拍 + 多平面 QoS；比 VNC/RDP 更轻，比 RustDesk 更可测，比 Airhand 更"协议化"（注册表/兼容规则/错误模型）。
- **最值得抄的是 Airhand**：累计 ack、在途字节窗口、跳过旧帧、静止精修、输入时钟基线/过期释放、光标 generation、音频 RED——这些是"跑起来才知道"的细节，V3 已并入 §11/§12/§13/§14。
- **RDP 值得抄"反馈与协商"**：RDPGFX 的 `FrameAcknowledge/QoE`、capability sets、auto-reconnect、独立 audio/clipboard 通道；V3 已有对应物，但可再借"无损回退"。
- **VNC 值得抄"编码偏好与增量语义"**：`SetEncodings` 有序偏好、`FramebufferUpdateRequest` 的 incremental 语义、cursor 伪编码、质量/压缩级；V3 已有 codec 列表/`FrameAck`/cursor 通道，但缺"无损回退""压缩级"和 VNC 那种"只请求变化区域"的语义。
- **RustDesk 值得抄"客户端上限 + codec 广度"**：`custom_fps` 上限模型与 V3 一致；VP8/VP9/H264/H265/AV1 + 多帧封装（时间层）是 V3 的缺口。

---

## 1. 五方定位

| | V3 | RustDesk 1.5.1 | VNC (RFB) | RDP (FreeRDP) | Airhand 0.2.3 |
|---|---|---|---|---|---|
| 传输 | QUIC + DATAGRAM，TCP 兜底 | TCP / WebSocket / WebRTC | 单 TCP | TCP + UDP（RDP-UDP2） | QUIC + relay/直连 |
| 加密 | TLS 1.3 + 应用层签名 | TLS/DTLS + SignedId 指纹 | 无传输加密（None/VNC auth） | TLS/NLA | TLS 1.3 + Noise/AES-GCM |
| 帧协议 | 36B 帧头 + frame_id/pts/rect/frag | protobuf `VideoFrame` + `EncodedVideoFrames` | `FB_UPDATE` 矩形 + encoding | fastpath + RDPGFX surface/cache | 24B 媒体头 + bitstream |
| fps 裁决 | 客户端 `max_fps` 上限，host 实际 | 客户端 `custom_fps` 上限，服务端全局 min | 客户端请求节奏（无 fps 字段） | 服务端主导 | 客户端 `QualitySettings.fps`，host 跳帧 |
| 反馈 | 累计 `FrameAck` + NetReport | 可选 `VideoReceived` + TestDelay | 无 ack（请求-响应） | RDPGFX ack + QoE + RTCP | 累计 ack + 每帧队列时延 |
| 适用 | 直连 LAN | 公网/中继 | 简单直连 | 企业/网关 | 公网+直连、浏览器 |

---

## 2. 逐项对比

| 维度 | V3 | RustDesk | VNC | RDP | Airhand | 判定 |
|---|---|---|---|---|---|---|
| 版本/能力 | `proto_version` + caps/TLV + `caps_required`（§5/§6） | 版本串 + `SupportedEncoding`（`message.proto:117-123`） | 3.3/3.7/3.8 + `SetEncodings` | capability sets + RDPGFX caps 版本×flags（`rdpgfx_main.c:746-788`） | 版本范围 + Features 位（`architecture.md:42-50`） | **V3/Airhand** |
| 消息演进 | JSON `type` + TLV + 未知跳过（§8） | protobuf 未知 tag 跳过 | 编码集 + 伪编码 | 动态虚拟通道 | CBOR 显式编号 + 未知跳过（`architecture.md:46`） | 平 |
| 帧标识/ack | `frame_id/pts/recv_ts`，累计 ack（§11.2/11.3） | `key/pts`，ack 可选（`message.proto:4-8`、`:80`、`:841`） | 无 | `frameId/queueDepth/totalFramesDecoded`（`rdpgfx_main.c:837-839`） | 累计 ack + 接收时间（`architecture.md:56`） | **RDP/Airhand/V3** |
| ABR 输入 | `queue_ms` + 在途字节（§11.3） | `TestDelay.last_delay/target_bitrate`（`message.proto:705-710`） | 无（靠请求节奏） | QoE ack + 网络特性探测 | 每 ack 的队列时延 + 带宽估计（`architecture.md:58`） | **Airhand/V3** |
| fps 控制 | 客户端上限，host 实际（§11.6） | 客户端上限 + 服务端 min-over-users（`video_qos.rs:667-674`） | 无 | 服务端 | 客户端 `fps` 设置（`session.rs:550/586`） | **V3/RustDesk/Airhand** |
| 编码 | JPEG/H264（H265/VP9/AV1 预留） | VP8/VP9/H264/H265/AV1/RGB/YUV（`message.proto:25-36`） | Raw/CopyRect/RRE/Hextile/Tight/ZRLE（`EncodingDefs.h:35-47`） | AVC444/AVC420/RemoteFX | AV1/HEVC/H264，硬编优先（`architecture.md:129`） | **RustDesk/Airhand** |
| 多帧/时间层 | 帧头 `layer` 预留（§11.2） | `EncodedVideoFrames` 多帧（`message.proto:10`） | 单帧矩形 | surface/cache | 单帧 | **RustDesk** |
| 光标 | 独立 ch4 + 本地合成 + generation（§13） | `CursorData/CursorPosition`（`message.proto:317-331`） | 伪编码 X/RICH_CURSOR（`EncodingDefs.h:68-70`） | Pointer Update | slot/generation + 本地光标（`architecture.md:134`） | **Airhand/V3** |
| 输入 | DATAGRAM 批量 + seq/ts + baseline/过期释放（§12） | protobuf 事件同流、无时间戳 | 单事件 | fastpath ≤15 事件/PDU（`fastpath.c:1130-1136`） | 批量 + 输入时钟 + release all（`architecture.md:56`） | **Airhand/V3** |
| 音频 | ch5 Opus，RED 前 2 包（§14） | 同连接音频帧，积压只丢音频 | 无 | RDPSND 独立通道 | QUIC datagram + RED（`architecture.md:147`） | **Airhand/RDP** |
| 剪贴板/文件 | ch7 + ch3，块级 digest（§15/§16） | Cliprdr + FileTransfer | CutText | cliprdr + 文件重定向 | bulk lane | **V3/RDP** |
| 多屏/DPI | `DisplayInfo{scale,x,y,w,h}`（§11.5） | `DisplayInfo{scale,orig,online}`（`message.proto:38-48`） | DesktopSize/Configuration（`EncodingDefs.h:73-74`） | monitor layout PDU | 控制器请求显示分辨率（`architecture.md:133`） | **RDP/V3** |
| 会话恢复 | `ResumeTicket` 300s（§9.3） | 重连重新登录 + ConnToken | 无 | auto-reconnect cookie 28B（`info.c:246-259`） | resume token（`architecture.md:20`） | **RDP/V3** |
| 多观看者 | active 提示 + 每会话定拍（§11.6） | 全局 min-over-users + ack 屏障（`video_qos.rs:818-836`；`video_service.rs:1009-1021`） | 共享/独占 | 控制台独占 | 每 viewer 独立账本，慢的跳帧（`architecture.md:64`） | **Airhand/V3** |
| 直连/中继 | 只直连（D-V3-18） | relay/rendezvous | 直连 | 直连/网关 | relay + 打洞直连 | 取舍不同 |
| 浏览器 | 非目标 | Web 客户端（WebRTC） | 无 | 无 | Web 控制台（WebCodecs） | Airhand/RustDesk |
| 成熟度 | draft | 已发布 | 老牌 | 老牌 | 0.2.3 | RustDesk/VNC/RDP |

---

## 3. 取各家所长

### 3.1 已并入 V3 的 10 项

| 来源 | 机制 | V3 落点 |
|---|---|---|
| Airhand | **累计 ack** + ack 丢失时 30ms×3 重发 | §11.3 |
| Airhand | **在途字节窗口** `bitrate × (base_rtt + 50ms)`，≤32 帧/4MiB | §11.3/§18 |
| Airhand | **跳过旧帧、只发最新**，不排队 | §11.3/§18 |
| Airhand | **静止精修**：停 200ms 后再编最多 8 次残差 | §11.3 |
| Airhand | **输入时钟基线**：`baseline = min(recv_ts − ts_us)`，逐秒最多 +1ms | §12.2 |
| Airhand | **过期输入丢弃 + release all keys** | §12.2/§12.3 |
| Airhand | **光标 slot/generation**，迟到形状不覆盖新形状 | §13 |
| Airhand | **音频 RED**：每包带前 2 包副本 | §14 |
| Airhand | **帧头带 `hdr_len`**，字段可追加 | §11.2 |
| RDP | FrameAck/QoE、caps 协商、auto-reconnect、独立 audio/clipboard 通道 | §9.3/§11.3/§14/§16 |
| VNC | 编码偏好列表、cursor 伪编码、质量档 | §11.1/§13 |
| RustDesk | 客户端 `custom_fps` 上限模型、codec 广度、TestDelay 队列时延 | §11.6/§11.3 |

### 3.2 建议 301 再借的 4 项

1. **VNC 的无损回退**：RFB 的编码集里有 `Raw/CopyRect/Tight/ZRLE`，V3 目前只有 JPEG/H264；应加 `Raw/PNG` 作为无损兜底，文字/截图场景收益大（`EncodingDefs.h:35-47`）。
2. **VNC 的质量/压缩级**：`QUALITY_LEVEL_0..9` / `COMPR_LEVEL_0..9`（`EncodingDefs.h:57-85`），V3 只有一个 `quality`，应拆成"质量 + 压缩级 + 分辨率上限"三档。
3. **RustDesk 的多帧/时间层**：`EncodedVideoFrames` 一帧多包（`message.proto:10`），V3 帧头已留 `layer`，301 定义 `layer_count/layer_id` 即可。
4. **Airhand 的版本范围**：`ClientHello` 带 min/max，取最高共同版本（`architecture.md:42-45`），比 V3 的单值 `proto_version` 更适合滚动升级。

### 3.3 明确不采纳

| 不采纳 | 理由 |
|---|---|
| RDP 的 MCS/TPKT/动态虚拟通道全套 | 为兼容旧 RDP 生态；V3 用 QUIC 流 + 8–15 保留通道即可 |
| VNC 的"请求-响应拉流" | 客户端定时器会把帧率锁死；V3 服务端推 + ack |
| RustDesk 的 relay/rendezvous | V3 只做直连（D-V3-18） |
| RustDesk 的全局 min-over-users + ack 屏障 | 会牺牲激活会话（`video_qos.rs:818-836`） |
| WebRTC/`rtc` 作为基础承载 | SCTP RTO 1s 下限（`docs/43`） |
| RDP 的每帧等所有连接 ack | 慢观看者拖累所有人；V3 的 ack 只喂 ABR |

---

## 4. 本轮 V3 修订（对应用户要求）

| # | 修订 | 位置 |
|---|---|---|
| 1 | **只做直连**：删 relay/carrier/NAT 穿透；QUIC 失败只走 TCP 兜底 | §0/§4.1/§6/§24 D-V3-18 |
| 2 | **客户端只设 `max_fps`**：删 `min_fps`/`target_fps`；实际 fps 由 host 决定 | §11.1/§11.6 |
| 3 | 删 `VideoDegraded` 的"下限承诺"，改 `VideoAdjusted` 仅通知 | §11.6/§17 |
| 4 | 累计 `FrameAck` + ack 重发 + 在途字节窗口 + 跳旧帧 | §11.3 |
| 5 | 静止精修 | §11.3 |
| 6 | 输入 baseline/过期释放 + release all | §12.2/§12.3 |
| 7 | 光标 generation | §13 |
| 8 | 音频 RED | §14 |
| 9 | 帧头 `hdr_len` + `layer` 位 | §11.2 |
| 10 | 默认 QUIC + TLS 1.3，无中继 | §4.1 |

---

## 5. 判定与风险

- **V3 现在是"直连 QUIC 的实时桌面协议"**：比 VNC/RDP 少历史包袱，比 RustDesk 更适合局域网/可测，比 Airhand 更强调注册表、兼容与错误模型。
- **最强项**：帧级可测、每会话定拍、客户端上限合同、多平面 QoS、文件块级续传。
- **最弱项**：codec 广度（无 VP9/AV1 实现）、音频/剪贴板成熟度、无损回退、浏览器（放弃）。
- **风险**：没有实现；T13–T15 未跑；Airhand 的"在途字节/ack 重发/输入基线"细节在 V3 里是条款，不是实测。
- **下一步**：先做 1080p60 硬编基线，按 T1/T13/T14 验证；再补无损 codec 与音频。

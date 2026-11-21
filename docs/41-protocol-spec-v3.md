---
id: aerlyn-wirecol-v3
type: architecture-design
title: aerlyn 协议 V3（高性能通用远程桌面协议）
status: draft                 # 待你评审；V4（五编码）设计稿见 docs/45，批准后本文转 deprecated
date: 2026-11-16
version: 3.0                  # wire 上 proto_version = 300（major*100+minor）
supersedes: docs/39-protocol-spec-v2.md
references:
  - docs/40-protocol-review-v2.md
  - docs/lessons/
  - docs/36-ui-requirements-spec.md
tags: [protocol, quic, datagram, remote-desktop, h264]
---

# aerlyn 协议 V3

> **历史文档（V3）**：现行协议规格为 1.0.0（2026-11-21 冻结），见 [`docs/45-protocol-spec-v4.md`](45-protocol-spec-v4.md)。本文 §4.1 的 QUIC 参数（idle 30 s、BBR 默认、`receive_window=VarInt::MAX`）与 §4.2 的 ALPN `aerlyn/3-tcp` 已被 docs/45 的 R1 参数（idle 90 s、keep-alive 15 s、Cubic 默认、`aerlyn/4-tcp`）取代，仅作 V3 历史参考。

> **一句话**：控制面继续用可读 JSON，**媒体 / 输入 / 文件面全部二进制**；可靠流负责"必须到"，
> QUIC DATAGRAM 负责"晚了没用"；每一帧都有 `frame_id / pts / ack`，每个 SLO 都有字段支撑。
> V3 不是 v2 的补丁，是**实时桌面协议**；v2 的线只作为过渡期双栈保留。

---

## 0. 定位与边界

V3 解决 v2 评审（[`40-protocol-review-v2.md`](40-protocol-review-v2.md)）判定的五类阻断：媒体面、输入面、QoS 闭环、能力/版本模型、通用性预留。

| 维度 | v2 | V3 |
|---|---|---|
| 媒体面 | 客户端 250ms 拉一帧全屏 JPEG | 服务端推、H.264/JPEG 编码协商、脏区、帧号/ack、ABR |
| 输入面 | 每事件一条 JSON，跑可靠流 | 二进制批量 + DATAGRAM + seq/ts + 注入回执 |
| 文件面 | `Vec<u8>` 在 JSON 里（效率 25–50%） | 独立流 + 1 MiB 块 + credit 窗口 + 块级 digest |
| 版本/能力 | 双版本源、u64 位图 | ALPN 定外壳、`min+回写`、位图 + TLV 参数 |
| 通用性 | 无音频/光标/续接 | 光标/音频/会话恢复/多客户端定稿；**只做直连**，不做中继/NAT 穿透 |

**非目标**：公网中继、NAT 穿透/打洞、rendezvous、浏览器客户端（WebTransport 仅预留 ALPN）。客户端直连 host 的 `IP:port`，默认 QUIC + TLS 1.3。

---

## 1. 术语

| 词 | 含义 |
|---|---|
| **client / host** | 控制端 / 被控端（v2 的 master / host 改名） |
| **session** | host 生成的应用会话，跨连接存活，最多 300s 可恢复 |
| **connection** | 一条 QUIC 连接或一条 TCP 连接；`conn_id` 唯一 |
| **plane** | 一类流量：control / input / video / file / cursor / audio / feedback / clipboard |
| **frame** | 视频平面的一次可独立确认的输出（有 `frame_id`、`pts`） |
| **caps** | `u64` 快筛位 + `caps_ext` TLV 参数 |
| **profile** | 一致性档：`CORE` / `MEDIA` / `GENERAL`（§3.2） |
| **ticket** | 会话恢复票据（300s） |
| **IDR** | 关键帧；V3 里"只请求 IDR、不重建编码器"是硬约束 |

---

## 2. 设计原则（含放弃的东西）

| # | 原则 | 因此放弃 |
|---|---|---|
| D1 | 热路径二进制，控制面 JSON | 放弃"所有消息抓包可读"；control 仍可读，媒体面用 Wireshark 解析器 |
| D2 | 每个 QoS 类一条独立通道 | 放弃"一条流跑所有东西"的简单；换来无队头阻塞 |
| D3 | 每帧可标识、可确认、可丢弃 | 放弃"帧就是一坨 JPEG"的简单；换来 ABR 与时延可测 |
| D4 | 可靠流与 DATAGRAM 分工 | 放弃"一种承载打天下"；输入/光标走 datagram，丢了不补 |
| D5 | 能力 = 位图快筛 + TLV 参数 | 放弃"一个 bit 表达 codec"；换来 profile/chroma/分辨率可协商 |
| D6 | 版本单一真源 + 回写 | 放弃"缺省 = 1"的兼容魔法；缺失即协议错误 |
| D7 | 身份 = TLS 管子 + 应用层签名（含证书指纹） | 放弃"TLS 证书即身份"；证书只证明"还是那台机器" |
| D8 | 背压按平面定义 | 放弃"写阻塞 2s 关连接"的一刀切 |
| D9 | 未知内容按帧长跳过 | 放弃"连续 8 条才断"的计数模型 |
| D10 | 协议自带测量字段 | 放弃"HUD 靠客户端猜"；每个 SLO 有对应字段 |

---

## 3. 目标与一致性档

### 3.1 性能合同（每条都可测）

| ID | 指标 | 目标 | 测量点 |
|---|---|---|---|
| SLO-LAT-1 | 视频端到端 p95 | LAN ≤ 80 ms；WAN(50ms RTT) ≤ 150 ms | 客户端 `present_ts − frame.pts_us` |
| SLO-LAT-2 | 输入 p95 | LAN ≤ 50 ms；WAN ≤ 100 ms | host `(recv_ts − batch.ts_us) − baseline`（§12.2） |
| SLO-FPS-1 | 1080p 帧率 | ≥ 60 fps @ ≤ 8 Mbps（H.264，动态画面） | `FrameAck` 到达率 |
| SLO-FPS-2 | 4K 帧率 | ≥ 30 fps @ ≤ 25 Mbps | 同上 |
| SLO-BW-1 | 静态 / 办公画面 | ≤ 50 kbps / ≤ 2 Mbps | 服务端码率统计 |
| SLO-FPS-3 | 帧率上限 | 实际 fps ≤ `max_fps × 1.05`；上限生效 ≤ 200 ms；host 报实际 fps | `HostStats.actual_fps` vs `max_fps` |
| SLO-BW-2 | 文件线效率 | ≥ 92%（500 MB @0.8 MB/s ≤ 10.5 min） | `file_bytes / wire_bytes` |
| SLO-RESUME | 断线恢复 p95 | ≤ 150 ms | `Resume` → 首帧 |
| SLO-CPU | 编解码占用 | host 1080p60 ≤ 1 核（硬编）；client 解码 ≤ 1 核 | 进程 CPU |
| SLO-MEM | 单会话内存 | host ≤ 200 MB；client ≤ 300 MB | RSS |
| SLO-CONC | 并发 | 单 client 4 会话；单连接 16 条双向流 / 64 条单向流 | 连接统计 |

### 3.2 一致性档（不是版本，是 cap 集合）

| Profile | 必须实现 | 说明 |
|---|---|---|
| **CORE** | control、input（可靠流兜底）、video（JPEG）、file、cursor、feedback、resume、§20 安全 | 最低互通档；任何 V3 端点必须能进 |
| **MEDIA** | CORE + H.264 解码（编码可硬可软）、脏区、ABR、DATAGRAM 输入、intra-refresh | 高性能档；本项目的目标档 |
| **GENERAL** | MEDIA + 音频（301）、剪贴板富格式/文件、多客户端 share | 通用档；自 301 起可声明；只跑直连 |

端点必须在 `Welcome` 里用 `caps` 声明自己达到的档；声明 `MEDIA` 却缺任一必需位 → `UnsupportedCapability`。

---

## 4. 承载

### 4.1 QUIC（首选）

- QUIC v1 + TLS 1.3，ALPN：`aerlyn/3`。
- **只做直连**：客户端解析/输入 host 的 `IP:port` 后直接建 QUIC；没有 rendezvous、STUN/TURN、relay、打洞。连接失败就是失败，不做承载切换（唯一例外是 QUIC→TCP 的直连兜底，§4.2）。
- **QUIC 1-RTT + TLS 1.3**；不使用 0-RTT（输入有重放风险）；重连走 `ResumeTicket`（§9.3）。
- **DATAGRAM 扩展（RFC 9221）必须开启**（参数见下表），应用载荷 ≤ 1100 B。
- **不使用连接迁移**：token 绑定 `peer_addr`，对端地址变化即断连（重连走恢复）。
- 参数：

| 参数 | 值 | 理由 |
|---|---|---|
| `stream_receive_window` | 8 MiB | 500 MB 文件、1 MiB 块、credit 8 |
| `receive_window` | 默认（`VarInt::MAX`） | quinn 默认已是最大，不再调小 |
| `max_concurrent_bidi_streams` | 16 | control/file/clipboard + 余量 |
| `max_concurrent_uni_streams` | 64 | 每屏 video + cursor + audio + feedback |
| `keep_alive_interval` | 15 s | 低于常见 NAT 30s；不做 1s 心跳 |
| `max_idle_timeout` | 30 s | 与 v2 一致 |
| `initial_mtu` / `min_mtu` | 1200 | 保留 DPLPMTUD |
| `max_datagram_frame_size` | 1200 | 输入/光标/切片专用；应用载荷 ≤ 1100 |
| `datagram_receive_buffer_size` / `datagram_send_buffer_size` | 256 KiB | 防突发丢包；满了丢旧 datagram |
| 拥塞控制 | BBR；30 s 内 p95 RTT > 2×baseRTT → 切 Cubic | 有判据的回退，不写"优先" |
| `SO_RCVBUF` | 4 MiB（启动回读并记日志） | 防突发丢包被误判成拥塞 |

### 4.2 TCP 降级 profile

- ALPN：`aerlyn/3-tcp`；魔数 `OPSD3\n` + TLS 1.3 + `[u8 channel][u32 len][payload]`。
- **明确降级契约**（不是"性能受限"四个字）：

| 平面 | TCP 上限 |
|---|---|
| video | 单帧 ≤ 256 KiB、在途 1 帧、≤ 15 fps、≤ 4 Mbps；**禁 4K** |
| input | 合并到 60 Hz，可靠流，写后立即 flush |
| file | 并发 1 个任务，credit 4 |
| audio | 关闭 |
| clipboard | 单条 ≤ 1 MiB |
| 写优先级 | control > input > cursor > video > file；file 每 8 次写让位 1 次（防饿死） |

- UDP 建连 3s 失败 / ICMP unreachable → 静默切 TCP，同一 host 5 分钟内粘住该选择；HUD 显示 `TCP` 与上述上限。

### 4.3 端口与绑定

默认 `UDP+TCP 21118`；`--bind` 对两者同时生效；`--no-quic` 只开 TCP（测试用，HUD 常驻警告）。

---

## 5. 版本

- `proto_version: u16 = major*100 + minor`；本版 **300**。
- **ALPN 决定外壳与 major**；`Hello.proto_version` 决定消息语义的 minor。
- 规则（单一真源，全部写死）：
  1. ALPN 只带 major（`aerlyn/3`），**不带 minor**；合法 `proto_version` 集 = `{300}`（次版 301 递增）；
  2. `Hello.proto_version` 的 major 必须等于 ALPN major，否则 `UnsupportedVersion`；
  3. `effective = min(hello_minor, host_max_minor)`，再量化到合法集（`host_max_minor` = 本端已实现的最大 minor，本版为 0）；
  4. `Hello.proto_version` **必填**，缺失 → `ProtocolError`；
  5. host 在 `Welcome.proto_version` **回写** `effective`，客户端必须采用；
  6. minor 高于本端 → 按 `min` 降级继续，不拒绝；ALPN major 无交集 = TLS 握手失败，**没有线上错误码**，客户端文案固定为"协议版本不兼容"，不得写成"网络超时"。
- v2 线（ALPN `aerlyn/2`、`aerlyn/2-tcp`）只由 §22 的适配器处理，**不与 V3 混用**。

---

## 6. 能力协商

### 6.1 快速位（`caps: u64`）

| bit | 名称 | since | 含义 |
|---|---|---|---|
| 0 | `VIEW` | 300 | 视频平面 |
| 1 | `INPUT` | 300 | 输入平面 |
| 2 | `FILE_PUT` | 300 | 上传 |
| 3 | `FILE_GET` | 300 | 下载 |
| 4 | `CLIPBOARD_TEXT` | 300 | 纯文本剪贴板 |
| 5 | `SCREENSHOT` | 300 | 被控端自抓图 |
| 6 | `SAS` | 300 | `SendCad` |
| 7 | `HEARTBEAT` | 300 | Ping/Pong 判死 |
| 8 | `FILE_BULK` | 300 | **V3 恒置位**（文件只走 ch3） |
| 9 | `FILE_RESUME` | 300 | 块级续传 |
| 10 | `MTIME` | 300 | 列目录带 mtime |
| 11 | `QUIC` | 300 | 本端 UDP 可用（TCP 上无意义） |
| 12–16 | `VIDEO_JPEG/H264/H265/VP9/AV1` | 300 | 编解码能力（参数走 TLV） |
| 17 | `CURSOR` | 300 | 光标形状/位置 |
| 18 | `AUDIO_OPUS` | 301 | 音频（Opus） |
| 19 | `STATS` | 300 | 协议内指标 |
| 20 | `CLIPBOARD_RICH` | 301 | RTF/HTML/PNG |
| 21 | `CLIPBOARD_FILES` | 301 | 文件剪贴板 |
| 22 | `MULTI_MONITOR` | 300 | 多屏 |
| 23 | `RESUME` | 300 | 会话恢复 |
| 24 | 保留 | — | 直连定位，不定义 RELAY |
| 25 | `DATAGRAM_INPUT` | 300 | 输入走 datagram |
| 26 | `VIDEO_DATAGRAM` | 301 | 视频切片走 datagram |
| 27 | `INTRA_REFRESH` | 300 | 帧内刷新替代 IDR |
| 28 | `REGION_CODED` | 300 | 脏区矩形 |
| 29 | `HW_ENCODE` | 300 | 硬件编码 |
| 30 | `TOUCH` | 300 | 触摸事件 |
| 31 | `ZSTD_FILE` | 300 | 文件块 zstd |
| 32 | `SHARE_SESSION` | 301 | 多客户端共享 |
| 33 | `ACK_OPTIONAL` | 300 | 允许每 ≤4 帧回一次 `FrameAck`（低 RTT 省带宽） |
| 34–47 | 保留 | — | 按 §21 注册 |
| 48–63 | 实验 | — | 不登记不得上线 |

### 6.2 扩展 TLV（`caps_ext`）

```
[u16 id][u8 ver][u16 len][body...]   // 连续排列，未知 id 按 len 跳过
```

| id | 名称 | body |
|---|---|---|
| 1 | `VideoCodecs` | 重复 `{codec u8, profile u8, chroma u8, max_w u16, max_h u16, max_fps u8, min_kbps u32, max_kbps u32, flags u8}` |
| 2 | `AudioFormats` | 重复 `{codec u8, rate u32, ch u8, frame_ms u8}` |
| 3 | `ClipboardFormats` | 重复 `{format u16, max_bytes u32}` |
| 4 | `FileCaps` | `{block_size u32, max_file u64, credit u16, zstd bool}` |
| 5 | `InputCaps` | `{max_events u8, max_batch u16, relative bool, touch bool}` |
| 6 | `Metrics` | `{report_ms u16, frame_ack bool, net_report bool}` |
| 7–255 | 保留 | — |

### 6.3 规则

- `caps_required: u64`：发送方**要求**对端支持的位；对端缺任一位 → `Rejected{UnsupportedCapability, need}`。
- 未置位且未要求的能力位：忽略；对应消息不得发送。
- `effective_caps = peer_caps & mask_for(proto_version)`；`since > proto_version` 的位按未置位处理。
- 未知 TLV **按 len 跳过并计数**，不报错。
- 位一旦定义**不许改语义**；弃用走 §21 三段式。

---

## 7. 平面与通道

| ch | 名称 | 方向 | QUIC 流 | QoS 类 | 载荷 |
|---|---|---|---|---|---|
| 0 | control | client 发起 bidi | 1 条 | 必达、有序 | JSON |
| 1 | input | client → host | datagram（兜底 uni 流） | 低延迟、不重传 | 二进制批量 |
| 2 | video | host → client | **每屏 1 条 uni** | 可丢帧、可降码率 | 帧头 + 编码数据 |
| 3 | file | client 发起 bidi，每任务 1 条 | 多 | 真背压 | 块 + ack |
| 4 | cursor | host → client | 1 条 uni | 最新值优先 | 形状；位置走 datagram |
| 5 | audio | host → client | 1 条 uni | 低延迟、可丢 | Opus 包（301） |
| 6 | feedback | client → host | 1 条 uni | 必达 | ack / 网络报告 |
| 7 | clipboard | client 发起 bidi | 1 条 | 必达、可等 | 格式 TLV + 数据 |
| 8–15 | 保留 | — | — | — | §21 注册 |

- **DATAGRAM 统一类型**（只在 `max_datagram_frame_size ≥ 1200` 时使用）：

| kind | 用途 | 载荷 |
|---|---|---|
| 1 | 输入批量 | `seq u32, ts_us u64, monitor u8, count u8, events…` |
| 2 | 光标位置 | `x i32, y i32, shape_id u32, visible u8` |
| 3 | 视频切片 | `frame_id u32, slice_idx u16, slice_count u16, data` |
| 4 | 探测 | 请求 `seq u32, client_ts_us u64`；host 原样回带并附 `host_ts_us u64`（client 算 datagram 路径 RTT） |

- **通道入学**：client 发起的流首消息 `ChannelHello{channel, session_id, token}` → `ChannelWelcome{channel}` 或 `Rejected{code, need}`。host 发起的 uni 流首消息 `StreamHello{channel, display?}`，client 按已协商能力校验。
- 未知 channel：`ChannelHello` 阶段直接 `Rejected{ProtocolError}`；已建立流上的未知 **type** 按 `len` 跳过并计数（单流 1 MiB/30s 上限），绝不"drain 到流结束"。
- v2 的 0–3 编号在 V3 语义不同，**两版永不混跑**（ALPN 不同）。

---

## 8. 分帧

```
ch0  : [u32 len][UTF-8 JSON]                        len ≤ 1 MiB
其它 : [u16 type][u16 flags][u32 len][payload]      len ≤ 16 MiB
dgrm : [u8 kind][u8 flags][u16 len][payload]        len ≤ 1100
```

- **解析顺序**：先读 `len` 并校验上界 → 再分配（预分配上限 256 KiB，超出按块读）→ 再读载荷。
- 未鉴权阶段 `len ≤ 128 KiB`；鉴权后恢复上限。
- `len == 0` 一律非法。
- JSON 必须是对象且带 `"type": "..."` 字符串；未知 `type` → 计数 + 忽略。
- 业务请求带 `req_id u32`（客户端分配、答复原样带回）；握手消息不带 `req_id`。
- 二进制未知 `type` → 按 `len` 跳过 + 计数。
- 计数只用于告警（`unknown_ratio > 1%` 写审计），**不用于断连**。

---

## 9. 握手、鉴权、恢复

### 9.1 完整握手（control 流）

```
client                                             host
  ── TLS 1.3（ALPN aerlyn/3）────────────────────▶
  ── Hello{proto_version, public_b64, actor_host,
           caps, caps_required, caps_ext, share,
           client_nonce} ──────────────────────────▶
                         按公钥查允许集合 → 角色（control / monitor）
  ◀── Challenge{nonce, host_fp, caps, caps_ext} ───
  ── Auth{sig_b64} ───────────────────────────────▶
                         验签 + 校验 caps 交集
  ◀── Welcome::Ok{proto_version, caps, caps_ext,
                  session_id, conn_id, token, token_ttl_s,
                  resume_ticket, displays,
                  policy{idle_fps,idle_kbps,max_sessions,share}} ──
```

### 9.2 签名原文（不可省字段）

```
sig = ed25519( nonce(32)
             ‖ u16be alpn_major ‖ u16be proto_version
             ‖ host_fp(32)          // SPKI SHA-256
             ‖ u64be caps ‖ u64be caps_required
             ‖ sha256(caps_ext_bytes) )
```

- `host_fp` 必须来自**本次 TLS 连接的实际证书 SPKI**，不是 Hello 里的字段。
- 校验失败 → `SignatureInvalid` 并断开；`host_fp` 与 TOFU 记录不符 → `HostFingerprintMismatch` 并断开。
- 客户端 TOFU：首连记 SPKI；不符拒绝，除非显式 `--repin <fp>`。

### 9.3 token 与恢复

- `token[32]`：绑定 `(session_id, channel, public_key, peer_addr, host_fp)`，TTL 60 s。
- 每个 `(session, channel)` 一次性；**成功入学后同 channel 重试幂等**（防 ChannelWelcome 丢失）。
- `resume_ticket{id u64, nonce[16], exp_ms u64}`：TTL 300 s，单次使用，恢复成功即换新票。
- 恢复流程：TLS 后**首消息二选一**——`Hello`（新会话）或 `Resume{ticket_id, nonce, last_frame_id, last_input_seq}`；`Resume` 成功回 `Welcome::Resumed{...}`，失败回 `ResumeResult::Rejected{code}`，客户端再走完整 `Hello`。
- 恢复后：视频流重开并以 **IDR** 起播；输入 `seq` 连续；剪贴板 owner 重置；文件任务全部取消并回 `FileCancel`。

### 9.4 超时与配额

| 阶段 | 超时 |
|---|---|
| QUIC 建连 | 3 s → 切 TCP |
| TLS | 3 s |
| `Hello → Challenge` | 2 s |
| `Challenge → Auth` | 2 s |
| `Auth → Welcome` | 3 s |
| `ChannelHello → ChannelWelcome` | 1 s |
| 单条 control 请求 | 5 s（`req_id` 超时回 `Timeout`） |

未鉴权配额：全局 64、每 IP 8、单消息 128 KiB、宽限 30 s；超限 `Busy`。未鉴权阶段只允许 `Hello` / `Resume` / `Auth`，其它立即 `ProtocolError`。

---

## 10. 会话、连接、状态机

| 实体 | 标识 | 生命周期 |
|---|---|---|
| session | `session_id u64`（host 生成） | 到 `SessionEnded` 或 300 s 无连接 |
| connection | `conn_id u32` | 到连接关闭 |
| stream | QUIC 流 | 到 FIN / reset |

- **多客户端**：`share ∈ {0 独占, 1 共享, 2 抢占}`；host 策略 `exclusive / shared / steal`；冲突回 `Busy`/`SessionTakenOver`。共享时输入按"最后控制者"裁决，`ControlOwner` 消息广播。
- 连接状态：`CONNECTING → TLS → AUTH → READY → STREAMING → CLOSING`；`READY` 起才允许业务消息。
- 状态外消息：必须**完整消费**后忽略并告警；`AUTH` 阶段只允许 `Hello`/`Resume`/`Auth`，其它立即 `ProtocolError`。
- 关闭：`Bye{code, reason}` → 关流 → `connection.close()`；收到 `Bye` 不再发消息。

### 10.1 角色权限（host 裁决，client 不预判）

| 能力 | control | monitor |
|---|---|---|
| 视频 / 光标 / 音频收听 / `DisplayList` | ✅ | ✅ |
| `ClipPull` / `Screenshot` | ✅ | ✅ |
| `FileList` / `FileGet`（下载） | ✅ | ✅（只读） |
| `Input*` / `SendCad` / `ClipOffer` / `FileOffer` / `FileMkdir/Delete/Rename` | ✅ | ❌ `PolicyDenied` |
| 会话 `share`/抢占 | ✅ | ❌ |

拒绝必须计数并写审计（`key_fp, session_id, code, peer`）；客户端收到 `PolicyDenied` 不得重试。

---

## 11. 视频平面

### 11.1 协商

`VideoConfig`（client→host，可随时重发）：`{display u8, codecs [u8], max_fps u16, max_kbps u32, active bool, priority u8, scale u16(百分比), quality u8(1–100，仅 JPEG), rect?}`
`VideoReady`（host→client）：`{display, codec, profile, chroma, w, h, max_fps u16, max_kbps u32}`
`VideoStop{display}`。

Codec 号：

| id | codec | 备注 |
|---|---|---|
| 0 | JPEG | CORE 基线，q 由 `VideoConfig.quality`（1–100，缺省 70） |
| 1 | H.264 Annex B | MEDIA 必须能解；SPS/PPS 随 IDR |
| 2 | H.265 | 可选 |
| 3 | VP9 | 可选 |
| 4 | AV1 | 可选 |

### 11.2 视频流（ch2，host 发起 uni）

`StreamHello{channel=2, display u8, codec u8, profile u8, chroma u8, w u16, h u16, fps u8, kbps u32}` → 帧消息 `type=1`。

**帧头（36 B，大端；`hdr_len` 允许后续追加字段）**：

| off | size | 字段 |
|---|---|---|
| 0 | 1 | `fmt = 1` |
| 1 | 1 | `flags`：bit0 KEY、bit1 CURSOR_EXCLUDED、bit2 LAST_FRAG、bit3 INTRA_REFRESH、bit4 REGION、bit5–7 `layer`（0–7，SVC 预留） |
| 2 | 1 | `codec` |
| 3 | 1 | `hdr_len`（本帧头长度，当前 36；读端从 `hdr_len` 开始取编码数据） |
| 4 | 4 | `frame_id` |
| 8 | 4 | `request_id` |
| 12 | 2 | `frag_idx` |
| 14 | 2 | `frag_count` |
| 16 | 8 | `pts_us` |
| 24 | 4 | `capture_ms` |
| 28 | 4 | `encode_ms` |
| 32 | 2 | `rect_count` |
| 34 | 2 | reserved |

`rect_count > 0` 时紧随 `rect_count × {u16 x,y,w,h}`，然后是编码数据（到 `len` 为止）。
`request_id` 是触发本次流/格式变化的 control 请求 `req_id`；主动推帧填 0。

- 大帧按 256 KiB 切片，`frag_count ≤ 64`，同一 `frame_id` 顺序发；`LAST_FRAG` 只在最后一片。
- **IDR 规则**：会话/流建立、`RequestKeyframe`、codec 切换、不可恢复丢包 → 下一帧 `KEY=1`；`INTRA_REFRESH` 置位时可用帧内刷新代替整帧 IDR。
- **编码器不重建**：只请求 IDR（`EncoderCmd::ForceIntra`），禁止 v2 的 `bail!("SWITCH")` 重建。

### 11.3 反馈与 ABR

`FrameAck`（ch6，**累计确认**）：`{ack_frame_id u32, recv_ts_us u64, decode_done_us u32, queue_depth u16, dropped u16}`
`NetReport`（ch6）：`{rtt_us, loss_ppm, recv_bps, queue_ms}`，每 500 ms。
置 `ACK_OPTIONAL` 时客户端可每 ≤4 帧回一次；否则每帧回。ack 可在 8 ms 内合并；若没有更新的 ack，客户端每 30 ms 重发最近一次（×3），之后随 Ping 每秒重发一次，避免 sender 等丢掉的最后一个 ack。

- **在途字节上限**：`inflight_bytes ≤ bitrate × (base_rtt + 50 ms)`，且 ≤ 32 帧 / 4 MiB；`base_rtt` 取最近 10 s 最小值。上限挡住时**跳过旧帧、只发最新帧**，不排队。
- `queue_ms = (recv_ts_us − pts_us) / 1000 − encode_ms − capture_ms`（`pts_us` 是 µs，后两者是 ms）。
- 每 500 ms 用最近 5 个 ack 的 `queue_ms` 中位数评估：> 100 → 码率 ×0.8；> 250 → ×0.6 并确保下一帧 KEY；< 40 连续 5 次评估 → ×1.1（上限 `VideoConfig.max_kbps`）。
- 码率到地板仍拥塞 → 降 fps（但**不超过 `max_fps`**；具体下限由 host 能力决定，见 §11.6）；恢复时先回码率再回 fps。
- **静止精修**：画面停止变化 200 ms 后，对最后一帧再编码最多 8 次（只编码残差），提升文字清晰度；无变化不重复发整帧。
- `loss_ppm > 20000` 且 3 秒内不降 → 切 `VIDEO_DATAGRAM`（若双方置位）。

### 11.4 DATAGRAM 视频（301，`VIDEO_DATAGRAM`）

- 切片 ≤ 1100 B，每帧 ≤ 64 片；`kind=3`。
- 收端 `SliceNack{frame_id, missing_bitmap u64}`（ch6）重传缺失片；超过 20 ms 未补齐 → `RequestKeyframe`。
- 无 FEC；FEC 作为 `VIDEO_FEC` 位预留。

### 11.5 多屏与 DPI

- `DisplayList{displays: [{id, x, y, w, h, scale, primary, name}]}`；坐标是**物理像素**的虚拟桌面坐标。`Welcome.displays` 只是初始快照，变化以 `DisplayChanged` 为准。
- 每屏一条视频流；`display = 0` 表示"所有屏拼接"（仅 JPEG/CORE 允许）。
- `DisplayChanged{displays}`：分辨率/缩放/拔插变化时 host 主动推；客户端按新布局重算 `rect` 与输入坐标。

### 11.6 帧率上限与激活会话提示

**客户端只设上限**：`max_fps` 是天花板，不是目标；实际 fps 由 host 按自身能力（抓屏/编码/链路/会话数）决定。客户端**不设下限**，host **不承诺下限**。

| 规则 | 条款 |
|---|---|
| 上限 | 实际 fps **必须** ≤ `max_fps`；允许 ±5% 抖动，不允许持续超出 |
| 下限 | 由 host 决定（建议 floor ≥ 5 fps）；客户端无法要求最低帧率，host 降到多少只受自身能力与拥塞约束 |
| 回执 | `VideoReady.max_fps` 回写 host 接受的上限；`HostStats.actual_fps` 报实际值 |
| 生效时延 | 收到新 `VideoConfig` 后 **≤ 1 帧间隔 + 50 ms** 生效；客户端焦点变化后 **≤ 100 ms** 内必须发出新的 `VideoConfig` |
| 暂停 | `max_fps = 0` 表示暂停画面（流保持、不发帧）；恢复时的第一帧必须是 `KEY` |
| 发送节奏 | host 按**实际 fps** 定拍；定拍看帧时间戳，不看上一帧何时完成；禁止补发突发；抓屏前丢弃过期帧 |
| 调整通知 | host 因能力/拥塞降 fps 时发 `VideoAdjusted{max_fps, actual_fps, reason(CAPABILITY/CONGESTION)}`，**仅信息**，不构成下限承诺 |

**激活会话提示（同一 client 最多 4 会话）**：

1. 客户端可用 `active=true` 标记当前焦点会话；同一时刻只有一个 active，host 以最后一条为准。
2. host 把 active 当**调度提示**：出口权重 `4:1`、优先带宽；但**不保证任何 fps 下限**，实际仍由 host 能力决定。
3. 非 active 会话：host 将其压到 `idle_fps`（默认 10）与 `idle_kbps`（默认 2 Mbps）；客户端显式 `max_fps` 更低时取更低者。
4. 多客户端竞争时：先按 `priority`（0–7，越大越优先），同优先级轮转。
5. host 必须在 `HostStats` 里报 `max_fps / actual_fps / accepted_max_kbps`。

**host 策略**：`Welcome.policy{idle_fps=10, idle_kbps=2000, max_sessions=4, share}` 下发默认值；客户端未显式 `VideoConfig` 时按策略执行。host 只能用低于 `max_fps` 的值，不能反向覆盖上限。

> 这与 RustDesk 的 `custom_fps` 是同一模型：客户端给上限，服务端决定实际 fps。V3 的差别是上限写成了契约、每会话独立定拍、ack 不做全局屏障；**两边都不承诺下限**——下限是服务端能力问题。

---

## 12. 输入平面

### 12.1 批量与事件

`kind=1` datagram（或 ch1 `type=1`）：

```
seq u32 | ts_us u64 | monitor u8 | count u8 | events[count]
```

事件头 `kind u8, flags u8`：

| kind | 事件 | 载荷 |
|---|---|---|
| 1 | `Move` | `x i32, y i32`（monitor 内物理像素） |
| 2 | `MoveRel` | `dx i32, dy i32`（clamp ±10000） |
| 3 | `Button` | `btn u8, down u8, x i32, y i32` |
| 4 | `Wheel` | `delta i32, pan i32, x i32, y i32` |
| 5 | `Key` | `vk u16, scan u32(HID), chr u32, mods u16` |
| 6 | `Text` | `u8 len, utf8[len]`（一次可多码点） |
| 7 | `Touch` | `id u8, phase u8(1=down 2=move 3=up), x u16, y u16(0..65535 屏内归一化)` |

`flags`：0x01 down、0x02 extended、0x04 dead、0x08 altgr、0x10 synthetic。
`mods`：shift 0x01、ctrl 0x02、alt 0x04、win 0x08、altgr 0x10、caps 0x20、num 0x40。

### 12.2 时序与可靠性

- 每 8 ms 或 16 个事件 flush 一批；同一 monitor 的 `Move` 只保留最后一个。
- 键/按钮批次**重复发 2 次**（间隔 10 ms，同 `seq`）；host 按 `(conn, seq)` 去重。
- `seq` 单调递增（u32 回绕）；host 丢弃 `seq` 更旧的批次。
- **时钟偏移**：`ts_us` 是客户端单调时钟；host 取 `baseline = min(recv_ts − ts_us)` 作为"时钟差 + 最快单程"的基线，延迟 = `(recv_ts − ts_us) − baseline`；baseline 每秒最多上调 1 ms（跟随时钟漂移）。
- **过期输入**：某批到达比 baseline 晚 2 s 以上，或注入队列满 → 丢弃该批并发 `InputState{mods, pressed_keys, release_all=true}`，让 host 释放所有按键；不重放陈旧操作。
- 无 datagram 时回落到 ch1 可靠流（同一载荷），此时不重复发送。
- **绝不阻塞**：注入队列满直接丢并计数，`InputStatus` 上报。

### 12.3 注入回执与状态

- `InputStatus{seq, code, injected, failed}`（control JSON）：每 100 ms 或失败时发；`code`：0 全部注入、1 部分失败、2 无桌面、3 UIPI 拒绝、4 不支持的事件。
- 恢复/焦点变化/丢弃过期批次时 host 发 `InputState{mods, pressed_keys[], release_all bool}`（control JSON）；客户端据此重放按键状态或释放全部按键，避免"粘键"。
- 输入不再有逐事件答复；权限拒绝走 `Error{PolicyDenied}`，注入结果走 `InputStatus`。

### 12.4 键盘模型

- 三通道并存：`vk`（Windows 语义）、`scan`（USB HID usage，跨平台唯一）、`chr`（Unicode 码点）。
- `AltGr`：客户端发 `mods.altgr` 且**不**发假的 `VK_LCONTROL`；host 按布局合成。
- 死键：`flags.dead`；host 维护端上死键状态机，`Text` 只发合成后的字符。
- IME：客户端在组合结束后发 `Text`（可一次多码点），组合中不发。

---

## 13. 光标平面

- `CursorShape`（ch4 `type=1`）：`{cursor_id u32, generation u16, hx i16, hy i16, w u16, h u16, fmt u8, data}`；`fmt`：0 BGRA、1 PNG、2 mask+AND/XOR。
- 缓存键是 `(cursor_id, generation)`；host 复用 id 时递增 generation，迟到的旧形状不会覆盖新形状。
- `CursorPos`（datagram `kind=2`）：`{x i32, y i32, shape_id u32, generation u16, visible u8}`，≤ 60 Hz。
- 无 DATAGRAM 的路径（TCP / 对端未开）上，位置改走 ch4 `type=3 CursorPos`（同字段），≤ 30 Hz。
- 视频帧 `CURSOR_EXCLUDED=1` 时客户端本地合成光标；否则光标已烘进画面（JPEG 兜底路径）。

---

## 14. 音频平面（301）

- `AudioStart{codec, rate, ch, frame_ms}` / `AudioStop`（control）。
- `AudioFmt`（ch5 `type=1`）：`{codec u8=0(Opus), rate u32=48000, ch u8=2, frame_ms u8=10}`。
- `AudioFrame`（ch5 `type=2`）：`{seq u32, pts_us u64, data}`。
- 每个音频 datagram 额外携带**前 2 包副本**（RED 式），丢 1–2 包时下一包即可补齐；队列 > 200 ms 丢音频不丢视频；音频不重传。
- 默认关闭，`AudioStart` 显式开启。

---

## 15. 文件平面

### 15.1 上传

```
C: FileOffer{task_id, dir, name, size, sha256, block_size=1MiB,
             block_sha_root, mtime_ms, conflict, compress?, resume?}
H: FileAccept{task_id, resume_offset, received_bitmap?, block_sha256[]?, final_name?, error?}
C: FileChunk（ch3 type=1）{offset u64, data}         // 1 MiB/块
H: FileAck（ch3 type=2）{received_upto u64, credit u16}  // 初始 credit=8
C: FileEnd（ch3 type=3）{sha256[32]}
H: FileDone{task_id, ok, size, error_code?}
```

- 块级校验：`block_sha_root = sha256(concat(block_sha256[i]))`；host 在 `.meta` 里存 `(size, block_size, block_sha256[])`。
- 压缩：`compress=true` 且双方置 `ZSTD_FILE` 时，块改走 ch3 `type=5 FileChunkZstd`（zstd level 3；压缩率 <0.9 才发，否则回退 `type=1`）。
- 续传：`FileOffer.resume=true` 时 host 在 `FileAccept` 里回 `received_bitmap` 与 `block_sha256[]`；客户端只补缺失/不一致块（**改几个字节不再整文件重传**）。
- `offset` 必须等于下一期望块起点；不一致回 `ResumeHint{resume_offset}`，不断任务。
- 冲突：0 覆盖、1 跳过、2 改名；缺省 1。
- 上限：单文件 **8 GiB**；块 1 MiB（可协商 64 KiB–4 MiB）；`block_count ≤ 8192`，`FileAccept.block_sha256[]` ≤ 512 KiB。更大文件改用 4 MiB 块或走 range 续传。

### 15.2 下载

`FileGet{task_id, dir, name, offset?}` → `FileMeta{size, sha256, mtime, block_size, block_sha256[]}` → host 在 ch3 推 `FileChunk`，客户端回 `FileAck{received_upto, credit}` → `FileEnd`。

### 15.3 目录

`FileList{dir, offset, limit=500(≤2000), show_hidden}` → `FileListing{entries:[{name, is_dir, size, mtime_ms, attrs}], next_offset, total}`。

### 15.4 路径安全
- 规范化后必须位于允许根内；拒 `..`、NUL、ADS `:`、设备名（`CON`/`NUL`…）、UNC（除非显式允许）。
- 符号链接/junction **解析后再校验**，指向根外即 `PathInvalid`。
- 大小写不敏感比较（Windows）。

### 15.5 文件操作

`FileMkdir{dir}` / `FileDelete{dir, name}` / `FileRename{dir, from, to}` → `Ok` / `Error{PathInvalid}`。仅 `control` + `FILE_PUT`；路径规则同 §15.4；删除走回收站为可选实现（`FileDelete.recycle=true`）。

---

## 16. 剪贴板平面

- `ClipPull{}`（C→H，`CLIPBOARD_TEXT`）：请求 host 当前剪贴板；host 回 `ClipOffer{owner=2}` 再走数据面。
- `ClipOffer{seq, owner(1=client,2=host), items:[{format, size, sha256_prefix}]}`。
- `ClipAccept{seq, formats[], credit u16}`；`ClipData`（ch7 `type=1`）`{seq, format, offset, data}`，credit 4 块 × 256 KiB。
- `ClipDone{seq}`；`ClipAck{seq, received_upto, credit u16}`。
- 格式注册：0 UTF-8 文本、1 RTF、2 HTML、3 PNG、4 JPEG、5 文件列表（JSON）、0x8000+ 私有。
- 回声抑制：收到 `owner` 等于自己的 offer 直接丢弃。
- 上限：单格式 16 MiB、总 64 MiB；超限 `ClipboardTooLarge`，**不截断**。

---

## 17. 反馈与测量

| 消息 | 平面 | 频率 | 字段 |
|---|---|---|---|
| `FrameAck` | ch6 | 每帧 | `frame_id, recv_ts_us, decode_done_us, queue_depth, dropped` |
| `NetReport` | ch6 | 500 ms | `rtt_us, loss_ppm, recv_bps, queue_ms` |
| `SliceNack` | ch6 | 按需 | `frame_id, missing_bitmap u64` |
| `InputStatus` | control | 100 ms/失败 | `seq, code, injected, failed` |
| `InputState` | control | 恢复/焦点变化 | `mods, pressed_keys[]` |
| `HostStats` | control | 1 s | `max_fps, actual_fps, accepted_max_kbps, capture_ms, encode_ms, drop_frames, codec` |
| `VideoAdjusted` | control | 事件 | `display, max_fps, actual_fps, reason(CAPABILITY/CONGESTION), retry_after_ms?` |
| `Ping/Pong` | control | 5 s（空闲时） | `seq, ts_ms, rtt_ms` |

- `base_rtt = min(观测)`，`avg_rtt = EWMA(α=0.125)`；指标落 `state/metrics.json`，恢复后先回填。
- HUD 的帧率/码率/RTT 必须来自这些字段，禁止用 `1/单帧耗时`。
- `HEARTBEAT` 未置位时**不做**判死（不因 10 s 无 `Pong` 断连），仅记录。

---

## 18. 背压与 QoS

| 平面 | 队列 | 满了 | 写超时 |
|---|---|---|---|
| control | 16 在途请求 | 新请求排队；超 5 s `Timeout` | 5 s |
| input | 4096 | 丢最旧 + 计数 | 不阻塞 |
| video | 每屏最新 1 帧；在途 ≤ `bitrate × (base_rtt + 50 ms)`，≤ 32 帧 / 4 MiB | 跳过旧帧、只发最新；连续丢 → 请求 IDR；active 仅作权重提示 | 12 s |
| file | credit 8 块 | 暂停读源文件（真背压） | 30 s |
| cursor | 形状 4、位置最新 | 丢旧位置 | 2 s |
| audio | 200 ms | 丢音频 | 2 s |
| clipboard | 1 个 offer | 拒绝新 offer `Busy` | 10 s |

- QUIC 写不得在输入回调/热路径 `await`；统一由 writer 任务发出。
- TCP 模式按 §4.2 的优先级与上限执行；file 每 8 次写让位 1 次防饿死。

---

## 19. 错误模型

统一 `Error{req_id, code, class, need?, retry_after_ms?, reason?}`；`reason` **只进日志**，UI 按 `code` 取文案。

`class`：0 换承载可重试、1 原承载可重试、2 需用户介入、3 致命。

| code | 名称 | class | 说明 |
|---|---|---|---|
| 0 | `Unspecified` | 3 | |
| 1 | `UnsupportedVersion` | 2 | 升级一端 |
| 2 | `UnsupportedCapability` | 2 | `need` 给出缺的位 |
| 3 | `Unauthorized` | 2 | |
| 4 | `PolicyDenied` | 2 | 角色/权限 |
| 5 | `Busy` | 1 | |
| 6 | `SessionGone` | 0 | 可走恢复 |
| 7 | `Timeout` | 1 | |
| 8 | `ProtocolError` | 3 | |
| 9 | `ShuttingDown` | 0 | |
| 10 | `UnknownKey` | 2 | |
| 11 | `HostFingerprintMismatch` | 3 | |
| 12 | `SignatureInvalid` | 3 | |
| 13 | `TokenInvalid` | 1 | 重开流 |
| 20 | `SessionTakenOver` | 3 | |
| 21 | `ResumeExpired` | 0 | 回完整握手 |
| 30 | `FileTooLarge` | 3 | |
| 31 | `DiskFull` | 2 | |
| 32 | `FileLocked` | 1 | |
| 33 | `PathInvalid` | 3 | |
| 34 | `ShaMismatch` | 2 | |
| 35 | `ResumeMetaMismatch` | 1 | |
| 50 | `CodecUnsupported` | 2 | |
| 51 | `VideoStalled` | 1 | |
| 60 | `InjectFailed` | 1 | 部分失败 |
| 61 | `NoDesktop` | 1 | |
| 62 | `UipiBlocked` | 2 | |
| 70 | `ClipboardTooLarge` | 2 | |
| 71 | `ClipboardBusy` | 1 | |
| 80 | `AudioUnsupported` | 2 | |

码段规则：0–29 通用/身份/会话，30–49 文件，50–69 视频/输入，70–89 剪贴板/音频，90+ 预留。**只增不改**。

---

## 20. 安全

- TLS 1.3 only（`protocol_versions = [TLS13]`，不协商 1.2）；ALPN `aerlyn/3` / `aerlyn/3-tcp`。
- 证书：host/client 各一张自签 ed25519，有效期 **2 年**，SPKI pin；到期/轮换需显式 `--repin`。
- 身份：§9.2 签名；`host_fp` 必须等于本次 TLS 证书 SPKI。
- token：§9.3；重放表保留 60 s。
- 明文：**V3 不接受**；仅 `--legacy-loopback` 允许 `127.0.0.1`，且 `caps` 清零、审计 `legacy_plaintext=true`。
- 配额：§9.4；另限单连接 64 条流、单会话 4 个视频流。
- 审计：连接/拒绝/文件/剪贴板/输入注入失败均落审计，含 `key_fp / session_id / code / peer`。
- 路径与剪贴板：§15.4 / §16。

---

## 21. 演进

| 方式 | 规则 |
|---|---|
| 加字段 | JSON 加可选字段；二进制加 `flags` 位或 TLV；接收端忽略未知 |
| 加消息 | control 加 `type`；二进制加 `type` 号（按平面注册） |
| 加通道 | 只用 8–15；`ChannelHello` 未知即拒 |
| 加 caps | 用 33–47；必须登记 `since` |
| 升版本 | 只用于破坏性改动；`proto_version` 次位 +1（301） |

- **弃用三段式**：加位默认关 → 下版默认开保留回退 → 再下版删旧路径并升 minor。
- 注册表纪律：任何新消息/位/码/通道先在附录 A/B 与 §6/§19 的注册表登记，再改代码；未登记的实现评审直接打回。
- 兼容矩阵：v3↔v3 全绿；v3↔v2 走 §22 适配器；v2↔v2 按 39 号；v1 只回环。

---

## 22. 与 v2 的迁移

- **双栈**：host 可同时监听 `aerlyn/3`、`aerlyn/3-tcp`、`aerlyn/2`、`aerlyn/2-tcp`。
- **v2 适配器**：把 v2 的 JSON `Request/Response` 映射到 V3 内部服务；v2 客户端得到 ch2 JPEG（走 V3 编码器，q=70）与 v2 四通道语义；**不把 v2 消息混进 V3 连接**。
- **v1**：不支持（v2 已用 `--legacy-tcp` 过渡）；V3 起删除明文路径。
- **证书/身份**：`keys.json` 不变；首次启动生成新的 V3 TLS 证书，客户端需重新 TOFU（一次显式确认）。
- **配置**：`--protocol auto|3|2`（默认 auto）、`--no-datagram`、`--repin <fp>`、`--bind`、`--port`。

---

## 23. 验收与测试

| # | 场景 | 判据 |
|---|---|---|
| T1 | v3↔v3 全能力，1080p60 | SLO-FPS-1、LAT-1、BW-1 达标 |
| T2 | 2% 随机丢包 + 40 ms RTT | 输入 SLO-LAT-2 达标；视频 3 s 内恢复 |
| T3 | 500 MB 上传/下载 | SLO-BW-2；块级续传只补差异块 |
| T4 | 拔网线 2 s 再插回 | SLO-RESUME；无重复鉴权、首帧 IDR |
| T5 | 错误指纹/错误签名/无 token | 拒绝且审计；无数据面流量 |
| T6 | 未知 type/字段/TLV | 忽略+计数，不断连 |
| T7 | 未鉴权洪泛 | 64/8/128 KiB 生效，RSS 增量 ≤ 8 MiB |
| T8 | 4K30 | SLO-FPS-2、CPU/内存达标 |
| T9 | 4 会话并发 | SLO-CONC、总带宽 ≤ 40 Mbps |
| T10 | TCP 降级 | 上限生效，HUD 显示 `TCP`，无 4K |
| T11 | 音频（301） | 200 ms 抖动下音频丢包不拖视频 |
| T12 | v2 客户端连 V3 host | 走适配器，功能与 39 号一致 |
| T13 | 客户端设 `max_fps` = 30 / 60 / 0 | 实际 ≤ max×1.05；0 时无帧；恢复首帧 `KEY` |
| T14 | 4 会话，active 在 1/2/3 间切换 | active 得到更高实际 fps（不承诺下限），inactive ≤ 11 fps，总带宽 ≤ 上限 |
| T15 | 焦点切换 | 200 ms 内 `actual_fps` 跟随；host 降帧时有 `VideoAdjusted` |

Fixture：`crates/opsdesk-ui/tests/fixtures/proto3/`，每类消息一条二进制样本 + 一条 JSON，测试只读。

---

## 24. 决策登记

| 编号 | 决策 | 状态 |
|---|---|---|
| D-V3-01 | 控制面 JSON、媒体/输入/文件面二进制 | 〔定〕 |
| D-V3-02 | 版本 = major*100+minor；ALPN 定外壳；`min+回写` | 〔定〕 |
| D-V3-03 | caps = u64 快筛 + TLV 参数 + `caps_required` | 〔定〕 |
| D-V3-04 | 通道 0–7 固定角色；8–15 保留 | 〔定〕 |
| D-V3-05 | 视频服务端推；每屏一条 uni 流 | 〔定〕 |
| D-V3-06 | 帧头含 frame_id/pts/capture/encode/rect；帧必可 ack | 〔定〕 |
| D-V3-07 | 输入默认 DATAGRAM，可靠流兜底 | 〔定〕 |
| D-V3-08 | 键盘 = vk + HID scan + chr + mods + flags | 〔定〕 |
| D-V3-09 | 文件 1 MiB 块 + 块级 digest + credit 8 | 〔定〕 |
| D-V3-10 | 会话恢复 ticket 300 s；session/conn 解耦 | 〔定〕 |
| D-V3-11 | 单一 `Error` + class/need；reason 仅日志 | 〔定〕 |
| D-V3-12 | 未鉴权配额 64/8/128 KiB/30 s | 〔定〕 |
| D-V3-13 | 证书 2 年 + SPKI pin + 签名含 host_fp | 〔定〕 |
| D-V3-14 | 明文仅回环；V3 默认拒绝 | 〔定〕 |
| D-V3-15 | 未知内容按长度跳过，删除"8 条"阈值 | 〔定〕 |
| D-V3-16 | 测量字段进协议（FrameAck/NetReport/HostStats） | 〔定〕 |
| D-V3-17 | 音频 wire 定稿，301 实现 | 〔待批准〕 |
| D-V3-18 | **只做直连**：不做 relay/carrier/NAT 穿透/rendezvous | 〔定〕 |
| D-V3-19 | TCP 降级有硬上限（§4.2） | 〔定〕 |
| D-V3-20 | v2 双栈适配器；v1 不支持 | 〔待批准〕 |
| D-V3-21 | 帧率：客户端只设 `max_fps` 上限；实际 fps 下限由 host 能力决定，客户端不设 min | 〔定〕 |
| D-V3-23 | 借 Airhand：累计 ack、在途字节窗口、跳过旧帧、静止精修、输入 baseline/过期释放、光标 generation、音频 RED | 〔定〕 |
| D-V3-22 | 帧头预留 `layer`（SVC）；`ACK_OPTIONAL` 允许每 ≤4 帧一次 ack；host policy 随 `Welcome` 下发 | 〔定〕 |

### 需要你确认的 5 件事（推荐值已写在括号里）

1. **MEDIA 档强制 H.264 解码**（推荐：强制；编码可软可硬）——否则"高性能档"名不副实。
2. **音频是否 300 实现**（推荐：300 只定 wire，301 实现）——先保住视频/输入/文件三条主线。
3. **多客户端默认独占**（推荐：`exclusive`，抢占需显式 `share=2`）。
4. **剪贴板文件 301**（推荐：是）——300 只做文本/富文本。
5. **证书 2 年轮换**（推荐：2 年 + 手动 repin；不做 10 年）。

---

## 附录 A：control 消息注册表

| type | 方向 | caps | 答复 |
|---|---|---|---|
| `Hello` / `Auth` / `Resume` / `ChannelHello` | C→H | — | `Challenge` / `Welcome` / `ResumeResult` / `ChannelWelcome` |
| `Challenge` / `Welcome` / `ResumeResult` / `ChannelWelcome` | H→C | — | — |
| `Bye` | 双向 | — | — |
| `VideoConfig` / `VideoStop` / `RequestKeyframe` | C→H | VIEW | `VideoReady` / `Ok` |
| `VideoReady` | H→C | VIEW | — |
| `DisplayList` / `DisplayChanged` | H→C | MULTI_MONITOR | — |
| `InputConfig` | C→H | INPUT | `Ok` |
| `InputState` / `InputStatus` | H→C | INPUT | — |
| `FileOffer` / `FileGet` / `FileList` / `FileCancel` | C→H | FILE_* | `FileAccept` / `FileMeta` / `FileListing` / `Ok` |
| `FileAccept` / `FileMeta` / `FileListing` / `FileDone` / `FileError` | H→C | FILE_* | — |
| `ClipPull` | C→H | CLIPBOARD_TEXT | `ClipOffer` |
| `ClipOffer` / `ClipAccept` / `ClipDone` | 双向 | CLIPBOARD_* | — |
| `Screenshot` | C→H | SCREENSHOT | `Saved{path}` |
| `SendCad` | C→H | SAS | `Ok` |
| `FileMkdir` / `FileDelete` / `FileRename` | C→H | FILE_PUT | `Ok` |
| `AudioStart` / `AudioStop` | C→H | AUDIO_OPUS | `Ok` |
| `SessionInfo` / `SessionEnded` / `ControlOwner` / `ShareRequest` | H→C / C→H | SHARE_SESSION | `Ok` |
| `HostStats` | H→C | STATS | — |
| `VideoAdjusted` | H→C | VIEW | — |
| `Ping` / `Pong` | 双向 | HEARTBEAT | `Pong` |
| `Error` | 双向 | — | — |

## 附录 B：二进制 type 注册表

| ch | type | 名称 | 方向 |
|---|---|---|---|
| 1 | 1 | `InputBatch` | C→H |
| 2 | 0 | `StreamHello` | H→C |
| 2 | 1 | `VideoFrame` | H→C |
| 2 | 2 | `StreamEnd` | H→C |
| 3 | 1 | `FileChunk` | 双向 |
| 3 | 2 | `FileAck` | 双向 |
| 3 | 3 | `FileEnd` | 双向 |
| 3 | 4 | `FileError` | 双向 |
| 3 | 5 | `FileChunkZstd` | 双向 |
| 4 | 1 | `CursorShape` | H→C |
| 4 | 2 | `CursorReset` | H→C |
| 4 | 3 | `CursorPos` | H→C |
| 5 | 1 | `AudioFmt` | H→C |
| 5 | 2 | `AudioFrame` | H→C |
| 6 | 1 | `FrameAck` | C→H |
| 6 | 2 | `NetReport` | C→H |
| 6 | 3 | `SliceNack` | C→H |
| 7 | 1 | `ClipData` | 双向 |
| 7 | 2 | `ClipAck` | 双向 |

## 附录 C：与 40 号评审的对应

**勘误（E-01…E-14）**

| 编号 | V3 落点 |
|---|---|
| E-01 文件块 JSON | §15 / §8（ch3 二进制，块 1 MiB） |
| E-02 输入判据不可测 | §3.1 SLO-LAT-2 / §12.3 |
| E-03 未知 channel 矛盾 | §7（握手拒、已建立跳过） |
| E-04 每通道 Hello 矛盾 | §7 / §9（ChannelHello 仅 client 流；host 流 StreamHello） |
| E-05 caps 与强制项冲突 | §6.1（V3 恒置位 FILE_BULK） |
| E-06 QUIC 位总置位 | §6.1（TCP 上无意义） |
| E-07 `Accepted` 双定义 | 不复用 v2 消息；§15 新 schema |
| E-08 连接级窗口写反 | §4.1（stream 8 MiB，连接默认） |
| E-09 TLS1.2 feature | §20（TLS13 only） |
| E-10 明文 legacy 冲突 | §20（仅回环，默认拒绝） |
| E-11 token 语义矛盾 | §9.3（一次性 + 幂等重试） |
| E-12 Frame 无关联 id | §11.2（frame_id/request_id） |
| E-13 HEARTBEAT 与判死冲突 | §6.1 / §17（未置位不判死） |
| E-14 剪贴板截断 | §16（超限拒绝） |

**提案（R-01…R-21）**

| 编号 | V3 采纳 | 落点 |
|---|---|---|
| R-01 推送 + 帧头 | ✅ | §11.2 |
| R-02 FrameAck/Keyframe/VideoConfig | ✅ | §11.1/§11.3 |
| R-03 CodecCaps/H.264/回落 | ✅ | §6.2/§11.1 |
| R-04 脏区/光标 | ✅ | §11.2（REGION）/§13 |
| R-05 输入 datagram/scan/mods/rel | ✅ | §12 |
| R-06 InputStatus/InjectFailed | ✅ | §12.3/§19 |
| R-07 剪贴板多格式 | ✅（文件 301） | §16 |
| R-08 ch3 必置位/credit/digest/分页 | ✅ | §15 |
| R-09 ResumeTicket | ✅ | §9.3 |
| R-10 版本仲裁 + 签名含指纹 | ✅ | §5/§9.2 |
| R-11 caps_ext/since | ✅ | §6 |
| R-12 错误分层 | ✅ | §19 |
| R-13 帧长权威 | ✅ | §8/§21 |
| R-14 未鉴权配额 | ✅ | §9.4 |
| R-15 指标 | ✅ | §17 |
| R-16 carrier 预留 | ❌ 不采纳 | V3 只做直连（D-V3-18），无 relay/carrier |
| R-17 多屏/DPI/rect | ✅ | §11.5/§12.1 |
| R-18 音频 | ✅（301 实现） | §14 |
| R-19 TCP 降级契约 | ✅ | §4.2 |
| R-20 zstd 适用范围 | ✅ | §15（`FileChunkZstd`） |
| R-21 QUIC 参数表 | ✅ | §4.1 |

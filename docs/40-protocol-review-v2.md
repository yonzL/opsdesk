# 协议评审：`docs/39-protocol-spec-v2.md` 够不够「高性能通用远程桌面协议」

```yaml
type: protocol-review
status: verdict
date: 2026-11-15
round: 63
reviewer: lead
target: docs/39-protocol-spec-v2.md        # 唯一权威协议规格（748 行，含附录 C）
method: upstream-lessons-mining            # 只读源码考古 → 两层落盘 → 带证据反写
evidence:
  - docs/lessons/transport-and-session.md  # 24 条已确认 + 6 条待验
  - docs/lessons/media-and-qos.md          # 23 条已确认 + 7 条待验
  - docs/lessons/input-clipboard-file.md   # 25 条已确认 + 5 条待验
  - docs/lessons/generality-and-evolution.md # 22 条 + 1 条分支裁决 + 6 条待验
related:
  - docs/36-ui-requirements-spec.md        # 评审会改它的 3 条判据
  - docs/38-protocol-vs-landesk.md         # 本文修正它 §3 的优先级判断
```

> **一句话结论**：v2 是一份**合格的「局域网截屏式运维台」协议增量**，但按它现在的媒体面（250 ms 拉一张全屏 JPEG）与能力面（无 codec 协商、无 QoS 闭环、无音频/光标/续接/中继预留），**它成不了「高性能通用远程桌面协议」**——物理上限是 1080p 约 3.4–4 fps、文字场景 36 Mbps/会话，而目标要求 1080p60 ≤ 8 Mbps。要走到目标，必须先改**通道 2 的帧协议**与**输入承载**，这两件拖到后面就是破版本。

---

## 0. 判定

### 0.1 分定位判定（同一份规格，两个定位两个结论）

| 定位 | 判定 | 依据 |
|---|---|---|
| 200 台工控机的**局域网运维台**（README 的原始定位） | **可用，B**：四通道模型、权限矩阵、文件续传语义、演进三原则都成立 | §2/§7/§10/§11 的设计是对的；扣分在 §9 背压表与文件块编码 |
| **高性能通用远程桌面协议**（本次评审的目标） | **不成立，3.3/10**：媒体面是「截屏轮询」不是「实时视频」，且缺 QoS 闭环 | P0-01…P0-14；见 §2 的目标反推 |

### 0.2 六维评分卡

| Gate | 维度 | 分 | 一句话理由 |
|---|---|---|---|
| G-A | 实时媒体面 | **1/5** | 帧率由客户端定时器决定（4 fps 上限）；帧无 id/pts/ack；无脏区、无光标、无 codec 协商 |
| G-B | 交互时延 | **1.5/5** | 通道 1 隔离是加分；但「丢了不补」跑在可靠有序流上，且只有 vk、无相对鼠标/时间戳/批量 |
| G-C | 带宽与多路 | **2/5** | QUIC + 四流方向正确、文件独立流方向正确；但文件块在 JSON 里膨胀 3.5–4×、TCP 兜底无优先级契约、QUIC 参数写反 |
| G-D | 通用能力面 | **1.5/5** | 文件消息模型与权限裁决比 LDesk 强；缺音频、剪贴板多格式、多屏参数、会话续接 |
| G-E | 演进与部署 | **2/5** | 「加字段/加消息/加通道/升版本」四条路是对的；但版本双真源、caps 装不下参数、身份条款不可执行、无 carrier 预留 |
| G-F | 规范自洽与可验收 | **2/5** | 结构完整、错误码/背压表齐全；但有 **14 条硬矛盾/不可达条款**（附录 C.1），且 G3/G4 判据不可测 |

**总分 10/30 ≈ 3.3/10。** 评分不是「写得不好」——规格的**组织方式**是四份文档里最好的；分数低是因为**它优化的是「截屏式远控」而不是「实时视频协议」**，而后者才是「高性能通用」的定义。

### 0.3 最要命的三条

1. **画面通路把帧率锁死在客户端定时器上**（P0-01）。250 ms 是 gpui 的 `timer`，回调里还是**阻塞**取帧；实际帧间隔 = 250 ms + RTT + 抓屏 + 编码。这不是调参能救的，是架构级封锁（`crates/opsdesk-ui/src/window/session/mod.rs:470-483`，注释自己写着「约 4 fps」）。
2. **文件块走 JSON 数字数组，带宽效率只有 25–50%**（P0-03）。`Vec<u8>` + `serde_json` 没有任何 `serde_bytes`/base64 处理，1 字节变 2–4 字节（混合数据 3.57×，实测）；G4 的「≥92%」在 channel 0 路径上**不可能达标**，500 MB 单台 37–42 min、50 台 31 h（0.8 MB/s 链路）。
3. **协议没有 QoS 闭环，也没有帧号**（P0-02/P0-07）。没有 `frame_id`/`pts`/`FrameAck`/`queue_depth`，ABR、关键帧请求、端到端时延三件事同时不可做——「高性能」既做不到也验不了。

---

## 1. 评审方法与边界

- **技能**：`upstream-lessons-mining`（只读源码考古 → 明细 + 索引两层落盘 → 带证据反写）。
- **做法**：按风险层切四路并行（传输/会话、媒体/QoS、输入/剪贴板/文件、通用性/演进），每条结论钉到 `文件:行`；四路共 **94 条已确认 + 24 条需真机**，去重后本评审引用 **73 条**，明细见 `docs/lessons/`。
- **证据基线**：RustDesk 1.5.1（主力）、hbb_common `fae47e0`（与 1.5.1 子模块一致）、FreeRDP 3.33.2-dev0、TightVNC 2.8.90、quinn-proto 0.11.15（本机 registry）。SubnetDesk 2.0.0 只作分支对照，**凡冲突以 1.5.1 为准**。
- **只读**：未编译、未改上游（四份参考仓库是源码快照，本轮只读未写入）。
- **抽查**：本评审独立复核了 12 处关键行号（quinn 默认值、RustDesk `biased` 注释与一帧一 ack、RFB 版本解析、FreeRDP 未知 PDU 跳过、RustDesk 未鉴权配额、TightVNC 编码表、`wire.rs`/`agent.rs` 现状），全部与明细一致；另实测了 `serde_json` 对 `Vec<u8>` 的字节膨胀（P0-03）。复核命令见 §8。
- **没覆盖**：真机数据（帧率/延迟/丢包下的 p95）全部标在明细的「需真机验证」节，**未混入已确认条数**；本评审不给实测结论，只给可执行的判据。

---

## 2. 目标反推：什么叫「高性能通用远程桌面协议」

### 2.1 性能预算（本评审建议写进规格 §0.1，替掉现在不可测的 G3/G4）

| # | 指标 | 目标（LAN / WAN） | v2 的现状（可推算） | 差距 | 判据 |
|---|---|---|---|---|---|
| B1 | 1080p 帧率 | 60 fps / 30 fps | **3.4–4 fps**（250 ms + RTT + 编码） | 15–18× | T1a |
| B2 | 端到端延迟 p95 | ≤ 80 ms / ≤ 150 ms | ≥ 250 ms（定时器本身） | ≥ 3× | T1b（需 `pts`+`ack`） |
| B3 | 输入延迟 p95（键按下→注入） | ≤ 50 ms / ≤ 100 ms | 无时间戳不可测；丢包时 = 重传 RTT | 不可控 | T2a |
| B4 | 1080p 动态画面码率 | ≤ 8 Mbps（H.264） | 20–36 Mbps（JPEG q70 10 fps，混合/文字） | 2.5–4.5× | T1c |
| B5 | 静态桌面码率 | ≤ 50 kbps（脏区/无变化不重发） | 2.7–36 Mbps（每帧全屏重发） | 50–700× | T1d |
| B6 | 4 会话总带宽 | ≤ 40 Mbps | 10.6–145.3 Mbps | 至 3.6× | T1e |
| B7 | 500 MB 单文件（0.8 MB/s 链路） | ≥ 链路 92%（≈10.4 min） | 37–42 min（JSON，混合数据效率 28%） | 3.6–4× | T3a |
| B8 | 重连恢复 | ≤ 150 ms（resume ticket） | 全握手 3–4 RTT + 重抓首帧 | ≥ 2× | T4a |
| B9 | 输入事件率 | 1000 Hz 采样 + 合并 | 每事件一条 JSON，可靠流 | 带宽够、时延不够 | T2b |
| B10 | 光标更新 | 60 Hz、≤ 8 B/次 | 无通道，烘进画面 → 全屏重编码 | 不可用 | T1f |

> 这些数不是拍脑袋：B4 对照 RustDesk 1080p 编码目标 2.0–2.8 Mbps（`rs/libs/scrap/src/common/codec.rs:929-959`）；B1 对照 `INIT_FPS=15/FPS=30/MAX=120`（`rs/src/server/video_qos.rs:51-55`）；B7 的 0.8 MB/s 取自规格自己的 §0.2。

### 2.2 通用能力清单（成熟协议都有，v2 缺哪几项）

| 能力 | RDP | VNC | RustDesk | v2 | 结论 |
|---|---|---|---|---|---|
| 编码协商 | ✅ caps 版本×flags | ✅ `SetEncodings` + JPEG 质量级 | ✅ `SupportedEncoding/Decoding` | ❌ 只 JPEG q70 | **必修** |
| 帧号/ack/队列深度 | ✅ RDPGFX ack | ⚠ 仅请求-响应 | ✅ 一帧一 ack | ❌ | **必修** |
| 脏区/矩形 | ✅ surface | ✅ 区域合并 | ✅ 编码器内部 | ❌ 全屏 | **必修** |
| 光标快路径 | ✅ Pointer Update | ✅ 伪编码 | ✅ `CursorData/Position` | ❌ | **必修** |
| 音频 | ✅ | ❌ | ✅ Opus 10 ms 包 | ❌ | 通用必须 |
| 剪贴板多格式/文件 | ✅ cliprdr | ⚠ 仅文本 | ✅ 7 格式 + 文件 PDU | ❌ 仅 text | 通用必须 |
| 会话续接 | ✅ ARC cookie | ❌ | ⚠ 重连需重新鉴权 | ❌ | 通用必须 |
| 多客户端/共享 | ⚠ 控制台独占 | ✅ `shared` | ⚠ 同会话多连接 | ❌ 明确不做 | 至少要预留 |
| 中继/穿透 | ✅ 网关 | ⚠ 反向连接 | ✅ rendezvous/relay | ❌ 明确不做 | 定位问题，见 P1-12 |
| 链路测量 | ✅ RTT/BW/NetChar | ⚠ 吞吐自适应 | ✅ `TestDelay` | ❌ 只有 Ping-seq | **必修** |

---

## 3. P0：阻断项（14 条）

> 判定标准：目标不可达、数据损坏、两份实现不互通。每条给出「规格原文 → 证据 → 后果 → 可直接贴进 §x 的改写 → 验收」。

### P0-01 画面帧率由客户端 250 ms 定时器决定，架构级 4 fps 上限

- **规格原文**：§9「画面**永不排队**：请求-响应模式天然如此（客户端 250ms 要一帧，服务端抓一帧给一帧）」（`:440`）；§12 T1 却要求 1080p60。
- **证据**：`crates/opsdesk-ui/src/window/session/mod.rs:470-483`（`.timer(250ms)`，注释「约 4 fps」；同文件 `:119` 注释「UI 每 250ms 的阻塞取帧会和输入事件串帧」）；实测 5.7 fps 的旧数据见 `docs/35:105-106`。成熟栈是服务端推 + 每帧 ack（`rs/src/server/video_service.rs:1009-1021`）。
- **后果**：无论编码器换成什么，帧率上限都是 4 fps；T1 的 60 fps 判据永远红。抓屏线程还会与输入抢同一把 socket 锁。
- **改写（§2.2 + §6.1）**：通道 2 由**服务端主动推帧**；客户端只在参数变化时发 `FrameRequest{monitor, max_fps: u16, max_bw_kbps: u32, since_frame_id: u64}`。删除 §9 的「客户端 250ms 要一帧」。
- **验收**：T1a —— 双机 RTT 5/20/60 ms 三档，1080p 静止+滚动两种场景，客户端 `fps` ≥ 30/25/15，且 `frame_interval_p95 ≤ 1.5 × 目标间隔`。

### P0-02 帧没有 `frame_id`/`pts`/`ack`，跨流请求-响应无法关联

- **规格原文**：§2.2 通道 2 `[u32 w][u32 h][u32 len][JPEG]`（`:76`）；§6.1 `Frame{monitor}` 在 ch0 请求、答复在 ch2（`:298-301`）。
- **证据**：RDPGFX `FrameAcknowledge{queueDepth,frameId,totalFramesDecoded}`（`frdp/channels/rdpgfx/client/rdpgfx_main.c:837-839`、`:1576-1587`）；RustDesk 每帧带 `key/pts/display`（`rs/libs/base/protos/message.proto:4-8`、`:35`）。
- **后果**：① 无法判断 ch2 这一帧对应哪次 `Frame` 请求（重试/并发即错配）；② 无法做 ABR；③ 无法算端到端时延；④ 丢帧后无法请求补齐。
- **改写（§2.2）**：通道 2 载荷改为
  ```
  [u8 fmt=2][u8 codec][u16 flags][u64 frame_id][u64 pts_us]
  [u32 capture_ms][u32 encode_ms][u16 rect_count][rect...][u32 len][bytes]
  flags: bit0 KEY, bit1 CURSOR_EXCLUDED, bit2 LAST_FRAGMENT
  ```
  通道 2 是 v2 新增（v1 不连），**现在改不欠兼容债**；真正不能动的是 ch0/ch1 既有 JSON 变体。
- **验收**：T1b —— 客户端日志能打出 `frame_id` 与 `pts_us`，`t_recv - t_pts` 的 p95 ≤ 80 ms（LAN）。

### P0-03 文件块 `Vec<u8>` 走 JSON 数字数组，带宽效率只有 25–50%

- **规格原文**：§6.4 `PutChunk{offset u64, data}（≤64 KiB）`、`Chunk{offset, data: Vec<u8>}`（`:338`、`:341`、`:376`）；§0.1 G4「500 MB 不发 base64；文件带宽利用率 ≥ 92%」（`:29`）。
- **证据**：`wire.rs:68`/`:121` 用 `serde_json::to_vec`，工程无 `serde_bytes`（`Cargo.toml:20-21`）→ 每字节变十进制数字 + 逗号。**本机实测**（64 KiB 块）：全 `0xFF` → 262,145 B（4.00×，效率 25%）；混合字节 → 233,985 B（3.57×，28.0%）；全 `'A'` → 196,609 B（3.00×，33.3%）；全 `0x00` → 131,073 B（2.00×，50.0%）。
- **后果**：G4 的 92% 判据不可能成立（实际 25–28%）；500 MB 单台 37–42 min、50 台 31 h；而且解析 3.5× 的文本比传二进制更耗 CPU。**这条比任何编码选型都致命**。
- **改写（§6.4 + §9）**：`PutChunk/Chunk` 的 `data` 移出 ch0；ch0 只留 `PutChunkMeta{offset,len,sha16}`，数据走 ch3 `kind=1`（已定义 `[u64 offset][u16 name_len][name][u32 len][data]`，并把 `name` 从每块移除，改由流的生命周期承载）。`caps::FILE_BULK` 从「二期」提为 **v2 必置位**。
- **验收**：T3a —— 500 MB 单文件，`bytes_on_wire / file_size ≥ 0.99`；链路 0.8 MB/s 下 ≤ 10.5 min；`FILE_BULK=0` 时 ch0 拒绝 > 4 KiB 的 `PutChunk` 并回 `ProtocolError`。

### P0-04 输入通道「丢了不补」却跑在可靠有序流上，且字段不足

- **规格原文**：§2.2 通道 1「JSON，**只发不等**……高频、单向、丢了不补」（`:75`）；§6.2 `InputEvent` 只有 `MouseMove{x,y}`/`MouseButton`/`Wheel`/`Key{vk,down}`/`KeyText{ch,down}`（`:312-318`）。
- **证据**：QUIC 流必可靠有序，收端明确拒绝非可靠通道（`hbb/src/webrtc.rs:741-754`）；不可靠承载是 datagram + 两级序号（`frdp/libfreerdp/core/rdpudp.c:1531-1551`）；键鼠要 vk/scancode/unicode/mods 四通道（`rs/libs/base/protos/message.proto:298-315`）；相对移动是独立类型（`rs/src/common.rs:73-80`）；RDP 每 PDU ≤15 事件（`frdp/libfreerdp/core/fastpath.c:1130-1136`）。
- **后果**：丢一个包 → 后续所有输入事件排在重传后面（延迟反而比「可靠」更差）；AltGr/死键/非美式布局/Ctrl+组合四类输入无字段可表达；pointer-lock 场景不可用。
- **改写（§2.2 + §6.2）**：输入改走 QUIC **DATAGRAM**（`max_datagram_frame_size ≥ 1200`，每包带 `seq`，关键事件重复 2 次），或保留流并删除「丢了不补」且写死「满即 `stream.reset(0)`」。事件改 `InputBatch{seq, ts_us, monitor, events: Vec<InputEvent>}`，`InputEvent` 增 `scan: u32`(HID usage)、`mods: u16`、`MouseMoveRel{dx,dy}`、`KeyText{ch,dead}`。
- **验收**：T2a/T2b —— 2% 随机丢包下 1000 Hz 鼠标 + 200 键/分，`inject_ts - event_ts` p95 ≤ 50 ms；德语/法语/波兰语三套布局各 20 字符零错字。

### P0-05 caps 位图装不下参数，且与 v2 自身强制项冲突

- **规格原文**：§3.2 `caps: u64`，REQUIRED=0，「缺位就不发该消息、UI 隐藏按钮」（`:128-147`）；同时 bit3 `FILE_GET`、bit7 `HEARTBEAT`、bit8 `FILE_BULK`、bit9 `FILE_RESUME`、bit10 `MTIME` 标「实现后置位/二期置位」（`:135-142`），但 §5 要求心跳判死、§10 要求续传、§13 把 `Get*` 列为 v2 项、G4 要求 500 MB 走 ch3。
- **证据**：能力带参数/强度/偏好/子能力（`rs/libs/base/protos/message.proto:117-123`、`:656-674`）；能力位可绑版本（`frdp/libfreerdp/core/gcc.c:1095-1106`）；RDPGFX 是「版本×flags」二维（`frdp/channels/rdpgfx/client/rdpgfx_main.c:746-788`）。
- **后果**：按规格实现会得到「功能缺失但验收要求全绿」的僵局；以后要表达 codec profile/分辨率/帧率只能为每个组合开一位，位图耗尽就只能改版本号——直接违反 G1。
- **改写（§3.2）**：u64 只做「有/无」快筛；新增 `caps_ext: Vec<Cap>`，`Cap{id: u16, ver: u8, body: bytes}`；每位加 `since_ver`，收端算 `effective_caps = raw & mask_for(proto_version)`；判据依赖的位在 v2 **必须置位**，推迟项从 v2 验收删除。
- **验收**：T5a —— 构造 `caps` 全部置位但 `caps_ext` 未知的 Hello，连接必须正常工作且 `unknown_cap=1`；构造 `proto_version=1` + `CAPS` 新位的帧，老端必须按未置位处理。

### P0-06 版本双真源，且 ALPN 不匹配时 `VersionMismatch` 不可达

- **规格原文**：§3.1「ALPN 是列表，双方取第一个共同项」（`:118-126`）；§4.2 `#[serde(default = "one")] proto_version`（`:209`）；§8 code 4 `VersionMismatch`（`:411`）。
- **证据**：RFB 只把服务端版本当上限、行为绑客户端声明值（`tvnc/rfb-sconn/RfbInitializer.cpp:81-89`）；FreeRDP `MIN(server,client)` + 白名单（`frdp/libfreerdp/core/gcc.c:210-243`）；ALPN 无交集 = TLS 握手失败，应用层拿不到说话机会（`frdp/libfreerdp/core/nego.c:1304-1383`）。
- **后果**：v3 客户端连 v2 服务端时，ALPN 落 2 而 Hello 说 3——没有条款说谁覆盖谁；滚动升级会**静默按 2 运行而 UI 以为自己是 3**，或把「连接失败」误报成网络问题。
- **改写（§3.1/§4.2）**：写死 `effective_ver = min(alpn_ver, hello_ver)`，合法集 `{1,2}`；`Hello.proto_version` 必填；host 在 `Welcome::Ok.proto_version` 回写生效值并权威；不一致时**照 min 继续**而不是拒绝（除 ALPN 无交集）。版本探测前移到 TLS 之前，否则明写「无 code 4」。
- **验收**：T5b —— 构造 ALPN=`opsdesk/2` + `proto_version=3`，服务端必须回 `Ok{proto_version=2}` 且后续全按 2；ALPN=`opsdesk/9` 必须连不上，客户端错误文案不得写成「网络超时」。

### P0-07 没有 QoS 闭环：无 ack、无队列深度、无丢包/解码耗时

- **规格原文**：§6.5 只有 `Ping{seq}`/`Pong{seq}`（`:357-358`）；§9 背压表没有「客户端画得动吗」这一维（`:429-445`）。
- **证据**：RDPGFX ack 带 `queueDepth/totalFramesDecoded`，另有 QoE ack 带 `timeDiffSE/timeDiffEDR`（`frdp/channels/rdpgfx/client/rdpgfx_main.c:837-891`）；RustDesk `TestDelay` 测的是**视频队列前**的排队延迟，并直接喂 ABR（`rs/src/server/video_qos.rs:42-47`、`:104-154`）。
- **后果**：ABR 无输入、卡顿无法归因、HUD 只能靠「客户端数帧」；「高性能」既做不到也验不了。
- **改写（§6.5）**：`Ping{seq, send_ts_ms}` / `Pong{seq, echo_ts_ms, rtt_ms, target_bitrate}`；`FrameAck{frame_id, recv_ts_us, decode_done_ts_us, queue_depth}` 走 ch2 上行；新增 `Stats{fps,bitrate_bps,capture_ms,encode_ms,drop_frames}` 1s 一条（`caps::STATS=14`）。
- **验收**：T1c —— HUD 的 `fps/bitrate/rtt` 与抓包统计一致（±1/±5%/±2 ms）；人为注入 150 ms 排队延迟后 3 s 内码率下降且不出现「降帧不降码率」。

### P0-08 心跳与 500 MB 文件块共用严格串行的 ch0，且 ack 粒度自相矛盾

- **规格原文**：§9「control 流内严格请求-响应，一次一个」（`:433`）；§5「10s 无 `Pong` → CLOSING」（`:282`）；§10.1「`PutChunk` × n … `Ok`（每 1 MiB 或 8 块回一次）」（`:459`）。
- **证据**：RustDesk 把 `biased`（视频优先）注释掉，原话就是「大文件传输时 `test_delay_timer` 失败」（`rs/src/server/connection.rs:739-741`）。
- **后果**：「严格一次一个」与「每 1 MiB 才回 Ok」不能同时成立（500 MB = 8000 个 64 KiB 块 / 500 个 1 MiB ack）；更重要的是**规格没规定 `Ping` 与 `PutChunk` 的交错**——客户端把上传写成「发 8 块再收 ack」时 `Ping` 排在 8 个块后，写成「只在块之间插 `Ping`」时心跳全程正常。两种实现都合规，现场行为不可预期。
- **改写（§9/§5）**：`Ping` 走独立 `channel 5`（uni），或写死「`Ping` 可跨请求插队」；`PutChunk` 改窗口 8 的流水确认（`window=8`，服务端回 `Ack{received_upto}`）。
- **验收**：T3b —— 500 MB 上传全程 `Ping` 的 p99 ≤ 100 ms，连接不进入 CLOSING；`Ack` 到达间隔 ≤ 8 块。

### P0-09 未知 channel：§2.2 说「drain 到流结束」，§12 C6 说「握手即拒」

- **规格原文**：§2.2 注「未声明的 channel（≥4）：**必须 drain 到流结束**（TCP 读到该通道 EOF 不可能，故按"读掉该帧+计数"处理）」（`:83`）；§12 C6「未知 channel id（如 9）→ 握手即拒 `ProtocolError`」（`:547`）。
- **证据**：上游对未知内容一律「帧长权威 + 跳过 + 告警」，从没有「无限 drain」（`frdp/libfreerdp/core/rdp.c:1426-1429`；`frdp/libfreerdp/core/capabilities.c:4658-4677`）。
- **后果**：两份实现一个拒一个 drain，互不兼容；drain 无上限 = 一条流就能让服务端读 32 MiB×N。
- **改写（§2.2/§12）**：统一为——**握手阶段**未知 channel 直接 `ChannelRejected{ProtocolError}`；**已建立流**上的未知帧按 `len` 跳过并计数，单流跳过上限 1 MiB/30 s，超限关流。
- **验收**：C6' —— 未知 channel 9 在 `ChannelHello` 阶段被拒且 control 流不受影响；已建立流上注入 10 个未知帧，连接存活、`unknown_message=10`。

### P0-10 「每通道首条消息必须是 Hello」与「TCP 只做一次挑战」互相矛盾

- **规格原文**：§2.4「每个通道首条消息必须是 `Hello`（含 channel 字段）」（`:110`）；§4.1「TCP 兜底只有一条连接：**一次完整挑战即可**，后续通道用 `channel` 前缀区分，不需要 ChannelHello」（`:202`）；§4.2 又定义了 `ChannelHello`（`:236`）。
- **证据**：这是纯文本矛盾，无需上游；同类设计里 FreeRDP 的 MCS 通道加入是独立 PDU（`frdp/libfreerdp/core/mcs.c`），不存在「每通道再来一次鉴权」。
- **后果**：实现者会写出两种不互通的东西（一种每通道 Hello，一种只一次），联调时表现为「第二个通道永远握不上手」。
- **改写（§2.4/§4.1）**：QUIC：每流首消息 `ChannelHello{channel,session_id,token,proto_version}`；TCP：每连接**一次** `Hello`，通道仅由 `[u8 ch]` 前缀区分，**禁止** `ChannelHello`。删掉 §2.4 那句「每个通道首条消息必须是 Hello」。
- **验收**：C1' —— QUIC 四流各自 `ChannelHello` 均 `Accepted`；TCP 上第二条通道只发 `[ch][payload]` 即被正确处理。

### P0-11 `--legacy-tcp` 明文与「v2 不再接受明文」直接冲突

- **规格原文**：§3.4「**v2 不再接受明文**。过渡期给 `--legacy-tcp`（默认关）只用于一次性迁移，且启动打警告」（`:167`）；§13 序 1「v1 明文客户端需 `--legacy-tcp` 过渡」（`:568`）。
- **证据**：上游踩过「身份校验失败就 fall back to non-secure」的坑（`rs/src/client.rs:1688-1698`、`:1755-1763`），所以这条正是要 fail-closed 的地方。
- **后果**：只要允许明文，运维网里就一定有人开；而「启动打警告」不是判据。
- **改写（§3.4/§13）**：`--legacy-tcp` 写死三条件——①仅 `127.0.0.1` 或显式 `--i-understand-plaintext`；②该连接 `Welcome::Ok.caps` 清零所有写位；③审计行 `legacy_plaintext=true` 且 UI 常驻警告。默认**拒绝**明文。
- **验收**：T6a —— 非回环 + 无显式开关时明文连接被拒；带开关时写操作全 `Denied`、审计有标记。

### P0-12 未鉴权阶段无配额、无消息上限，「8 条才断」等于白送资源

- **规格原文**：§2.3 `len ≤ 32 MiB`（`:89`）；§5「状态外收到消息只记日志并忽略；连续 8 条越界消息才断连」（`:269`）；§4.4 只有超时表（`:255-263`）。
- **证据**：RustDesk 未鉴权全局 64 槽、每地址 16、单消息 128 KiB、宽限 180s，注释算过「1 GiB → 8 MiB」（`rs/src/server/connection.rs:85-105`）；帧上限默认 0x3FFF_FFFF 但预分配封顶 256 KiB（`hbb/src/bytes_codec.rs:6-8`、`:65-74`）。
- **后果**：一条未鉴权连接就能让服务端按 32 MiB 分配并「免罚」8 次；无连接数上限时是直白的远程内存 DoS。
- **改写（§4.4/§5）**：新增 `max_unauth_conns=64`、`max_unauth_conns_per_ip=8`、`max_unauth_frame=128 KiB`、`login_grace=30s`；超限回 `Busy`(6)；未鉴权阶段收到非 `Hello` 帧**立即** `ProtocolError`，不适用 8 条阈值。
- **验收**：C9 —— 100 条未鉴权连接并发，服务端 RSS 增量 ≤ 8 MiB；第 65 条收到 `Busy`。

### P0-13 身份条款只有一句原则，`host_fp_short` 不入签名

- **规格原文**：§3.4「身份与角色仍由应用层 ed25519 挑战裁决」（`:157`）；§4.2 `Auth{sig_b64 = ed25519(nonce)}`（`:220`）；token 绑定 `(session_id, channel, public_key, peer_addr)`（`:201`）。
- **证据**：上游把 `dtls_fingerprint` 与 `kx_version` 一起签进 `SignedId` 并 fail-closed（`rs/src/client.rs:1705-1719`；`rs/src/server.rs:289-305`）。
- **后果**：TOFU 首连窗口里，中间人可同时替换证书与公钥并「首次信任」；`host_fp_short` 明文回传等于装饰。
- **改写（§3.4.1 新增）**：`sig = ed25519(nonce ‖ session_id ‖ host_fp_short ‖ caps)`；token 绑定扩到 `(session_id, channel, public_key, peer_addr, host_fp_short)`；校验失败回 `HostFingerprintMismatch`(3) 并**断开**。
- **验收**：T6b —— 伪造证书 + 伪造 `host_fp_short` 的首连必须被拒；`Auth` 签名改一位则验签失败。

### P0-14 通道 2/3 的请求与答复没有关联 id，且 ch3 每块重复 `name`

- **规格原文**：§2.3 ch3 `kind=1 → [u64 offset][u16 name_len][name][u32 data_len][data]`（`:101`）；§6.4 `PutChunk{offset,data}` 在 ch0、`FILE_BULK` 时改走 ch3（`:338`）；§10.1 不描述 ch3 的语义（`:450-462`）。
- **证据**：RustDesk 文件块带 `file_num/blk_id` 由任务标识，不带路径（`rs/libs/base/protos/message.proto:452-458`）；v2 自己说「`task_id` 由流的生命周期承担，不需要在消息里带」（`docs/39:80`），却又在每块里塞 `name`——自相矛盾且浪费。
- **后果**：同一文件多块无法校验归属；每块重复 20–260 B 路径；`Frame` 请求与 ch2 帧同样无 id（见 P0-02）。
- **改写（§2.3/§10.1）**：ch3 `kind=1` 改为 `[u64 offset][u32 data_len][data]`，`name` 只在 `PutStart`（走 ch0）出现一次；ch2 帧头带 `frame_id` 与 `request_id`（见 P0-02）。
- **验收**：T3a 复用 —— 500 MB 上传中随机丢弃并重发一块，服务端能按 `offset` 续接且不产生第二个文件。

---

## 4. P1：重要但不阻断（15 条）

| # | 缺什么 | 现状/证据 | 改法 | 关联 |
|---|---|---|---|---|
| P1-01 | 脏区/矩形 | 每帧全屏 JPEG（§2.2）；TightVNC 用区域合并 + 一次更新多矩形（`tvnc/desktop/UpdateKeeper.cpp:40-54`；`tvnc/fb-update-sender/UpdateSender.cpp:490-559`） | `FrameHeader.rect_count` + `Rect{x,y,w,h}`；静态桌面不重发 | B5/T1d |
| P1-02 | 光标通道 | 无；上游 `CursorData/CursorPosition`（`rs/libs/base/protos/message.proto:317-331`） | channel 4 `cursor`；帧头 `CURSOR_EXCLUDED` | B10/T1f |
| P1-03 | codec 协商与 H.264/硬编/IDR | 只 JPEG q70；上游四元组协商 + 版本×flags（`rs/.../message.proto:117-123`；`frdp/channels/rdpgfx/client/rdpgfx_main.c:746-788`） | `CodecCaps` + `VideoReady{codec,profile}` + `RequestKeyframe`（只重建 IDR，不重建 encoder） | B4/T1c |
| P1-04 | 音频 | 四通道无音频；上游 Opus 10 ms 包、积压只丢音频（`rs/src/server/audio_service.rs:24`、`:133`） | channel 5 `audio` + `caps::AUDIO` | 通用 |
| P1-05 | 多屏/DPI/裁剪 | `Displays{id,x,y,w,h,primary}`；上游有 `scale/orig/online/cursor_embedded`，屏可为子矩形（`rs/.../message.proto:38-48`、`:605-621`） | `DisplayInfo` 扩展 + `FrameRequest.rect` + `InputEvent.monitor` | B3 |
| P1-06 | 剪贴板多格式/回环 | 仅 text ≤1 MiB「超出截断」；上游 7 格式 + seq/owner（`rs/.../message.proto:338-358`；`rs/src/clipboard.rs:283-289`） | `ClipItem{format,data}` + `seq/owner`；超限拒绝（E-14） | 通用 |
| P1-07 | 会话续接 | 「断开即结束」+ token 60s；ARC cookie / resume ticket（`frdp/libfreerdp/core/info.c:246-259`） | `ResumeTicket` 300s + session/conn 解耦 | B8/T4a |
| P1-08 | 每请求超时/未知请求语义 | 无；新请求到老端会被忽略且客户端永久等待 | 写死 per-message timeout（默认 5s）与 `Unsupported` 答复 | 演进 |
| P1-09 | 错误分层 | 一张平表，无「可重试/需用户介入」；上游三层 + 客户端策略表（`frdp/libfreerdp/core/nego.c:120-143`；`rs/src/client.rs:4473-4498`） | `ErrorClass` + `retry` + `need` + `help_url`；`reason` debug-only | UI 文案 |
| P1-10 | TCP 兜底降级契约 | 单连接 4 通道无优先级；300 KB 帧 @0.6 MB/s ≈0.5 s（`hbb/src/stream.rs:9-14`） | TCP 模式：帧 ≤256 KiB、`frame_q=1`、fps/分辨率上限、文件并发 1、input 短写 flush | B1/B6 |
| P1-11 | QUIC 参数 | `receive_window` 写反、缺 MTU/ack/uni 上限、keep_alive 1s（`quinn/src/config/transport.rs:362-389`） | 重写 §9/§14.2 参数表：`stream_receive_window=8 MiB`、`initial_mtu=1200`、`keep_alive=15s`、`SO_RCVBUF=4 MiB`、BBR+回退判据 | B4 |
| P1-12 | 承载/中继预留 | `Hello` 无 `carrier/relay_id`；上游部署面独立一层（`hbb/protos/rendezvous.proto:164-206`） | 只留位不实现：`carrier/relay_id/endpoint_v6` + `caps::CARRIER` | 「通用」定位 |
| P1-13 | 文件续传/分页 | 整文件 sha + `.meta`；`List{dir}` 无分页（§10.3/§6.4） | 块级 digest + `List{offset,limit}` → `next_offset/total` | B7 |
| P1-14 | 压缩禁令过宽 | §0.2「不做协议层压缩」；上游 zstd 只用于剪贴板/光标/终端（`hbb/src/compress.rs:7-39`），RFB 的 zlib 省的是位图块 | 允许 ch3 文件块按阈值 zstd（`payload ≥ 4 KiB && ratio < 0.9`），视频永不走协议层压缩 | B7 |
| P1-15 | 注入回执 | `Input → Ok/Denied` 把「已受理」伪装成「已注入」；上游只日志（`rs/src/server/input_service.rs:1377-1392`） | `InputStatus{seq,code}` + `InjectFailed=26` | 可运维 |

---

## 5. P2：规范卫生（12 条）

| # | 问题 | 位置 | 处理 |
|---|---|---|---|
| P2-01 | `Accepted` 两处定义不一致（§6.4 带 `serde(default)`，§6.6 不带） | `:349-350` vs `:368` | E-07 统一为带 default |
| P2-02 | `Response::List_(Vec<DisplayInfo>)` 变体名带下划线 | `:371` | 改名 `DisplayList`（wire 名同步登记进附录 B） |
| P2-03 | 宿主侧状态机缺 `AUTHENTICATING` | `:275` | 补 `CONNECTED → CHALLENGED → READY` 三态与每态允许消息 |
| P2-04 | 兼容矩阵缺场景：未知通道/流洪泛、半帧、TLS 失败、证书轮换、cap 组合、未知响应 | §12 `:540-554` | 增 C9–C14 |
| P2-05 | 判据不可测：G3「<50ms」无时间戳、G4「≥92%」无丢包模型 | `:28-29` | E-02；改用 §2.1 的 B1–B10 |
| P2-06 | 「173 个测试 + 新增 12 个」未核；`crates/opsdesk-ui/tests/fixtures/proto/` 不存在 | `:542`、`:556` | 标注「待核」；先建目录再加 fixture |
| P2-07 | §8「新增从 20 往后排」与 20–25 已被文件错误占用冲突 | `:425` | 改成「文件域 20–39，其它域 40+」 |
| P2-08 | §14.3 估算 10–13 天完成 QUIC+TLS+四流+TOFU（工程判断） | `:630-637` | 拆成「能连通」与「可验收」两档，后者按 §7 路线图重估 |
| P2-09 | token「可多次使用，用完即弃」自相矛盾 | `:200` | E-11 写死一次性/重试规则 |
| P2-10 | 术语「会话 = 一条连接」与多流/续接冲突 | `:53` | 拆 `session_id`（host）与 `conn_id`（连接） |
| P2-11 | rustls 开了 `tls12` feature，与「TLS 1.3」并存 | `:592` | E-09 写死 `protocol_versions=[TLS13]` |
| P2-12 | 错误码 11–19 空洞无说明 | `:403-425` | 注明「预留给身份/承载」 |

---

## 6. 与相邻文档的一致性

### 6.1 `docs/36-ui-requirements-spec.md` 要改的判据

| 判据 | 现写法 | 评审后 |
|---|---|---|
| UI-22 | HUD 帧率/码率「与被控端推流统计一致」 | 改为「`FrameAck` 统计一致」；HUD 增 `codec` 与 `queue_ms`（D-UI-10 的「等 H.264 再加画质档」提前到 v2.2） |
| UI-24 | 拔网线 10s 内显示断线并重连 | 加「重连走 `ResumeTicket`，≤150ms 恢复续流；无 ticket 才回完整握手」 |
| UI-19 | `Frame{monitor}` 语义确认 | 改为 `FrameRequest{monitor, rect, max_fps, max_bw_kbps}`，并显示实际选中的 codec |
| HUD 八段 | 分辨率/帧率/码率/RTT | 增 `codec`、`queue_ms`；RTT 用 `Pong.rtt_ms` 而非一次 Ping |

### 6.2 `docs/38-protocol-vs-landesk.md` 的结论修正

38 号 §3 把差距归为「下载方向/加密/Ping/版本/续传/mtime」六件，并称「这四件补上就超过 LDesk 的纸面设计」。**这个判断偏了**：本轮考古显示，真正的差距在**媒体面与 QoS**（RustDesk 的 ABR 控制器 1300+ 行、RDPGFX 的 ack/QoE 两套 PDU），而 38 号把「不迁 protobuf」的理由建立在「性能不是瓶颈」上——那个前提与 1080p 实测字节数（文字场景 443.5 KB/帧）冲突。**不迁 protobuf 的结论仍可保留**（JSON 可读性的收益真实），但理由要改成「消息层不构成带宽瓶颈；构成瓶颈的是文件块编码与媒体帧格式，这两处必须二进制」。

---

## 7. 路线图：从 v2 到「高性能通用」

> **关键工程洞察**：channel 2/3/4/5 都是 v2 新增，v1 客户端**不会去连**（§2.2）。所以现在重定义这些通道的载荷格式**不欠兼容债**；真正不能动的是 channel 0/1 的既有 JSON 变体（只能加字段/加变体）。P-0（未知消息容错）必须最先做，否则 ch0 上一条新消息都上不去。

| 阶段 | 内容 | 协议变更 | 验收（数字） | 估算 |
|---|---|---|---|---|
| **A. v2.1 勘误 + 帧协议** | E-01…E-14 全部；P-0 三态读；`FrameHeader`/`FrameRequest`/`FrameAck`/`RequestKeyframe`；ch5 heartbeat；未鉴权配额；TCP 降级契约 | 改 ch2 载荷（新增通道，不欠债）；ch0 加 3 条消息 | 1080p ≥15 fps；ack 覆盖 100%；500 MB ≥99% 线效率；未知消息容忍 C4' 全绿 | 1.5–2 周 |
| **B. v2.2 编码与交互** | `CodecCaps` + H.264 硬编 + IDR-only；脏区 + 光标通道；输入 datagram + scancode/mods/rel + `InputStatus`；剪贴板多格式；`List` 分页；块级 digest；音频 | 新增 ch4/ch5；ch0 加 6 条消息；caps 扩 | 1080p60 ≤8 Mbps；静态 ≤100 kbps；2% 丢包下输入 p95 ≤50 ms；光标 60 Hz | 2–3 周 |
| **C. v3 通用** | `ResumeTicket`；`carrier/relay_id` 预留；多客户端 share 策略；剪贴板文件；TLV 扩展注册表；错误分层 | ch0 加字段/消息；ALPN `opsdesk/3` | 重连 ≤150 ms；中继路径消息不变；两会话共享/抢占语义可测 | 3–4 周 |

> 阶段 A 的所有条目都是「改一份还没实现的规格」的成本，不是改线上协议的成本；阶段 B 起才有真正的编码器工程。
>
> **落地**：V3 设计稿已按本路线图落成 —— [`41-protocol-spec-v3.md`](41-protocol-spec-v3.md)（`status: draft`，待评审）。

---

## 8. 复现与核对

```powershell
# 1) 只读边界：上游是源码快照（无 .git），本轮未写入；opsdesk 侧只应有 docs/ 变更
git -C D:\dev_ai\opsdesk status --short

# 2) 关键行号抽查（本评审抽了 12 处）
Select-String -Path C:\Users\Hugh\.cargo\registry\src\*\quinn-proto-0.11.15\src\config\transport.rs -Pattern 'receive_window: VarInt::MAX|CubicConfig::default|keep_alive_interval: None'
Select-String -Path D:\dev_ai\_upstream\rustdesk\src\server\connection.rs -Pattern 'biased; // video has higher priority'
Select-String -Path D:\dev_ai\_upstream\rustdesk\src\server\video_service.rs -Pattern 'timeout_millis = 3_000'
Select-String -Path D:\dev_ai\_upstream\freerdp\libfreerdp\core\gcc.c -Pattern 'MIN\(serverVersion, clientVersion\)'
Select-String -Path D:\dev_ai\opsdesk\crates\opsdesk-ui\src\infra\wire.rs -Pattern 'serde_json::from_slice'
Select-String -Path D:\dev_ai\opsdesk\crates\opsdesk-ui\src\window\session\mod.rs -Pattern 'timer\(std::time::Duration::from_millis\(250\)\)'

# 3) 证据条数核对（明细 → 本评审）
Select-String -Path docs\lessons\*.md -Pattern '^\| [A-Z][0-9]{2} \|' | Group-Object Filename | Select-Object Name,Count
```

核对结果：四份明细共 `24+23+25+22(+1 分支裁决)` 条，需真机 `6+7+5+6` 条；本评审引用 73 条，未引用的 21 条留在明细里作背景（不重复计数）。另：`serde_json` 膨胀实测（临时工程，64 KiB 块）——混合字节 233,985 B（3.57×）、全 `0xFF` 262,145 B（4.00×）、全 `0x00` 131,073 B（2.00×）。

---

## 9. 未覆盖项（必须真机才能定论）

1. 250 ms 定时器 + 阻塞取帧的真实端到端帧率（双机 5/20/60 ms RTT）。
2. 真实 Windows 桌面（IDE/浏览器/文档）的 1080p q70 帧字节数（当前 443.5 KB 来自合成图）。
3. 2% 随机丢包下 QUIC 流 vs datagram 的输入 p95 差异。
4. `stream_receive_window=8 MiB × 16 bidi` 的常驻内存上界。
5. `--legacy-tcp` 打开后写位清零是否真的覆盖所有写路径（需审计）。
6. 中继/打洞路径下 `carrier` 预留是否够用（等阶段 C）。

---

## 附录 A：14 条勘误与 21 条提案

- **勘误（立即生效）**：`docs/39-protocol-spec-v2.md` **附录 C.1**，编号 E-01…E-14。这些是「自相矛盾 / 算术不可能 / 静默数据损坏」，不需要设计决策，实现直接按勘误执行。
- **提案（待批准）**：同文 **附录 C.2**，编号 R-01…R-21。这些是设计修订，批准后逐条落到附录 B 并标注生效版本。

## 附录 B：评审自己承认的两处判断修正

1. 我在 §2.1 用「文字场景 443.5 KB/帧」推出 36 Mbps/会话——这个数来自**合成图**（纯黑底 + 密排文字），不是真实 IDE 截图；方向可信，绝对值要等真机复测（§9 第 2 项）。
2. 我一度想把「channel 0 严格串行会饿死心跳」写成必然结论；复核后发现客户端可以在块之间插 `Ping`，所以真正的问题是**规格没有规定交错规则**，而不是物理必然。P0-08 已按「未规定」表述。

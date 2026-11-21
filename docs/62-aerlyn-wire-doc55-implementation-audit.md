---
type: audit-report
status: applied-code
date: 2026-11-19
audience: 协议库维护者
scope: crates/aerlyn-wire（0.5.0 审计 → 0.6.0 复核 → 0.6.1 固化前终审 → 1.0.0 冻结）
audited-against: docs/55-aerlyn-wire-vs-upstream-direct-connect.md; docs/45-protocol-spec-v4.md @ 0.5.0 tag 2a8c38f; docs/65-aerlyn-wire-requirements-from-code.md; 0.6.0 复核 @ c32bf6d; 0.6.1 终审 @ c753ed6
method: 源码逐条核对 + cargo test 实测
---

# aerlyn-wire 对照 docs/55 的实现审计

状态：**2026-11-19 审计快照**。本文只回答一个问题：docs/55 里写在 `aerlyn-wire` 账上的能力，有多少真在 `crates/aerlyn-wire` 内成立？"设计过"不算"已实现"，"外层 crate 实现了"也不算本 crate 实现了。§6.1 记录后续实现；当前结论以 §6.1 为准。

结论先说（**审计时**）：**四项核心能力成立、五处记账错位、三处数字/口径漂移、六处实现缺口**；其中 F2/F7/TLV/R5/R7 与多帧重组已在 §6.1 关闭。

- 成立：八平面独立复用、credit 真背压、位图乱序续传、块级+全文件双摘要的**线格式**。
- 记账错位：zstd(3)、压缩率阈值、SHA-256 计算与原子改名都在 `opsdesk-service/src/file_stream.rs`，不在本 crate。
- 口径漂移：DATAGRAM 片数上界（64 vs 1024）、control 类型数（49 vs 53）、resume 之外还有一个 60 s token TTL。

## 0. 复现

```bash
cargo test -p aerlyn-wire --all-features --offline
```

当前结果（2026-11-19 本机实测）：

```text
aerlyn-wire: 185 unit passed; tests/plane_loopback.rs 1 passed;
             tests/spec_consistency.rs 6 passed; tests/v4_flow.rs 5 passed
合计:        194 passed, 0 failed；doc-tests 0
```

> docs/51:25 已同步为 185 unit / 306 全仓（工作树 F2/F7/TLV/R5/R7 与 R6/R8/R9/R10 修订后）。

范围边界：本 crate 是**纯逻辑 crate**——`lib.rs:1-8` 明文"只做纯逻辑（无 IO、无编码器依赖）；真实 QUIC/TCP 由 opsdesk-net 实现"。因此凡是"真实连接上的行为"（R1 TransportConfig、R2 多流、R3 黑磖检出、R9 共享编码器）都不在本文判据内。

## 1. docs/55 声明 → 实现判定

以下表格是**审计时快照**；F2/F7/TLV/R5/R7 与多帧重组当前状态见 §6.1。

| # | docs/55 声明 | 实现实况 | 判定 | 证据 |
|---|---|---|---|---|
| 1 | 分帧 ch0=`[u32 len][JSON]`，ch1–7 为 9 B 头 | 一致；另有 control 1 MiB / handshake control 128 KiB / frame 16 MiB 上限 | ✅ | `src/channel.rs:21-25` |
| 2 | 8 平面 ch0–ch7 | `CH_CONTROL=0` … `CH_CLIPBOARD=7` | ✅ | `src/channel.rs:12-19` |
| 3 | 视频头 36 B | 固定段 36 B + 每 rect 8 B（`36+8N ≤ 255`）→ 最多 27 rect | ✅（需脚注） | `src/media.rs:9-13`、`src/media.rs:153-173` |
| 4 | 脏矩形 ≤27 rect | `MAX_RECTS=27`，超限 encode 报错 | ✅ | `src/media.rs:13`、`src/media.rs:157` |
| 5 | 帧标志 KEY/CURSOR_EXCLUDED/LAST_FRAG/INTRA_REFRESH/REGION/3 bit layer | 位定义与 `LAYER_SHIFT=5`/`LAYER_MASK=0b111` 一致 | ✅ | `src/media.rs:15-23` |
| 6 | 握手 2 RTT（Challenge+Welcome 同航班） | 服务端先连续写 Challenge+Welcome 再读 Auth；Auth 失败补 Bye 12 | ✅ | `src/handshake.rs:239-287` |
| 7 | 七段签名转录 | `transcript()` 逐段吻合，`ALPN_MAJOR=4` | ✅ | `src/handshake.rs:81`、`src/handshake.rs:94-117` |
| 8 | 版本区间协商 + 49 类型未知保留 | **已改为单值版本** `Hello.version: u16`，不等即 Bye 1；未知 control 保留在 `ControlMessage::Unknown{type_name, raw}`；`CONTROL_MESSAGE_TYPES` **53 条** | ⚠️ 数字与语义双漂移 | `src/message.rs:27/52/71`、`src/message.rs:279-320`、`src/message.rs:381-435` |
| 9 | DATAGRAM ≤1100 B / 帧 ≤64 片 + `SliceNack{missing_bitmap u64}` | 1100 B ✓（含 20 B 头）；**DATAGRAM 路径上界 1024 片**，64 片属 `fragment.rs` 可靠流；u64 位图只能表达 64 片 | ⚠️ 口径混用 + 上界不匹配 | `src/video_datagram.rs:13-20`、`src/fragment.rs:12-14`、`src/plane.rs:308-320` |
| 10 | 无 FEC | 全 crate 无 FEC/parity 代码 | ✅（与 R7 待办一致） | `grep -i 'fec\|parity' src/` 无命中 |
| 11 | 文件块 1 MiB（64 KiB–4 MiB），credit 8 块 = 8 MiB | 常量与 `FileWindowConfig::with_block` 区间校验一致 | ✅ | `src/transfer.rs:12-22`、`src/transfer.rs:145-152` |
| 12 | 位图续传 LSB-first、`FileResumeHint` 12 B | `FileBitmap` LSB-first 有专测；hint 结构 12 B | ✅ | `src/transfer.rs`（`file_bitmap_is_lsb_first_and_rejects_padding_bits`）、`src/plane.rs:154-178` |
| 13 | 每块 SHA-256 + FileEnd 全文件 SHA-256 → 原子改名 | **不在本 crate**：只校验摘要长度（offer 0 或 32；accept 块数×32）；文件头明写"不读文件、不压缩、不校验 SHA-256" | ❌ 记账对象错 | `src/transfer.rs:1-4`、`src/transfer.rs:306`、`src/transfer.rs:344-356`、`src/transfer.rs:744` |
| 14 | zstd level 3、压缩率 <0.9 才发 | 只有 `FileChunkZstd{offset,uncompressed_len}` 线格式与 `FileOffer.compress: bool` 透传 | ❌ 记账对象错 | `src/plane.rs:128-152` |
| 15 | Opus 48 kHz/10 ms、RED ≤3 包、抖动 20–200 ms 目标 50 ms、EWMA 0.875/0.125 | 常量与 `push()` 逐项吻合（第 5 包起 0.875/0.125，`target=50+2*jitter` clamp 20..200） | ✅ | `src/audio.rs:9-21`、`src/audio.rs:122-165` |
| 16 | 剪贴板 5 格式 / 单 16 MiB / 总 64 MiB / credit 4 | 256 KiB 块、credit 4、`MAX_CLIP_BYTES=16 MiB` ✓；**格式是 `u16` 透传，值域未定义**；**无"总 64 MiB"聚合预算** | ⚠️ 部分未落地 | `src/transfer.rs:20-22`、`src/data.rs:342-368`、`src/control.rs:264-293` |
| 17 | 输入批 ≤16 事件、队列 4096 丢旧 | `MAX_INPUT_EVENTS=16`、`INPUT_QUEUE_CAPACITY=4096`；视频队列 1 整帧、光标 4 | ✅ | `src/data.rs:6`、`src/backpressure.rs:9-15` |
| 18 | Resume 票据 TTL 300 s | `ResumeTicket::TTL_MS=300_000`；四态错误（Unknown/SessionMismatch/NonceMismatch/Expired/AlreadyUsed）可区分重放 | ✅（另有未记录的 60 s `ChannelHello` token TTL） | `src/control.rs:361`、`src/tickets.rs:11-70`、`src/machine.rs:151-153`、`src/timeouts.rs:TOKEN_TTL_MS` |
| 19 | Resume 不承载视频在途 | `snapshot()` 只带 `video: Option<VideoSession>` 配置态；`accept_resume` 拒绝超前 frame_id/input_seq | ✅ | `src/machine.rs:191-232` |
| 20 | `control.rs` Ping/Pong 无定时器 | crate 内零定时器（时间全部注入）；收 Ping 自动回 Pong 并 `sample_rtt` | ✅（"全仓"已过时） | `src/machine.rs:474-490`、`src/control.rs:321-329` |
| 21 | 五编码 + RAW 兜底、有序偏好、profile/chroma/bit-depth/fps/码率全协商 | `select_codec` 逐条实现；无交集落地 RAW，否则 `NoCommonCodec` | ✅ | `src/codec.rs:24-45`、`src/codec.rs:276-390` |
| 22 | 扩展容器 TLV | `ext.rs` 完整（≤64 项 / 4096 B / tag 去重 / 未知跳过），但**未嵌入任何消息**：`Hello.caps_ext`、`Welcome.extensions` 恒 `Vec::new()`，转录里 `sha256(caps_ext)` 为常量 | ⚠️ 死路径 | `src/ext.rs:1-20`、`src/handshake.rs:129-201`、`src/handshake.rs:203-287` |
| 23 | R9 4 viewer 共享编码器 | service 侧（`ViewerSet`），与本 crate 无关 | ➖ 不适用 | docs/55:261 自述 |

判定口径：✅ = 声明与实现一致且有可执行证据；⚠️ = 部分成立或数字/语义已漂移；❌ = 能力不在本 crate；➖ = 不属于本 crate 范围。

## 2. 审计时建议修订 docs/55 的七处（F1–F7）

以下 F1–F7 是审计时快照；F2/F7 已于 §6.1 关闭。

- **F1 片数上界混用**：docs/55:95 的"≤64 片"是 `fragment.rs:14` 的**可靠流**切片上限；DATAGRAM 路径是 `video_datagram.rs:20` 的 `MAX_VIDEO_FRAGMENTS=1024`（约 1.05 MiB/帧）。两条路径必须分列。
- **F2 `SliceNack` 覆盖面不足**：`plane.rs:308-320` 的 `missing_bitmap: u64` 只能表达 64 片，与 1024 片上界不匹配 → 大帧丢片只能整帧 KEY。这是**设计缺口**，不是文档笔误。
- **F3 "49 类型"过时**：注册表实测 **53 条**（`message.rs:381-435`）；docs/51:57 又写"52 个"，两份文档各差 1–4 个。
- **F4 "版本区间协商"已被 R4 推翻**：现为单值 `version: u16`，不匹配即 `Bye 1`；真正的兼容闸门是 `caps_required` 位掩码（`handshake.rs:203-230`）。docs/55:225 仍标"已解，保持"。
- **F5 zstd/SHA-256/原子改名记账错位**：本 crate 只有线格式与窗口逻辑（`transfer.rs:1-4`、`transfer.rs:744` 明文声明）；实现是 `opsdesk-service/src/file_stream.rs`（docs/51:66 记对了）。docs/55:118/119 需标注"线格式在本 crate，实现在 service"。
- **F6 "36 B 视频头"需脚注**：固定段 36 B，实际帧头 = 36 + 8×rect（≤27 rect）。
- **F7 剪贴板"总 64 MiB"无实现**：只有单条 `MAX_CLIP_BYTES=16 MiB`；无聚合预算计数器；5 格式只是 `ClipItem.format: u16` 透传，值域定义不在本 crate。

## 3. 审计时实现缺口（均已于 §6.1 关闭）

1. **FEC（R7）零代码**：与 docs/55 R7 待办一致；当前抗丢包完全依赖 QUIC 重传 + 片上界。
2. **R5 自适应未做**：块大小由 `FileOffer.block_size` 固定下发，credit 恒 8，无 BDP 估算、无与块大小反比调整（`transfer.rs:136-180` 全是固定几何）。
3. **剪贴板聚合预算缺失**（同 F7）。
4. **TLV 扩展未接线**（同 #22）：前向兼容能力停在纸面。
5. **`VideoReassembler` 同时只跟踪一帧**（`fragment.rs:102-110`）：乱序宽容只在同帧内成立，跨帧乱序丢弃旧帧。对 2 RTT 单流够用，与"帧级 ABR + 多层"组合时需要显式约束或改小窗口。
6. **crate 内零定时器是设计而非缺陷**：超时表在 `timeouts.rs:9-23`（连接 3 s、TLS 3 s、Hello-Challenge 2 s、Auth-Welcome 3 s、ChannelHello 1 s、control 请求 5 s），触发责任在调用方；`PlaneIo::recv_timeout` 只是薄封装。docs/55 R3 那行"全仓无定时器"应改为"crate 内无定时器，心跳在 `opsdesk-client-core/src/heartbeat.rs`"。

## 4. 工程质量判定

- **测试密度**：182 单测覆盖 30 个模块；集成侧三层——`tests/plane_loopback.rs`（六平面往返）、`tests/v4_flow.rs`（协商/切换/RAW 回落/未知 control）、`tests/spec_consistency.rs`（解析 docs 正文当夹具）。
- **`tests/spec_consistency.rs` 是本次审计里最有价值的资产**：用 `include_str!` 把 docs/45/51/52/53 拉进测试，比对 `CONTROL_MESSAGE_TYPES`、struct 字段名、固定头 LEN、错误码表 → docs/45 与代码的漂移会被 CI 拦住。**但 docs/55 是纯散文对比报告，没有任何可执行校验**，所以 F1–F7 只能靠人工审计发现。建议把 docs/55 的定量列（片数上界、类型数、双摘要归属）抽成表格进 `spec_consistency`。
- **纯逻辑约束守得干净**：`transport.rs` 只有 `trait Connection`；`transfer.rs`/`payload.rs` 明写不做 IO/压缩/哈希 → 边界清晰，代价是"能力归属"容易被误记。
- **前向兼容走对了路**：未知 control 保留 `raw` JSON 再回序列化（`message.rs:291-317`），未知二进制帧 `Unsupported` 跳过并计数、连续 1024 条才断（`plane_io.rs:32`）。这比版本区间协商更抗漂移。

## 5. 本审计未覆盖（不做过度声称）

- 真实 QUIC 行为（keep_alive / idle / 流数 / `TransportConfig`）在 `opsdesk-net`；docs/55 R1/R2 的实测数字（95 s 空闲、339.6 MB/s、video p95 282 µs）无法从本 crate 证伪。
- zstd level 3、"压缩率 <0.9 才发"、块级/全文件 SHA-256 的执行路径在 `opsdesk-service`；本 crate 只能证明**线格式与长度校验存在**。
- R6 抖动基线：crate 内无显式"归零"API，`first_arrival_us` 只在首包写入（`audio.rs:124-125`），但抖动估计是双向 EWMA，会随 lateness 下降而回落，不存在单向上锁；若 docs/55 R6 指显式清零则未实现，影响面需 service 侧实测定论。
- 冻结状态不在本文范围：1.0.0 仍为 `freeze=blocked-user-approval`（docs/57），本文不构成冻结依据。

## 6. 修订状态

2026-11-19 已把 F1–F7 落到 `docs/55-aerlyn-wire-vs-upstream-direct-connect.md`：

- F1/F2：可靠流 ≤64 片与 DATAGRAM ≤1024 片分列；`SliceNack` 的 u64 位图只覆盖 64 片、DATAGRAM 大帧丢片只能整帧 KEY，标为设计缺口。
- F3：control 类型数统一为 **53**；同步 `docs/51-aerlyn-wire-implementation-status.md` 的 185 unit / 53 类型。
- F4：改为单值 `version` + `caps_required`，删除“版本区间协商”。
- F5：zstd、块级/全文件 SHA-256、原子改名的执行位置标注为 `opsdesk-service/src/file_stream.rs`；`aerlyn-wire` 只负责线格式与长度校验。
- F6：视频头改为“36 B 固定头 + 8 B/rect（≤27 rect）”。
- F7：剪贴板改为“5 格式仅 u16 透传、单条 16 MiB、无总 64 MiB 聚合预算”。

F2/F7 在审计时是代码/设计缺口，当时只修正文档口径；二者已于 §6.1 关闭。

### 6.1 后续实现（2026-11-19）

- **F2 已关闭**：`VideoReassembler` 支持最多 8 帧并发；`SliceNack` 为 12 B + 0–16 个 `u64` 扩展字，覆盖 1024 片；DATAGRAM 每组 16 数据片可选 1 个 XOR parity，接收端每组恢复 1 丢片；>64 片 NACK 与 FEC 单丢片恢复均有单测。
- **F7 已关闭**：剪贴板格式改为显式 `text/rtf/html/png/dib` 枚举；`ClipItem::validate` 限制单项 ≤16 MiB，`ClipOffer::validate` 限制聚合 ≤64 MiB；`SessionMachine` 入口执行。
- **TLV 死路径已关闭**：`Hello.caps_ext`/`Welcome.extensions` 实际写入 `wire_version` + `caps`，`Challenge` 复制 `caps_ext`；握手转录中的 `sha256(caps_ext)` 不再恒定，新增 `handshake_extensions_are_non_empty_and_roundtrip`。
- **R5/R7 已落地**：`FileWindowConfig::adaptive`/`FileSendStream::open_adaptive`/`HostSession::send_file_stream_adaptive_window`；DATAGRAM XOR FEC 为显式 API，默认仍不发 parity。
- 测试基线：`aerlyn-wire --lib` 182；五包 306 passed / 4 ignored；`tools/p0_audit.sh` 仍 `freeze=blocked-user-approval`。

## 7. 复审计：docs/45 @ 2a8c38f（0.5.0 规格）

基线：`docs/45-protocol-spec-v4.md` 在 HEAD 提交 `2a8c38f`「release: Aerlyn Wire 0.5.0」更新，`76b62be..HEAD` 为 **+231/−53**，文件 961 行。复现：`cargo test -p aerlyn-wire --all-features` → **194 passed / 0 failed**（185 unit + `plane_loopback` 1 + `spec_consistency` 6 + `v4_flow` 5）。

判定口径同 §1。下表只覆盖 docs/45 本次真正改动的行，不再重列 §1 的 23 项。

| # | docs/45 主张 | 判定 | 证据 |
|---|---|---|---|
| 1 | 单值 `Hello.version`，删除 `version_range`，不等即 `Bye{code=1}` | ✅ | `handshake.rs:26,38,50` 三处 `pub version: u16`（ClientConfig/ServerConfig/Welcome），全 crate 无 `version_range`；`handshake.rs:217-219` `hello.version != cfg.version` → `send_bye(conn, 1, …)`；单测 `single_version_is_not_negotiated`（`handshake.rs:563`，双端 500 仍通过）、`version_mismatch_rejected`（`:664`） |
| 2 | 2 RTT：`Challenge`+`Welcome` 同航班，`Auth` 后置，验签失败补 `Bye{12}` | ✅ | `handshake.rs:239-253` 连续两次 `write_control_msg`（注释即写明 2-RTT 与「先验 Auth」）；`:255-261` 再读 `Auth`；`:272-274` 失败 `send_bye(conn, 12, "signature invalid")`；客户端 `:180` 发 `Auth` → `:182` 读 `Welcome` |
| 3 | 错误码 1 `UnsupportedVersion` / 11 `HostFingerprintMismatch` / 12 `SignatureInvalid` / 13 `TokenInvalid` | ✅ | `error.rs:30,40,41,42`；`:144-156` 的已发布码锁定测试；`handshake.rs:163` 用到 11 |
| 4 | `VideoConfig{req_id,…}`、`VideoReady{req_id,…,width,height,…}` | ✅ | `message.rs:99,166` 有 `req_id`；`w/h → width/height` 改名由 `spec_consistency::control_field_registry_matches_spec` 实际通过（该测试解析 docs/45 §7.5.1 表逐字段比对） |
| 5 | §7.5/§7.15 `PlanePriorities` 双向、ack 原样回显、默认 `[100,90,50,10,60,40,30,20]` | ✅ | `control.rs:336-341`；`machine.rs:487-495` 生成同 `req_id`/`priorities` 的 `ack=true`；`:585` 归为免 caps 双向消息；`:1104-1116` 单测断言默认数组；`plane_io.rs:235-256,286` `send_control`/`recv` → `apply_priorities` 且 `Unsupported` 静默；`plane_io.rs:400` 覆盖 ack 回环 |
| 6 | §7.5 `FileGet`/`FileList`/`FileCancel` 形状、`limit 1..=2000` 缺省 500、未知任务 `UnknownTask`、仅 C→H | ✅ | `control.rs:217-260`（`default_file_list_limit`、`:249-250` 报 `"FileList.limit must be 1..=2000"`）；单测 `control.rs:586-609`；`machine.rs:338-346` 未知 `task_id` → `MachineError::UnknownTask`；`:592` 方向校验 |
| 7 | §7.5.1「关键 control JSON 字段」表 | ✅ | 表与结构体逐字段一致（同一测试）——本轮唯一把散文规格变成可执行校验的改动 |
| 8 | §7.6 `next_chunk_adaptive(level)`、`ZSTD_MIN_RATIO_PERCENT=90` 才发 `FileChunkZstd` | ❌ 不在本 crate | 全 crate 无 `next_chunk_adaptive`/`ZSTD_MIN_RATIO_PERCENT`；实现在 `opsdesk-service/src/file_stream.rs:25,330-350`，`HostSession::send_file_stream_adaptive` 在 `opsdesk-service/src/lib.rs:1228` |
| 9 | §7.11 `RttEstimator`（base=min、α=1/8）、`ClockBaseline`（基线归零、向上漂移 ≤1 ms/s、延迟下限 0） | ✅ | `timing.rs:9-53`、`:61-107`（`EWMA_SHIFT=3`、`MAX_ADJUST_US_PER_SEC=1_000`、`latency_us` 取 `max(0,…)`）；`machine.rs:156-167` `sample_rtt/base_rtt_ms/avg_rtt_ms` |
| 10 | §7.11 `HostSession::observe_input_clock`、`ClientSession::heartbeat_on_pong` | ➖ 会话层 | `opsdesk-service/src/lib.rs:705`、`opsdesk-client-core/src/lib.rs:332`；本 crate 只提供 `ClockBaseline`/`RttEstimator` 纯逻辑 |
| 11 | §7.12 七段超时预算 + token TTL 60 s、`set_channel_token_at`/`set_now_ms`、`Session.token_issued_ms` | ✅ | `timeouts.rs:9-23` 八个常量与表逐行相同；`handshake.rs:55,195,281` `Session.token_issued_ms`；`machine.rs:103,140-152`（`<= TOKEN_TTL_MS` 判定）；单测 `machine.rs:1052-1067`（60 999 通过 / 61 001 拒） |
| 12 | §7.13 QUIC 基线 16 bidi / 64 uni / 15 s keep-alive / 90 s idle / 8 MiB 单流窗 / 32 MiB 连接窗 | ➖ 传输层，但数值全对 | `opsdesk-net/src/transport.rs:14-22`，`to_quinn` `:74-91`，默认 Cubic `:28-39` |
| 13 | §7.14 DATAGRAM 1100/20/1080/1024、KEY=bit0、大端头、空帧 1 片、重复片须字节相同、跨片一致 | ✅ | `video_datagram.rs:13-22` 五常量；`:40-48` 字段序与表一致；`:140-147` 空帧 `count=1`、超 1024 → `FrameTooLarge`；`:194-241` `push` 校验 `frag_count/key/codec/pts_us`（`:211-217 FrameMismatch`）、重复片相同则忽略（`:220`）否则 `DuplicateConflict`（`:221`） |
| 14 | §7.15 `PlaneConnection` 映射到 `set_priorities` | ✅ | 映射实现在 `opsdesk-net/src/plane_conn.rs:297`、trait 实现 `:643`；本 crate 侧是 `transport.rs:74` 默认 `Unsupported` + `plane_io` 适配 |
| 15 | §7.16 `recv_timeout` 默认 `Unsupported`、`last_channel()` | ✅ | `transport.rs:23-33`、`:82-89`；`plane_io.rs:265-300`；单测 `plane_io.rs:624 recv_timeout_propagates_would_block` |
| 16 | §7.17 `BroadcastHost`/`ViewerSet`/`SharedVideoFrame` | ➖ 不在本 crate | `opsdesk-service/src/broadcast.rs:3-18`，导出 `opsdesk-service/src/lib.rs:24` |

**结论**：docs/45 这轮 16 项改动里，本 crate 内可实现者 9 项全部成立并被测试锁定（§7.5.1 还新增了字段级可执行校验）；1 项（§7.6 自适应压缩）与 4 项会话/协调层 API 在 `opsdesk-service`/`opsdesk-client-core`，1 项传输参数在 `opsdesk-net`。**docs/45 没有 docs/55 那类数字漂移**：写进规格的常量与代码逐项相同；残余风险只是「归属没写清」。

### 7.1 本轮新缺口（2026-11-19 已修，只涉及文档归属）

- **F8** `docs/45:515`（§7.6 自适应压缩 bullet）：写了 `next_chunk_adaptive(level)` 却没标 crate，读者会以为在 `aerlyn-wire`；建议补「执行在 `opsdesk-service/src/file_stream.rs`」。
- **F9** `docs/45:766`（§7.11）：`HostSession::observe_input_clock` / `ClientSession::heartbeat_on_pong` 未标 crate，建议补 `opsdesk-service` / `opsdesk-client-core`。
- **F10** `docs/45:864`（§7.17）：`BroadcastHost` 称「库级协调器」，实际在 `opsdesk-service/src/broadcast.rs`，建议直接点名。

修订（2026-11-19）：F8/F9/F10 已写入 `docs/45`——§7.6 标注 `next_chunk_adaptive` 执行在 `opsdesk-service/src/file_stream.rs`；§7.11 标注 `HostSession::observe_input_clock` 在 `opsdesk-service`、`ClientSession::heartbeat_on_pong` 在 `opsdesk-client-core`；§7.17 改为 `opsdesk-service/src/broadcast.rs` 提供的服务层协调器，不再称“库级”。

### 7.2 本轮未覆盖

- §7.13 的 `serve_multistream`/`connect_multistream` 与 `open_extra` 的「同 channel 双投递无回归测试」自述，均在 `opsdesk-net`/`opsdesk-service`。
- §7.14「TCP 降级路径禁用视频 datagram」的拦截点不在本 crate（`video_datagram.rs` 不感知传输），应由会话层保证。
- R2/R4 的实测数字（video p95 282 µs、input p95 506.4 µs、ready_us 737731/1891305）无法从本 crate 证伪。

## 8. 口径修正：wire + engine vs 参考实现（2026-11-20）

基线（项目架构边界）：**Aerlyn Wire 只做 wire + engine；`opsdesk-*` 做参考实现与产品。**

- **wire**：线格式、消息集合与字段、状态机与方向校验、常量与不变量、错误码与超时预算。
- **engine**：纯逻辑算法——credit 窗口、位图续传、抖动缓冲、DATAGRAM 重组、XOR FEC、优先级策略、RTT/时钟基线。
- **参考实现 / 产品**（`opsdesk-net`、`opsdesk-service`、`opsdesk-client-core`、`opsdesk-lan`、`apps/*`）：IO 执行、zstd/SHA-256 计算、编码器与采集接线、并发模型、指标实测、部署。

据此，§1/§3/§7 里标为「❌ 不在本 crate」「➖ 会话层/传输层」的项，重新判定为**责任边界外**，不再计入 aerlyn-wire 的实现缺口：

| 原判定项 | 原标签 | 新归属 | 状态 |
|---|---|---|---|
| zstd(3) / `ZSTD_MIN_RATIO_PERCENT` / `next_chunk_adaptive` | ❌ 不在本 crate | 参考实现（`opsdesk-service/src/file_stream.rs:25,330-350`） | 边界外，非缺口 |
| 块级/全文件 SHA-256 计算 | ❌ 不在本 crate | 参考实现（`opsdesk-service/src/file_stream.rs`）；wire 只负责 `FileChunk.sha256` 与 `FileEnd.sha256` 字段 + 长度校验（`transfer.rs:321-339`） | 边界外，非缺口 |
| `BroadcastHost` / `ViewerSet` / 4 viewer 共享编码 | ➖ 不在本 crate | 参考实现（`opsdesk-service/src/broadcast.rs:3-18`） | 边界外，非缺口 |
| QUIC `TransportConfig`、默认 multistream、`TcpQos` 降档执行 | ➖ 传输层 | 参考实现（`opsdesk-net/src/transport.rs:14-22,74-91`、`plane_conn.rs`、`tcp_conn.rs:67-112`） | 边界外，非缺口 |
| `observe_input_clock` / `heartbeat_on_pong` | ➖ 会话层 | 参考实现（`opsdesk-service/src/lib.rs:705`、`opsdesk-client-core/src/lib.rs:332`）；本 crate 只出 `ClockBaseline`/`RttEstimator`（`timing.rs`） | 边界外，非缺口 |
| `set_priorities` 跨端映射 | ➖ 传输层 | wire 侧已给 `PlanePriorities` 双向消息 + `apply_priorities` 适配（`control.rs:336-341`、`plane_io.rs:235-256`）；映射在参考实现（`opsdesk-net/src/plane_conn.rs:297,643`） | 边界外，非缺口 |
| OP-14「九类消息无发送方」 | 缺口 | wire 已定义消息 + `machine.rs:592-610` 已做方向校验与处理；构造点属参考实现的产品策略 | 边界外，非缺口 |
| `FileOffer.credit` 未在会话层收发 | 缺口 | wire 字段（`control.rs:127-130`）+ engine 校验（`transfer.rs:323`）已就位；实际收发属参考实现（`lan_probe.rs:284-297,712-732` 已按同组 RTT/kbps 双侧启用） | 边界外，非缺口 |
| R2/R4 与 R9 的实测数字 | 未覆盖 | 参考实现的度量 | 边界外，非缺口 |

### 8.1 历史未闭合项（3 条，均已关闭）

1. ~~**R6 抖动缓冲无斜率拟合**：`audio.rs:128-149` 只有「到达间隔 > 5 s」的 `reanchor()`，全 crate 无 `skew`/`slope`/`drift` 拟合。~~ **2026-11-21 推翻**：`audio.rs:43` 已出 `pub clock_skew_ppm: i32`，`:61-66` 是五元最小二乘累加器（`skew_n/skew_sx/skew_sy/skew_sxx/skew_sxy`），`:157` 在 `reanchor()` 里清零，单测 `audio::tests::clock_skew_is_estimated_and_removed_from_target`。原文按 2026-11-20 工作树写，已失效。
2. ~~**TCP 降级契约常量偏低**：`transport.rs:7,9` `TCP_MAX_VIDEO_FPS=15`、`TCP_MAX_VIDEO_KBPS=4_000` 是 wire 常量，参考实现的 `TcpTier::Good` 直接用它们（`opsdesk-net/src/tcp_conn.rs:17-18,45`）。~~ **2026-11-21 关闭**：常量已从 wire 移到 `opsdesk-net/src/tcp_conn.rs`，`TcpTier::Good=30 fps/8 Mbps`、`Fair=15 fps/4 Mbps`、`Poor=8 fps/2 Mbps`；`aerlyn-wire` 不再导出 TCP 策略。
3. ~~**engine 只有 `MemoryConnection`**：`memory.rs` 仍是「一次 send 恰好一次 recv」的内存管道。~~ **2026-11-21 推翻**：`memory.rs` 已有 `ChoppyConnection`（`:180-243` 按 `max_chunk` 随机切块写入、`send_batch` 合帧，`:193-210` `take_frame` 做 4 B 长度前缀重组，`:246-265` 循环取帧），分帧语义可被验证。原文描述的是同一文件里更早的 `MemoryConnection`。

### 8.2 归属重算（对 Airhand 的「胜」）

8 项胜里，**能力完全由本 crate 承载的 5 项**：八平面 + 9 B 平面头、36 B 视频头 + 8 B/rect、文件 credit + 位图续传 + 双摘要线格式、1100 B/1024 片 DATAGRAM + 16 字 `SliceNack`、`PlanePriorities` 双向 + `AdaptivePriorities`。

**依赖参考实现才成立的 3 项**：QUIC 参数调优、默认 8 流 multistream、4 viewer 共享编码。

结论不变的是结构：**0 负**；变的是记账——「wire 领先」由本 crate 单独举证，「端到端领先」必须带参考实现一起举证。R8 的 TCP Good 档已提到 30 fps/8 Mbps（`opsdesk-net/src/tcp_conn.rs`），仍低于 QUIC 主路径，按「不落后」计。

### 8.3 文档动作

- 已修 `docs/55-aerlyn-wire-vs-upstream-direct-connect.md:267`（R10 现状格改为当前实现：`PlanePriorities` 双向 + ack 回显 + `AdaptivePriorities`，映射在 `opsdesk-net`）。
- 建议在 `docs/45-protocol-spec-v4.md` 头部补一行职责声明（wire/engine 在 `aerlyn-wire`，执行在 `opsdesk-*`），这样后续规格不必逐条标注 crate。未改，等确认。

## 9. 按 docs/65 复审 + 上游差距 + 固化条件（2026-11-21）

基线：`docs/65-aerlyn-wire-requirements-from-code.md`（174 行，51 条 = 45 条 `AW-REQ-*` + 6 条 `INV-*`）+ 当前工作树（`2a8c38f` 之后未提交改动）。

### 9.0 复现

| 命令 | 结果 |
|---|---|
| `cargo test -p aerlyn-wire --all-features --offline --lib -- --list` | 178 个单测名（`--all-features` lib 计数；默认 feature lib 为 174） |
| `cargo test -p aerlyn-wire -p opsdesk-net -p opsdesk-service -p opsdesk-client-core -p opsdesk-lan --offline` | **307 passed / 1 failed / 3 ignored**，失败项见 9.2-B1 |
| `bash tools/p0_audit.sh` | `P0_AUDIT_OK package=aerlyn-wire version=0.5.0 matrix=22/0/0 freeze=blocked-user-approval` |
| `bash tools/check_layering.sh` | `LAYERING_OK wire=L0/L1 net=L2 service/client=L3` |

### 9.1 docs/65 条款判定（51 条）

**统计：51 条全部能在代码里定位到证据；抽检 20 条逐字一致；0 条与代码冲突；2 条表述不完整（A-1/A-2）；0 条有测试守卫（A-3）。**

| 组 | 条数 | 判定 | 代表性证据 |
|---|---|---|---|
| INV-01…06 | 6 | ✅ | `parse_frame` 拒 ch0（`channel.rs:183-188`）、`parse_incoming` 首字节分派（`:223-244`）、9 B 头（`:189-197`）、`PlaneMessageError::Unsupported`（`plane_message.rs:56`） |
| AW-REQ-001…006 分帧 | 6 | ✅ | `transport.rs` 5 动作；`channel.rs:236` 校验 `len+4==buf.len()`；`MAX_CONTROL_LEN`/1 MiB、128 KiB 握手限（`handshake` 读 Hello 前拒绝） |
| AW-REQ-010…019 握手/恢复 | 10 | ✅ | 单值 version + `send_bye(1)`；Challenge+Welcome 同航班；七段转录；`TOKEN_TTL_MS=60_000`（`timeouts.rs:23`） |
| AW-REQ-020…023 控制面 | 4 | ✅ | 53 类型表 `control_dispatch!`；`Unknown{type_name,raw}` 保留 |
| AW-REQ-030…038 编码/视频 | 9 | ✅ | `codec.rs:20` 六个 id、`:357-385` RAW 回落；`media.rs` 36 B + 8 B/rect（`:9,13`）；`fragment.rs:20` 8 帧并发；`plane.rs:319-321` SliceNack 12 B + 16 字 = 132 B 上限；`video_datagram.rs` 20 B/1100/1080/1024 |
| AW-REQ-040…046 文件/剪贴板 | 7 | ✅ | `transfer.rs:12-22` 8 GiB/8192 块/64 KiB–4 MiB；`:286-292` `count`/`is_full` O(1)；`plane.rs:130-136` zstd 12 B；`data.rs:343` ClipDataHeader；聚合 64 MiB 校验 |
| AW-REQ-050…054 音频/反馈 | 5 | ⚠️ 3 ✅ + 2 附注 | `audio.rs:9-21` 48 kHz/10 ms/RED 3；`message.rs:247` `FrameAck::LEN=20`；`control.rs:336-341` 默认权重数组；附注 A-1/A-2 |
| AW-REQ-060…063 错误/安全 | 4 | ✅ | `error.rs:29-62` 码段 + 52 保留（51→53 跳号）；`ErrorInfo`→`Error`；TLV 重复/尾随拒绝 |

附注：

- **A-1 AW-REQ-054 漏写一段超时**：`timeouts.rs:9-21` 是 7 段（Connect 3 s、TLS 3 s、Hello 2 s、ChallengeAuth 2 s、**AuthWelcome 3 s**、ChannelHello 1 s、ControlRequest 5 s），`docs/65:133` 只写「Auth 2 s」，把「Challenge→Auth 2 s」与「Auth→Welcome 3 s」压成一条。
- **A-2 AW-REQ-050 未提 skew**：`docs/65:129` 只写「空闲 5 s 可重锚」，斜率估计写在 AW-REQ-051；但 `audio.rs:43,61-66,157` 的 `clock_skew_ppm` 是 `JitterBuffer` 的公开统计字段，说明书/需求书应并到 050。
- **A-3 docs/65 无守卫**：`tests/spec_consistency.rs:20-23` 只 `include_str!` 了 `docs/45`、`docs/53`、`docs/51`、`docs/52`；`docs/65` 的 51 条没有任何测试断言其存在、编号或常量，后续漂移不会被 CI 捕获。

### 9.2 阻断项（都是「审计无漂移」判据下的硬证据）

**B1 回归不绿（硬阻断；2026-11-21 已在 0.6.0 修复，见 §9.6）**：`crates/opsdesk-service/tests/multistream_session.rs:101` 的 `multistream_entrypoints_negotiate_over_eight_planes` 3 次复跑 **2 失败 / 1 通过**：

```
client multistream failed: Io(Custom { kind: InvalidData, error: "bad control frame length:
len=33554688, buf=48 bytes, head=[02, 00, 01, 00, 00, 00, 00, 00]" })
server: Some(Io(Custom { kind: UnexpectedEof, error: "connection closed" }))
```

`head=[02,00,01,...]` 是 ch2（video）帧头，被 ch0 控制读端按 `u32` 长度读成 33 554 688，在 `channel.rs:123` 报错。路由侧在 `opsdesk-net/src/plane_conn.rs:377-405`：`accept` 把每条流的「一条消息」当 channel hint 消费，`open` 在 `:241-248` 只 `send(&[channel])` 一个裸字节后立刻可写业务帧——hint 与首帧若被同一 chunk 合并，或 hint 读取晚于首帧入队，就会把平面帧留给控制读端。**结论（审计时）：**`docs/59:29`「多流入口测试通过」与 `docs/58:79` D10「符合」在本工作树不成立。

> 2026-11-21 复测：`multistream_session` 连跑 20 次 **20 通过 / 0 失败**，五包全量 **308 passed / 0 failed / 4 ignored**，`p0_audit.sh` 报 `version=0.6.0`。上面这段保留为审计时的原始证据，根因与修法见 §9.6。

**B2 已修**：`PlaneIo`/`backpressure` 现位于 `crates/opsdesk-net/src/plane_io.rs:53`（`PlaneIo<C: Transport>`、`:258` `adapt_priorities`、`:286` `recv_timeout`）与 `crates/opsdesk-net/src/backpressure.rs:9-15`（16/4096/1/4 不变）。`docs/58` §0.3 D21/D23 与本节路径已改为 `opsdesk-net`；wire 不再导出这两个模块。

**B3 docs/58 自相矛盾**：`:60` 与 §0.3 逐项表判 D4/D5/D6/D10/D13/D21/D23「符合」；`:119-121`（§0.6）仍写「漂移 4 + 缺失 3 未清零」「运行期策略仍是库级可选、产品未接」；`:109`/`:112` 仍写「默认未接」「服务端无 poll 驱动点」，`:115` 仍是「6 胜 2 负 2 平」。

**B4 docs/62 §8.1 两条过期**：R6 skew 与 `MemoryConnection` 两条已在本轮就地推翻（见 §8.1 的 2026-11-21 标注）。

### 9.3 与上游差距（按 wire/engine vs 参考实现 分层）

| 维度 | Airhand | FreeRDP | RustDesk 1.5.1 | SubnetDesk 2.0 | TightVNC | aerlyn-wire 归属 |
|---|---|---|---|---|---|---|
| 传输底座 | QUIC | TCP/TPKT/MCS | TCP 单流 | TCP 21118 / UDP 21119 | 单 TCP | wire 中立，QUIC 在 `opsdesk-net` |
| 握手 | 1 / 1.5 / 2 RTT | 多轮 | 无挑战应答 | 2 RTT | 3 RTT | **wire 层 2 RTT**（`handshake.rs`），胜/平 |
| 视频机制 | 切片+1100 B 数据报+20 ms NACK+三档 ABR，默认开 | fastpath ≤16383 | 3 s 阶梯 QoS | `abr_config=false` | 编码优先级只用第一个 | **wire/engine 齐备**；DATAGRAM 默认路径仍 ❌（D22 显式 API） |
| 文件 | 无 | rdpdr 无续传 | 128 KiB 无窗口 | 128 KiB+digest 续传 | 20k–400k 块+MD5 | **wire/engine 领先**（credit 协商+位图+双摘要+按 BDP 自适应） |
| 音频 | RED 2 包 | 独立通道 | Opus 10 ms | 同 RustDesk | 无 | **领先**（RED 3 + EWMA + 最小二乘 skew） |
| 存活 | 30 s 直判 | 无心跳 | 30 s | 30 s | 1 s 轮询 | 传输层 15 s keep-alive；**host 侧无 poll 驱动点**（参考实现） |
| 平面隔离 | 未分平面 | 通道化 | 单流 | 双端口 | 单流 | **wire 层 8 平面 + 9 B 头**；默认多流在 `plane_conn.rs:40`，多流回归连跑 20/20（§9.6） |
| 优先级 | 无 | 无 | 无 | 无 | 无 | **wire 层独有**（`PlanePriorities` 双向 + `AdaptivePriorities`） |
| 底座参数 | `direct/tls.rs:31-38`：idle 10 s / keep-alive 1 s / 流窗 16 MiB / 连接 64 MiB / BBR | — | — | — | — | 我们 `transport.rs:16-22,59-62`：8 MiB / 32 MiB / 16+64 流 / idle 90 s / keep-alive 15 s / **Cubic 默认**（`:107-113` `AERLYN_CONGESTION=bbr` 仅 A/B） |

结论：**wire + engine 层 0 负**（对 Airhand 至少持平，5 项纯胜：8 平面 + 9 B 头、36 B 媒体头 + 8 B/rect、文件 credit + 位图 + 双摘要、1100 B/1024 片 + 16 字 NACK + XOR FEC、双向优先级 + 自适应）。剩余 4 项差距全在参考实现：底座参数、host 存活驱动点、DATAGRAM 默认路径、TCP Good 上限（`aerlyn-wire/src/transport.rs:7,9` 15 fps / 4 000 kbps）。按 `docs/45:952` D-V4-21，WAN 参数不构成冻结门槛。

### 9.4 固化条件判定

判据来源：`docs/45:950` D-V4-19 + `docs/57:58-64` §5。

| # | 条件 | 判定 | 证据 |
|---|---|---|---|
| 1 | 全平面库完成 | ✅ | `channel.rs:12-19` CH0–CH7；`plane_message.rs:27-51` 20 个线上变体覆盖 input/video/file/cursor/audio/feedback/clipboard，ch0 走 `ControlMessage`（53 类型） |
| 2 | T1–T22 达标 | ✅ | `p0_audit.sh` → `matrix=22/0/0` |
| 3 | P0 R1/R3/R4/R2 结构/回归完成 | ✅（B1 修后复核） | R1 `transport.rs:16-22,59-62`；R2 `plane_conn.rs:40 DEFAULT_MULTISTREAM=true`；R3 `heartbeat.rs:197 detection_bound_ms()==15_000`；R4 `handshake.rs:239-253`；回归：`multistream_session` 连跑 20/20、五包 308 passed / 0 failed（§9.6） |
| 4 | 审计无漂移 | ⚠️ | B2/B3/B4 已闭（B2 路径已改、B3 `docs/58` §0.5/§0.6 已重写、B4 就地推翻）；仅剩 docs/41 四条历史文本（`docs/58:98-101` 已声明不阻塞 0.6）+ `docs/65` 无守卫 + A-1/A-2 措辞 |
| 5 | 用户批准 | ❌ 未给 | `freeze=blocked-user-approval` |

**结论：不具备固化条件 —— 但唯一的技术阻断 B1 已闭（2026-11-21 复核）。** 四项技术条件现为 1/2/3 ✅、4 ⚠️（仅剩文档文本与守卫缺口），唯一未满足的是判据 5「用户批准」（`freeze=blocked-user-approval`）。与上游差距不是阻断项（D-V4-17/D-V4-21 把 relay/NAT/WAN 参数排除在外）。

### 9.5 清零清单（按代价排序）

1. ✅ **已闭**（0.6.0 `c32bf6d`）：`plane_conn.rs` 的 hint/首帧竞态（B1）——控制面改走 `MessageIo::recv_control` 只取 ch0；`multistream_session` 连跑 20/20，五包 `308 passed / 0 failed`。
2. ✅ **已闭**：`plane_io.rs` 现位于 `crates/opsdesk-net/src/plane_io.rs:53`，`backpressure.rs` 在 `crates/opsdesk-net/src/backpressure.rs:9-15`（16/4096/1/4 不变），wire 不再导出这两个模块。
3. ✅ **已闭**：`docs/58` §0.5/§0.6 已重写为 2 RTT / 8 平面默认 / 0 负 / `freeze=blocked-user-approval`（`:103-121`、`:243`）。
4. 给 `docs/65` 加守卫：`spec_consistency.rs` `include_str!("../../../docs/65-aerlyn-wire-requirements-from-code.md")` + 断言 51 条 ID、关键常量（36/9/1100/1024/8192/48 kHz）与表内数字一致。
5. `docs/41` 补 4 条旧值，或在 `docs/58` 显式声明 `docs/41` 为历史规格、不再计入漂移。
6. 修 A-1/A-2 两处措辞。
7. 决策 TCP Good 档是否从 15 fps/4 000 kbps 上调（不涉线格式，1.x 可做）。

### 9.6 B1 修复复核（2026-11-21，0.6.0 `c32bf6d`）

复现命令与结果：

```
for i in $(seq 1 20); do cargo test -p opsdesk-service --offline --test multistream_session; done
→ pass=20 fail=0            （审计时 3 次 2 失败）

cargo test -p aerlyn-wire -p opsdesk-net -p opsdesk-service -p opsdesk-client-core -p opsdesk-lan --offline
→ passed=308 failed=0 ignored=4 failed_suites=0   （修复前 307 passed / 1 failed / 3 ignored）

bash tools/p0_audit.sh      → P0_AUDIT_OK package=aerlyn-wire version=0.6.0 matrix=22/0/0 freeze=blocked-user-approval
bash tools/check_layering.sh → LAYERING_OK wire=L0/L1 net=L2 service/client=L3
```

HEAD = `c32bf6d`「release: Aerlyn Wire 0.6.0」（2026-11-21 14:46:41 +0800，上一版 0.5.0 = `2a8c38f`）；`git diff -- crates/opsdesk-net/src/plane_conn.rs` 为空，修复已进提交而非工作树漂移。

修复机理（`crates/opsdesk-net/src/plane_conn.rs`）：

1. **控制面与控制数据分读**：`impl aerlyn_wire::MessageIo for PlaneConnection`（`:569`）中 `recv()`（`:570-589`）仍是任意 channel 汇聚（`rx.recv_timeout(10 ms)`，`active_readers==0` 才返回 `None`），而 `recv_control()`（`:591-593`）= `<Self as crate::Transport>::recv_channel(self, aerlyn_wire::channel::CH_CONTROL)`，只取 ch0，物理上读不到 ch2 视频帧；`recv_timeout()`（`:595-628`）保持 `Timeout → WouldBlock` 语义（`:624-627`）。
2. **trait 拆分**：0.6.0 把 `Connection` 拆成 `Transport`（raw channel 收发）+ `MessageIo`（消息语义 `recv` / `last_channel`），导入语句改为 `use aerlyn_wire::MessageIo as _`（`:29`）。
3. **写侧时间窗**：`VideoMailbox::pop` → `try_pop`（去掉内部 2 ms Condvar 等待），writer 主循环改为 `video.try_pop()` + `rx.recv_timeout(10 ms)`，并新增 `WriteCommand::Wake` 唤醒写线程，消除 hint/首帧与视频帧在写侧的竞态窗口。
4. **路由逻辑未变**：`accept`（`:375-434`）仍按首帧 1 字节 hint 路由，校验 `hint.len()!=1 || hint[0] as usize >= PLANES` → `"bad channel hint"`（`:379-388`）；`accept_extra`（`:333-372`）同构，`open_extra`（`:299-330`）仍 `stream.send(&[channel as u8])`。

结论：B1 关闭，固化判据 3 由 ⚠️ 转 ✅；剩余卡点只有判据 4（文档文本）与判据 5（用户批准）。

> 2026-11-21 0.6.1 终审更新：判据 3 因两个 P0 基线用例自锁回落为 ⚠️，见 §10.3。

### 9.7 0.6.1 最终守门（2026-11-21）

- `docs/65` 的 51 条需求 ID（45 个 `AW-REQ-*` + 6 个 `INV-*`）与关键常量由 `spec_consistency` 锁定，测试数 6 → 7。
- `opsdesk-net/tests/tcp_profile.rs` 锁定 TCP Good = 30 fps / 8 000 kbps / 256 KiB，并校验 docs/55 的 `Good 30fps/8Mbps/256KiB` 判据。
- 全量 **316 passed / 0 failed / 4 ignored**；`P0_AUDIT_OK package=aerlyn-wire version=0.6.1 matrix=22/0/0 freeze=blocked-user-approval`。
## 10 固化前最终审计：0.6.1（2026-11-21）

目标：在 tag `0.6.1` = `c753ed6` 上重跑 docs/45:950 D-V4-19 的五条固化判据，判定「能不能冻」。

### 10.0 复现命令与结果

```
# 六包全量（wire/net/service/client-core/codec/lan，--offline）
cargo test -p aerlyn-wire -p opsdesk-net -p opsdesk-service \
           -p opsdesk-client-core -p opsdesk-codec -p opsdesk-lan --offline
→ 316 passed / 0 failed / 4 ignored
   分项：aerlyn-wire 187（174 unit + 1 plane_loopback + 7 spec_consistency + 5 v4_flow）
         opsdesk-net 36 / 1 ignored（30 lib + datagram + m2_transport + plane_conn 2 + sync_conn + tcp_profile）
         opsdesk-service 75 / 3 ignored（35 unit + loopback + multi_session + full_plane 30 + quic_session 5 + tcp_session 2 + multistream 1）
         opsdesk-client-core 12、opsdesk-codec 6、opsdesk-lan 0

for i in $(seq 1 20); do cargo test -p opsdesk-service --offline --test multistream_session; done
→ pass=20 fail=0

bash tools/p0_audit.sh      → P0_AUDIT_OK package=aerlyn-wire version=0.6.1 matrix=22/0/0 freeze=blocked-user-approval
bash tools/check_layering.sh → LAYERING_OK wire=L0/L1 net=L2 service/client=L3
cargo fmt -p aerlyn-wire -p opsdesk-net -- --check → 干净（WIRE_NET_FMT_OK）
cargo clippy --workspace --all-targets --offline → 0 error / 20+ warning（非 gating）

# 4 个 ignored 手工回归
cargo test -p opsdesk-net --test idle --offline -- --ignored          → ok，95.01 s
cargo test -p opsdesk-service --test quic_session --offline -- --ignored --exact heartbeat_detects_15s_udp_blackhole → ok，15.05 s
cargo test -p opsdesk-service --test p0_baseline --offline -- --ignored → 挂起（timeout 90 s 被杀，exit 124）
cargo test -p opsdesk-service --test p0_quic     --offline -- --ignored → 挂起（>60 s，timeout 150 s 被杀）
```

### 10.1 五条判据逐条

| # | 判据 | 判定 | 依据 |
|---|---|---|---|
| 1 | 全平面库完成 | ✅ | 8 平面常量在 `channel.rs:12-25`；`PlaneIo` 在 `opsdesk-net/src/plane_io.rs:53`（0.6.x 归属迁移后），wire 侧 `channel.rs`/`MessageIo` 契约完整 |
| 2 | T1–T22 达标 | ✅ | `tools/p0_audit.sh` 报 `matrix=22/0/0`；`v4_flow` 5 个、`full_plane` 30 个用例覆盖平面矩阵 |
| 3 | P0 R1/R3/R4/R2 结构 + 回归 | ⚠️ | 结构全绿（`multistream_session` 20/20、`idle` 95 s、`heartbeat` 15 s）；但两个 P0 基线用例自锁不可运行，见 §10.3 |
| 4 | 审计无漂移 | ✅ | 本轮修掉 5 类文本漂移（§10.2）；`docs/65` 的旧 A-1/A-2 附注在 0.6.1 已闭合（:133 七段超时逐项一致、:130 AW-REQ-051 收录 `clock_skew_ppm`） |
| 5 | 用户批准 | ❌ | `freeze=blocked-user-approval`，脚本硬编码 |

### 10.2 本轮修掉的文档漂移（工作树，未提交）

1. **trait 拆分没进规格（真实漂移）**：`transport.rs:11-37` 的 `MessageIo` 有 6 个动作，其中 `recv_control`（`:17-19`，默认退化 `recv`）是 B1 修复引入的，`docs/45` §7.10.1 与 `docs/65` AW-REQ-001 都还写着 5 个 → 已在 `docs/45` §7.10.1 增补 `recv_control()` 契约（只取 ch0、多流实现必须覆写），`docs/65` AW-REQ-001 改为 6 个动作。
2. **`docs/65` 基线过期**：frontmatter `basis` 由 `0.5.0 代码线` → `0.6.1 代码线（tag 0.6.1 = c753ed6）`；`:49`、AW-REQ-010 的「0.5.0 只有单版本」→「0.6.x 只有单版本」。
3. **`docs/51` §1 基线表数字自相矛盾**：原表只列 4 包、`opsdesk-net: 8 lib`（实际 30）、缺 `multi_session`/`m2_transport`/`tcp_profile`，按表加总只有 288 而合计写 316 → 已改为六包分项（wire 187 / net 36+1i / service 75+3i / client-core 12 / codec 6 / lan 0）。
4. **`docs/55:290` 开放问题 6 已闭合**：TCP 30 fps 确由 `opsdesk-service/src/lib.rs:790-804、:862` 强制，改为「已闭合（0.6.1 复核）」。
5. **历史文档未标历史**：`docs/41` 加 banner（§4.1 的 idle 30 s / BBR / `receive_window` 与 §4.2 的 `aerlyn/3-tcp` 已被 R1 参数取代）；`docs/59:3`、`docs/60:1` 的「0.5.0 开发线」→「0.6.1 开发线」；`docs/63:80` 改为六包合计 316。

改完后重跑 `cargo test -p aerlyn-wire --test spec_consistency --offline` → 7 passed（守卫未被破坏）。

### 10.3 唯一的技术阻断：两个 P0 基线用例自锁（stale harness）

现象：`p0_memory_baseline`（`crates/opsdesk-service/tests/p0_baseline.rs:96`）与 `p0_quic_baseline`（`crates/opsdesk-service/tests/p0_quic.rs:95`）在 0.6.1 上永不返回。

根因（同一处，两个用例共用写法）：

1. 两个用例都只发不 ACK——除 `ClientSession::connect` 内部的第 100 帧回执外，全程没有 `send_ack`。
2. 0.6.x 的 `HostSession` 引入了在途窗口：`media_window.rs:11` `MAX_IN_FLIGHT_FRAMES = 32`、`:13` `MAX_IN_FLIGHT_BYTES = 4 MiB`，接线在 `opsdesk-service/src/lib.rs:407` `media_in_flight: Some(MediaInFlightWindow::new(selected.max_kbps))`。
3. 窗口满后 `send_video_rects` 不是阻塞而是**静默丢帧**：`lib.rs:876-881` `if !window.can_send(media_bytes) { window.record_drop(); self.force_keyframe = true; return Ok(()); }`。
4. 用例却按「每轮必须凑到 2 个 `PlaneEvent::Frame`（视频 + 文件块）」死等：`p0_baseline.rs:155-159`、`p0_quic.rs:173-177` `while received < (frame_id as usize - 1) * 2 { ... }`。视频被丢后计数永远补齐不了 → 自锁。

判定：这是**测试夹具过期**，不是 wire/engine 缺陷（协议层丢帧行为符合 docs/45 的在途窗口设计）。影响面：`docs/51` 里 P0 基线的数字（首帧、input p95、文件+视频交织）在 0.6.1 上不可复现，判据 3 的「回归完成」不能算全绿。

**2026-11-21 已修（冻结前）**，两个用例各改三处：

1. 每收到视频帧立即回 `FrameAck`（`p0_baseline.rs`、`p0_quic.rs` 的 `ack_video` 位置内联）：`MediaHeader::decode(&frame.payload)` 取 `frame_id` 后 `client.send_ack(&FrameAck { ack_frame_id, recv_ts_us: 1_000_010, decode_done_us: 3_000, queue_depth: 0, dropped: 0 })`。
2. host 侧排空回执：内存用例 `host.recv_timeout(0ms)` 循环；QUIC 用例必须阻塞 `host.recv()`——`QuicConnection` 未覆盖 `MessageIo::recv_timeout`，走默认实现返回 `Unsupported`（`crates/aerlyn-wire/src/transport.rs:23-33`），非阻塞排空永远拿不到 ack。
3. 在途窗口只在 `post_recv`（`opsdesk-service/src/lib.rs:1505-1539`）里释放，所以 host 必须读；用例本来的「只发不读」写法与 0.6.x 窗口化发送不兼容。

修后实测（`--ignored --nocapture`，debug 构建，本机 loopback）：

| 用例 | connect_us | first_frame_us | file_video_us(200 帧) | input_p95_us | viewers |
|---|---|---|---|---|---|
| `p0_memory_baseline`（0.6.1 修复首跑） | 398.3 | 11.9 | 266.7 | 1.5 | 870 / 600 |
| `p0_quic_baseline`（0.6.1 修复首跑） | 3141.2 | 114.0 | 8396.2 | 50.0 | 870 / 600 |
| `p0_memory_baseline`（1.0.0 冻结复跑） | 499.1 | 13.9 | 353.5 | 0.6 | 870 / 600 |
| `p0_quic_baseline`（1.0.0 冻结复跑） | 2545.8 | 52.2 | 6912.4 | 42.3 | 870 / 600 |

两轮都是 `test result: ok. 1 passed`，差异属本机 loopback 噪声（未取多次中位数）；`idle_90s` 仍指向 `opsdesk-net/tests/idle.rs` 的 95.01 s 实测。

### 10.4 结论

- 实现侧 **0 阻断**：1.0.0 冻结线六包 **316 passed / 0 failed / 4 ignored**、`multistream_session` 20/20（1.0.0 验收时追加 10/10）、`P0_AUDIT_OK package=aerlyn-wire version=1.0.0 matrix=22/0/0 freeze=frozen-1.0.0`、`LAYERING_OK wire=L0/L1 net=L2 service/client=L3`；`clippy` 与 `fmt` 无 gating 问题。
- 文档侧：本轮修掉 5 类漂移，其中 `MessageIo::recv_control` 是真实规格缺失（会影响任何自研传输实现），其余是版本号/统计口径。
- 负债清零：两个 P0 基线用例已修通（§10.3 修后实测），`docs/65` 的旧附注（A-1 超时表、A-2 `clock_skew_ppm`）早已闭合——`docs/65:133` 七段超时与 `timeouts.rs:9-21` 逐项一致（3/3/2/2/3/1/5 s），`clock_skew_ppm` 已单列为 AW-REQ-051（`docs/65:130`）。
- **固化判定：1.0.0 已冻结（2026-11-21 用户批准，tag `v1.0.0`）**：判据 1/2/3/4/5 全部满足——316 passed / 0 failed / 4 ignored（两个 P0 基线 `--ignored` 单独跑通）、`multistream` 20/20、`P0_AUDIT_OK version=1.0.0 matrix=22/0/0 freeze=frozen-1.0.0`、`LAYERING_OK`。




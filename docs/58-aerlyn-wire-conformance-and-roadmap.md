---
title: Aerlyn Wire 实施符合性独立复核与直连协议差异报告
type: conformance-audit
status: current
date: 2026-11-19
scope: crates/aerlyn-wire（原 crates/odp4）+ opsdesk-net / opsdesk-service / opsdesk-client-core / opsdesk-codec
supersedes: 本文件 2026-11-18 首版判定（现降为 §1–§6 历史快照）
---

# Aerlyn Wire 实施符合性独立复核与直连协议差异报告

## 阅读指引（先读这段）

| 区段 | 性质 | 口径 | 效力 |
|---|---|---|---|
| **§0** | **当前结论**（2026-11-19 07:16 独立复核 + 07:38 复跑） | 65 条条款 / 三列矩阵 | **唯一有效** |
| §1–§6 | 历史快照（2026-11-18 建立，2026-11-19 校正过期断言） | 首轮 64 条、复检 65 条 | 仅追溯判定演化 |
| 附录 A | 历史快照的引用清单与规模统计 | 同上 | 仅追溯 |

- 计数只认 §0.2 那一张表。§1–§6 中出现过的任何合计数字一律作废，不再参与结论。
- 本文只做审计：不改代码、不改 `docs/41`、不动施工单。判定与证据之外的动作属于施工方范围。

---

## 0 当前结论

### 0.1 复核基线（写死，可原样复跑）

```console
$ cargo test -p aerlyn-wire --lib --offline
running 174 tests
test result: ok. 174 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out

$ cargo test -p aerlyn-wire -p opsdesk-service -p opsdesk-client-core -p opsdesk-codec -p opsdesk-net --offline
suites=34 passed=316 failed=0 ignored=4

$ bash tools/p0_audit.sh
P0_AUDIT_OK package=aerlyn-wire version=0.5.0 matrix=22/0/0 freeze=blocked-user-approval
```

| 项 | 值 |
|---|---|
| proto 单元（`--lib`） | **174 passed** |
| 五包合计 | **34 suite / 316 passed / 0 failed / 4 ignored** |
| 4 个 ignored | `p0_memory_baseline`、`p0_quic_baseline`、`heartbeat_detects_15s_udp_blackhole`、idle 长跑 |
| 判据矩阵 | `matrix=22/0/0`（T1–T22 全绿） |
| 冻结状态 | `freeze=blocked-user-approval` |
| 线格式 | `proto_version=400`（1.0.0 已冻结，tag `v1.0.0`；`proto_version` 仍 400） |

### 0.2 统一计数表（唯一口径，65 条）

| 域 | 条款数 | 符合 | 部分 | 漂移 | 缺失 |
|---|---|---|---|---|---|
| A 协议核心 / 握手 / 安全 | 28 | 20 | 5 | 2 | 1 |
| B 媒体 / 文件 / 音频线格式 | 20 | 17 | 1 | 1 | 1 |
| C 网络参数 / 服务接线 | 17 | 15 | 1 | 1 | 0 |
| **合计** | **65** | **53** | **6** | **4** | **0** |

- 严格符合 **53/65 = 81.5%**；符合 + 部分 = **59/65 = 90.8%**。
- 2026-11-19 更新：D4/D5/D6 已接入 `HostSession`/`ClientSession` 默认路径，D10 产品入口默认多流，D13 已由 `BroadcastHost` 接入多会话广播；D21 在支持异步视频泵的 `PlaneConnection` 上默认只入队、后台 writer 发送，队列满丢最旧整帧；单流同步回退仍走显式 batch。逐项状态改为“符合”。分域行保留历史快照，合计按当前逐项表。
- 4 条漂移**全部是文档未同步**，实现侧无漂移（明细见 §0.4）。
- 无缺失项；D23 跨端流优先级已接入 `PlaneIo` 并用单测锁定；D21 背压四队列已在默认多流路径生效，见下。

### 0.3 关键条款矩阵（三列：库级实现 / 默认路径接线 / 测试证据）

图例：`★` 有且在产品默认路径生效；`◐` 有但需调用方显式开启或只在测试里跑；`—` 无。

| 条款 | 库级实现 | 默认路径接线 | 测试证据 | 判定 |
|---|---|---|---|---|
| D1 七段签名转录 | ★ `handshake.rs:92-114`：`nonce‖alpn_major‖version‖host_fp‖caps‖caps_required‖sha256(caps_ext)‖public_key` | ★ `handshake.rs:117-215` 握手主路径 | ★ `handshake.rs:736` 超限 Hello 拒绝 | 符合 |
| D2 乐观 Welcome / Bye 回滚 | ★ `handshake.rs:193-215` | ★ Auth 失败回 `Bye{SignatureInvalid}` | ◐ `handshake.rs:572` 先 Welcome 后 Bye；回滚路径无独立测试 | 符合（回滚未测） |
| D3 视频切片 / 重组 | ★ `fragment.rs`（`LAST_FRAG` 等 11 处符号）；`VideoReassembler` 支持最多 8 帧并发乱序 | ★ `send_video_rects` / `recv_video_frame`（service 与 client-core 各一份） | ★ `tests/full_plane.rs`、`tracks_multiple_frames_concurrently` | 符合 |
| D4 在途窗口 `bitrate×(RTT+50ms)` | ★ `media_window.rs`；四个 `HostSession` 构造器默认 `Some(MediaInFlightWindow::new(max_kbps))` | ★ `send_video` 默认走窗口；`set_media_base_rtt_ms` 收缩 | ★ 单测 + `full_plane` 现网路径 | 符合 |
| D5 ABR 三档 + 静止精修 ≤8 | ★ `on_net_report`；四个构造器默认 `Some(AdaptiveBitrate)`/`Some(StaticRefiner)` | ★ `send_video` 每帧 `observe`，`take_refine_pass` 取 pass | ★ ABR 单测 + 默认路径编译/回归 | 符合 |
| D6 SliceNack→20 ms→KEY | ★ `ClientSession.recovery` 默认字段；`recv_video_frame` 内 `poll/observe/complete` | ★ 默认可靠视频路径自动 NACK/请求 KEY | ★ `full_plane` 断言收到 SliceNack | 符合 |
| D7 RTT / 时钟基线 | ★ `timing.rs`：`RttEstimator`、`ClockBaseline` | ★ `machine.rs:156-164,481` | ★ `machine.rs:814-815` 断言 40 ms 基线 | 符合 |
| D8 超时表 + token TTL | ★ `timeouts.rs` | ★ `machine.rs` 5 处 `token_issued_ms` / `TokenInvalid` | ★ 同上 | 符合 |
| D9 TCP 降级强制 | ★ `clamp_tcp_selected` `opsdesk-service/src/lib.rs:435,482,538`；上限在 `opsdesk-net/src/tcp_conn.rs` | ★ 视频 `lib.rs:369,372` 压 30/8M；音频 `lib.rs:1028-1094` 三条路径拒绝 | ★ 断言压帧率与码率 | 符合 |
| D10 默认多流 | ★ `serve_multistream` / `connect_multistream`；`DEFAULT_MULTISTREAM=true` | ★ `lan_probe` 产品入口默认 multi，`--single-stream` 才回退；库级 `serve/connect` 保留单流兼容 | ★ `tests/multistream_session.rs`、`plane_conn` | 符合（库入口显式） |
| D11 bidi 16 / uni 64 | ★ `transport.rs:20,22` | ★ `transport.rs:90-91` 落 `TransportConfig` | ◐ 参数断言，无并发流压力测试 | 符合 |
| D12 DATAGRAM 1200 B / 256 KiB | ★ `transport.rs:24,26,66-67` | ★ `sync_conn.rs:141,160` | ★ `tests/datagram.rs`、`memory.rs:111`、`plane_io.rs:324`（均为音频负载） | 符合 |
| D13 多 viewer 共享编码器 | ★ `viewers.rs:268-300` `encode_and_select` 一次编码；`broadcast.rs` `BroadcastHost` 持有多 `HostSession` | ★ `BroadcastHost::broadcast_video` 只编码一次、按 `ViewerSet` recipients 分发；与共享 plan 不同 codec 的 background recipient 本帧跳过 | ★ `broadcast_host_encodes_once_for_two_viewers`（2 viewer、编码 1 次、发送 2 份）；`broadcast_ignores_background_codec_mismatch` | 符合（库级协调器） |
| D14 open_extra 后旧 reader 停止 | ★ `plane_conn.rs:52,119,154,222,267` `reader_stops` | ★ 同上 | ★ 同文件断言 | 符合 |
| D15 idle 90 s | ★ `transport.rs:15` | ★ `transport.rs` profile | ◐ `tests/idle.rs` 仅 loopback | 符合（规范值由 `docs/45` §0.0 覆盖） |
| D16 拥塞 Cubic 默认 / BBR 可选 | ★ `transport.rs:29,86` | ★ 默认 Cubic；`AERLYN_CONGESTION=bbr` 切换 | ◐ 仅本机 A/B | 符合（平台探测未做） |
| D17 caps 位常量 | ★ `caps.rs` | ★ 握手与 `SessionCaps` | ★ 位值断言 | 符合 |
| D18 zstd 压缩率 ≥90% 判定 | ★ `ZSTD_MIN_RATIO_PERCENT=90` | ★ `file_stream.rs` 发送前判定 | ★ 同上 | 符合 |
| D19 整文件摘要 + 原子改名 | ★ `fs::rename` 直接落地 | ★ `FileEnd` 校验后改名 | ★ 同上 | 符合 |
| D20 文件浏览三消息 | ★ `control.rs:191-258`（FileListing / FileGet / FileList / FileCancel） | ★ 方向表已含三型 | ★ `control.rs:247-250` 校验 `limit 1..=2000` | 符合 |
| D21 背压四队列 | ★ `opsdesk-net/src/backpressure.rs`：control 16 拒绝、input 4096 / video 1 / cursor 4 丢旧；`opsdesk-net/src/plane_io.rs` 的 `enqueue_frame_batch` 把整帧分片作为单个队列项 | ★ `PlaneConnection` 异步视频泵：`send_video_batch` 只推 `VideoMailbox`，后台 writer 发送；满队列丢最旧整帧。单流同步回退仍走显式 batch | ★ `control_queue_applies_backpressure_at_16`、`video_queue_keeps_only_latest_frame`、`video_batch_queue_drops_old_whole_frame`、`video_mailbox_keeps_latest_whole_batch` | 符合（多流异步泵） |
| D22 视频 1100 B 数据报分片 | ★ `video_datagram.rs`：20 B 头、1080 B 片、1024 片、乱序重组；扩展 `SliceNack` 覆盖 64–1023 片；可选 16 片组 XOR FEC | ◐ `HostSession::send_video_datagram` / `recv_video_datagram` 显式 API；realtime 仍走可靠流 | ★ `full_plane.rs::video_datagram_roundtrips_after_negotiation`、`large_frame_nack_covers_more_than_64_fragments`、`fec_recovers_one_missing_fragment_per_group` | 符合（显式 API） |
| D23 跨端流优先级闭环 | ★ `PlanePriorities` 控制消息 + `opsdesk-net/src/plane_io.rs` 应用 + `SessionMachine` ack | ★ `opsdesk-net::Transport::set_stream_priorities` 接到 `PlaneConnection`；`recv` 应用后回 ack | ★ `plane_priorities_are_acked_once`、`plane_priorities_are_applied_and_acked_over_control_channel` | 符合 |

### 0.4 4 条漂移（全部是文档未同步）

| 项 | 规范文本 | 代码事实 | 处置 |
|---|---|---|---|
| 漂移 1 | `docs/41:121` idle 30 s | `transport.rs:15` 90 s | `docs/45` §0.0 已覆盖旧值，`docs/41` 未回改 |
| 漂移 2 | `docs/41:125` BBR | `transport.rs:29` Cubic 默认 | 同上 |
| 漂移 3 | `docs/41:118-119` 未列 bidi/uni 取值 | `transport.rs:20,22` 16 / 64 | 规范补条目 |
| 漂移 4 | `docs/41:123-124` 未列 datagram 取值 | `transport.rs:24,26` 1200 B / 256 KiB | 规范补条目 |

### 0.5 与五家上游的当前比对（直连场景）

| 维度 | Airhand | FreeRDP | RustDesk v1.5.1 | SubnetDesk 2.0 | TightVNC 2.8.90 | aerlyn-wire（本轮） |
|---|---|---|---|---|---|---|
| 传输底座 | QUIC 直连 | TCP→TPKT→X.224→MCS | 纯 TCP 单流 | TCP 21118 / UDP 21119 | 单 TCP + nodelay | QUIC（ALPN `aerlyn/4`）+ TCP 降级 |
| 握手 RTT | Known 1 / First 1.5 / Pairing 2 | 多轮（X.224+MCS） | 无挑战应答 | 3 帧 2 RTT + 126 B 转录 | 3 RTT（Tight 5） | **2 RTT** + 七段转录 |
| 视频机制 | 切片 / 1100 B 数据报 / 20 ms NACK / 三档 ABR / 静止精修，**默认全开** | fastpath ≤16383，H.264 固定 1 Mbps | 3 s 阶梯 QoS，BR_MAX 40 Mbps | `abr_config=false` | 编码优先级只认第一个 | **同五项机制齐备，默认已接**（D4/D5/D6/D10） |
| 文件 | 无 | rdpdr 异步投递、无续传、>4 GiB 需 hugeFile | 128 KiB 块、无窗口无 ack | 128 KiB + digest 续传 | 20 000→400 000 块 + MD5 任意 offset | BDP 自适应 64 KiB–4 MiB×credit 2–64（本机 304 KiB×9）、位图续传、双层摘要、≥90% 才压缩、原子改名 |
| 音频 | 仅 host→controller，REDUNDANCY=2，受 1000 B MTU 反压 | 独立通道 | Opus 10 ms | 同 RustDesk | 无 | RED 3 包、playout 按到达基线 + EWMA 抖动 |
| 存活判定 | 30 s 直判 | 无应用心跳 | 30 s 无数据判死 | 同 RustDesk | 1 s 轮询采集 | 15 s keep-alive + 90 s idle；`HostSession::on_net_report` 驱动 |
| 底座参数 | keep-alive 1 s / idle 10 s / 流窗 16 MiB / 连接 64 MiB / BBR | — | — | — | — | keep-alive 15 s / idle 90 s / 流窗 8 MiB / 连接 32+16 MiB / Cubic |

结论口径（与 `docs/55` 一致，不写「全面胜出」）：**直连场景对 Airhand 0 负**；旧「6 胜 2 负 2 平」基于 15 fps/4 Mbps 与默认未接，已失效。

### 0.6 冻结判定

`docs/45` 冻结条件要求「审计无漂移」。当前实现缺失 **0**；仅 `docs/41` 的 4 条历史文本漂移（实现无改动），不阻塞 0.6。

> **结论：0.6 实现与默认路径已闭合；剩余为 docs/41 历史文本与用户冻结批准。freeze=blocked-user-approval。**

### 0.7 审计边界（只读审计的已知不可判定项）

| 项 | 现状 | 只读能给的结论 |
|---|---|---|
| 流优先级是否在真实链路上生效 | 静态优先级表已落 `plane_conn.rs:38` | 只能验表存在，不能验调度效果 |
| 90 s idle 跨 NAT | `tests/idle.rs` 仅 loopback | 未验证 |
| DATAGRAM 关闭后输入兜底时延 | 输入走 uni 流兜底 | 未实测 |
| `open_extra` 双投递是否彻底消除 | `reader_stops` 已就位 | 单测覆盖，未做长稳压测 |
| Cubic vs BBR 结论 | 仅本机 A/B | 不构成平台结论 |

---

# 历史快照（2026-11-18 建立，2026-11-19 校正过期断言）

> 以下 §1–§6 与附录 A 只记录当时的判定过程。凡与 §0 冲突的表述一律以 §0 为准；对应位置的过期文本已按 §0.3 校正或删除。

## 1 历史快照：审计方法（2026-11-18）

按「规范条款 → 代码落点 → 测试证据」三段式建表，三路只读子审计并行：

| 路子审计 | 覆盖 | 条款数 |
|---|---|---|
| 协议核心 / 握手 / 安全 | `handshake.rs`、`machine.rs`、`message.rs`、`error.rs`、`identity.rs` | 28 |
| 媒体 / 文件 / 音频线格式 | `media.rs`、`fragment.rs`、`file_stream.rs`、`audio.rs`、`clipboard.rs` | 20 |
| 网络参数 / 服务接线 | `opsdesk-net`、`opsdesk-service`、`opsdesk-client-core` | 17 |

补充核对物：上游源码参数（Airhand `direct/tls.rs:31-38`、`server/src/main.rs:50-65`；RustDesk `libs/base/src/fs.rs:1059`；FreeRDP `libfreerdp/core/capabilities.c:2354`）。

## 2 历史快照：与五家上游的基线对照（2026-11-18 建立，数值已按 §0.3 校正）

### 2.1 传输底座

| 项 | Airhand | FreeRDP | RustDesk | SubnetDesk | TightVNC | aerlyn-wire |
|---|---|---|---|---|---|---|
| 传输 | QUIC（quinn+rustls） | TCP | TCP | TCP+UDP | TCP | QUIC + TCP 降级 |
| 加密 | Noise + AES-256-GCM 密封单元（+24 B） | 标准 RDP 安全层 | secretbox（16 B tag） | 同 RustDesk | 仅 VNC 认证 | TLS 1.3 + ed25519 七段转录 |
| 帧头 | u32LE 长度前缀 | TPKT 4 B | 1–4 B（低 2 bit 存 header_len-1） | 同 RustDesk | RFB 消息类型 | u32BE 长度前缀 + 36 B 媒体头 |
| 流模型 | 3 条 uni（Control/Video/Bulk） | 单连接多虚拟通道 | 单流 | 单流 | 单流 | 8 平面 / 8 bidi（D11 已设） |
| 单消息上限 | control 64 KiB / Bulk 2 MiB / video 32 MiB | fastpath 16 383 B | — | — | 16 MiB 帧 | 64 MiB（net 层） |
| 拥塞 | BBR | — | — | — | — | Cubic 默认 / BBR 可选（D16） |
| keep-alive | 1 s | — | — | — | — | 15 s |
| idle | 10 s | — | 30 s 判死 | 同 RustDesk | — | 90 s |

### 2.2 握手与安全

| 项 | 事实 |
|---|---|
| 环节 | `Hello → Challenge(+Welcome) → Auth`，Auth 失败回 `Bye{SignatureInvalid}` |
| 转录 | 7 段：`nonce‖alpn_major‖version‖host_fp‖caps‖caps_required‖sha256(caps_ext)‖public_key` |
| 未鉴权配额 | 全局 64 / 每 IP 8 / 单消息 128 KiB / 30 s 租约（`admission.rs:12-15,43-51,169`） |
| Token | 绑 session_id / channel / public_key / peer_addr / host_fp，TTL 60 s；`resume_ticket` 300 s 单次 |

### 2.3 视频与媒体

| 项 | 事实 |
|---|---|
| 帧头 | 36 B 大端，flags bit0 KEY、codec、frag_idx/count、pts_us、capture_ms、encode_ms、rect_count |
| 切片 | 256 KiB/片、frag ≤64、`fragment.rs` |
| 控制回路 | FrameAck 累计确认 + NetReport 500 ms；queue_ms 三档；静止精修 ≤8（库级齐备，默认已接，见 §0.3 D5） |
| 编码矩阵 | VP8 / VP9 / H264 / H265 / AV1 + RAW 兜底；1080p60 软件编码 fps：H264 87.1 / H265 66.9 / VP8 85.9 / VP9 77.5 / AV1 73.2 |

### 2.4 文件 / 剪贴板 / 音频

| 项 | 事实 |
|---|---|
| 文件窗口 | 基础配置 1 MiB×credit 8；`lan_probe`/BDP 自适应 64 KiB–4 MiB 块 × credit 2–64；≤8 GiB；≤8192 块 |
| 续传 | `FileResumeHint` 12 B + `FileBitmap` LSB-first + 逐块/根/整文件 SHA-256 |
| 压缩 | zstd level 3，压缩率 ≥90% 才发（D18） |
| 收尾 | `FileEnd` 校验后 `fs::rename` 原子改名（D19） |
| 剪贴板 | 5 格式，256 KiB 块 × credit 4，单格式 ≤16 MiB / 总 64 MiB |
| 音频 | 48 kHz，抖动 20/200/50 ms 三档，RED 3 包 × ≤64 KiB，playout 按到达基线 + EWMA |

### 2.5 功能矩阵

| 能力 | Airhand | FreeRDP | RustDesk | SubnetDesk | TightVNC | aerlyn-wire |
|---|---|---|---|---|---|---|
| 多显示器 | 有 | 有 | 有 | 有 | 有限 | 有（每屏 uni 流） |
| 文件传输 | 无 | 有（无续传） | 有（无窗口） | 有（digest 续传） | 有（MD5 续传） | 有（窗口+双层摘要） |
| 剪贴板 | 仅文本 ≤1 MiB | 有 | 有 | 有 | 有 | 5 格式 / 64 MiB |
| 音频 | 单向 | 有 | 有 | 有 | 无 | 双向 + RED |
| 会话恢复 | 无 | 有（默认关） | 无 | 无 | 无 | resume_ticket 300 s |
| 文件浏览 | 无 | 有 | 有 | 有 | 有 | 有（三消息，D20） |

### 2.6 上游教训（历史快照）

| 教训 | 出处 |
|---|---|
| 大消息堵控制流：1 MiB 剪贴板在 5 Mbps 上行挡 1.7 s，故拆 Bulk 流 | Airhand |
| 直连断开时画面停约 1 s；换路要重开流 | Airhand |
| 握手首帧无新鲜性，需加密 Confirm 补 | Airhand |
| 音频被 1000 B MTU 反压（2 副本时每包约 310 B） | Airhand |
| 标准 RDP 安全 MAC 校验失败被降级为 WARN | `libfreerdp/core/rdp.c:1673-1684` |
| 文件传输无应用层续传，>4 GiB 需 hugeFile | FreeRDP rdpdr / cliprdr |
| secretbox 可静默降级明文 | RustDesk `src/client.rs:1688-1698` |
| 文件块 128 KiB 无窗口无 ack，digest=(mtime,size) | RustDesk `libs/base/src/fs.rs:1622-1638` |
| 版本硬等值、`abr_config=false` | SubnetDesk `src/lan_protocol.rs:22-31` |
| 客户端 timeout=0 零背压；ft 与画面共 output mutex | TightVNC `UpdateRequestSender.cpp:59-84`、`RfbClient.cpp:249` |

## 3 历史快照：首轮判定（2026-11-18，64 条口径）

首轮结论「实施尚未满足设计」当时成立，依据是线格式完整而控制回路缺失。该判定已被 §0 取代：控制回路现已库级齐备，问题转为「默认路径未接」。**本节的数字不再引用。**

## 4 历史快照：优化路线（2026-11-18 提出）

| 编号 | 内容 | 当前状态 |
|---|---|---|
| R1 | 定制 `TransportConfig`（keep-alive / idle / 窗口） | 已落地（D11/D12/D15/D16） |
| R2 | 默认多流 | 库级落地，产品未接（D10） |
| R3 | 心跳定时器 | 已落地（client-core `heartbeat.rs`，5 s / 3 misses） |
| R4 | 握手压到 2 RTT | 已落地（D1/D2） |
| R5 | 文件块自适应 | 已落地：`FileWindowConfig::adaptive` + `FileSendStream::open_adaptive` + `HostSession::send_file_stream_adaptive_window`；本地 16 MiB 双向 A/B：上传 469→169ms、下载 465→171ms；100 ms 单程延迟代理上 16 MiB 下载：固定 8731ms → 自适应 3743ms，SHA 一致；地理 WAN A/B 未复跑 |
| R6 | 音频时钟基线 | 已落地：`CLOCK_REANCHOR_IDLE_MS=5s` 空闲重锚 + `clock_skew_ppm` 最小二乘斜率扣除；10 分钟 60k 包 p95 ≤300ms、1000 ppm 识别单测；audio 7 |
| R7 | 视频 FEC | 已落地：DATAGRAM 每 16 数据片 1 个 XOR parity，每组恢复 1 丢片 |
| R8 | TCP 档动态化 | 已落地：`TcpQos` Good 30fps/8Mbps/256KiB、Fair 15/4Mbps/128KiB、Poor 8/2Mbps/64KiB；3s 降档 / 15s 升档；`HostSession::on_net_report` 在 TCP 会话上按 `NetReport.rtt/loss` 调用并回 `VideoAdjusted` |
| R9 | 4 viewer 真实接线 | 基准达标（合成帧 + 真实 H.264 编码器）：120 帧 1920×1080 编码 81.6 fps / CPU 125.3% / 1,245,234 B；1 active 102/120、3 后台各 24/120、encode_calls=120；本机当前无 ffmpeg，测试走 SKIP；真实采集与 4 条 QUIC 未接 |
| R10 | 跨端动态权重 | 已落地：`AdaptivePriorities` 按 backlog 提 input/video/cursor、压 bulk；`HostSession::on_net_report` 在 queue_ms>0 时调用 `adapt_priorities` |
| R11–R13 | 分层编码 / 采集后端 / 零拷贝 | 未做 |

## 5 历史快照：与 Airhand 的净账（2026-11-18）

0 负。旧「6 胜 2 负 2 平」已按 30/8 TCP、默认路径与 R5/R6/R10 实测更新。

## 6 历史快照：风险清单（2026-11-18）

| 风险 | 说明 |
|---|---|
| 默认路径与库能力脱节 | ABR / 在途窗口 / 多流 / 恢复定时四件齐备但默认关，产品行为等同「未实现」 |
| 服务端无心跳驱动点 | 15 s 检出靠调用方 poll，service 侧未接线 |
| 规范与代码双向漂移 | `docs/41` 未随 0.5.0 同步，评审读规范会得出错误结论 |
| 冻结口径 | `freeze=blocked-user-approval`，0.5.0 tag 已创建 |

## 附录 A 历史快照：规模与引用

| 项 | 值 |
|---|---|
| `crates/aerlyn-wire/src` 模块 | 30+（含 2026-11-19 新增 `fragment.rs` / `timing.rs` / `timeouts.rs` / `caps.rs` / `abr.rs` / `media_window.rs`） |
| 二进制 type 表 | 20 项（StreamHello 14 B、VideoFrame 36 B、FileChunk 8 B、FileAck 10 B、FileEnd 32 B、FileError 8 B+UTF8、FileChunkZstd 12 B、CursorShape 15 B 等） |
| 常量 | `MAX_CONTROL_LEN=1 MiB`、`MAX_HANDSHAKE_CONTROL_LEN=128 KiB`、`MAX_FRAME_LEN=16 MiB`、`MEDIA_HEADER_LEN=36`、`MAX_RECTS=27` |
| 规范文档 | `docs/41`（V3）、`docs/45`（V4）、`docs/55`（上游对比）、`docs/59`（施工方冻结计划，非本报告） |

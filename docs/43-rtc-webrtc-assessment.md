---
type: technology-assessment
status: draft
date: 2026-11-16
targets:
  - rtc 0.8.2（crates.io，2026-01-24）
  - rtc 0.21.1（crates.io，2026-10-11，最新）
  - docs/41-protocol-spec-v3.md
related:
  - docs/42-v3-vs-rustdesk.md
---

# `rtc` 能不能承载 opsdesk V3？

> **后续**：V3 已改为**只考虑直连**（D-V3-18，QUIC 默认）；本文的 WebRTC/carrier 结论仅作未来非直连场景参考。0.8.2 仍然不建议。
> 对象：crates.io 的 `rtc`（webrtc-rs 的 **sans-I/O** WebRTC 实现）。
> 方法：读 0.8.2 与 0.21.1 的源码/元数据；不编译、不集成。
> 结论先行：**能当 carrier，不能"直接用"；0.8.2 不建议。**

---

## 0. 结论

| 问题 | 答案 |
|---|---|
| `rtc` 有 V3 需要的能力吗？ | 有：ICE/STUN/TURN、DTLS、SCTP data channel、RTP/RTCP、媒体轨道、NACK/TWCC/PLI、simulcast/SVC |
| 能把 V3 的消息跑上去吗？ | 能：control/file 走 reliable ordered channel；input/cursor 走 partial-reliable unordered；video 建议走 media track |
| 能直接满足 V3 的 SLO 吗？ | **不能直接满足**：`rtc-sctp` 的 `RTO_MIN=1000ms`（0.8.2 初始 RTO 还是 3000ms），一次尾丢包就是 1–3 秒；与 RustDesk fork 的原因一致 |
| 0.8.2 能用吗？ | **不建议**：比最新 0.21.1 旧 9 个月，API/依赖都旧，SCTP 问题没修，离线 registry 也没有 |
| 那怎么用？ | 只作为 `carrier=webrtc` 的 301 档：video 走 media track，control 走 reliable channel，input 走 partial-reliable；或干脆继续 QUIC |

---

## 1. 它是什么

- 描述：**Sans-I/O WebRTC implementation in Rust**（webrtc-rs 新一代内核）。
- API 形态：你提供网络 I/O 和时钟，它只做协议状态机：
  `poll_write / poll_event / poll_read / poll_timeout / handle_read / handle_timeout`。
  不是"开箱即用的 async PeerConnection"；要么自己写 UDP 事件循环，要么用上层 `webrtc` 门面。
- 版本：0.8.2 发布于 2026-01-24；之后跳到 0.20.x/0.21.x，最新 **0.21.1**（2026-10-11）。
- 0.8.2 规模：约 2.0 万行、134 个文件、325 KB 包；28 个 normal 依赖，包括 15 个 `rtc-*` 子 crate、`rustls 0.23.35`、`rcgen 0.14.6`、`rand 0.9.2`。
- 能力：ICE/STUN/TURN、DTLS、SCTP、data channel（reliable / partial-reliable rexmit/timed，ordered/unordered）、RTP/RTCP、媒体轨道、PLI/NACK/TWCC/RTCP Reports、simulcast/SVC。

---

## 2. 与 V3 的映射

| V3 平面 | `rtc` 上的承载 | 判定 |
|---|---|---|
| control（JSON） | 一条 reliable ordered data channel | ✅ 可用；丢包时按 SCTP 重传（1 s 级） |
| file / clipboard | 同上（或独立 reliable channel） | ✅ 可用；大块传输会占 SCTP 拥塞窗口 |
| input / cursor | unordered + `PartialReliableRexmit`，`max_retransmits=0` | ✅ 语义接近 DATAGRAM；V3 已有 `seq/ts`，丢了不补 |
| video（帧头 + 编码数据） | **media track（RTP/RTCP）**，或 unordered partial-reliable channel | ⚠ media track 要写 RTP 映射，V3 的 36B 帧头/FrameAck 不适用；channel 方案会受 SCTP 拥塞与分片影响 |
| 会话恢复 / 信令 | SDP offer/answer + ICE，需外部信令 | ✅ 但 V3 的 `ResumeTicket` 要另做 |

---

## 3. 硬指标：SCTP 的 RTO

这是决定"能不能流畅"的唯一硬数字。

| 版本 | 常量 | 值 | 证据 |
|---|---|---|---|
| `rtc-sctp` 0.8.2 | `RTO_INITIAL` | **3000 ms** | `rtc-sctp-0.8.2/src/association/timer.rs:129` |
| `rtc-sctp` 0.8.2 | `RTO_MIN` | **1000 ms** | 同上 `:130` |
| `rtc-sctp` 0.21.1 | `RTO_INITIAL` | **1000 ms** | `rtc-sctp-0.21.1/src/association/timer.rs:170` |
| `rtc-sctp` 0.21.1 | `RTO_MIN` | **1000 ms** | 同上 `:171` |

对照 RustDesk 1.5.1 的 `Cargo.toml:239-242` 原话：

> “RFC 4960's 1s RTO floor makes a single loss cost 1–3s on a link whose RTT is 24–64ms … its AIMD pins a lossy long-haul link to MSS/(RTT*sqrt(p)) …”

含义：

- **可靠 data channel 上丢一个尾包，恢复要 ≥1 秒**；60 fps 下就是 60 帧的停顿。控制/文件能忍，视频和输入不能。
- **partial-reliable unordered** 可以规避重传等待（丢了就丢），但 SCTP 仍按关联做拥塞控制；大文件传输会挤压视频/输入的发送窗口。
- 所以 `rtc` 不能"直接"达到 V3 的 SLO-LAT-1/2（80/50 ms），除非：
  1. 视频走 media track（RTP/RTCP 的 NACK/PLI/TWCC，不走 SCTP）；或
  2. fork `rtc-sctp` 把 RTO/CC 换掉（RustDesk 路线）；或
  3. 接受 1 s 级恢复，明确降级。

补充：0.8.2 的 `INITIAL_MTU=1228`（`rtc-sctp-0.8.2/src/config.rs:10`），与 RustDesk 注释里"IPv6 上会分片"的 1228 一致；Windows 网卡 IPv6 解析问题也在 RustDesk 的 fork 注释里出现过（`Cargo.toml:230-234`），0.8.2 未必修了。

---

## 4. 三种接法

### A. 只做 LAN/原生（V3 现状）

不建议引入 `rtc`：QUIC 已有 streams + DATAGRAM + TLS1.3，且没有 SCTP RTO 问题；WebRTC 的 ICE/STUN/TURN/SDP/DTLS 在静态 IP 局域网是纯开销。

### B. 作为 `carrier=webrtc`（浏览器/公网）

用 **最新 0.21.x**（不要 0.8.2），按 V3 平面映射：

| 通道 | 类型 | 用途 |
|---|---|---|
| `ctrl` | reliable ordered | control / file / clipboard |
| `rt` | partial-reliable unordered（`max_retransmits=0`） | input / cursor（V3 自带 `seq/ts`，丢了不补） |
| video | **media track**（H.264，RTP/RTCP） | 视频；用 RTCP PLI/NACK/TWCC 做关键帧与 ABR |
| 信令 | SDP + ICE/TURN | 走现有 rendezvous，不进媒体平面 |

注意：
- media track 意味着 V3 的 36B 帧头/`FrameAck` **不适用**；要么写 RTP 映射层（把 `frame_id/pts/rect` 映射到 RTP 头/扩展与 RTCP），要么放弃这套帧协议。
- DTLS 指纹必须进应用层签名（RustDesk 的 `SignedId` 就是因此）。
- SCTP 与 RTP 在同一 peer connection 上各自拥塞控制，文件传输与视频会互相踩；要限制 file 的 rate 或独立 peer connection。

### C. 混合

LAN 走 QUIC（V3 原生），公网/浏览器走 `carrier=webrtc`。两套 carrier 共享 V3 消息层，但视频路径不同（QUIC 帧协议 vs RTP）。这是最现实的"通用"路线，代价是双栈维护。

---

## 5. 判定

- **`rtc` 0.8.2：能承载 V3 消息，但不能满足 V3 性能；不建议采用。** 它比 0.21.1 旧 9 个月，SCTP 仍是 3s 初始/1s 下限，且离线 registry 没有。
- **`rtc` 0.21.x：可以作为 `carrier=webrtc` 的实现**，前提是视频走 media track、控制/输入分通道、接受 SCTP 的 1s 重传下限或 fork。
- **V3 的默认路径仍应是 QUIC**：它没有 SCTP RTO 问题，且 V3 的帧协议/多平面/DATAGRAM 已经按 QUIC 设计。
- 一句话：**`rtc` 不是 V3 的替代品，是 V3 在浏览器/公网场景下的一条 carrier；0.8.2 连这条 carrier 都不该选。**

---

## 6. 待验证（真机）

1. `rtc` 0.21.x 在 Windows 上的 ICE host candidate（IPv4/IPv6）是否正常，是否仍需 RustDesk 那类 fork。
2. partial-reliable unordered channel 的实际丢包率、乱序率与端到端延迟（RTT 5/20/60 ms + 2% 丢包）。
3. media track 的 H.264 在 1080p60 下的 PLI 恢复时间、TWCC 收敛速度。
4. SCTP + RTP 双拥塞控制下，文件传输对视频 p95 帧间隔的影响。
5. 与浏览器（Chrome/Edge/Safari）的互通：SDP、H.264 profile、data channel 参数。

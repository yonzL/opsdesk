---
type: comparison-report
status: draft
date: 2026-11-18
scope: Aerlyn Wire 直连协议 vs Airhand / FreeRDP / RustDesk / SubnetDesk / TightVNC
related:
  - docs/41-protocol-spec-v3.md
  - docs/45-protocol-spec-v4.md
  - docs/48-m2-transport-verification.md
  - docs/51-aerlyn-wire-implementation-status.md
  - docs/52-protocol-drift-audit.md
  - docs/53-t1-t22-acceptance-matrix.md
  - docs/54-five-codec-baseline.md
---

# Aerlyn Wire 直连协议差异与优化路线

> **一句话结论（初始评估）**：aerlyn-wire 在「直连 + 单会话 + 视频/文件/音频三面并发」这个战场上，协议设计密度是五个上游里最高的——八平面、帧级 ABR、位图续传、会话内编码切换、RED 音频都是别人没有的；初始版本输在三件工程细节上：**握手多 1 RTT**、**默认仍是单流（队头阻塞没解）**、**QUIC TransportConfig 全走 quinn 默认（心跳/空闲/BBR 全未落地）**。
>
> **2026-11-19 后续状态**：R1 已注入 keep_alive 15s / idle 90s / 窗口配置，95s 空闲、本地 500 MB 339.6 MB/s、T4 2s 黑洞通过；R2 默认 8 流（`--single-stream` 回退），并发 video p95 增量 282 µs、input p95 506.4 µs；R3 完成（Heartbeat + 15.05s 黑洞检出）；R4 结构完成（`Hello.version` 单值、`Challenge`+`Welcome` 同航班、乐观 Welcome 后 Auth）。**场景口径已按用户 2026-11-19 指令调整：LAN-only 为主验收，WAN 直连只要求协议可适用，WAN 延迟/吞吐不作冻结门槛**；VPS WAN 数据（R1 3.30 Mbps、R4 ready 738/1891 ms）仅作参考。最新执行状态见 `docs/56-p0-optimization-status.md`；本文 R1–R4 表格保留初始评估口径。
>
> **口径**：本报告判定的是技术差异，不是 docs/45 §6.1 的「0 负」验收口径——后者只覆盖 T1–T22 判据。主对标仍是 Airhand（0 负底线），其余四家作参照系。

---

## 1. 范围、方法与判定规则

### 1.1 范围

| 维度 | 纳入 | 不纳入 |
|---|---|---|
| 场景 | 直连（LAN / 点对点 VPN / 无中继） | 中转、STUN 打洞、Web 网关、云信令 |
| 平面 | 控制、输入、视频、光标、音频、文件、剪贴板、反馈 | 录屏导出、端口转发、摄像头、终端、白板 |
| 判定 | 协议设计与已落地实现的差异 | 商用性能承诺、未实测的上游目标值 |

### 1.2 证据分级（全文严格遵守）

| 标记 | 含义 |
|---|---|
| **[源码]** | 可直接打开对应 文件:行 核对 |
| **[实测]** | aerlyn-wire 仓库内已有可复现的验证记录（docs/48、51、53、54） |
| **[待验]** | 只能靠真机/抓包确认，不得当结论引用 |

**重要前提**：五个上游里，**只有 aerlyn-wire 有直连实测数字**（M2 回环 + VPS 真机 + lan_probe VM 真机）。RustDesk / SubnetDesk / FreeRDP / TightVNC / Airhand 的仓库内均无直连延迟或吞吐实测值（SubnetDesk 的 docs 仅 7 个 md，全是品牌/DRM/UI；Airhand 的性能数字只存在于代码注释）。所以第 3 节凡涉及上游的「性能」列，只能给**机制差**，给不出**数字差**——这是证据不对称，不是 aerlyn-wire 性能更强。

### 1.3 判定符号

- **胜**：机制上上游没有等价实现，且 aerlyn-wire 有实测或单测锁定。
- **平**：双方机制等价，或差异落在同一量级且未实测分出胜负（音频、多 viewer 按平计）。
- **负**：上游有等价或更强机制，aerlyn-wire 明显落后。

---

## 2. 直连协议栈横向对照

### 2.1 传输与线格式

| 项 | **aerlyn-wire** | Airhand | FreeRDP | RustDesk 1.5.1 | SubnetDesk 2.0 | TightVNC 2.8.90 |
|---|---|---|---|---|---|---|
| 传输 | QUIC v1 + TLS1.3（quinn 0.11.12），协议层只有 trait Connection（aerlyn-wire/src/transport.rs:1-11） | QUIC(quinn)+rustls，直连 ALPN airhand-direct/1 | TCP → TPKT → X.224 → MCS 分层 | 纯 TCP + nodelay | 纯 TCP 21118 + UDP 发现 21119 | 单条 TCP + nodelay |
| ALPN/端口 | aerlyn/4、aerlyn/4-tcp | airhand/1、airhand-direct/1 | 3389（无 ALPN） | 21118 | 21118 | 5900 |
| 分帧 | ch0 为 [u32 len][JSON]；其余 9 B 头 [u8 ch][u16 type][u16 flags][u32 len] | u32 LE len + 16 B 会话头（magic AHS9+sid+lane+prio） | 慢路径 6+4 B、快路径 3 B | 1–4 B 长度（低 2 bit 存 header_len-1）+ protobuf | protobuf，长度帧头在 hbb_common | 1 B type + 定长结构 |
| 魔数/版本 | 无魔数，靠首字节 0..7 分流；版本在 Hello 区间协商 | SIGNAL 9 / SESSION 1，ALPN 带大版本 | 协商包 RDP_NEG_REQ 8 B | 无魔数无版本字段，另走 kx_version | **版本硬等值，差 1 即 bail** | RFB 003.008 + 换行，12 B |
| 复用 | **8 平面 ch0–ch7**；兼容单流 / 实验 8 条 bidi | 3 条 uni（Control/Video/Bulk） | 单 TCP + 动态虚拟通道（最多 30） | **单流单会话，全复用** | 单流（仅端口转发另开 mux） | 单 socket，ft 与画面共锁 |
| 帧头开销 | 9 B 平面 + 36 B 固定头 + 8 B/rect（≤27 rect） | **52 B/帧**（4+24+24 密封） | 3–10 B + 8 B VC 分块头 | 1–4 B + protobuf + 16 B tag | protobuf + 16 B MAC | 每矩形 12 B |
| 加密 | TLS1.3 + ed25519 握手签名 + 一次性票据 | QUIC TLS + **再套一层 Noise**（双层） | 标准 RDP 安全 / TLS / NLA | secretbox（**可静默降级明文**） | Ed25519 transcript + secretbox | 8 字节口令 DES |
| 完整性/摘要 | FileEnd.sha256[32] 线格式；块级/全文件 SHA-256 执行在 `opsdesk-service/src/file_stream.rs` | 无（无文件传输） | 标准安全 MAC **失败仅 WARN** | .digest（mtime+size，非内容哈希） | .digest（mtime+size） | MD5(path,offset,size) 任意粒度 |

### 2.2 握手往返（直连首帧前）

| 实现 | 帧数 | RTT | 证据 |
|---|---|---|---|
| **Airhand** | Known=Noise_IK | **1**（QUIC 1 + IK 语义并行，实际约 2） | handshake.rs:37-42 |
| **RustDesk** | SignedId→PublicKey，再 LoginRequest | **2** | tcp.rs:248-252 |
| **SubnetDesk** | LanClientHello→LanServerHello→PublicKey | **2** | lan_protocol.rs:58-113 |
| **aerlyn-wire** | QUIC 建连 + Hello→Challenge→Auth→Welcome | **3**（Resume 2） | handshake.rs:117-182 |
| TightVNC | 版本 / 安全类型 / ClientInit（Tight tunneling 再 +2） | **3（5）** | RfbInitializer.cpp:61-79 |
| FreeRDP | INITIAL→…→ACTIVE 约 20 状态 + NLA | **待验**（抓包确认） | connection.c:2209-2269 |

**实测**：VPS 真机 connect 162 ms / handshake 151 ms（含一次 RTT + Hello/Welcome），跨省 WAN（docs/48 §3）。LAN 未测——这是第 8 节第 1 个待验项。

---

## 3. 性能逐维对比

### 3.1 视频

| 项 | **aerlyn-wire** | Airhand | FreeRDP | RustDesk | SubnetDesk | TightVNC |
|---|---|---|---|---|---|---|
| 编码集 | VP8/VP9/H264/H265/AV1 + RAW 兜底，偏好 Av1>H265>Vp9>H264>Vp8>Raw | 单编码（H.264 系） | CODECID 10 种（AVC420/444/HEVC/Progressive 等），**GfxH264 默认 FALSE** | H264/H265（VRAM→HWRAM→VP9 回退）/VP8/VP9/AV1 | 同 RustDesk | RAW/RRE/Hextile/Tight/ZRLE + JPEG 子编码 |
| 1080p60 软编实测 | H264 87.1 / H265 66.9 / VP8 85.9 / VP9 77.5 / AV1 73.2 fps（docs/54） | 无 | 无 | 无（QoS 只给目标 40 Mbps） | 无（ABR 在 LAN 路径被关） | 无（无视频编解码） |
| 全链路实时 | 软件 59.4/59.5/59.2 fps（595/595 帧）；AMF 硬件 60.4/59.3/59.1（606/606）（docs/50） | 无 | 无 | 无 | 无 | 无 |
| 码率控制 | **帧级**：FrameAck 20 B（含 decode_done/queue_depth/dropped）+ NetReport 500 ms；在途 ≤ bitrate×(base_rtt+50ms) 且 ≤32 帧/4 MiB | 端到端环路：在途 ≤32 帧/4 MiB，排队 >30 ms 降到 85%、<10 ms 每秒 +15% | **无自适应**，H.264 BitRate 固定 1 Mbps 默认 | 3 s 周期阶梯，先降码率后降帧，每 3 s 最多 +150 kbps | **产品路径 ABR 关闭**，码率直接取质量档 | 无码率概念（无编码器） |
| 关键帧策略 | 请求去抖 + 20 ms 未补齐即请求 KEY；切 codec 首帧必 KEY | RequestKeyframe(after) 去重 | 无应用层请求机制 | keyframe_interval=None，refresh_video 上限 20 次、**间隔 >10 s** | 同 RustDesk | 无 |
| 分片/重传 | 可靠流切片 ≤64 片（`fragment.rs`）；DATAGRAM ≤1100 B、≤1024 片（约 1.05 MiB/帧）；`SliceNack` 12 B + 最多 16 个 u64 扩展字，覆盖 1024 片；可选每组 16 片 1 个 XOR parity；**无跨组 FEC** | 一帧不分片整帧 write_chunk（52 B 固定开销） | fastpath ≤0x3FFF，安全分片 0x3F80 | 一帧一 Message，**无分片** | 同 | 矩形级 |
| 采集驱动 | 脏矩形（≤27 rect）+ pacer（可提前 1/4 周期，落后不补发） | 只编最新帧、丢旧帧 | GDI orders | 60 fps 轮询 | 同 | **1 s 轮询 + 16×16 网格** |

**判定：胜。** 帧级 ABR + 五编码矩阵 + 会话内切换（T16 实测 <300 ms，frame_id 1..5→6）在五个上游里没有等价物。Airhand 的端到端环路是同量级设计但只有单编码；RustDesk/SubnetDesk 的 QoS 是 3 s 级阶梯，SubnetDesk 更是直接关掉了 ABR；TightVNC 根本没有视频编码器。

### 3.2 音频

| 项 | **aerlyn-wire** | Airhand | RustDesk | SubnetDesk | FreeRDP | TightVNC |
|---|---|---|---|---|---|---|
| 编码/包长 | Opus 48 kHz，10 ms，RED 最多 3 包 | Opus 48 kHz 立体声 **20 ms**，REDUNDANCY=2 | Opus LowDelay **10 ms** | Opus **10 ms** 固定立体声 | rdpsnd（PCM/ADPCM/Opus 视后端） | **无** |
| 抖动缓冲 | 20–200 ms，目标 50 ms，EWMA 0.875/0.125 | 应用层排队 | 无显式缓冲策略 | 无 | 无 | — |
| 实测 | p95 71 ms / A-V 漂移 -9.5 ms；T20 200 ms 抖动+125 丢帧+RED 恢复 169 包 → p95 69 ms、A-V -10.5 ms、60.6 fps（docs/53） | 无；文档称被 MTU 反压（1000 B 上限下 2 副本时每包仅约 310 B） | 无 | 无 | 无 | — |
| 上行麦克风 | 有（ch5 双向能力，未接实测） | **无**（仅 host→controller） | 半（VoiceCall 单向为主） | 半 | 有（audin） | 无 |

**判定：平（对 Airhand 按平计）**。aerlyn-wire 有 RED + 抖动上界 + 实测 p95，机制完整；但真实 Opus 网络打包仍属缺口（docs/51 §3）。Airhand 的 20 ms 包 + RED2 在 MTU 下被反压到 310 B，反而更差——按口径记平不记胜。

### 3.3 文件传输

| 项 | **aerlyn-wire** | Airhand | RustDesk | SubnetDesk | FreeRDP(rdpdr) | TightVNC |
|---|---|---|---|---|---|---|
| 是否存在 | 有（ch3 独立平面） | **无**（全仓 transfer/file 零命中） | 有（复用单流） | 有（复用单流） | 有（虚拟通道） | 有（复用控制连接） |
| 块大小 | 1 MiB（64 KiB–4 MiB 可调） | — | 128 KiB（BUF_SIZE） | 128 KiB | IRP 不限，VC 层按 **1600 B** 切（对端不写 VCChunkSize 时） | 20 000 起，/2 或 ×2，上限 **400 000** |
| 窗口/背压 | **credit 8 块；在途 = credit × block（固定 1 MiB 时 8 MiB，自适应 311 KiB×9≈2.8 MiB）** | — | **无窗口、无块级 ACK**，1 ms tick 一块 | 无窗口 | 异步投递，StreamPool 1024 | 无（单块循环） |
| 压缩 | 线格式在 `aerlyn-wire`；zstd(3)/压缩率 <0.9 执行在 `opsdesk-service/src/file_stream.rs` | — | 块级 zstd 3，压小才用 | 先 compress() 更小才用 | zgfx（RDP61）默认，单段 ≤65535 | Tight zlib 3 流持久 + JPEG |
| 完整性 | 线格式/长度校验在 `aerlyn-wire`；块级 + FileEnd 全文件 SHA-256、校验后原子改名执行在 `opsdesk-service/src/file_stream.rs` | — | .digest = (mtime,size) | 同 | 无应用层校验 | MD5(path,offset,size) 任意粒度 |
| 断点续传 | **位图（LSB-first）乱序调度**，FileResumeHint 12 B，FileSparse* 真乱序 | — | 字节偏移续传，先发 digest 等确认（+1 RTT） | 同 | 无应用层续传 | 任意 offset MD5 续传 |
| 实测 | 500 MB 回环：原始 2.112 s（≈1.98 Gbps）、zstd(3) 1.051 s、下载 2.133 s，SHA-256 一致；lan_probe 单流 loopback 174.4 MB/s、VM 真机 5 块 307 207 B zstd 校验通过（docs/53、48） | — | 无 | 无 | 无 | 无 |

**判定：胜。** 唯一同时具备「独立平面 + credit 窗口 + 块级/全文件双摘要 + 位图乱序续传」的实现。RustDesk/SubnetDesk 无应用层流控，压力全给 TCP 发送缓冲；FreeRDP 在 VCChunkSize 缺失时退化为 1600 B 切片；TightVNC 与大文件抢同一把 output 锁；Airhand 直接没有这个功能。

### 3.4 输入与光标延迟

| 项 | **aerlyn-wire** | Airhand | RustDesk | SubnetDesk | TightVNC | FreeRDP |
|---|---|---|---|---|---|---|
| 通道 | ch1 独立平面，单批 ≤16 事件 | Control 流（优先级 10） | 与视频同流 | 同 | 与画面同 socket | fastpath 输入 |
| 实测 | input p95 **0.157 ms**（回环）；2% 丢包+40 ms RTT 下控制 RTT **61 ms**（docs/48、53） | 无 | 无 | 无 | 无 | 无 |
| 阻塞风险 | 单流模式会被 1 MiB 文件块阻塞（**已知**） | 控制流优先级 10，但大消息同样堵（1 MiB 剪贴板挡 1.7 s） | 大帧独占线路，源码自述无法区分大消息与死连接 | 同 | ft 与帧更新共 output mutex | VC 分块 1600 B |

**判定：胜（机制）；负（默认配置）**。机制上 ch1 是独立平面 + 16 事件批 + 4096 队列丢旧，比任何上游都干净；但 sync_conn 默认把 8 路压进 1 条 bidi 流（sync_conn.rs:7-9），文件块或 16 MiB 剪贴板一上来就把输入顶在后面——这条必须靠第 7 节 R2 修掉，否则是纸面胜。

### 3.5 丢包、抖动与恢复

| 项 | **aerlyn-wire** | Airhand | RustDesk | SubnetDesk | FreeRDP | TightVNC |
|---|---|---|---|---|---|---|
| 丢包恢复 | QUIC 重传 + 扩展 SliceNack 请求关键帧；DATAGRAM 可选 16 片组 XOR FEC（每组恢复 1 丢片） | 视频不重传，靠关键帧 | 全靠 TCP | 全靠 TCP | 全靠 TCP；FECR/FECL 只定义未启用 | 全靠 TCP |
| 2% 丢包 + 40 ms RTT | 输入/控制 RTT 61 ms，30/30 帧 3 s 内到（T2） | 无 | 无 | 无 | 无 | 无 |
| 2 s 全丢包 | 会话存活（QUIC 内部恢复，Ping1/Pong1→Ping2/Pong2，T4） | 断时画面停约 1 s（写超时 1 s + 等帧 1 s + 关键帧） | 30 s 无数据判死，无 Resume | 同 | AutoReconnect 默认 FALSE | 无 |
| 重连/续会话 | ResumeState + 一次性票据（TTL 300 s）+ watchdog 库级循环，1 RTT | 换路 250 ms 探测（劣 2 s / 优 3 s / 丢 5 s 判死），**换路要重开流** | 无 resume | 无 | 20 次自动重连（默认关） | 无 |
| 心跳 | **只有 Ping/Pong 消息，无定时器**；QUIC keep-alive 未设 | QUIC keep-alive 直连 1 s / idle 10 s，应用 Ping 15 s，PEER_TIMEOUT 30 s | 服务端 1 s TestDelay 回显 | 同 | TCP keepalive 3 次/5 s/2 s，TCP_USER_TIMEOUT 9 s | 无 |

**判定：平（对 Airhand）**。aerlyn-wire 的 Resume 票据 + watchdog 是 Airhand 没有的（Airhand 换路要重开流、丢旧流未送达帧）；但 Airhand 的双层心跳（QUIC 1 s + 应用 15 s）比 aerlyn-wire 现状态（无定时器、QUIC 默认）更硬。净下来记平，并把心跳补进 R3。

### 3.6 多 viewer / 编码器共享

| 项 | **aerlyn-wire** | Airhand | RustDesk | SubnetDesk | TightVNC |
|---|---|---|---|---|---|
| 机制 | ViewerSet 调度 + 每 viewer 队列 + 共享编码器**设计** | 单 controller | 每屏独立 video_thread + 队列，fps 取最慢者 | 同 | **每 client 独立 FrameBuffer + 编码线程** |
| 实测 | 600 帧模拟：active 600/600、后台 <200 帧（T21） | 无 | 无 | 无 | 无 |
| 真实接线 | **未接** | — | 有 | 有 | 有 |

**判定：平（设计胜、实现未接）**。按会话口径记平，第 7 节 R9 把它接到真实 4 会话。

---

## 4. 功能矩阵（直连视角）

| 功能 | **aerlyn-wire** | Airhand | RustDesk | SubnetDesk | FreeRDP | TightVNC |
|---|---|---|---|---|---|---|
| 多显示器 | 有（DisplayInfo/List/Changed） | 有（列表+切换） | 有（每屏独立线程） | 有 | 有（monitor layout） | 有（DesktopSize 伪编码） |
| 输入注入 | 有（Move/Button/Wheel/Key/Text/Touch） | 有（Win/macOS/X11/evdev/Android） | 有（enigo/uinput/rdp_input） | 有 | 有 | 有 |
| 光标 | 有（CursorShape 15 B，BGRA/PNG/mask 三格式） | 有（槽位+代际缓存） | 有 | 有 | 有（hotspot 越界被静默清零） | 有（RichCursor+PointerPos） |
| 文件传输 | **有（位图续传+双摘要）** | **无** | 有 | 有 | 有（驱动器重定向） | 有（MD5 续传） |
| 剪贴板 | 有（5 格式显式枚举 `text/rtf/html/png/dib`，单条 ≤16 MiB，聚合 ≤64 MiB，credit 4） | 半（仅文本 ≤1 MiB） | 有（MultiClipboards，解压上限 256 MiB） | 有（同 + 文件） | 有（文件流带偏移，>4 GiB 需 hugeFile） | 有（文本 + UTF-8 扩展，无上限） |
| 音频 | 有（Opus + RED + 抖动上界） | 半（仅下行） | 有（下行） | 有（下行） | 有（rdpsnd；audin 麦克风） | **无** |
| 会话内切编码 | **有**（T16 <300 ms） | 无 | 无 | 无 | 无 | 无 |
| 截图 | 有（单帧 PNG/JPEG） | 有 | 有 | 有 | 无 | 无 |
| 录屏导出 | **无** | 无 | 有（Recorder，GOP 240） | 有 | 无 | 无 |
| 端口转发/终端/摄像头 | **无** | 无（有 Web 控制台） | 有 | 有 | 有（rdpdr/rdpsnd 生态） | 无 |
| Web 客户端 | **无** | 有（E2E 在控制台终止） | 有 | 有（WebCodecs：VP9/H264/AV1） | 有（Web 网关） | 有（遗留 Web 端） |
| 采集后端覆盖 | 半（VM 交互桌面 gdigrab error 5） | Win/macOS/X11/evdev | Win/macOS/Linux/Android/iOS | 同 | Win 生态最全 | Win32（老） |

**功能面明确落后三项**：Web 客户端、端口转发/终端/摄像头生态、采集后端覆盖。这三项都不在直连视频/文件/音频对比口径内，列在这里是为了不把「协议密度高」误读成「产品完整」。
---

## 5. 差异结论

### 5.1 对 Airhand（主对标，0 负底线）

| 维度 | aerlyn-wire | Airhand | 判定 |
|---|---|---|---|
| 视频编码广度 | 5 编码 + RAW，各有 1080p60 实测 | 单编码 | **胜** |
| 码率/关键帧回路 | 帧级 FrameAck + NetReport 500 ms + 20 ms 未补齐即 KEY | 端到端环路 + RequestKeyframe 去重 | **胜**（帧级粒度更细） |
| 文件传输 | 独立平面 + credit/block 自适应 + 位图续传 + 双摘要 | **无** | **胜** |
| 剪贴板 | 5 格式显式枚举 / 单 16 MiB / 聚合 64 MiB / 独立平面 | 仅文本 / 1 MiB / 曾堵控制流 | **胜** |
| 平面隔离 | 8 平面（ch0–ch7） | 3 条 uni | **胜** |
| 恢复/续会话 | Resume 票据 1 RTT + watchdog | 换路重开流、丢未送达帧 | **胜** |
| 传输层调优 | QUIC 参数全默认（**未落地**） | BBR + 流窗 16 MiB + keep-alive 1 s + 探测 250 ms | **负** |
| 握手 RTT | 3（Resume 2） | 2（Noise_IK + QUIC） | **负**（差 1 RTT） |
| 音频 | Opus + RED3 + 抖动 20–200 ms，p95 69–71 ms 实测 | 20 ms 包 + RED2，被 1000 B MTU 反压到约 310 B | 平 |
| 多 viewer | 设计 + 模拟实测，未接线 | 单 controller | 平 |

**净账：6 胜 2 负 2 平。** 两负都是**工程落地项而非设计项**，且都能在不动协议的前提下修掉（R1、R4）。这就是本报告的核心判断：**aerlyn-wire 的协议设计不落后，落地成熟度落后。**

### 5.2 对 FreeRDP / RustDesk / SubnetDesk / TightVNC（参照系）

| 对手 | aerlyn-wire 明显强在哪 | 对手明显强在哪 |
|---|---|---|
| **FreeRDP** | 帧级 ABR（对手 H.264 BitRate 固定 1 Mbps）、五编码、文件窗口与摘要、8 平面、QUIC 多流 | 生态完整度（rdpdr/rdpsnd/audin/cliprdr 全通道）、位图/离屏/字形缓存、Windows 兼容面 |
| **RustDesk** | 帧级 ABR、文件 credit 窗口、独立平面、Resume、加密不降级 | 硬件编码路径成熟（VRAM→HWRAM→VP9 回退）、Web 端、录屏、端口转发、产品化成熟度 |
| **SubnetDesk** | 同 RustDesk，且 aerlyn-wire 的 ABR 真的开着（对手 LAN 路径 abr_config=false） | 自带文件压缩 + digest 续传、WebCodecs 端、白名单含 CGNAT/VPN 段 |
| **TightVNC** | 视频编码、码率控制、8 平面、文件窗口、任意维度（对手 1 s 轮询） | 极小实现、文件任意粒度 MD5 续传、部署简单、RFB 生态 |

### 5.3 与「经典协议族」的设计取向差异

| 协议族 | 拉/推模式 | 流控归属 | aerlyn-wire 的取向 |
|---|---|---|---|
| RFB / TightVNC | **拉**：客户端 FBUpdateRequest 10 B 驱动，服务端无速率概念 | 无（TCP 缓冲兜底） | 取推模式 + 显式 credit，避免「客户端请求速度 = 服务端发送速度」的被动 |
| RDP | 推：graphics pipeline + 虚拟通道 | 无应用层，固定 BitRate | 取帧级 ack 闭环，避免固定 BitRate 在 LAN 上浪费 |
| RustDesk / SubnetDesk | 推：单流 protobuf oneof | 无，全靠 TCP | 取多平面，避免「大帧独占线路」 |
| Airhand | 推：3 条 uni + 端到端环路 | 自研码率环 | 同向，但 aerlyn-wire 用 8 平面 + 帧级 ack，更细 |
| WebRTC（docs/43 已评估） | 推 + GCC/transport-cc | 传输层拥塞 + 应用层 pacer | 取 QUIC 内 BBR + 应用层帧级反馈，两层各管一段 |

---

## 6. 上游踩坑清单 → aerlyn-wire 处置

| # | 上游坑（证据） | 根因 | aerlyn-wire 现状 | 处置 |
|---|---|---|---|---|
| 1 | Airhand：1 MiB 剪贴板在 5 Mbps 上行堵控制流 1.7 s，导致 ack 迟到→在途窗口停→ABR 误判拥塞（crates/airhand-proto/src/session.rs:14-17） | 大消息与控制帧同流 | 已分 ch7；但**单流模式下仍同一条 bidi** | R2 必须落地 |
| 2 | RustDesk：一帧一 Message，源码自述「无法区分传大消息与半途死掉，30 s 超时是唯一活性信号」（hbb_common/src/stream.rs:112-125） | 无分片、无平面 | 有 9 B 平面头 + 36 B 固定视频头（+8 B/rect） | 已解，保持 |
| 3 | SubnetDesk：版本硬等值，差 1 即 bail；CHANGELOG 记录曾因版本误判禁用剪贴板/续传（src/lan_protocol.rs:22-31） | 用版本字符串做能力闸门 | 单值 `version`（不等即 `Bye 1`）+ `caps_required` 位掩码 + 53 类型未知保留 | 已解（R4 删除区间协商） |
| 4 | FreeRDP：标准 RDP 安全 MAC 校验失败被注释降级为 WARN，注释直言无法防 MITM（libfreerdp/core/rdp.c:1673-1684） | 兼容优先 | 握手签名硬失败 + ticket 单次 | 已解；补一条「失败不得降级」的单测 |
| 5 | RustDesk：签名不符/无信任身份则继续非安全连接（src/client.rs:1688-1698） | 宁可明文也不断 | 同 4 | 明文降级列为禁止项 |
| 6 | TightVNC：客户端 timeout=0 立刻重发请求，服务端零背压，注释自留 todo（viewer-core/UpdateRequestSender.cpp:59-84） | 拉模式无预算 | credit 窗口 + 在途上限 | 已解，保持 |
| 7 | TightVNC：ft 与画面抢同一 output mutex，大文件期间帧更新被阻塞（rfb-sconn/RfbClient.cpp:249） | 单 socket 单锁 | ch3 独立平面 | 已解；R2 保证真的走上独立流 |
| 8 | TightVNC：默认 1 s 轮询采集 + 16×16 网格（desktop/Poller.cpp:110-112） | 老实现 | 脏矩形 + pacer | 已解，保持 |
| 9 | Airhand：换路要重开流，旧流未送达帧直接丢（crates/airhand-link/src/host/write.rs:94-100） | 每帧校验 stable_id | Resume 保留 frame_id 连续性 | 已解，保持 |
| 10 | Airhand：握手首帧无新鲜性，需补加密 Confirm（crates/airhand-proto/src/handshake.rs:59-68） | IK 首帧 | nonce32 入签名 + 2 RTT | 已解（R4 合并时不得丢新鲜性） |
| 11 | RustDesk：续传身份用 mtime+size，跨机拷贝会误判可续传（libs/base/src/fs.rs:1622-1638） | 无内容哈希 | 块级 SHA-256 + 位图 | 已解，保持 |
| 12 | Airhand：音频被 1000 B 数据报 MTU 反压，2 副本时每包只剩约 310 B（crates/airhand-proto/src/lib.rs:232-234） | RED 副本挤在 MTU 里 | 音频走 QUIC 流（非 DATAGRAM），无此限制 | 已解，保持 |
| 13 | FreeRDP：VCChunkSize 对端不写即回落 1600 B（libfreerdp/core/capabilities.c:2275-2287） | 单向默认值 | 块大小双向显式协商 | 已解；R5 把块大小做成自适应 |
| 14 | RustDesk：大帧独占线路期间输入事件排队 | 单流 | 见 1 | R2 |

---

## 7. 优化路线

排序原则：先修「会让设计优势在真机上失效」的落地项（P0），再补「守住胜势」的边缘机制（P1），最后做「拉开差距」的增量（P2）。每条都给验收判据，且判据必须是可复跑的数字，不接受「感觉更顺」。

### P0 — 不修就等于没做（4 项，估 3–5 人日 + 真机 1 天）

| ID | 事项 | 现状证据 | 做法 | 验收判据 |
|---|---|---|---|---|
| **R1** | QUIC TransportConfig 定制 | crates/opsdesk-net/src/lib.rs:107-125 只建 crypto，全走 quinn 默认 | 显式设 keep_alive_interval 15 s、max_idle_timeout 30 s、stream_receive_window 8 MiB、send_window、initial_mtu 1200、max_datagram_frame_size 1200、拥塞 BBR（p95 RTT>2×base 持续 30 s 切 Cubic）、SO_RCVBUF 4 MiB | 空闲 90 s 会话不断（现默认下必断）；T4 复跑绿；WAN 下行 Mbps ≥ 现状 23.55 不退化 |
| **R2** | 默认切 8 平面多流 | ~~crates/opsdesk-net/src/sync_conn.rs:7-9 单流承载 8 路；plane_conn.rs 已有 8 bidi 但非默认~~ **2026-11-18 已完成本地出口**：`DEFAULT_MULTISTREAM=true`，`lan_probe` 默认多流、`--single-stream` 回退 | 把 PlaneConnection 提为默认，单流降为兼容回退 | 500 MB 文件传输并发时，视频帧时延 p95 增量 ≤ 10 ms；输入 p95 ≤ 5 ms（同机基线对比）→ **实测 video 增量 282 µs、input 506.4 µs**；WAN 仅参考 |
| **R3** | 应用层心跳定时器 | crates/aerlyn-wire/src/control.rs:271-282 只有 Ping/Pong 消息，全仓无定时器 | HostSession 5 s Ping，3 次无 Pong 判死；与 Resume 票据联动 | 拔网线/黑洞注入后 ≤15 s 检出并进 Resume；Ping 帧 ≤64 B |
| **R4** | 握手压到 2 RTT | crates/aerlyn-wire/src/handshake.rs:117-182 四帧 = 2 RTT，加 QUIC 建连共 3 | 方案 A：Challenge 与 Hello 合并（caps 入 QUIC 首帧 ext）；方案 B：Auth 与 ChannelHello 合并。任一方案都必须保留 nonce 新鲜性与 ed25519 签名原文 | 初始评估阈值 WAN 首帧 ≤110 ms（2026-11-19 起仅参考，不作冻结门槛）；签名/票据单测全绿；重放测试仍拒绝 |

### P1 — 守住胜势（5 项，估 5–8 人日）

| ID | 事项 | 现状证据 | 做法 | 验收判据 |
|---|---|---|---|---|
| **R5** | 文件块大小与 credit 自适应 | `FileWindowConfig::adaptive` 按 BDP 计算；`FileSendStream::open_adaptive`/`HostSession::send_file_stream_adaptive_window` 已接；`FileOffer.credit` 由发送方携带并由接收端继续广告 | 按 BDP 估块大小（LAN 0.2 ms×1 Gbps 约 25 KB → 用 64–256 KiB；WAN 提到 2–4 MiB），credit 随块大小反比调整；在途 = credit×block，本轮 311296×9≈2.8 MiB | 本机 16 MiB 双向 A/B：上传 469→169ms、下载 465→171ms；100ms 单程代理 16 MiB 下载：固定 8731ms→自适应 3743ms，SHA 一致；地理 WAN A/B 待补 |
| **R6** | 音频抖动缓冲时钟基线归零 | `crates/aerlyn-wire/src/audio.rs` 除 5s 空闲重锚外，新增到达时间对 RTP 时间戳的最小二乘斜率 `clock_skew_ppm`，按 ppm 从目标窗口扣除持续漂移；60k 包/10 分钟 p95 单测通过 | 用空闲重锚 + ppm 斜率拟合，而非累计晚到顶到 200 ms 上界 | 10 分钟 p95 ≤300ms、1000ppm 漂移识别均测；更严的 80ms/A-V 漂移尚未实测 |
| **R7** | 视频 DATAGRAM 切片加前向纠错 | `fragment_video_fec` 每 16 数据片追加 1 个 XOR parity；接收端每组恢复 1 丢片 | XOR 奇偶校验片（每 16 片 1 片），显式 API 启用 | 已实现单丢片恢复；默认不启 parity，1% 随机丢包实测待补 |
| **R8** | TCP 降级档动态化 | `TcpQos` Good 30fps/8Mbps/256KiB、Fair 15fps/4Mbps/128KiB、Poor 8fps/2Mbps/64KiB；3s 降档、15s 升档；`HostSession::on_net_report` 已接 | 按 RTT/loss 分三档并 clamp fps/kbps/帧长 | 控制器单测通过；三档 60s 实测待补 |
| **R9** | 4 viewer 共享编码器真实接线 | 合成帧 + 真实 H.264 编码器基准：120 帧、81.6 fps、CPU 125.3%、1,245,234 B；4 会话 encode_calls=120。本机当前无 ffmpeg，测试走 `R9_ENCODER_SKIP` | 单编码器多路分发 + 每 viewer 独立 credit 与丢帧策略 | 真实 4 条 QUIC/采集/present 未接；当前为编码+内存分发基准，数字来自配置过 ffmpeg 的运行 |

### P2 — 拉开差距（4 项，估 10–15 人日）

| ID | 事项 | 理由 | 验收判据 |
|---|---|---|---|
| **R10** | 同 channel 多流加权 + 跨端权重协商 | `PlanePriorities` 双向消息已在 `crates/aerlyn-wire/src/control.rs:336-341` 定义、`machine.rs:487-495` 同 req_id 回显 ack、`plane_io.rs:235-256` 应用到连接；`AdaptivePriorities` 按各平面 backlog 动态调权（`control.rs:431-470`）；参考实现映射在 `crates/opsdesk-net/src/plane_conn.rs:297,643` | 双端协商后权重在 NetReport 回读一致；100 Mbps 限制下 control 时延不受 video 影响 |
| **R11** | 分层编码（VP9 SVC / H.265 temporal layers） | 多 viewer 与弱网下比「整帧丢弃」更省带宽 | 3 层空间/时间分层，后台 viewer 只收 base layer，active 码率不变 |
| **R12** | 采集后端补齐 | VM 交互桌面 gdigrab error 5（docs/51 §3） | Win VM / RDP 会话 / 无 GPU 三环境各出一帧 1080p，帧率 ≥25 |
| **R13** | 文件路径零拷贝 + 并行摘要 | 1 MiB 块串行 SHA-256 是 174 MB/s 的隐性上限 | 4 KiB 对齐 read_at/overlapped；摘要线程池 4 路；500 MB 端到端 ≤0.8 s（现 1.051 s） |

### 里程碑映射

| 阶段 | 内容 | 出口 |
|---|---|---|
| M1（1 周） | R1 + R2 + R3 | T4 复跑绿；空闲 90 s 不断；文件并发下视频 p95 增量 ≤10 ms |
| M2（1.5 周） | R4 + R5 + R6 | 首帧 ≤110 ms；小文件 −30%；音频 10 min 不漂 |
| M3（2 周） | R7 + R8 + R9 | 1% 丢包 ≥58 fps；4 viewer 真实接线 |
| M4（3 周） | R10–R13 | 权重协商、SVC、采集三环境、零拷贝 |

---

## 8. 需真机验证清单（不得当结论引用）

1. **LAN 首帧耗时**：aerlyn-wire 3 RTT vs Airhand 2 RTT，在 0.1–0.3 ms RTT 的 LAN 上折算差约 0.2–0.6 ms；WAN 差约一个 RTT。两者都要实测。
2. **单流 vs 8 流**：队头阻塞的实际帧时延增量（docs/52:45 只验证了握手/Resume/文件块，无帧时延）。
3. **R1 前的默认行为**：quinn 默认 idle timeout 下 LAN 空闲多久断开（决定 R3 紧迫度）。
4. **自适应 block×credit 是否匹配 LAN BDP**：固定 1 MiB×credit 8 时在途 8 MiB；当前自适应按 BDP 取 block/credit，本机 200 ms/100 Mbps A/B 为 311296 B×9≈2.8 MiB，LAN BDP 约 25 KB 时仍应按实际路径重算。
5. **zstd(3) 2.112 s→1.051 s 的收益**在真实磁盘（非内存源）上的复现。
6. **TCP profile 的 30 fps** 已闭合（0.6.1 复核）：`HostSession::on_net_report`（`opsdesk-service/src/lib.rs:790-804`）在 `TcpQos::observe` 判定换档后写回 `selected.max_fps/max_kbps` 与 `fps_cap`，并下发 `VideoAdjusted`；发送节拍用 `effective_fps_cap()`（`:862`）计算周期，Good 档 30 fps 会被真正执行，而非只存在于常量。
7. **4 会话共享编码器**的真实 CPU/内存曲线。
8. **QUIC DATAGRAM ≤1100 B 在两个 MTU 不同路径上的丢弃率**（影响 R7 设计）。
9. **音频真实 Opus 打包**后 p95 是否仍 ≤80 ms（现为本地链路）。
10. **上游对照数字**：五个上游仓库内均无直连实测，若要做「数字级」对标，必须在同一台机器、同一段网线、同一段录制源上重跑它们的官方 build——否则只能停在机制对比。

---

## 附录 A：证据索引

**aerlyn-wire 规格**：docs/41-protocol-spec-v3.md（握手/八平面/ABR/文件/剪贴板/背压）、docs/45-protocol-spec-v4.md（五编码/§6.1 判据/§7.6 文件窗口/§7.7.1 类型表/§7.10 QUIC 适配）、docs/48-m2-transport-verification.md（M2 回环 + VPS 真机）、docs/51-aerlyn-wire-implementation-status.md §3（缺口）、docs/52-protocol-drift-audit.md（漂移）、docs/53-t1-t22-acceptance-matrix.md（T1–T22）、docs/54-five-codec-baseline.md（五编码 fps）。

**aerlyn-wire 源码**：crates/aerlyn-wire/src/channel.rs:21-25（上限常量）、crates/aerlyn-wire/src/media.rs:9（36 B 固定头 + 8 B/rect）、crates/aerlyn-wire/src/transfer.rs:12-22（块/credit/上限）、crates/aerlyn-wire/src/audio.rs:9-21（48 kHz/RED3/抖动）、crates/aerlyn-wire/src/handshake.rs:117-182（2 RTT）、crates/aerlyn-wire/src/machine.rs:160-190（Resume 不承载视频在途）、crates/aerlyn-wire/src/control.rs:271-282（Ping/Pong 无定时器）；crates/opsdesk-net/src/lib.rs:107-125（TransportConfig 未定制）、crates/opsdesk-net/src/pacer.rs:1-5、crates/opsdesk-net/src/tcp_conn.rs:15-20、crates/opsdesk-net/src/sync_conn.rs:7-9、crates/opsdesk-net/src/plane_conn.rs:34-38。

**上游**（全部只读，未做任何改动）：Airhand crates/airhand-proto/src/framing.rs、crates/airhand-proto/src/media.rs、crates/airhand-proto/src/handshake.rs、crates/airhand-proto/src/lib.rs、crates/airhand-proto/src/session.rs、crates/airhand-link/src/host/write.rs、crates/airhand-link/src/flow.rs；FreeRDP libfreerdp/core/tpkt.c、libfreerdp/core/rdp.c、libfreerdp/core/fastpath.c、libfreerdp/core/nego.c、libfreerdp/core/capabilities.c、libfreerdp/core/channels.c、libfreerdp/core/security.c、libfreerdp/codec/rfx.c、libfreerdp/codec/progressive.c、libfreerdp/codec/h264.c、channels/rdpdr、channels/cliprdr、channels/drdynvc；RustDesk hbb_common/src/bytes_codec.rs、hbb_common/src/tcp.rs、hbb_common/src/stream.rs、src/server/video_qos.rs、src/server/video_service.rs、src/server/audio_service.rs、libs/base/src/fs.rs；SubnetDesk src/lan_server.rs、src/lan_protocol.rs、src/lan.rs、src/server/video_qos.rs、libs/base/protos/message.proto；TightVNC rfb-sconn/RfbInitializer.cpp、rfb-sconn/EncodeOptions.cpp、rfb-sconn/RfbClient.cpp、fb-update-sender/UpdateSender.cpp、viewer-core/RemoteViewerCore.cpp、viewer-core/UpdateRequestSender.cpp、desktop/Poller.cpp。

## 附录 B：术语

- **平面（plane）**：aerlyn-wire 的通道抽象，ch0–ch7 各自独立类型空间，可映射到独立 QUIC 流。
- **credit**：接收方显式授予的发送额度（块数），aerlyn-wire 用它做文件/剪贴板的真背压。
- **ABR**：应用层码率自适应，靠 FrameAck/NetReport 闭环调节。
- **RED**：音频冗余编码，每包携带前 N 包副本以抗丢包。
- **RTT（握手列）**：从 TCP/QUIC 建连完成到应用层可发第一条业务消息的往返数，不含 DNS。

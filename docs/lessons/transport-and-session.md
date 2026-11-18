# 上游考古 · 传输与会话层（评审 v2 用）

> **覆盖**：版本协商、ALPN/握手、降级、QUIC 参数、拥塞控制、TCP 兜底复用、会话恢复、未鉴权资源上界、链路测量。
> **规模**：已确认 **24 条** + 需真机 **6 条** + 分支裁决 **1 条**；覆盖 20 个文件。
> **只读边界**：未编译、未修改任何上游或 opsdesk 文件；证据行号为本机树实测（2026-11-15）。

## 证据基线与路径缩写

| 缩写 | 仓库 | 版本/commit |
|---|---|---|
| `rs/` | `D:\dev_ai\_upstream\rustdesk`（**权威主力**） | 1.5.1（`Cargo.toml:3`） |
| `hbb/` | `D:\dev_ai\_upstream\hbb_common` | `fae47e0`，与 rustdesk 1.5.1 钉住的子模块一致（rustdesk 树内该子模块为空目录） |
| `frdp/` | `D:\dev_ai\_upstream\freerdp` | 3.33.2-dev0（`cmake/GetProjectVersion.cmake:7`） |
| `tvnc/` | `D:\dev_ai\_upstream\tightvnc-2.8.90-gpl` | 2.8.90（Windows C++ 树，**无** `rfbproto.h`） |
| `quinn/` | 本机 registry `quinn-proto-0.11.15` | 对应 §14.1 的 `quinn 0.11.12` |

**分支裁决**：传输层与安全加固一律以 **rustdesk 1.5.1** 为准；**不采用** SubnetDesk 2.0.0 的传输层实现（全树缺 `MAX_UNAUTHORIZED*` / `admit_unauthorized` / 未鉴权消息上限，见 T24）。

---

## 一、已确认（24 条）

| # | 坑（现象） | 源码真相 | 证据（文件:行） | 新项目采纳 |
|---|---|---|---|---|
| T01 | 一个连接里两个版本信号，谁说了算 | RFB 服务端先报自己的版本只当上限，行为全绑客户端声明值；FreeRDP 取 `MIN(server,client)` 再过白名单；RustDesk 把 `kx_version` 绑进 KDF transcript | `tvnc/rfb-sconn/RfbInitializer.cpp:81-89`；`frdp/libfreerdp/core/gcc.c:210-243`；`hbb/src/tcp.rs:366-376` | `effective_ver = min(alpn_ver, hello_ver)`；合法集写死 `{1,2}`；`Welcome::Ok.proto_version` 为权威回写，客户端必须覆盖本地值 |
| T02 | ALPN 无交集时版本错误码根本发不出 | 版本协商在 RDP 里是**加密前**的 NEG PDU，才留出 failure code 的出口；ALPN 无交集 = TLS 握手失败 | `frdp/libfreerdp/core/nego.c:1304-1383`、`:1611-1613` | 要么把版本探测前移到 TLS 之前（`OPSD2\n` 后加明文 `Probe{v_min,v_max}`），要么在规格里明写"版本不匹配表现为连接失败、无 code 4" |
| T03 | 字段缺失被当"正常值" | RFB 逐字符校验 12 字节版本串，major≠3 直接抛错；FreeRDP 无 negData 时只放行显式启用的最老协议 | `tvnc/rfb-sconn/RfbInitializer.cpp:331-350`；`frdp/libfreerdp/core/nego.c:907-915` | `Hello.proto_version` 去掉 `default=1` 改必填；缺失即 `ProtocolError`；只有显式 `proto_version:1` 才走 v1 |
| T04 | 降级必须可检测 | `advertised` 与 `picked` 两个版本值都进 KDF transcript，改任一个就解不开 | `hbb/src/tcp.rs:27-42`、`:366-376`；`rs/src/server.rs:317-323` | `Auth.sig = ed25519(nonce ‖ alpn_ver ‖ proto_version ‖ host_fp_short)`，四值缺一不可 |
| T05 | "input 走 uni 流 + 丢了不补"物理上不存在 | QUIC 流必可靠有序；收端明确拒绝非 ordered / 非 fully-reliable 的 data channel（分片头无序号，乱序即拼错） | `hbb/src/webrtc.rs:741-754` | 输入改 QUIC **datagram**（`max_datagram_frame_size ≥ 1200`）；保留流就必须删掉"丢了不补"表述，并写"满即 `stream.reset(0)` + 计数" |
| T06 | 不可靠承载的正确形态 | RDP-UDP2：包级 32/16 位 seq + 通道级 `channelSeq`，`AckOfAcks` 显式放弃；FEC 包不 ACK | `frdp/libfreerdp/core/rdpudp.c:1531-1551`、`:1683-1694` | datagram 头至少 `[u16 ch][u32 seq][u32 ack][u32 ack_bits]`；没到齐不重传，只上报丢包 |
| T07 | 严格优先级会饿死测量与心跳 | `tokio::select!` 里的 `biased` 被**注释掉**，原话：`video has higher priority // causing test_delay_timer failed while transferring big file` | `rs/src/server/connection.rs:739-741` | 不加 `biased`；按通道轮转，权重 `control:input:frame:file = 4:4:1:1` |
| T08 | 一个超时值套所有流量类别 | `SEND_TIMEOUT_VIDEO=12s`、`SEND_TIMEOUT_OTHER=120s`；消息/视频/输入队列全 unbounded | `rs/src/server/connection.rs:508-509`、`:555-557` | control 2s / frame 12s / file 30s / input 直接丢，分开计时 |
| T09 | TCP 兜底四通道共用一个写者 | 一个 `Stream` 只有一条写路径（Tcp/WebSocket/WebRTC 三选一），无通道优先级 | `hbb/src/stream.rs:9-14`、`:54-71` | TCP 模式 `frame_q=1`、单帧 ≤ 256 KiB、input 短写后立即 flush；文件并发降到 1 |
| T10 | BBR 不是默认，且是实验品 | quinn 默认 `CubicConfig`；BBR 模块头 `Experimental! Use at your own risk.` | `quinn/src/config/transport.rs:389`；`quinn/src/congestion/bbr/mod.rs:18` | 显式装 BBR；回退判据写死"30s 内 p95 RTT > 2×baseRTT → 切 Cubic"，并记 `cc_switch` 事件 |
| T11 | 连接级窗口写反了 | quinn 默认 `receive_window = VarInt::MAX`、`stream_receive_window ≈ 1.25 MB` | `quinn/src/config/transport.rs:366-368` | **删掉**"连接级 ≥ 32 MiB"；改 `stream_receive_window = 8 MiB`；连接级保持默认 |
| T12 | 漏掉的 QUIC 旋钮 | 默认 `initial_rtt=333ms`、`initial_mtu=1200`、`ack_frequency=None`、`max_concurrent_{bidi,uni}_streams=100`、`max_idle_timeout=30s` | `quinn/src/config/transport.rs:362-381` | 参数表补 `initial_mtu/min_mtu`、`max_concurrent_uni_streams`、`ack_frequency`、`send_window`；不要照 §9 的"bidi ≥16"去调小默认 100 |
| T13 | keep_alive 1s 的代价没算 | quinn 默认 `keep_alive_interval=None` | `quinn/src/config/transport.rs:381` | 改 15s（低于常见 NAT 30s），仅 READY 后启用 |
| T14 | 内核缓冲不设，丢包被误判成拥塞 | RustDesk UDP 启动时 `set_recv_buffer_size` 并回读打日志；FreeRDP 强制 `SO_RCVBUF ≥ 32 KiB`、UDP 侧 2 MiB | `hbb/src/udp.rs:65-72`；`frdp/libfreerdp/core/tcp.c:1396-1416`、`rdpudp.c:124` | `SO_RCVBUF = 4 MiB`，启动期回读并写日志 |
| T15 | 高性能参数集可直接抄的一组数 | MTU 1232/min 1132 且 SYN 内协商；delayed-ack=`srtt/2`；window 64；in-flight 64；SYN 1s×3；keepalive 5s；peer timeout 65s；RTO 上限 120s | `frdp/libfreerdp/core/rdpudp.c:87-91`、`:101`、`:113`、`:136-149`、`:979-985`、`:1847-1850` | 这 9 个数进 §14.2 参数表；我方局域网可先用 keepalive 15s / peer timeout 30s |
| T16 | 会话恢复用独立 cookie，不用 TLS 恢复 | 28 B：`cbLen/version/logonId + 16B ArcRandomBits`；客户端在 Client Info 回传即接回同一登录会话 | `frdp/libfreerdp/core/info.c:246-259`、`:298-301` | 加 `resume_ticket = session_id ‖ [u8;16]`，TTL 300s；只续应用会话，不续 TLS |
| T17 | RustDesk 重连 = 全握手 + 只复用凭据 | `ConnToken{password, password_source, session_id}`；`RESTART_REMOTE_DEVICE_GRACE=5min` 只是弹窗抑制窗 | `rs/src/client.rs:110-111`、`:3924-3948` | token TTL 60 → 300s；token 失效回落到**完整挑战**而不是直接断连 |
| T18 | "禁 PSK"不是解决恢复绕过的唯一解 | 服务端把 DTLS 指纹签进身份（`SignedId`），客户端比对签名指纹与实际 DTLS 指纹，不符 `bail!`（fail-closed） | `rs/src/server.rs:272-304`；`rs/src/client.rs:1705-1719` | 保留 `session_tokens`（省 1 RTT），把 `host_fp` 纳入 `Auth` 签名；禁 0-RTT 可以保留（输入有重放风险） |
| T19 | 未鉴权阶段必须有资源上界 | 全局 64 槽、每地址 16 槽、鉴权前单消息 128 KiB、宽限 180s；注释算账"against the 1 GiB a single one could make us hold before"（实际压到 8 MiB） | `rs/src/server/connection.rs:85-105`、`:120-144` | 未鉴权：全局 64 / 每 IP 8 / 单消息 128 KiB / 宽限 30s；超限回 `Busy`(6) |
| T20 | 帧上限默认值本身就是攻击面 | `MAX_FRAME_LENGTH=0x3FFF_FFFF`；`max_packet_length` 默认 `usize::MAX`，但预分配封顶 256 KiB | `hbb/src/bytes_codec.rs:6-8`、`:34`、`:65-74`；`hbb/src/stream.rs:37-51` | `MAX_PREALLOCATED_PAYLOAD_LEN = 256 KiB`；未鉴权 `len ≤ 128 KiB`，鉴权后 32 MiB |
| T21 | caps 裸位图没有命名空间 | 能力交换是 `code(4B)+vendorSignature(4B)+nameSignature(8B)`，两个签名长度都有断言 | `tvnc/rfb-sconn/CapContainer.cpp:36-46` | 保留 u64 快筛，另加 `caps_ns: [u8;8]`；未知 ns 的位一律忽略 |
| T22 | 测量必须是协议字段，且要回传码率 | `TestDelay{time,from_client,last_delay,target_bitrate}` 1s 一次；FreeRDP 有 RTT/BW/NetChar 三种 PDU，`baseRTT=min(观测)` | `rs/libs/base/protos/message.proto:705-710`；`rs/src/server/connection.rs:1187-1207`；`frdp/libfreerdp/core/autodetect.c:31-48`、`:549-554` | 新增 `Metric{rtt_ms, base_rtt_ms, loss_ppm, bw_est_bps, conn_type, alpn, cc}`，2s 一条；`base_rtt = min`，`avg_rtt = EWMA(α=0.125)` |
| T23 | 测量结果要跨重连保留 | auto-reconnect 时 connect-time 测量直接用上次带宽/RTT 作答并结束测量 | `frdp/libfreerdp/core/autodetect.c:586-590` | 指标落 `state/metrics.json`，重连后先回填再采样 |
| T24 | **分支裁决**：SubnetDesk 2.0.0 缺这套加固 | 全树 0 处 `MAX_UNAUTHORIZED*` / `admit_unauthorized` / `set_max_packet_length`；只有同款 `biased` 注释 | `SubnetDesk/src/server/connection.rs:613`（全树搜索无匹配） | 传输层以 rustdesk 1.5.1 为准，不采信 2.0.0 |

## 二、需真机验证（不计入 24 条）

1. 3 RTT 建连（TLS1.3 + 双挑战）在 200 ms RTT / 2% 丢包下的 p95；关 PSK 实际省多少。
2. TCP 兜底：300 KB 帧 @0.6 MB/s 时 control/input 的 p95 延迟（验证 G3「<50 ms」是否必然失守）。
3. `stream_receive_window=8 MiB` × `max_concurrent_bidi_streams=16` 的常驻内存（推算上界 128 MiB/连接）。
4. BBR vs Cubic 在 2% 随机丢包下的 p95 帧间隔与重传率。
5. `keep_alive_interval` 1s vs 15s 在 200 台常连设备上的流量/功耗基线。
6. 现场"静默丢 UDP"时，从建连到切 TCP 的真实耗时（§4.4 声称 3s，含握手重传）。

## 三、对 v2 的直接影响（被推翻的写法）

| v2 原写法 | 源码真相（文件:行） | 后果 |
|---|---|---|
| §3.1「ALPN 是列表，双方取第一个共同项」+ §4.2「缺省 = 1」 | 上游全部"取 min + 量化 + 回写"或"缺失即失败"（T01/T03） | 滚动升级会静默按低版本运行，或把版本不匹配误判成网络故障 |
| §2.2「只发不等…丢了不补」+ client uni | QUIC 流不可靠不了；上游不可靠承载是 datagram + 两级序号（T05/T06） | 丢一个包，后续输入全排在重传后面，G3 不可达 |
| §9「接收窗口单流 ≥8 MiB、连接级 ≥32 MiB」 | quinn 连接级默认已是 `VarInt::MAX`（T11） | 按规格写反而把窗口调小，制造瓶颈 |
| §3.4「BBR 优先、失败回退 Cubic」 | 默认 Cubic，BBR 标注实验（T10） | 无实现路径、无回退判据，现场行为未定义 |
| §5「连续 8 条越界才断连」用于未鉴权阶段 | 上游用配额 + 单消息上限 + 宽限（T19） | 未鉴权连接白拿 8 次解析与内存分配，且无并发上限 |
| §3.4「PSK 恢复会跳过证书校验」作为禁用会话恢复的唯一理由 | 用"指纹入签名 + fail-closed"解决同一问题（T18） | 论证不成立；真实代价是每次重连多 1 RTT |

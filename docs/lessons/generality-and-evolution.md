# 上游考古 · 通用性 / 演进 / 可运维性（评审 v2 用）

> **覆盖**：版本仲裁、能力模型（参数/强度/偏好/版本绑定）、未知内容容错、错误分层与重试策略、会话续接、多客户端、身份锚点、部署面（ID/中继/打洞）、测量闭环。
> **规模**：已确认 **22 条** + 分支裁决 **1 条** + 需真机 **6 条**；覆盖 20 个文件。
> **只读边界**：未编译、未修改任何上游或 opsdesk 文件。路径缩写与版本见 [transport-and-session.md](transport-and-session.md#证据基线与路径缩写)。

---

## 一、已确认（22 条）

| # | 坑（现象） | 源码真相 | 证据（文件:行） | 新项目采纳 |
|---|---|---|---|---|
| G01 | 一个连接里两个版本信号，谁说了算 | RFB 服务端只把自己的版本当上限，后续分支全绑客户端声明值；FreeRDP 取 `MIN(server,client)` 再过白名单 | `tvnc/rfb-sconn/RfbInitializer.cpp:81-89`；`frdp/libfreerdp/core/gcc.c:210-243` | 写死 `effective_ver = min(alpn_ver, hello_ver)`；ALPN 定帧外壳、`proto_version` 定消息语义；host 在 `Welcome::Ok` 回写生效值 |
| G02 | 版本必须量化到"本端已实现集合" | RFB 客户端把 3.4–3.6 归到 3.3、3.9+ 归到 3.8 | `tvnc/viewer-core/RemoteViewerCore.cpp:1305-1317` | 合法集 `{1,2}`；其它值一律 `VersionMismatch`；`--legacy-tcp` 不计入合法集 |
| G03 | ALPN 无交集时版本错误码不可达 | 版本协商在 RDP 里是加密**前**的 NEG PDU，才有 failure code 出口；ALPN 无交集 = TLS 握手失败 | `frdp/libfreerdp/core/nego.c:1304-1383`、`:1611-1613` | 版本探测前移到 TLS 之前，或明写"版本不匹配表现为连接失败、无 code" |
| G04 | u64 位图装不下"能力带参数" | `SupportedEncoding{h264,h265,vp8,av1, i444:CodecAbility}`——能力里有子能力子树 | `rs/libs/base/protos/message.proto:117-123` | 加 `caps_ext: Vec<Cap>`，`Cap{id:u16,ver:u8,body:bytes}`；u64 降级为"有/无"快筛 |
| G05 | 能力还有强度与偏好 | `SupportedDecoding{int32 ability_*, PreferCodec prefer, CodecAbility i444, Chroma prefer_chroma}` | `rs/libs/base/protos/message.proto:656-674` | 参数化能力单独表；`prefer` 客户端建议、host 裁决；回带 `NegotiatedCodec{codec,chroma,profile,max_w,max_h}` |
| G06 | 能力位可以依赖版本，位图无此维度 | `HasRelativeMouseEvent` 只在 `RdpVersion >= RDP_VERSION_10_12` 生效，否则强制 FALSE（引 MS-RDPBCGR） | `frdp/libfreerdp/core/gcc.c:1095-1106` | 位表加 `since_ver` 列；收端算 `effective_caps = raw & mask_for(proto_version)` |
| G07 | 未知能力要"按长度跳过"，不是"按条数容忍" | capset = `(type,length)` 头 + 静态子缓冲，`SafeSeek(length-4)` 越过；未知 type 只 `WLOG_ERROR unknown capability type` 后继续；声明数与实际不符只 ERROR 不失败 | `frdp/libfreerdp/core/capabilities.c:4658-4677`、`:4288-4290`、`:4682-4699` | 请求/响应外挂 `ext: Vec<Tlv>`；规则：未知 **id** 跳 body，未知**变体**才计数；`len` 是唯一权威 |
| G08 | "连续 8 条才断"没有上游依据，且模型方向错了 | 未知 data PDU → `[UNHANDLED] … length: N` 后跳过；按期望 flags 判定而不计数 | `frdp/libfreerdp/core/rdp.c:1426-1429`、`:1929-1957` | 删掉 8：帧长可信就跳过并计数；只有长度/JSON 解析失败才断；`unknown_ratio > 1%` 只告警 |
| G09 | 状态外消息正确姿势是"消费 + 告警 + 不动状态机" | 收 PDU 后比对 finalize flags，不符只 `WARN "unexpected server message, expected flag X [have Y]"`，不推进状态、不断连 | `frdp/libfreerdp/core/rdp.c:1929-1957`、`:1968-1970` | 写死：状态外消息必须**已完整消费**才允许忽略；`CONNECTED` 只允许 `Hello`，其余立即 `ProtocolError` |
| G10 | 未鉴权阶段必须有资源上界 | `LOGIN_GRACE=180s`、`MAX_UNAUTHORIZED_CONNS=64`、每地址 16、鉴权前单消息 128 KiB；注释算过"1 GiB → 8 MiB" | `rs/src/server/connection.rs:85-105`、`:120-144` | `max_unauth_conns=64`、`per_ip=8`、`max_unauth_frame=128 KiB`、`login_grace=30s`；超限回 `Busy`(6) |
| G11 | 错误必须分"线上码 / 恢复动作 / 终态错误"三层 | `nego_failure_to_error` 注释："a failure code on its own is usually recoverable by falling back to another security protocol"；每个码对应恢复动作 | `frdp/libfreerdp/core/nego.c:120-143`、`:1513-1576`、`:279-303` | 码表加两列 `retry ∈ {never, other_transport, user}` 与 `fatal:bool`；`Bye.code` 复用同表但禁止 `other_transport` |
| G12 | 可重试/需用户介入是客户端策略表 | `LoginErrorMsgBox{msgtype,title,text,link,try_again}` + `LOGIN_ERROR_MAP`；密码空/错/2FA → 交互重输 | `rs/src/client.rs:4473-4498`、`:4503-4533`、`:115-131` | `ErrorClass{Retryable,NeedsUser,Fatal}` + `help_url`；i18n 走 code→文案表，`reason` 只进日志 |
| G13 | 把自由文本 `reason` 当协议会静默失配 | 服务端 `res.set_error(format!(...))`，客户端按**精确串**查 map | `rs/src/server/connection.rs:2066-2073`；`rs/src/client.rs:4483-4498` | 规定 `reason` 为 debug-only；所有可判定分支必须给码；日志同时留 `code + reason + actor_host` |
| G14 | 缺 per-message / per-channel 的拒绝原因码 | FreeRDP failure code 是 per-NEG-REQ；RustDesk 每次 `LoginResponse.error` 独立 | `frdp/libfreerdp/core/nego.h:44-53`；`rs/libs/base/protos/message.proto:147-155` | `ChannelRejected{channel,code,need:Option<CapBit>,retry_after_ms}`；`Denied` 增 `need` 字段 |
| G15 | 断线续接在上游是**协议内状态** | `AutoReconnectionEnabled` + `AutoReconnectMaxRetries=20` + `ARC_CS/SC_PRIVATE_PACKET` 可落盘 + `ARC_STATUS` PDU 回告是否接受 | `frdp/libfreerdp/common/settings.c:1288-1312`、`:3088-3145`；`frdp/libfreerdp/core/rdp.c:1123-1131` | 预留 `Hello.resume: Option<ResumeTicket{session_id,nonce:[u8;32],exp_ms}>`，缺省 = 新会话 |
| G16 | 多客户端是"服务端策略 × 客户端意图"两维 | RFB `ClientInit` 一字节 `shared`；服务端 `AlwaysShared/NeverShared/per-client`，独占时按 `isDisconnectingExistingClients()` 决定踢新还是踢老 | `tvnc/rfb-sconn/RfbInitializer.cpp:276-279`；`tvnc/tvnserver-app/RfbClientManager.cpp:68-96` | 预留 `Hello.share:u8{0=独占,1=共享}` + `share_policy`；冲突用现有 `Busy`(6) |
| G17 | 同一会话允许多条连接是常态 | 同 `peer_id+session_id` 允许多条；关闭时按"另一条是否 Remote"决定是否删 session，注释写"ignore network fluctuations" | `rs/src/server/connection.rs:7000-7027` | 解耦 `session_id`(host 生成) 与 `conn_id`(每连接)；`Bye` 只关 conn，`session_ended` 单独一条 |
| G18 | 身份锚点在第三方签名，且指纹要签进去 | `SignedId{id,pk,dtls_fingerprint,kx_version}` 用 rendezvous 公钥验；WebRTC 把 DTLS 指纹绑进签名，绑不上 fail-closed | `rs/src/client.rs:1653-1699`、`:1705-1719`；`rs/src/server.rs:289-305` | §3.4.1：`sig = ed25519(nonce ‖ session_id ‖ host_fp_short ‖ caps)`；token 绑定扩到五元组 |
| G19 | "身份校验失败就降级"是上游的坑，别当模型 | 无 trusted identity → 发空消息继续；`pk mismatch, fall back to non-secure`（只 `log::info`） | `rs/src/client.rs:1688-1698`、`:1755-1763` | `--legacy-tcp` 写死三条件：仅回环或显式确认 + 清空写位 + 审计标记；不符即拒 |
| G20 | 部署面（ID/发现/中继/打洞）全在元数据层 | `RequestRelay{id,uuid,socket_addr,relay_server,secure,licence_key,conn_type,token,…}`、`RelayResponse{…,refuse_reason,version,socket_addr_v6,upnp_port,webrtc_sdp_answer}`、`FetchLocalAddr`、`RegisterPk` | `hbb/protos/rendezvous.proto:164-192`、`:200-206`、`:113-121` | 只留位不实现：`Hello.carrier:u8{0=direct,1=relay,2=lan}`、`Hello.relay_id:u64`、`Welcome::Ok.endpoint_v6`、`Bye.relay_hint`；caps 预留 `CARRIER=13` |
| G21 | "高性能"闭环靠带数值的字段 | `TestDelay{time,from_client,last_delay,target_bitrate}`；服务端 1s 回 `last_delay` + `VIDEO_QOS.bitrate()`，再把 elapsed 喂回 QoS | `rs/src/server/connection.rs:1187-1207`；`rs/libs/base/protos/message.proto:705-709` | `Ping{seq,send_ts_ms}` / `Pong{seq,echo_ts_ms,rtt_ms,target_bitrate}`；新增 `Stats{...}` + `caps::STATS=14` |
| G22 | 心跳/指标会被大块饿死——v2 已埋雷 | 上游把 `biased` 注释掉并留原话（见 transport T07） | `rs/src/server/connection.rs:738-741` | `FILE_BULK=0` 时 `Ping` 必须能插队；或 `Ping` 永远走独立 uni 流（channel 5） |
| G23 | **分支裁决**：SubnetDesk 2.0.0 无更正确做法 | `message.proto` 22508 B vs RustDesk 22871 B，缺 `trusted_device_v2_*`；`session_id/SupportedEncoding/TestDelay.target_bitrate` 同构 | `SubnetDesk/libs/base/protos/message.proto`（全文件）；对照 `rs/libs/base/protos/message.proto:68-155`、`:705-709` | 一律以 RustDesk 1.5.1 为准；冲突只引 1.5.1 行号 |

## 二、需真机验证（不计入 22 条）

1. rustls 0.23 / quinn 0.11 在 ALPN 无交集时的错误形态（能否给出可读错误）。
2. FreeRDP `MIN()` 版本语义之外的取值是否真的走 `default:` 复用（`gcc.c:237-241`）。
3. RFB 3.3 老客户端连 TightVNC 2.8.90 的错误帧格式分支（`RfbInitializer.cpp:96-100`）。
4. v2 `FILE_BULK=0` 时 500 MB 上传期间 `Ping` RTT p99（是否突破 10 s）。
5. TOFU 首连 MITM 窗口：伪造 ed25519 公钥能否在"允许名单未绑定"路径上被接受并驻留 `known_hosts`。
6. 未鉴权配额缺失时的内存峰值（对照 RustDesk 注释里的 1 GiB 说法）。

## 三、被推翻的写法

| v2 原写法 | 源码真相（文件:行） | 后果 |
|---|---|---|
| §3.1 ALPN + §4.2 `proto_version` 缺省 1 并存 | 上游全部"取 min + 量化 + 回写"或"缺失即失败"（G01–G03） | 滚动升级静默降级或误判；ALPN 不匹配时 code 4 不可达 |
| §8 一张共用平表 + §6.5 一条 `Bye` | 线上码、恢复动作、终态错误是三层；可重试性在客户端策略表（G11–G13） | 客户端无法区分"换个承载能好"与"必须找人输密码"；审计无法按可重试分类 |
| §3.2「REQUIRED=0；缺位就不发该消息」 | 能力带参数/强度/偏好/子能力，且可绑版本（G04–G06） | 要表达 codec profile/分辨率/帧率就得为每个组合开一位，位图耗尽后只能改版本号，违反 G1 |
| §5 / §11.2「连续 8 条才断」 | 上游按帧长权威跳过未知内容，不计数（G07–G09） | 挡不住"7 条合法 + 1 条恶意"的灌包；正常升级期会误断；且 §11.2 自述现状会 `break`（`wire.rs:190-191`、`agent.rs:156-159`） |
| §1「断开即结束，不跨连接续接」+ §0.2「不做多客户端」 | ARC cookie 可落盘跨连接；RFB `shared` 一字节 + 三档策略；同会话多连接是常态（G15–G17） | 一次抖动 = 重连 + 重新输密码 + 重新选屏；token 60s 语义无处承载"续接" |
| §3.4「身份与角色仍由应用层 ed25519 裁决」（只有这一句） | 上游把 DTLS 指纹与 kx_version 签进身份并 fail-closed（G18/G19） | `host_fp_short` 明文回传不入签名 → TOFU 首连可被整体替换；叠加 `--legacy-tcp` 构成完整降级链 |
| §0.2「不做公网穿透、不做中继」+ §2.1 只有两种承载 | 部署面是一整层独立消息（G20） | 要"通用"时不是加功能，是重写消息层：`Hello` 无 carrier、无 relay、无 endpoint 协商 |
| §6.5 只有 `Ping{seq}` | 上游测量带 `last_delay/target_bitrate`，并直接喂 ABR（G21/G22） | "高性能"无法验收，ABR 无输入 |

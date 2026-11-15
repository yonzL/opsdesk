# LDesk 协议与传输层：只读源码考古（我们该抄什么、别抄什么）

> **方法与边界**：对 `D:\dev_ai\LDesk` 做**只读**考古，未编译、未修改上游任何文件。所有 `文件:行` 均按当前工作树逐条 `read`/`grep` 核对过，可直接打开对照。
> **对照对象**：本仓库 opsdesk 现状（`crates/opsdesk-ui/src/infra/wire.rs`、`agent.rs`、`client.rs`）。
> **术语**：Host=被控端（`ldesk-service`），Master=控制端（`ldesk-client`）。
> 文中“未找到”= 在 `crates/`、`apps/` 全量源码里搜过，确实没有实现，不是没看。

---

## 一、结论摘要（5 条）

1. **序列化 = protobuf（prost 0.13）+ `u32 BE` 长度前缀，单帧 16 MiB 上限**；control 与 video 都套了 `oneof` 信封，演化靠 `caps` 能力位而不是版本号分支（`crates/ldesk-proto/src/lib.rs:46,49,84-109,194-256,478-499`、`Cargo.toml:12`）。**信封 + 能力位值得抄**，这套组合是它全篇最成熟的部分。
2. **一条 QUIC 连接上多路复用**：control 是客户端开的双向流；video 是服务端开的单向流；**文件是“每个任务各开一条单向流”，数据一条、ack 另开一条**（`crates/ldesk-transport/src/lib.rs:511,596,1136-1150`）。clipboard / audio 只有通道编号没有实现（`ldesk-proto/src/lib.rs:52-57`，全仓无 `ClipText` 发送点、无 audio 消息）。**“文件不要和控制流挤一条流”是它踩坑后修出来的，值得抄；但当前 file 有两套并存协议，别抄。**
3. **身份 = TLS 1.3 双向证书（ed25519 自签）+ 服务端 SPKI 白名单 + 客户端 TOFU 指纹钉 + 禁用会话恢复**（`crates/ldesk-crypto/src/lib.rs:31-49,209-214`、`ldesk-transport/src/lib.rs:100-170,172-243,290-291`）。但 `HelloAck.host_fingerprint` 被写死成 32 个零（`ldesk-transport/src/lib.rs:546`），**消息层的指纹校验这条腿是空的**，真实防冒充只靠 TLS 层 pin。抄 TLS 层，别以为消息字段在生效。
4. **角色与权限“只有形状、没有裁决”**：协议里有 `SessionRole{CONTROL,VIEW}`、`RejectReason::PolicyDenied`、`PolicyInfo`（`ldesk-proto/src/lib.rs:113-118,145-159,290-298`），但服务端收到 `SessionRequest.role` **只打了一行日志**（`ldesk-transport/src/lib.rs:570`），`HelloAck.policy` 三个字段硬编码 `true`（`:554-558`），全链路没有任何 role/caps 拒绝分支。相比之下 opsdesk 是**服务端逐请求强制**（`crates/opsdesk-ui/src/infra/agent.rs:161-195`）。**这一块反过来抄我们自己，别抄 LDesk。**
5. **心跳/超时/续传范式清楚**：Ping/Pong 1 s + “10 s 无 Pong 判半开” + QUIC `keep_alive 1s / max_idle 15s`（`ldesk-transport/src/lib.rs:250-251,1663,1751-1756,1904-1909`），重连放在 CLI/UI 层做指数退避（1→30 s，`apps/ldesk-client/src/main.rs:342-380`、`crates/ldesk-ui/src/session_window.rs:348-394`），**会话不跨连接续接，只有文件级 `resume_offset`**；文件协议 = 同名 `.part` + `.meta`(size+sha) + 128 KiB 分片 + 按 offset 定位写 + 收完比 size/sha256 + 成功才 rename（`crates/ldesk-transport/src/file_rx.rs:123-208,210-288,290-307`）。**续传与校验范式值得抄；“停等发一片等一片”不值得抄（实测 0.42 MB/s，作者自己改成滑动窗口，`:1169-1171`）。**

---

## 二、源码证据表

### 2.1 序列化与分帧

| # | 问题 | 结论 | 证据（文件:行） |
|---|---|---|---|
| 1.1 | 用什么序列化？ | **protobuf（prost 0.13 derive）**，`Message`/`prost::Oneof`/`prost::Enumeration`，无 serde/bincode/json 依赖 | `crates/ldesk-proto/Cargo.toml:8`、`crates/ldesk-proto/src/lib.rs:6,194-256,260,113-118`、`Cargo.toml:12` |
| 1.2 | 为什么用 protobuf？ | 代码里没写理由；可核对的动机只有两条：① 枚举/oneof 直接映射，加分支不改解析器；② 帧有 `encoded_len()` 可在**编码前**判上限，避免“先分配再判断” | `crates/ldesk-proto/src/lib.rs:83-92`（注释：“不得先分配再判断”）、`:96` |
| 1.3 | 帧怎么分界？ | `[u32 BE len][protobuf payload]`，`LEN_PREFIX=4`，`MAX_FRAME_LEN=16 MiB` | `crates/ldesk-proto/src/lib.rs:46,49,84-92,97-109` |
| 1.4 | 半包怎么办？ | `decode_frame` 返 `Ok(None)`（“不足一帧不是错误”），超上限立刻 `TooLarge` | `lib.rs:97-109`、测试 `:644-656` |
| 1.5 | 读一帧的写法 | `read_msg` 循环：先试 `decode_frame`，不够再用 64 KiB 栈缓冲 `read`，`buf.drain(..used)` 消费 | `crates/ldesk-transport/src/lib.rs:326-350` |
| 1.6 | 信封（为什么） | control 全部消息装 `ControlMsg{oneof body}`（tag 1..20）；video 装 `VideoMsg{oneof}`。注释明说：直接发 `VideoFrame` 时“以后想加光标/帧确认/码率反馈，老客户端会把新消息当帧解” | `lib.rs:190-256`、`:473-499` |
| 1.7 | 演化策略 | `PROTO_VERSION=1` + `ALPN_VERSIONS=["ldesk/1"]` + `caps` 位图（FORCE_IDR/CLIPBOARD_SEQ/FILE_RESUME/MULTI_MONITOR/VIDEO_ENVELOPE），`caps::REQUIRED=VIDEO_ENVELOPE`，缺位即 `AuthReject{VersionMismatch}` | `lib.rs:9-40`、`ldesk-transport/src/lib.rs:518-528,1519-1521` |

### 2.2 通道与多路复用

| # | 问题 | 结论 | 证据（文件:行） |
|---|---|---|---|
| 2.1 | 几条通道？ | 编号四条：`CONTROL=0 / VIDEO=1 / CLIPBOARD=2 / FILE=3`；**实际实现三条**（control、video、file），clipboard 无发送点，**audio 完全没有**（proto 里没有任何 audio 消息，只有注释“为 v2 的 audio 留位”） | `lib.rs:52-57`、`ldesk-transport/src/lib.rs:1555-1566`；`ClipText/ClipAck` 仅定义于 `lib.rs:539-555`，全仓无构造点 |
| 2.2 | 同一连接多路复用还是多连接？ | **一条 QUIC 连接内多流**：control=客户端 `open_bi`；video=服务端 `open_uni`；file=每个任务各开一条 `open_uni`，ack 由服务端再开一条 `open_uni` | `ldesk-transport/src/lib.rs:511,596,1136-1137,1148-1150` |
| 2.3 | 通道怎么自证身份？ | 每条流第一帧必须是 `ChannelHello{channel,proto_version}`（video 也是），文件流同样 | `lib.rs:302-308`、`ldesk-transport/src/lib.rs:645-652,1137,1256,614-620` |
| 2.4 | 未知通道怎么办？ | 客户端**读 ChannelHello 后持续 drain 到流结束**再继续 accept（向前兼容范式） | `ldesk-transport/src/lib.rs:1556-1566` |
| 2.5 | 文件为什么不走控制流？ | 注释给了上游证据：文件块与视频帧同流 + `biased` 抬视频优先 → 延时探测失败只能回滚（引 `rustdesk src/server/connection.rs:738-740`）；改成独立流后“两边各有独立流控，互不饿死” | `lib.rs:708-712`、`ldesk-transport/src/lib.rs:598-600,1093` |
| 2.6 | TCP 兜底怎么复用？ | 单 TCP 流 + `u8 channel` 前缀：`[u8 ch][u32 BE len][payload]`，连接建立先发 5 字节 `LDSK1` 再进 TLS；服务端用**一个写任务串行化**所有出站帧（读任务只投递） | `ldesk-transport/src/tcp.rs:21-31,33-48,97-102,148-199` |
| 2.7 | UDP 与 TCP 端口 | 同端口双栈，服务一次起两个监听（默认 21118） | `crates/ldesk-proto/src/lib.rs:60`、`apps/ldesk-service/src/main.rs:209-212` |
| 2.8 | 音频通道 | **未找到**（无 audio 消息、无 audio 流、无采集侧音频模块） | 全仓 grep `Audio` 仅命中 gpui 图标资源，非协议 |

### 2.3 握手与身份认证

| # | 问题 | 结论 | 证据（文件:行） |
|---|---|---|---|
| 3.1 | 密钥类型 | **ed25519 自签 X.509**，有效期 10 年（注释：rcgen 默认 1975→4096 必须显式设） | `crates/ldesk-crypto/src/lib.rs:27-49` |
| 3.2 | 身份怎么表示 | “证书即身份”：**SPKI 的 SHA-256 就是指纹**；手写 DER 走位取 SPKI（不引 x509 解析器） | `:171-214`（`spki_der`/`spki_sha256`） |
| 3.3 | 谁信任谁 | 服务端：`AllowListVerifier` 在 TLS 层比 `spki_sha256(client_cert) ∈ allowed`，另有 `--allow ANY` 旁路（`allow_any`）；客户端：`TofuVerifier` 首次记 pin、二次必须一致 | `ldesk-transport/src/lib.rs:100-170,256-276`、`:172-243,278-293` |
| 3.4 | 挑战应答？ | **没有应用层挑战应答**。认证完全由 TLS 1.3 双向证书完成；替代品是客户端 SSH 式 `known_hosts`（`地址,指纹` 两列，pin 前先比对，不匹配直接 `conn.close` 并 bail） | `lib.rs:1430-1467`；`crates/ldesk-crypto/src/lib.rs:256-289`（`PinStore`）、`:8`（注释写 `TrustStore` 接 rustls 仍是 M1 待办） |
| 3.5 | 一个必须抄的细节 | **禁用 TLS 会话恢复**，注释给实测数据：“否则 48/50 次连接会走 PSK、证书校验被整体跳过” | `ldesk-transport/src/lib.rs:290-291`、`crates/ldesk-crypto/src/lib.rs:6` |
| 3.6 | 消息层指纹校验有效吗？ | **无效**：`HelloAck.host_fingerprint = vec![0u8; 32]` 硬编码；客户端 `report.host_fingerprint` 取的是 TLS pin，不是消息字段 | `ldesk-transport/src/lib.rs:546`、`:1522-1525` |
| 3.7 | 防探测？ | 没有（`AllowListVerifier` 直接拒 TLS，等于告诉对方“这把钥匙不在名单”）；opsdesk 反而做了“无论认不认识都发挑战” | `ldesk-transport/src/lib.rs:126-134` vs `agent.rs:116-118` |
| 3.8 | 主机指纹存在哪 | 产品里私钥放 `<exe>/identities/`（靠 ACL），落盘格式 `[u32 BE cert_len][cert][key]`，写 tmp 再 rename；`Debug` 手写避免私钥进日志 | `crates/ldesk-crypto/src/lib.rs:56-89,20-25` |

### 2.4 权限 / 角色：怎么表达，服务端怎么拒绝越权

| # | 问题 | 结论 | 证据（文件:行） |
|---|---|---|---|
| 4.1 | 角色怎么表达 | `SessionRequest.role` 是 `SessionRole{Control=0, View=1}`；`HelloAck.policy` 是 `PolicyInfo{clipboard_enabled,file_transfer_enabled,force_view_only}` | `ldesk-proto/src/lib.rs:113-118,349-361,290-298` |
| 4.2 | 服务端怎么裁决越权 | **没有裁决**。`handle_conn` 对 `req.role` 只 `log::info!`，随后任何 `KeyEvent/PointerEvent/FileOffer/FileChunk` 都无条件执行；`policy` 回给客户端但服务端自己从不读它 | `ldesk-transport/src/lib.rs:566-570,796-849`；`policy` 硬编码 `:554-558` |
| 4.3 | 有兜底吗 | 有一份**没接线**的策略骨架 + 单测：`Session::accepts_input() = !view_only && !policy.force_view_only`（注释：“VIEW 角色或策略强制只读时丢弃输入而不是拒绝连接”） | `crates/ldesk-host/src/lib.rs:42-72,88-104,110-122`（`Session` 在 transport 里无构造点） |
| 4.4 | 拒绝原因枚举 | `RejectReason` 11 值（`NoBoundKey/UnknownClient/HostFingerprintMismatch/VersionMismatch/NetworkNotAllowed/Busy/PolicyDenied/HelloTimeout/ProtocolError/ShuttingDown`）+ `human()` 现场文案 | `ldesk-proto/src/lib.rs:145-178` |
| 4.5 | 网段限制 | `HostConfig.private_networks_only` 默认 true，但**未实现**（transport 里无来源 IP 检查） | `crates/ldesk-host/src/lib.rs:21-40`；`ldesk-transport/src/lib.rs:448-504` 无 peer-IP 判断 |
| 4.6 | 设计意图文档（比代码先进） | `docs/24` 要求“每条消息都按 `required_cap` 校验，不是建连时算一次”，并把控制/监视落成两把独立密钥 + `grant(target,key)->caps` | `docs/24-key-permission-model.md:28-38,86-89`；代码侧仅 `SessionRole`/`PolicyInfo` 形状 |

### 2.5 心跳、超时、重连

| # | 问题 | 结论 | 证据（文件:行） |
|---|---|---|---|
| 5.1 | 心跳协议 | 客户端每 1 s 发 `Ping{seq,ts_ms}`，服务端原样回 `Pong` | `ldesk-transport/src/lib.rs:1663,1776-1781,783-785` |
| 5.2 | 半开检测 | 以“最后一次收到 Pong”计时，**>10 s 判定连接已死**，返回 Err 让上层重连（注释：不能用 pending，每次发新 Ping 会重置） | `:1751-1756,1904-1905` |
| 5.3 | QUIC 层保活 | `keep_alive_interval=1s`，`max_idle_timeout=15s`，拥塞控制 BBR | `:247-253`；**注意与规格文档 `docs/06:48` 写的 30 s 不一致，以代码 15 s 为准** |
| 5.4 | 各阶段超时 | 建连 `connect_timeout`（CLI 默认 3 s / UI 5 s / 推送 20 s）；文件 done 等待 600 s；列目录流 30 s idle；连接关闭后 `wait_idle` 2 s | `:1424-1428`、`apps/ldesk-client/src/main.rs:267-271`、`crates/ldesk-ui/src/session_window.rs:357,531`、`ldesk-transport/src/lib.rs:1238-1242`、`file_rx.rs:507-522`、`lib.rs:1901` |
| 5.5 | 重连策略 | **不在传输层**：CLI `--reconnect N` 指数退避 `min(1<<(n-1),30)`；UI 网络线程 `loop { connect; sleep(backoff); backoff=(backoff*2).min(30) }` | `apps/ldesk-client/src/main.rs:342-380`、`crates/ldesk-ui/src/session_window.rs:348-394` |
| 5.6 | 会话恢复 | **不做**：规格明确“一次成功握手后的一条连接；断开即结束，不跨连接续接”；只有文件任务级 `resume_from/resume_offset` 续传 | `docs/06-protocol-spec-v1.md:21`、`ldesk-proto/src/lib.rs:667-686,688-704` |
| 5.7 | 降级 | `--transport auto`：QUIC 失败静默改走 TCP；服务端 UDP/TCP 同端口 | `apps/ldesk-client/src/main.rs:351-369`、`ldesk-service/src/main.rs:209-212` |
| 5.8 | 半开时的真问题 | 服务端 `write_msg(send_v)` 是**同步 await**，客户端不读就阻塞整个 `select!` 循环（连 Ping 回包都被拖住）；没有“视频队列 2 帧、满了丢最旧”的实现 | `ldesk-transport/src/lib.rs:695-728`；规格要求见 `docs/06:190`，代码**未找到**丢帧队列 |

### 2.6 文件传输协议

| # | 问题 | 结论 | 证据（文件:行） |
|---|---|---|---|
| 6.1 | 消息族 | `FileOffer{id,name,size,sha256,resume_from,conflict}` → `FileAccept{id,resume_offset,error,skipped,final_name}` → `FileChunk{task_id,rel_path,offset,data}` → `FileAck{received_upto}` → `FileDone{ok,size,error,code}`，另有 `FileList`/`FileListResp` | `crates/ldesk-proto/src/lib.rs:559-626,667-704,766-792`；信封 `FileMsg` `:706-739` |
| 6.2 | 分块 | 固定 **128 KiB/片**（`const CHUNK`），按 `offset` 定位 seek+write，天生支持乱序/重发 | `ldesk-transport/src/lib.rs:1113-1114,1220-1225`、`file_rx.rs:234-239` |
| 6.3 | 续传 | 客户端报 `resume_from`；服务端看 `.meta` 里 `size+sha` 是否同一个文件，是则 `resume_offset = .part 长度`，否则丢半成品从头；**续传必须把盘上已有前缀喂进 hasher**，否则整文件 sha 永远不符（注释：实测踩到） | `file_rx.rs:133-170,148-149` |
| 6.4 | 完成判定 | `base + written >= size`（注释：漏掉 base 会让续传任务永远不完成） | `file_rx.rs:248-250` |
| 6.5 | 校验 | 收满后比 `final_size != size` → `SizeMismatch`；再比 `sha256`（十六进制小写）；失败**保留 `.part`** 供下次续传，成功才 `rename` 到目标名并删 `.meta` | `file_rx.rs:259-286,290-307` |
| 6.6 | 路径安全 | 只传相对名：拒绝对路径/盘符/NUL/`..`/空段，段长 ≤200；落盘根由被控端 `--inbox` 决定（默认 `%ProgramData%\LDesk\Inbox`） | `file_rx.rs:53-68`、`ldesk-service/src/main.rs:183-186` |
| 6.7 | 冲突策略 | 0=覆盖 / 1=跳过（回 `skipped=true`）/ 2=改名 `name (i).ext` | `file_rx.rs:90-122`、`ldesk-proto/src/lib.rs:683-685` |
| 6.8 | 流控 | 客户端滑动窗口（`Semaphore` 窗口片在途，ack 归还额度）+ 全局令牌桶 `RateLimiter`（默认 4 MB/s）+ 目录并发 `clamp(1,16)` | `ldesk-transport/src/lib.rs:44-75,1172-1173,1215-1226,1354` |
| 6.9 | 为什么必须窗口化 | 注释给了实测：D2→D1 RTT≈950 ms 时“发一片等一片”只有 **0.42 MB/s**，被 `128 KiB/RTT` 钉死 | `:1169-1171` |
| 6.10 | 目录列表 | **分页**（`page_token` 用“偏移量”而非“最后一条名字”，防目录优先排序导致游标原地打转）；不跟随符号链接；条目上限 `min(2000)` | `file_rx.rs:314-378`（游标注释 `:368-369`）、单测 `:549-586` |
| 6.11 | 侧车清理 | 启动一次 + 每小时一次清 `.part`/`.meta`（>24 h 或孤儿 meta）；注释：上游 rustdesk 没有这个逻辑，会一直堆 `.download`/`.digest` | `file_rx.rs:380-414`、`ldesk-transport/src/lib.rs:461-471` |
| 6.12 | 致命小坑 | `read_msg` 可能把 `ChannelHello` 之后的字节一起读进缓冲，**必须把 leftover 交给业务**，否则永远等下去；author 用参数显式传 | `file_rx.rs:434-446`、`ldesk-transport/src/lib.rs:613-620` |
| 6.13 | PULL（远端→本端）/ `FileTask` | **未找到实现**：`FileTask{op,items,dest_dir,...}` 仅在 proto 定义，无任何构造/消费点 | `crates/ldesk-proto/src/lib.rs:571-587` |
| 6.14 | 两套文件实现并存 | 旧：`FileOffer/Chunk` 走**控制流**，停等（`push_file`）；新：走独立单向流 + 窗口（`push_file_uni`）。两套都在码里 | `ldesk-transport/src/lib.rs:820-849,970-1091` vs `:1093-1247` |

### 2.7 错误与拒绝怎么回传

| # | 问题 | 结论 | 证据（文件:行） |
|---|---|---|---|
| 7.1 | 握手/会话级 | 结构化：`AuthReject{reason: RejectReason, detail: String}`；优雅关闭 `Bye{reason,detail}`；视频侧 `VideoEos{reason,detail}`（定义未使用） | `ldesk-proto/src/lib.rs:379-385,447-453,529-535`；`Bye` 使用点 `ldesk-transport/src/lib.rs:1737-1738,1890-1899` |
| 7.2 | 文件级 | **枚举 + 文案双轨**：`FileDone{ok,size,error,code: FileErrorCode}`，`FileErrorCode` 8 类（DiskFull/PermissionDenied/Busy/PathRejected/SizeMismatch/PeerCancel/Timeout/Io）；注释：上游只有 `error: String`，批量推送无法按类型统计/重试 | `ldesk-proto/src/lib.rs:740-764,611-626` |
| 7.3 | 拒绝示例（无 inbox） | 结构化：`FileAccept{error:"被控端未启用文件接收（缺 --inbox）"}`；列目录则 `FileListResponse{error, code: PathRejected}` | `ldesk-transport/src/lib.rs:820-838,808-819` |
| 7.4 | 还有什么 | 帧级 `FrameError{TooLarge,Encode}`；TCP 对帧超限 `bail!("frame too large")`（无 reason 码） | `ldesk-proto/src/lib.rs:64-81`、`tcp.rs:39-41` |
| 7.5 | 客户端怎么呈现 | 只 `bail!("rejected: {detail} ({reason})")`——**reason 数字原样给用户**，没有走 `human()` 映射 | `ldesk-transport/src/lib.rs:1515,1544`；`human()` 定义在 `lib.rs:161-178` 但全仓无调用点 |

### 2.8 应用层怎么拉起连接（服务端/客户端/集中管理）

| # | 问题 | 结论 | 证据（文件:行） |
|---|---|---|---|
| 8.1 | 被控端怎么起 | `--serve`：读 `--allow HEX64`（可重复，`ANY` 旁路）+ `--identity` → `Identity::load_or_create` → 同时起 QUIC 与 TCP 监听；无 `--allow` 时“任何客户端都会被拒（预期行为）” | `apps/ldesk-service/src/main.rs:138-226`（allow 解析 `:150-167`、双栈 `:209-212`） |
| 8.2 | 服务化 | `--service-run`：SCM 服务跑在 Session 0，**借交互会话令牌 `CreateProcessAsUserW` 拉起 agent**，JobObject `KILL_ON_JOB_CLOSE` 绑生命周期；参数全来自 ImagePath，`ServiceConfig::validate` 缺参即拒 | `apps/ldesk-service/src/service.rs:1-46`、`main.rs:252-291` |
| 8.3 | 控制端怎么起 | `--connect`：`Target::parse` → `ClientOptions`（指纹 pin / 超时 / dump / push / list / input_channel）→ `connect()`；`--ui` 走 `session_window::run_ex` | `apps/ldesk-client/src/main.rs:251-339,44-52,93-104` |
| 8.4 | 会话 UI 怎么接线 | 三条线程：解码线程、网络线程（自建 tokio runtime + 断线重连）、HUD 线程；帧走 `frame_channel`，stats 走 `info_channel` | `crates/ldesk-ui/src/session_window.rs:300-416` |
| 8.5 | 集中管理/列表同步 | **未找到**。`ldesk-master` 只有 `Target{addr,port,identity,view_only}`、`SessionState` 状态机、`QualityPreset` 三档（12/20/30 fps × 2000/4000/12000 kbps），无服务器下发、无名单同步 | `crates/ldesk-master/src/lib.rs:10-52,72-87,89-105`；通讯录是本地 JSON（`crates/ldesk-ui/src/book_json.rs`） |

### 2.9 顺手挖到的工程纪律问题（抄之前要知道它们是坏的）

| # | 现象 | 证据 |
|---|---|---|
| 9.1 | `file_rx.rs` 单测调用 `sanitize(...)`（函数实际叫 `sanitize_rel`）且断言“`dir/file` 应被拒”——与实现（允许子目录）相反，说明**测试模块长期没编译过** | `crates/ldesk-transport/src/file_rx.rs:588-594` vs `:41-68` |
| 9.2 | TCP 兜底**只处理 Ping/ForceIdr/Bye**，`KeyEvent`/`PointerEvent` 被 `_ => {}` 吞掉 → TCP 模式下键鼠静默失效，且协议没声明能力子集 | `crates/ldesk-transport/src/tcp.rs:202-218` |
| 9.3 | 同一份 `ServerOptions` 硬编码 `Codec::H264 1920x1080 4000kbps`，`HelloAck.display` 是假的 `display_info()`；客户端 `HostFingerprint`/`host_id` 全零 → 骨架期痕迹仍在 | `ldesk-transport/src/lib.rs:540-564,572-585,859-869` |
| 9.4 | HUD 的 `Stats` 走**视频流**（而非控制流），理由是“控制流在极端时序下会丢消息”；正解是把控制读拆独立任务（已修），但把诊断塞进媒体流是补偿性设计 | `:771-777`；修法注释 `:676-678,1667-1668` |
| 9.5 | `SessionRole::View` 从无构造点；`InputSink`/`FrameSource` 是 trait 边界（好的部分），但 policy 没接到 trait 上 | `lib.rs:113-118`、`ldesk-transport/src/lib.rs:357-396` |

---

## 三、消息 / 通道拓扑图

### 3.1 QUIC 主路径（一条连接、多条流）

```mermaid
flowchart LR
  subgraph M[Master / ldesk-client]
    C1[control 读写]
    V1[video 只读]
    F1["file: 每任务一条 uni 写流"]
    A1["file-ack: 一条 uni 读流"]
  end
  subgraph H[Host / ldesk-service]
    C2[control 读写]
    V2[video 写: ChannelHello→VideoConfig→VideoFrame/Feedback]
    F2[accept_uni 循环: 读 ChannelHello=FILE]
    A2["open_uni: Accept/Ack/Done/ListResp"]
  end
  C1 <-- "bi stream #1（客户端 open_bi）" --> C2
  V2 -- "uni stream #2（服务端 open_uni）" --> V1
  F1 -- "uni stream #3..n（客户端 open_uni，ch=3）" --> F2
  A2 --> A1
  subgraph CTL["control(0) 内的一封 oneof 信封 ControlMsg"]
    direction TB
    H1[Hello / HelloAck / SessionRequest / AuthOk / AuthReject]
    H2[Ping / Pong / ForceIdr / QualitySet / Bye / Stats]
    H3[KeyEvent / PointerEvent]
    H4[FileOffer/FileAccept/FileChunk/FileAck/FileDone/FileList/FileListResp（旧路径，仍在）]
  end
  C1 --- CTL
```

证据：control `open_bi` / video `open_uni` / file `open_uni` + ack `open_uni`（`crates/ldesk-transport/src/lib.rs:511,596,1136-1150`）；`ChannelHello` 先行（`:645-652,1137`）；ControlMsg oneof 20 个 tag（`crates/ldesk-proto/src/lib.rs:194-256`）。

### 3.2 握手时序（应用层看到的顺序）

```
Master                                              Host
  │ TLS1.3 双向证书（ed25519 自签；客户端 TOFU pin；服务端 SPKI∈允许集合；resumption 关闭）
  │── control(bi) Hello{proto_version, client_id, caps, codecs[], max_fps, platform} ─▶
  │                                        caps 缺 VIDEO_ENVELOPE → AuthReject{VersionMismatch}
  │                                        proto_version 不等 → AuthReject{VersionMismatch}
  │◀─ HelloAck{proto_version, host_id, host_fingerprint(=全零), codecs[], displays[], policy(=全true), caps, alpn}
  │── SessionRequest{role, display_id, desired_fps, desired_bitrate_kbps, codec_preference} ─▶
  │◀─ AuthOk{session_id, display, codec, fps, bitrate_kbps, keyframe_interval}
  │◀─ video(uni) ChannelHello{ch=1} → VideoConfig → VideoFrame×(seq,pts_ms,keyframe,data) + 每秒 Feedback(Stats)
  │── Ping(1s) / ForceIdr(2s 时一次) / KeyEvent / PointerEvent ─▶   （Pong 原路回）
  │── file(uni) ChannelHello{ch=3} → FileMsg{Offer|Chunk|List} …    ◀─ 服务端另开 uni 回 Accept/Ack/Done/ListResp
```

证据：`crates/ldesk-transport/src/lib.rs:514-585,596-666,780-807,1556-1581,1492-1553`；`docs/06-protocol-spec-v1.md:81-92`。

### 3.3 TCP 兜底帧格式

```
[MAGIC "LDSK1" 5B] → TLS → 之后所有帧: [u8 channel][u32 BE len][protobuf payload]
send 侧：一个写任务串行化（mpsc），控制回包由读任务投递 → 保证不交错
```
证据：`crates/ldesk-transport/src/tcp.rs:21-48,148-210`。

### 3.4 文件传输状态（单文件）

```
Offer(id,name,size,sha256,resume_from) ──▶
        .meta 比对(size+sha) ─┬─ 同一文件 → resume_offset=len(.part)，前缀喂 hasher
                              └─ 不同/无 meta → 删 .part/.meta，resume_offset=0
◀── Accept{resume_offset, skipped, final_name, error}
Chunk{offset,128KiB} ──▶  seek(offset)+write ；sha_upto 对齐时更新 hasher
◀── Ack{received_upto}（窗口额度归还）
… 收满 base+written>=size → 比 size → 比 sha256 → rename(.part→目标) + 删 .meta
◀── Done{ok,size,error,code}
（失败保留 .part，下次同 id 续；侧车由 cleanup_stale 兜底清理）
```
证据：`crates/ldesk-transport/src/file_rx.rs:80-208,210-288,290-307,380-414`。

---

## 四、与 opsdesk 现状的差异

opsdesk 现状（本文核对到的实现）：

- 线格式：`u32 BE 长度前缀 + serde_json`，`MAX_FRAME = 32 MiB`（注意**文件头注释写“4 MiB”，与常量不一致**），另有裸 JPEG 负载帧 `[u32 w][u32 h][u32 len][jpeg]`，`(0,0)+文本` 约定为错误帧 —— `crates/opsdesk-ui/src/infra/wire.rs:7,14,120-132,134-150,152-175`
- 单 TCP 连接、请求/响应一一对应，`Request`/`Response` 两大枚举（含 `InputFire` 单向事件、`Denied{reason}`/`Error{reason}`）—— `wire.rs:62-117`、`client.rs:19-20,36-78`
- 握手：`Hello{public_b64,actor_host}` → `Challenge{nonce}` → `Auth{sig_b64}` → `Welcome{Ok{control}|UnknownKey|Rejected}`，ed25519 真签名 —— `client.rs:49-77`、`agent.rs:99-143`、`keys.rs:76-112`
- 权限：服务端按公钥指纹判角色（control/monitor），**逐请求拒绝**写操作与键鼠/剪贴板/CAD/删除/改名；两把公钥不得相同 —— `agent.rs:36-47,66-74,114,161-195`
- 无心跳/无重连：会话窗口“后台连一次”，Ping 只在建连后打一次算 RTT —— `crates/opsdesk-ui/src/window/session/mod.rs:159-236`、`client.rs:97-108`

| 维度 | LDesk | opsdesk | 谁更好 |
|---|---|---|---|
| 序列化 | protobuf + u32 BE 前缀，16 MiB（`ldesk-proto/src/lib.rs:46-109`） | serde_json + u32 BE 前缀，32 MiB（`wire.rs:14,120-132`） | **LDesk**：帧更小、枚举/可选字段天然向后兼容；JSON 的好处是抓包可读（`wire.rs:3-5` 自述动机） |
| 消息演化 | 每通道 oneof 信封 + `caps` 位图（`lib.rs:194-256,22-40`） | 大 enum，加变体即改解析器；无能力位（`wire.rs:62-117`） | **LDesk** |
| 通道模型 | 1 连接多流（control bi / video uni / file uni×N）（`ldesk-transport/src/lib.rs:511,596,1136`） | 1 连接单流，请求-响应串行（`client.rs:19-20`） | **LDesk**（大文件+实时画面共存时是硬需求）；但 opsdesk 现在功能面窄，成本要算清 |
| 画面传输 | H.264（MF 编码器）+ 视频流可丢帧（`ldesk-transport/src/lib.rs:653-666`） | JPEG 裸帧按需 `Request::Frame` 拉（`wire.rs:134-150`） | **取向不同**：opsdesk 更简单、可核对；持续 20 fps 时会话式拉帧会抖，LDesk 的推流才是远程桌面形态 |
| 身份 | TLS 层双向证书 + SPKI 白名单 + TOFU pin + 禁 resumption（`ldesk-transport/src/lib.rs:100-170,290-291`） | 明文 TCP 上 ed25519 挑战应答（`client.rs:49-77`） | **各有所长**：LDesk 白送加密与主机认证；opsdesk 的挑战应答防重放更直接，但**没有传输加密与主机身份**（可被中间人冒充服务端） |
| 应用层挑战应答 | **没有**（TLS 代劳） | 有（nonce+签名） | opsdesk（在其无 TLS 的前提下必需） |
| 角色/权限 | 协议有形状，服务端无裁决（`ldesk-transport/src/lib.rs:566-570`） | 服务端逐请求强制 + 单测覆盖（`agent.rs:161-195,818-839`） | **opsdesk**（这是反向抄的项，别丢） |
| 心跳/半开 | Ping 1 s + 10 s 判死 + QUIC keepalive（`:1751-1756`） | 无周期心跳，仅 socket 读写超时 10 s（`client.rs:40-45`） | **LDesk** |
| 重连 | CLI/UI 指数退避 1→30 s（`main.rs:342-380`） | 无自动重连（`session/mod.rs:159-236` 一次连接） | **LDesk** |
| 文件续传 | `.part`+`.meta`+offset 写+size/sha 校验+失败保留（`file_rx.rs:123-307`） | `.part` 续传 + 服务端算已收字节 + sha 校验（`wire.rs:65-72,105-108`、`agent.rs:50-56`） | **打平**；opsdesk 缺“.meta 判断是不是同一个文件”这一层（同名不同文件会误续） |
| 文件并发 | 滑动窗口 + 令牌桶 + 目录并发 1–16（`ldesk-transport/src/lib.rs:44-75,1172-1226,1354`） | 单文件分片串行、无窗口/无限速（`client.rs:111-178`） | **LDesk**（长 RTT、大目录时差距是数量级） |
| 错误模型 | 枚举 reason + code + detail 双轨（`lib.rs:145-178,740-764`） | `Denied{reason}` / `Error{reason}` 纯文本（`wire.rs:100-104`） | **LDesk**（可统计、可重试分类）；opsdesk 的 `Denied` 语义分离得很好，保留 |
| 审计 | 只有 `session_log` 设计（`docs/24:75-79`），代码无实现 | 有 `audit_log.rs` + `push_log.rs` 落盘 | **opsdesk** |
| 集中管理 | **未找到**（`ldesk-master` 只有 Target/状态机/画质档） | 有通讯录 JSON/CSV 导入导出（`book_io.rs`） | **opsdesk** |

---

## 五、给 opsdesk 的改造建议（按优先级）

> 判据统一：**不改会不会在真实运维场景炸 / 改了省多少排障时间**。凡是“抄了只是更优雅”的一律标 P2 或不改。

### P0（建议立刻做，代价小、收益硬）

1. **加周期心跳 + 半开检测**（抄 `Ping/Pong seq` + “10 s 无 Pong 判死”的判据）。
   - 落点：`Request::Ping` 已有（`wire.rs:74`）、服务端已回 `Pong`（`agent.rs:198`），只缺发送侧定时器；在会话/传输线程里每 1 s 发一次，记录 `last_pong`，>10 s 置断线态并重连。
   - 为什么值：opsdesk 现在只靠 socket 10 s 读写超时（`client.rs:40-45`），**NAT/休眠/半开链路上表现为“界面还在但画面永远不刷新”**——这是运维现场最常见的“说不清”故障。
   - 代价：~50 行；证据侧的判据写法可直接照 `ldesk-transport/src/lib.rs:1751-1756`。

2. **自动重连（指数退避 1→30 s）**，并把“重连中/已断”写进 HUD。
   - 落点：`window/session/mod.rs:159-236` 现在“连一次”；改成 `loop { connect; backoff = (backoff*2).min(30) }`，参考 `crates/ldesk-ui/src/session_window.rs:348-394`。
   - 为什么值：无人值守批量运维的前提；现在断一次就要人手点。代价：~40 行。

3. **文件续传加“.meta 认同一个文件”这一层**。
   - 现状风险：opsdesk 服务端按 `.part` 现有长度直接续（`agent.rs:50-56`）：**同名不同文件 → 续出一个 sha 永久不符的坏文件**（且每次都从错位置续）。
   - 抄法：`.meta` 写 `size + sha256`，只有匹配才续，否则删半成品从头（`file_rx.rs:133-149`）。代价：~20 行。

4. **错误回传从纯文本升级为“枚举码 + 文案”双轨**（保留 `Denied`/`Error` 的语义分离）。
   - 落点：`Response::Denied{reason}` 加 `code: u16`（或新增 `code` 字段进 `wire.rs:100-104`），码表抄 `FileErrorCode`（`ldesk-proto/src/lib.rs:744-764`）：DiskFull/PermissionDenied/Busy/PathRejected/SizeMismatch/PeerCancel/Timeout/Io。
   - 为什么值：批量分发要“按失败类型统计/自动重试”，纯文本做不到；这正是 LDesk 注释里写明的动机（`:740-743`）。代价：~30 行 + 一处码表。

### P1（值得做，但要先定形态）

5. **把“画面/输入/文件”从一条请求-响应连接里拆开**（不必一步到 QUIC）。
   - 最小可用形态：**文件传输单独开一条 TCP 连接**（控制/输入/画面留在原连接），照 LDesk “文件不与控制流挤一条流”的结论（`crates/ldesk-proto/src/lib.rs:708-712`）。
   - 为什么值：opsdesk 现在传 300 MB 时，画面/输入请求排在文件块后面，表现为“拖文件时键鼠卡”。LDesk 的上游坑正是同流互饿。
   - 代价：中等（协议不变，只加“连接用途”字段 + 服务端按用途分流）；**不做 QUIC 迁移也能拿到 80% 收益**。
   - 不值得的部分：整套 QUIC + 多 uni 流（迁移成本 ≫ 当前收益，且要先解决 opsdesk 没有 TLS 这件事，见第 6 条）。

6. **给链路加加密与主机认证**（这条比“换 protobuf”重要得多）。
   - 现状：明文 TCP，ed25519 只证明**客户端**身份，服务端身份靠……没有（`client.rs:36-78` 直接 `TcpStream::connect`，无 pin）。任何能改路由的人可冒充被控端收走键鼠与文件。
   - 两条可选路径，按成本排序：
     a) **轻**：保留现有 ed25519 挑战应答，在握手后加一条“服务端也签名 nonce”，客户端 pin 服务端公钥指纹（把 `crates/ldesk-crypto` 的 `PinStore` 思路搬来：`ldesk-crypto/src/lib.rs:256-289`）。代价：小，且不动传输栈。
     b) **重**：整条链路上 TLS（rustls + 双向自签证书 + **禁用 resumption**，`ldesk-transport/src/lib.rs:290-291` 那条注释是必须遵守的坑）。
   - **建议先 a**：opsdesk 的威胁模型是内网运维，b 的收益主要在“白送加密”，可延后到有跨网段需求时再做。

7. **画面从“按需拉帧 + JPEG”往“推流 + 可丢帧”挪**（分阶段）。
   - 现状：`Request::Frame` 拉一帧、`(0,0)` 错误帧、HUD 靠 3 帧估算 fps（`session/mod.rs:182-188`）。拉到 15–20 fps 时是“轮询式远程桌面”，延迟随 RTT 抖动。
   - 建议：先做**服务端主动推 JPEG/持续帧 + 客户端丢旧帧**（不需要 H.264），并把“最新一帧优先”写成硬约束（LDesk 规格 `docs/06:190` 的“队列 2 帧、满丢最旧”，其代码**未实现**——这里我们抄规格，不抄代码）。
   - H.264/MF 编码器：**暂不抄**。opsdesk 现在 JPEG q70 已把 2560×1600 从 16 MB 压到 200–500 KB（`wire.rs:136-138` 自述），换 H.264 是“带宽更省、复杂度更高”，等真有 20 fps 长时段需求再评估。

### P2（可做，收益偏“优雅”）

8. **给消息加信封 + 能力位**：把 `Request`/`Response` 各自套 `oneof`-式信封（JSON 里就是一个 `{"t":"...", "body":{...}}`），并加 `caps: u64` 字段做能力协商（`ldesk-proto/src/lib.rs:22-40`）。
   - 值不值：**中期值得**。它解决的是“老客户端把新消息当旧消息解”的真实事故（LDesk 注释 `:473-477` 写明踩过）。但如果 opsdesk 客户端/被控端永远同版本发布，可以推迟。
   - 不建议做：无脑迁移 protobuf。JSON 的“抓包能读”在运维工具里是**特性**不是缺陷（`wire.rs:3-5` 的动机成立），而 LDesk 选 protobuf 也没留下“为什么”的记录（见 1.2）。

9. **目录列举分页 + 游标用偏移量**（抄 `file_rx.rs:314-378`，尤其 `:368-369` 那条“用名字比较会原地打转”）。
   - 值不值：只在“20 万文件目录”场景值；opsdesk 当前 `List` 一次性返回全部。若确定运维目录都不大，可不做。

10. **`.part`/`.meta` 侧车定期清理**（抄 `file_rx.rs:380-414`）。opsdesk 现在中断会留 `.part`，但没有清理器。成本 ~30 行，值。

### 明确「不要抄」清单

| 别抄 | 理由（证据） |
|---|---|
| 角色只做形状、服务端不裁决 | LDesk `SessionRole` 只 log（`ldesk-transport/src/lib.rs:566-570`）；opsdesk 已有更强实现（`agent.rs:161-195`），**别为了对齐接口把强制逻辑删掉** |
| `HelloAck.host_fingerprint` 这类“看着在校验其实写死”的字段 | `ldesk-transport/src/lib.rs:546` 全零；要么真填并校验，要么别放字段 |
| HUD 的 `Stats` 走视频流 | `:771-777` 是补偿性设计；诊断通道应独立于媒体通道 |
| TCP 兜底只实现 Ping 的“功能子集不声明” | `tcp.rs:202-218` 键鼠被静默吞；若做降级通道，必须声明能力子集并在 UI 标注 |
| 停等式文件发送 | `:1169-1171` 实测 0.42 MB/s；要么窗口化，要么显式说明“只支持小文件/低 RTT” |
| 两套 file 协议并存（控制流版 + 单向流版） | `:820-849` 与 `:1093-1247` 同时存在于码中；opsdesk 任何新协议都应“换代即删旧路” |
| 以“会话不跨连接续接”为前提却不做重连 | 规格 `docs/06:21` 明确不续接，但重连逻辑只在 CLI/UI（`main.rs:342-380`）——库层不提供，导致每个调用方都要自己写一遍；opsdesk 应把重连放进传输层 API |

---

## 六、需真机/需上游确认的项（与上面“已确认”分开计数）

1. **QUIC 在目标网络是否可用**：LDesk 用 `--transport auto` 3 s 超时降级（`main.rs:351-369`），但我们没有现场数据；opsdesk 若要上 QUIC，必须先在自己的网段测 UDP 放行率。（需实测）
2. **滑动窗口对吞吐的实际倍率**：0.42 MB/s→? 只有 LDesk 注释（`:1169-1171`）的定性说法，没有对比表；我们的 RTT 分布不同，需自测。（需实测）
3. **`max_idle_timeout` 究竟哪个值对**：代码 15 s（`ldesk-transport/src/lib.rs:251`）vs 规格 30 s（`docs/06:48`），文档未同步；怀疑是为“10 s 无 Pong 判死”让路而收紧，需上游确认。（需确认）
4. **`docs/24` 的 caps/grant 模型是否已实现**：代码侧只见形状（第 4 节），`grant` 表、配对码、撤销踢会话均**未找到**；若上游称“已实现”，指的很可能是另一份（`D:\dev_ai\landesk` Flutter 版）。（需确认）

---

*本报告只读产出，未修改 `D:\dev_ai\LDesk` 任何文件。*

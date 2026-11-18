# opsdesk 协议规格 v2（唯一权威）

```yaml
type: protocol-spec
status: authoritative        # 唯一权威；协议变更先登记附录 B。第 63 轮评审见 docs/40，14 条勘误见附录 C.1（随本文生效）；V3 设计稿见 docs/41（draft，批准前本文仍权威）
date: 2026-11-15
version: 2                   # wire 上 proto_version = 2；v1 帧（无版本字段）按 1 处理
supersedes: 代码里没有 v1 规格文档；v1 的行为基线见附录 A
related:
  - docs/36-ui-requirements-spec.md      # UI 规范（本协议要满足它的 P-0…P-11）
  - docs/38-protocol-vs-landesk.md       # 与 LDesk 的逐条对照与取舍依据
  - docs/35-opsdesk-vs-landesk-gap.md    # 现状与差距
```

**一句话**：**QUIC 首选、TCP 兜底**，一套消息两种承载；控制 / 输入 / 画面 / 文件各占一条**流**；
JSON 管小消息、裸二进制管大块；**加功能靠能力位和"忽略未知消息"，不靠改版本号**。

---

## 0. 目标与非目标

### 0.1 目标（每条都能验收）

| # | 目标 | 验收 |
|---|---|---|
| G1 | **可演进**：加字段、加消息不必全网同时升级，老端不崩、不断连 | 兼容矩阵测试（§13）全绿 |
| G2 | **可排查**：小消息抓包可读 | `tcpdump`/Wireshark 里能直接看懂 Request/Response |
| G3 | **不串帧**：慢的视频拉流不能挡住输入与文件 | 拉流 10s 期间输入事件延迟 < 50ms |
| G4 | **大块不膨胀**：500 MB 文件不发 base64，且不与画面抢同一条流 | 文件带宽利用率 ≥ 92%；文件传输时画面 fps 掉幅 < 20% |
| G5 | **权限在服务端**：客户端只出示密钥，写操作一律服务端裁决 | 监视密钥调写接口全部 `Denied` 且计数 |
| G6 | **续传可验证**：中断后能证明"从哪个字节续的" | `.meta` + `resume_offset` 落日志 |
| G7 | **加密与防重放**：链路上看不到明文，0-RTT 与会话恢复关闭 | 抓包无非明文；二次连接不复用 PSK |

### 0.2 非目标（明确不做，别再讨论）

- 不用 protobuf / msgpack（理由见 38 号 §4：消息层收益与 UI 判据无关，代价大）。
- 不做公网穿透、不做中继、不做多客户端共享会话。
- 不做协议层压缩（链路 0.5–0.8 MB/s，压缩收益 < 5%，CPU 换不起）。
- **不做多路 QUIC 连接**（一条 QUIC 连接够用；连接池留给二期）。
- 不做 0-RTT 早期数据、不做 TLS 会话恢复/PSK（防指纹校验被绕过，见 §3.4）。

---

## 1. 术语

| 词 | 含义 |
|---|---|
| **通道 channel** | 一条 TCP 连接承担的逻辑角色：0=control / 1=input / 2=frame / 3=file |
| **帧 frame** | `u32 BE 长度` + 载荷；载荷编码**按通道**定（§2.2） |
| **控制端 / 被控端** | 发起方（opsdesk-client UI）/ 监听方（`--agent-serve`）；协议里叫 `master` / `host` |
| **角色 role** | 由被控端按**公钥**裁决：`control`（可读可写）或 `monitor`（只读） |
| **能力位 caps** | `u64` 位图，声明"我支持哪些可选行为"（§4） |
| **会话 session** | 一条连接从握手到断开；断开即结束，不跨连接续接 |

---

## 2. 传输与通道

### 2.1 两条承载，一套通道

| 承载 | 何时用 | 通道怎么映射 | 加密 |
|---|---|---|---|
| **QUIC（首选）** | 默认 | **一条 QUIC 连接内的多条流**，一条流一个通道 | TLS 1.3（rustls），自签证书 + TOFU pin |
| **TCP 兜底** | UDP 建连 3s 超时 / 收到 ICMP unreachable / 现场封 UDP | **一条 TCP 连接**内用 `u8 channel` 前缀复用 | TLS 1.3（同一套证书），前置 6 字节魔数 `OPSD2\n` |

- **降级由控制端单向决定**：先试 QUIC，失败**静默**改 TCP，HUD 标注 `TCP 模式（性能受限）`，不弹窗。
- 两种承载**消息完全一致**（同一套 JSON 与二进制块），只有分帧外壳不同（§2.3）。
- 被控端**同时监听** UDP 21118 与 TCP 21118；`--bind` 对两者都生效。

### 2.2 通道（逻辑）

| channel | 名称 | 谁发起 | QUIC 流类型 | TCP 前缀 | 承载 | 为什么独立 |
|---|---|---|---|---|---|---|
| 0 | control | 控制端 | client **bi** | `0` | JSON：握手、鉴权、列目录、上传下载**控制帧**、剪贴板、截图、SAS、心跳 | 必达、有序、要能读 |
| 1 | input | 控制端 | client **uni** | `1` | JSON，**只发不等**（`InputFire`） | 高频、单向、丢了不补 |
| 2 | frame | 控制端 | client **bi** | `2` | 二进制 `u32 w \| u32 h \| u32 len \| JPEG` | 大块、按 UI 节奏拉 |
| 3 | file | 控制端 | **每个传输任务一条 bi** | `3` | `1 字节 kind + 载荷` | 大块、要流控、不能与画面抢 |

- **文件必须每任务一条流**：上游 RustDesk 把文件块和视频塞同一条流、加 `biased` 抬视频优先后
  延时可测地变差（LDesk 规格 §4.4 引用了这段回滚历史）。我们的 `task_id` 就由流的生命周期承担，**不需要在消息里带**。
- **v2 起画面走 channel 2**（v1 挤在 control 上：一条 300 KB 的 JPEG 会挡住后面的剪贴板请求）。
- channel 3 由 `caps::FILE_BULK` 控制；不置位时文件块仍在 channel 0 上跑（两种都合法，见 §3.3）。
- 未声明的 channel（≥4）：**必须 drain 到流结束（TCP 读到该通道 EOF 不可能，故按"读掉该帧+计数"处理）**，不影响既有通道。

### 2.3 分帧

```
QUIC：每条流内部
      [u32 BE len][payload]          len ≤ 32 MiB，len==0 非法
TCP ：先发 6 字节魔数 OPSD2\n，再做 TLS1.3 握手，之后每条消息
      [u8 channel][u32 BE len][payload]
```

各通道 `payload` 编码：

```
channel 0 / 1 ：JSON（UTF-8）
channel 2     ：[u32 w][u32 h][u32 len'][bytes]；w==0 && h==0 → 错误帧，bytes 是 UTF-8 错误文本（沿用 v1）
channel 3     ：[u8 kind][...]
                kind=0 → 其后是 JSON（控制帧：PutStart/GetStart/FileAck/FileDone…）
                kind=1 → 其后是 [u64 offset][u16 name_len][name][u32 data_len][data]
                kind≥2 → 保留；接收方**必须忽略并计数**，不得断连
```

**解析顺序（防灌包）**：先读 `len` 并校验上界 → 再分配 → 再读载荷。**永远不许**"先按 len 分配再判断"。

### 2.4 端口与监听

- 默认 `UDP+TCP 21118`，`--port` 可改；`--bind ADDR` 默认 `0.0.0.0`（v1 硬编码 `127.0.0.1`，见 36 号 P-1）。
- 每个通道首条消息必须是 `Hello`（含 channel 字段），否则按协议错误处理（§5）。

---

## 3. 版本、能力与 TLS

### 3.1 `proto_version` 与 ALPN

- `proto_version` 写在 `Hello.proto_version` 与 `Welcome.Ok.proto_version`；**缺省 = 1**（v1 客户端不发）。
- **ALPN 是列表**，双方取第一个共同项（滚动升级不必全网同时换版）：

| ALPN | 含义 | 帧外壳 |
|---|---|---|
| `opsdesk/2` | v2 over QUIC | 流内 `[u32 len][payload]` |
| `opsdesk/2-tcp` | v2 over TCP（兜底） | `OPSD2\n` + TLS + `[u8 ch][u32 len][payload]` |

- 升 v3 时把 `opsdesk/3` 排在最前；老服务端只认 `opsdesk/2` 会自动落回。

### 3.2 能力位 `caps`（`u64`）

| bit | 名称 | 含义 | v2 是否置位 |
|---|---|---|---|
| 0 | `VIEW` | 支持 `Frame` 拉画面 | ✅ 总是 |
| 1 | `INPUT` | 支持 `Input` / `InputFire` | ✅ 总是 |
| 2 | `FILE_PUT` | 支持上传（`Put*`） | ✅ 总是 |
| 3 | `FILE_GET` | 支持下载（`Get*`） | v2 实现后置位 |
| 4 | `CLIPBOARD` | 支持剪贴板读写 | ✅ 总是 |
| 5 | `SCREENSHOT` | 支持被控端抓图（CLI 排障） | ✅ 总是 |
| 6 | `SAS` | 支持 `SendCad` | ✅ 总是（三键近似） |
| 7 | `HEARTBEAT` | 支持 `Ping/Pong` | v2 实现后置位 |
| 8 | `FILE_BULK` | 支持 channel 3 走文件块 | 二期置位 |
| 9 | `FILE_RESUME` | 支持 `.meta` 续传与 `resume_offset` | 实现后置位 |
| 10 | `MTIME` | `List` 返回 `mtime_ms` | 实现后置位 |
| 11 | `QUIC` | 对端同时监听 QUIC（客户端据此决定要不要先试 UDP） | ✅ 总是 |
| 12–63 | 保留 | 未定义；接收方**忽略** | — |

- **`REQUIRED = 0`**（v2 不强制任何位）。缺某位时的行为：**不发该消息**，UI 隐藏对应按钮。
- 位一旦启用**不许回收语义**；弃用走 §12.4 三段式。

### 3.3 协商规则

1. 控制端在 `Hello` 里带上自己支持的位；被控端在 `Welcome::Ok` 里带上交集（**服务端说了算**）；
2. 双方只在"双方都置位"时启用新行为（`有效位 = client_caps & host_caps`）；
3. 认不出的位**必须忽略**，不许报错（否则老端遇到新位就崩）。

### 3.4 TLS 1.3：证书、指纹与必须关掉的东西

**分层原则：TLS 只负责"管子是加密的、对端是上次那台机器"，身份与角色仍由应用层 ed25519 挑战裁决。**
（LDesk 把角色塞进证书白名单，结果 role/caps 全成了纸面协议——`transport/lib.rs:570`。我们不重复。）

| 项 | 规定 |
|---|---|
| 证书 | 被控端与客户端各持一张**自签 ed25519 证书**（`rcgen` 生成，`ring` provider），有效期 10 年，落盘 `<exe>/tls/<role>.crt`（私钥同名 `.key`），**与现有 `keys.json` 私钥分开**（一张证书一把密钥，别复用签名密钥） |
| 服务端校验 | 要求客户端出示证书（`WebPkiClientVerifier`），但**允许任意 issuer**（自签），真正裁决在应用层 |
| 客户端校验 | `ServerCertVerifier` 做 **TOFU**：首次连接把服务端证书 SPKI 记进 `known_hosts`（现有 `state/perm.rs` 的 `verify_host/bind_host` 真正接上）；第二次不一致即断，错误码 `HostFingerprintMismatch` |
| **必须关掉** | `enable_early_data = false`（禁 0-RTT）、`session_tokens` 不发送（禁会话恢复/PSK）。理由：PSK 恢复会跳过证书校验，LDesk 实测"48/50 次走了 PSK" |
| 传输参数 | `keep_alive_interval = 1s`、`max_idle_timeout = 30s`、拥塞控制 BBR 优先、失败回退 Cubic |
| 明文 | **v2 不再接受明文**。过渡期给 `--legacy-tcp`（默认关）只用于一次性迁移，且启动打警告 |

> 注意区分两个"指纹"：**证书指纹**（TOFU，管"这台机器还是不是它"）与**身份公钥指纹**（`keys.json`，管"你是谁、什么角色"）。
> 日志与审计里两个都要有，别混成一条。

---

## 4. 握手（**每条流 / 每条 TCP 通道**都要一次）

### 4.1 两次握手，不重复付 RTT

QUIC 的每条流是独立的，但**不必每流都做 ed25519 挑战**（那是 4 次额外往返）。做法：

```
第 1 次：control 流做完整挑战，拿一张短期 token
第 2 次起：其它流用 token 入学（服务端只查内存表）

[control 流]
master                                     host
  │ ── Hello{proto_version, channel:0, public_b64, actor_host, caps} ──▶
  │                             按公钥查允许集合 → 定角色（control / monitor）
  │ ◀──────────────────── Challenge{nonce} ─────────────────────────────
  │ ── Auth{sig_b64 = ed25519(nonce)} ──▶
  │                             验签
  │ ◀── Welcome::Ok{control, proto_version, caps, host_fp_short,
  │                 session_id, token, token_ttl_s} ────────────────────
  │ ◀── 或 Welcome::UnknownKey / Welcome::Rejected{code, reason} ───────

[其它流]
master → ChannelHello{channel, session_id, token, proto_version} → host
host   → ChannelAccepted{channel} | ChannelRejected{code, reason}
```

- `session_id: u64` + `token: [u8;32]`（服务端随机生成，内存表保存 **60s**，可被同一连接内多次使用，用完即弃）。
- token **绑定** `(session_id, channel, public_key, peer_addr)`；channel 1/3 还额外校验角色（§4.3）。
- TCP 兜底只有一条连接：**一次完整挑战即可**，后续通道用 `channel` 前缀区分，不需要 ChannelHello。

### 4.2 消息定义

```rust
// 控制端 → 被控端（QUIC 每流首消息 / TCP 建连后首消息）
struct Hello {
    #[serde(default = "one")] proto_version: u32,   // 缺省 1
    #[serde(default)]         channel: u8,          // 缺省 0 = control
    public_b64: String,                             // ed25519 公钥，32 字节
    actor_host: String,                             // 客户端机器名（审计用）
    #[serde(default)]         caps: u64,            // v2 新增；缺省 0
}

// 被控端 → 控制端
struct Challenge { nonce: Vec<u8> }                 // 32 字节随机

// 控制端 → 被控端
struct Auth { sig_b64: String }                     // ed25519(nonce)，base64，64 字节

// 被控端 → 控制端（三选一）
enum Welcome {
    Ok { control: bool,
         #[serde(default = "one")] proto_version: u32,   // v2 新增
         #[serde(default)]         caps: u64,            // v2 新增
         #[serde(default)]         host_fp_short: String,// v2 新增：证书 SPKI 前 8 字节 hex
         #[serde(default)]         session_id: u64,      // v2 新增
         #[serde(default)]         token: Vec<u8>,       // v2 新增：32 字节
         #[serde(default)]         token_ttl_s: u32 },   // v2 新增：60
    UnknownKey,
    Rejected { #[serde(default)] code: u16, reason: String },
}

// 其它流的入学（QUIC 专用；TCP 不走这条）
struct ChannelHello { channel: u8, session_id: u64, token: Vec<u8>,
                      #[serde(default = "one")] proto_version: u32 }
enum ChannelWelcome { Accepted { channel: u8 }, Rejected { code: u16, reason: String } }
```

**兼容性**：v1 客户端只认 `Ok{control}`，多出来的字段**忽略**；v1 客户端不发 `proto_version/channel/caps`，
被控端按缺省处理。**两个方向都不破。**（v1 客户端走不了 QUIC，会在 TCP 上收到 `OPSD2` 魔数不符 → 需 `--legacy-tcp`。）

### 4.3 每通道的鉴权与角色

| channel | 允许的角色 | 不合法时 |
|---|---|---|
| 0 control | control / monitor | — |
| 1 input | **仅 control** | `Rejected{PolicyDenied}` |
| 2 frame | control / monitor | — |
| 3 file | **仅 control** | `Rejected{PolicyDenied}` |

### 4.4 握手超时

| 阶段 | 超时 | 失败动作 |
|---|---|---|
| QUIC 建连（UDP） | **3s** | 静默降级到 TCP |
| TCP 建连 + `OPSD2` 魔数 | 2s | 控制端报"连接被拒/超时" |
| TLS 1.3 握手 | 3s | 报错（不降级：TLS 失败换承载也救不了） |
| `Hello → Challenge` | 2s | 被控端断开；控制端 `HelloTimeout` |
| `Challenge → Auth` | 2s | 同上 |
| `Auth → Welcome` | 3s | 同上（含验签耗时） |
| `ChannelHello → ChannelWelcome` | 1s | 该流关闭，不影响 control 流 |

---

## 5. 会话状态机

两条侧各有自己的状态机，**状态外收到消息只记日志并忽略；连续 8 条越界消息才断连**（照 38 号 §8.3）。

```
控制端： NEW ─transport─▶ CONNECTED ─Hello/Challenge/Auth─▶ READY ─首帧─▶ STREAMING
                            │                                  │            │
                            └─QUIC 失败→切 TCP→再失败─▶ CLOSED  └─8 条越界─▶ CLOSING ─Bye─▶ CLOSED
被控端： LISTEN ─accept─▶ CONNECTED ─Welcome::Ok─▶ READY ─任意请求─▶ STREAMING
```

| 状态 | 允许的消息 | 超时 |
|---|---|---|
| CONNECTED | TLS 已通但未鉴权：只允许 `Hello` | 见 §4.4 |
| READY | 全部 control 消息；`Ping` 必须已开始 | 5s 内无首帧 → 提示"已连接但无画面"（**不断连**） |
| STREAMING | 全部 | `HEARTBEAT` 生效时：10s 无 `Pong` → CLOSING |
| CLOSING | `Bye` | 1s 后关流/关连接 |

- **流级状态**（QUIC 特有）：每条流独立走 `HANDSHAKING → READY → CLOSED`；
  单流失败只关该流（`ChannelWelcome::Rejected` + `stream.finish()`），**不牵连 control 流与其它流**。
- 心跳：控制端每 **1s** 在 control 流发 `Ping{seq}`；任一侧 **10s** 未收到对方的 `Ping/Pong` 即判半开。
- 关闭：优先 `Bye{code, reason}`，再 `connection.close(code, reason)`；收到 `Bye` 后不再发任何消息。

---

## 6. 消息表（control，channel 0）

> 方向：M→H = 控制端到被控端；H→M 反向。`*` = 可选字段（v2 新增）。

### 6.1 画面

| 消息 | 方向 | 字段 | 答复 | 权限 |
|---|---|---|---|---|
| `Frame` | M→H | `monitor u8`（**0=所有屏拼接；1..n=第 n 台**） | channel 2 上一帧裸帧；参数非法时回错误帧 | VIEW |
| `Displays` *(v2 新增)* | M→H | — | `List(Vec<DisplayInfo{id,x,y,w,h,primary}>)` | VIEW |

### 6.2 输入

| 消息 | 方向 | 字段 | 答复 | 权限 |
|---|---|---|---|---|
| `Input` | M→H | `ev: InputEvent` | `Ok` / `Denied` | INPUT + role=control |
| `InputFire` | M→H | `ev: InputEvent` | **无答复**（写完即返回） | INPUT + role=control |
| `SendCad` | M→H | — | `Ok` / `Denied` | SAS + role=control |

```rust
enum InputEvent {
    MouseMove   { x: i32, y: i32 },                 // 远端**像素**坐标（服务端归一化 0..65535）
    MouseButton { button: u8, down: bool, x: i32, y: i32 },
    Wheel       { delta: i32, x: i32, y: i32 },     // 正数向上
    Key         { vk: u16, down: bool },            // 虚拟键码
    KeyText     { ch: u32, down: bool },            // v2 新增：unicode 码点（中文/IME）
}
```

### 6.3 剪贴板 / 截图

| 消息 | 方向 | 字段 | 答复 | 权限 |
|---|---|---|---|---|
| `SetClipboard` | M→H | `text String`（≤1 MiB，超出截断） | `Ok` / `Denied` | CLIPBOARD + control |
| `GetClipboard` | M→H | — | `Clipboard{text}` | CLIPBOARD（monitor 也可） |
| `Screenshot` | M→H | — | `Saved{path}`（被控端本地存档，**CLI 排障用**） | SCREENSHOT（monitor 也可） |

### 6.4 文件（控制帧）

| 消息 | 方向 | 字段 | 答复 | 权限 |
|---|---|---|---|---|
| `List` | M→H | `dir String`（v2：允许绝对路径；空=被控端默认根） | `Listing(Vec<Entry>)` | FILE_PUT/GET |
| `Mkdir` *(v2 新增)* | M→H | `dir String` | `Ok` / `Denied` | FILE_PUT + control |
| `Delete` | M→H | `name String`（v2：`dir`+`name`） | `Ok` / `Denied` | FILE_PUT + control |
| `Rename` | M→H | `from String, to String` | `Ok` / `Denied` | FILE_PUT + control |
| `PutStart` | M→H | `name, size, sha256, dir*, conflict*` | `Accepted{resume_offset, skipped, final_name, error}` | FILE_PUT + control |
| `PutChunk` | M→H | `offset u64, data`（≤**64 KiB**；`FILE_BULK` 时改走 channel 3） | `Ok` | FILE_PUT + control |
| `PutEnd` | M→H | `sha256 String` | `Verified{ok, size, error_code}` | FILE_PUT + control |
| `GetStart` *(v2 新增)* | M→H | `dir, name` | `GetMeta{size, sha256, mtime_ms}` / `Denied` | FILE_GET + control |
| `GetChunk` *(v2 新增)* | M→H | `offset u64, len u32` | `Chunk{offset, data}`（或 `FILE_BULK` 走 channel 3） | FILE_GET + control |
| `GetEnd` *(v2 新增)* | M→H | — | `Verified{ok, size, error_code}`（sha 由控制端比对后自报） | FILE_GET + control |

```rust
struct Entry { name: String, is_dir: bool, size: u64, #[serde(default)] mtime_ms: u64 }  // mtime v2 新增
struct PutStart { name: String, size: u64, sha256: String,
                  #[serde(default)] dir: String,          // v2：目标目录，空=被控端默认 inbox
                  #[serde(default)] conflict: u8 }        // v2：0 覆盖 / 1 跳过 / 2 改名（缺省 1）
struct Accepted { #[serde(default)] resume_offset: u64, #[serde(default)] skipped: bool,
                  #[serde(default)] final_name: String,  #[serde(default)] error: String }
```

### 6.5 通用

| 消息 | 方向 | 字段 | 答复 |
|---|---|---|---|
| `Ping` *(v2)* | 双向 | `seq u32` | `Pong{seq}` |
| `Pong` *(v2)* | 双向 | `seq u32` | — |
| `Bye` *(v2)* | 双向 | `code u16, reason String` | 无（随后关连接） |

### 6.6 答复枚举（H→M）

```rust
enum Response {
    Ok,
    Denied { reason: String },                       // 权限/角色
    Error  { #[serde(default)] code: u16, reason: String },   // v2：code 见 §8
    Accepted { resume_offset: u64, skipped: bool, final_name: String, error: String },
    Verified { ok: bool, #[serde(default)] size: u64, #[serde(default)] error_code: u16 },
    Listing(Vec<Entry>),
    List_(Vec<DisplayInfo>),                         // Displays 的答复
    Pong { seq: u32 },                               // v2
    Clipboard { text: String },
    Saved { path: String },
    GetMeta { size: u64, sha256: String, mtime_ms: u64 },   // v2
    Chunk { offset: u64, data: Vec<u8> },                    // v2
}
```

---

## 7. 权限矩阵（被控端裁决，客户端不预判）

| 消息 | control | monitor | 备注 |
|---|---|---|---|
| `Frame` / `Displays` | ✅ | ✅ | 只读 |
| `GetClipboard` | ✅ | ✅ | 只读 |
| `Screenshot` | ✅ | ✅ | 只读（属"看"） |
| `List` | ✅ | ✅ | 只读 |
| `Ping/Pong/Bye` | ✅ | ✅ | — |
| `Input` / `InputFire` | ✅ | ❌ `Denied` | 计入 `denied_ops` |
| `SendCad` | ✅ | ❌ `Denied` | |
| `SetClipboard` | ✅ | ❌ `Denied` | |
| `Mkdir/Delete/Rename` | ✅ | ❌ `Denied` | |
| `PutStart/PutChunk/PutEnd` | ✅ | ❌ `Denied` | |
| `GetStart/GetChunk/GetEnd` | ✅ | ❌ `Denied` | 监视角色没有 FILE_GET |

- 拒绝必须**逐步计数**（`denied_ops`）并写审计行（36 号 UI-27 要求日志里有"用的哪把密钥"）。
- 客户端拿到 `Denied` 不得重试，直接提示（36 号 §6 的权限文案）。

---

## 8. 错误码（`Welcome::Rejected.code` / `Error.code` / `Bye.code` 共用）

| 值 | 名称 | 现场一句话 | 谁发 |
|---|---|---|---|
| 0 | `Unspecified` | 连接失败 | 双方 |
| 1 | `NoBoundKey` | 被控端没有绑定任何公钥 | H |
| 2 | `UnknownKey` | 这把钥匙不在允许名单里 | H |
| 3 | `HostFingerprintMismatch` | 对方机器指纹变了（可能重装或被冒充） | M |
| 4 | `VersionMismatch` | 两端版本不兼容，升级其中一端 | H |
| 5 | `NetworkNotAllowed` | 来源网段不在允许范围（v2 预留，未启用） | H |
| 6 | `Busy` | 被控端忙（同机任务冲突） | H |
| 7 | `PolicyDenied` | 被控端策略禁止（角色/通道不符） | H |
| 8 | `HelloTimeout` | 对方无响应 | 双方 |
| 9 | `ProtocolError` | 协议错误（附 reason，仅日志） | 双方 |
| 10 | `ShuttingDown` | 被控端正在停止服务 | H |
| 20 | `FileTooLarge` | 文件超过被控端允许上限 | H |
| 21 | `DiskFull` | 目标磁盘空间不足 | H |
| 22 | `FileLocked` | 目标文件被占用 | H |
| 23 | `PathInvalid` | 路径非法或越权（穿越检查失败） | H |
| 24 | `ShaMismatch` | 校验不一致 | H |
| 25 | `ResumeMetaMismatch` | `.meta` 与本次传输不符，已丢弃重传 | H |

> 错误码**只增不改**：已有值的含义不许变，新增从 20 往后排（避免与 LDesk 的 1–10 混淆时也便于对照）。

---

## 9. 背压与丢帧

| 通道 | 承载与队列 | 满了怎么办 | 依据 |
|---|---|---|---|
| 0 control | 流内严格请求-响应，一次一个 | 写阻塞 > 2s 视为链路故障，关连接 | 必须保证"答复不串帧" |
| 1 input | 本端有界 4096，`try_send`（**不进 QUIC 缓冲就丢**） | **丢弃新事件**并计数（丢几条不影响操作；阻塞会摘钩子） | v1 现状，保留 |
| 2 frame | 服务端只保留最新 1 帧 | **丢弃旧帧**，客户端慢就以客户端节奏为准 | 36 号 UI-22 |
| 3 file | 每流 8 块（512 KiB）在途，靠 QUIC 流控 | 暂停读源文件（真背压，**不是丢块**） | 与画面抢带宽 |

- **QUIC 注意**：`send_stream` 的 `write_all` 在流控窗口满时会 await，**不许**放在 input 的回调/热路径里
  （输入通道必须是"投递到队列即返回"，真正的写由独立的 writer 任务做）。
- 画面**永不排队**：请求-响应模式天然如此（客户端 250ms 要一帧，服务端抓一帧给一帧）。
  换 H.264 推流后按"队列 2、满了丢最旧"（36 号 G3 二期）。
- 输入通道**兜底**：`try_send` 失败即丢，不许 `blocking_send`（v1 已踩：钩子回调里阻塞会被系统摘钩）。
- **QUIC 流控参数**：`receive_window` 单流 ≥ 8 MiB、连接级 ≥ 32 MiB（否则 500 MB 文件会被窗口卡成涓流）；
  `max_concurrent_bidi_streams ≥ 16`（4 通道 + 每任务 1 流 + 余量）。

---

## 10. 文件传输（完整语义）

### 10.1 上传（`Put*`）

```
M: PutStart{name,size,sha256,dir,conflict}
H:   查 dest = resolve(dir), 若 .part 存在且 .meta(size,sha) 匹配 → Accepted{resume_offset=已收字节}
     若目标已存在且 conflict=跳过 → Accepted{skipped:true}
     若改名 → Accepted{final_name=<新名>}
     若磁盘不足/占用/路径非法 → Accepted{error:...}（**不开始收**）
M: PutChunk{offset,data} × n           ← offset 必须等于服务端已收字节，否则 PathInvalid 断任务
H: Ok（每 1 MiB 或 8 块回一次）
M: PutEnd{sha256}
H: 比 size+sha → Verified{ok,size,error_code}；成功则 rename、删 .part/.meta；失败保留 .part
```

### 10.2 下载（`Get*`，v2 新增）

```
M: GetStart{dir,name}
H:   校验存在且是文件 → GetMeta{size,sha256,mtime_ms}；否则 Denied/PathInvalid
M: GetChunk{offset,len} × n            ← 客户端写 .part + .meta(size,sha)，记录偏移
M: GetEnd
H:   Verified{ok,size}（服务端不算 sha，客户端比对自己那份与 GetMeta.sha256）
```

### 10.3 续传的两条硬规则

1. **`.meta` 必须存在且 `(size, sha256)` 与本次一致**才允许续；否则删 `.part` 从头传。
   （v1 只有 `.part`，同名不同文件会续出永久 sha 不符的坏文件 —— 36 号 P-9）
2. 续传偏移以**服务端 `resume_offset`** 为准，客户端不许自报（防客户端记错）。

### 10.4 路径与安全

- `dir` 必须过穿越检查（拒 `..`、盘符跳跃、NUL、空段）；v1 已做，v2 保持。
- 绝对路径**允许**（36 号 T2 要"可浏览全盘"），但 `Delete/Rename/Get*` 一律要求"解析后仍在允许根内"，
  二期再加"只读目录白名单"。

---

## 11. 演进规则（这是 §0 G1 的落地条款）

### 11.1 加功能的四条路（按代价从低到高）

| 方式 | 做法 | 老端看到什么 | 限制 |
|---|---|---|---|
| **加字段** | 用**新字段名**加可选字段，配 `#[serde(default)]` | 忽略该字段，按缺省处理 | 不许改名、不许改类型/单位、不许复用旧名 |
| **加消息** | 在 `Request`/`Response` 加新变体 | **必须能"忽略并计数"**（§11.2），否则断连 | 只有装在对端能容忍的位置才安全 |
| **加通道** | 新 channel id + 自己的帧语义 | 老端不会去连它 | 通道 id 不复用 |
| **升版本** | `proto_version + 1` | `VersionMismatch`，文案"升级其中一端" | 最贵，只用于破坏性改动 |

**判断标准**：能只加字段就别加消息；能加消息就别升版本。

### 11.2 未知消息容错（**v2 的强制条款，代码现状不满足**）

- 接收端读到"能解析出帧、但载荷认不出"的内容：**读掉这一帧 → 记 `unknown_message` → 计数 → 继续**。
- **连续 8 条**认不出才断连（单条只记日志）。任一条成功消息把计数清零。
- Rust 落地（二选一，推荐 A）：

```rust
// A. 读帧返回三态：Ok(msg) / Unknown(已消费) / Err(真 IO 错误)
pub enum ReadOutcome<T> { Ok(T), Unknown, Eof }
pub fn read_message<R: Read, T: DeserializeOwned>(r: &mut R) -> io::Result<ReadOutcome<T>>;

// B. 保持 io::Result<T>，但解析失败时返回一个哨兵错误，由循环识别并 continue
```

> **现状**：`wire.rs:190` 把解析失败变成 `io::Error`，`agent.rs:156-158` 直接 `break` 关连接。
> 所以今天加任何一条新消息都会让老端**静默断连**。这条不修，§11.1 的"加消息"路线等于不可用。

### 11.3 字段级兼容

- **禁止** `#[serde(deny_unknown_fields)]`（一加就失去前向兼容）。
- 新增字段一律 `#[serde(default)]`；`Option<T>` 与 `default` 二选一，不许既 optional 又必填。
- 枚举新变体：接收端若用 `serde(other)` 需内部标签；我们是外部标签，**靠 §11.2 的容错兜**，不需要改标签风格。

### 11.4 弃用三段式（照 38 号 §8.5）

1. 先加能力位，新行为默认关 → 发版；
2. 下一版默认开，保留"对端没有该位就退回旧行为"的分支；
3. 再下一版删旧分支，`proto_version + 1`，老端收到 `VersionMismatch`。

### 11.5 变更纪律

1. **先改本文档、再改代码**；附录 B 登记（字段/消息/通道/能力位/错误码）。
2. 一个 PR 里"改协议"必须同时给：文档 diff + 兼容性说明 + 至少一条兼容测试。
3. 不许在代码里私加"未登记的消息"——评审看到 `wire.rs` 出现附录 B 里没有的变体直接打回。

---

## 12. 兼容矩阵与测试计划

| # | 场景 | 期望 | 测法 |
|---|---|---|---|
| C1 | v2 ↔ v2（全能力） | 全部功能可用 | 现有 173 个测试 + 新增 12 个 |
| C2 | v2 客户端 ↔ v1 被控端 | 客户端按 `host_caps=0` 隐藏新功能；基础画面/输入/上传可用 | 用固定 v1 帧 fixture 起一个假被控端 |
| C3 | v1 客户端 ↔ v2 被控端 | 被控端按 `proto_version=1` 只回 v1 字段；**不许因新消息崩** | 假客户端发 v1 `Hello`（无 caps） |
| C4 | v2 收到未知消息 | 忽略 + 计数；8 条才断 | 发 1 条 / 7 条 / 8 条假变体，断言连接状态 |
| C5 | v2 收到未知字段 | 忽略，正常处理 | 在合法帧里塞 `{"__junk":1}` |
| C6 | 未知 channel id（如 9） | 握手即拒 `ProtocolError`，不影响其它连接 | — |
| C7 | 续传 `.meta` 不符 | 删 `.part` 重传，最终 sha 一致 | 预置不同内容的 `.part`+`.meta` |
| C8 | 权限：monitor 调写接口 | 全部 `Denied`，`denied_ops` 递增，审计行有密钥名 | 已有 3 条测试扩到新消息 |
| **T1** | QUIC 正常路径 | 一条连接四条流；input 流 10s 内 500 个事件延迟 < 50ms | 本机 + 双机各一次 |
| **T2** | QUIC 被墙 → TCP 兜底 | 3s 内静默切 TCP，HUD 显示 `TCP 模式`，功能不缺 | 用防火墙封 UDP 21118 |
| **T3** | 证书指纹变化 | 第二次连接被拒 `HostFingerprintMismatch`，文案可读 | 重新生成服务端 TLS 证书 |
| **T4** | 0-RTT/会话恢复关闭 | 二次连接仍走完整 TLS 握手（抓包看 ClientHello 无 early_data；服务端不发 NewSessionTicket） | `Wireshark` 过滤 QUIC |
| **T5** | 单流失败不牵连 | 关掉 file 流后 control/input 仍可用 | 主动 `stream.finish()` 模拟 |

**fixture 目录**：`crates/opsdesk-ui/tests/fixtures/proto/`，每个 v1/v2 消息一条 `.json` 原文（含未知字段样本），
测试只读这些文件，**保证"老帧永远能解"**。

---

## 13. v1 → v2 迁移清单

> 承载换成 QUIC 是**破坏性变更**（v1 明文 TCP 不再默认接受），所以它排在最前；
> 之后的每一条都是"加字段/加消息"，靠 P-0 与 caps 保兼容。

| 序 | 项 | 类型 | 兼容性 | 对应 36 号 |
|---|---|---|---|---|
| 1 | **传输层：TLS 1.3 + QUIC 主路 + TCP 兜底**（含证书生成、TOFU、禁 0-RTT） | **破版本（承载层）** | v1 明文客户端需 `--legacy-tcp` 过渡；ALPN 决定承载 | §3.4 |
| 2 | P-0 未知消息容错 | 行为变更（纯增益） | 不改变线上字节 | §11.2 |
| 3 | `Hello/Welcome` 加 `proto_version/caps/channel` | 加字段 | 双向兼容（缺省） | §4 |
| 4 | `Ping/Pong/Bye` | 加消息 | 老端会收到 → 依赖 P-0 | P-7 |
| 5 | 会话状态机（连接级 + 流级） | 行为变更 | `caps::HEARTBEAT=0` 时不启用判死 | UI-24 |
| 6 | `Frame` 挪到 channel 2（独立流） | 行为变更 | 老端不连该流 | §2.1 |
| 7 | `PutStart` 加 `dir/conflict`；`PutEnd` 答复加 `size/error_code` | 加字段 | 兼容（缺省=旧行为） | P-2 |
| 8 | `.meta` + `resume_offset` 严格判定 | 行为变更 | 字段早有，改判定严格度 | P-9 |
| 9 | `List` 加 `mtime_ms`；`dir` 允许绝对路径 | 加字段 + 放宽 | 兼容 | P-4/P-11 |
| 10 | `Mkdir` / `GetStart/GetChunk/GetEnd` | 加消息 | 依赖 P-0 | P-5/P-10 |
| 11 | channel 3 文件块（`FILE_BULK`） | 加通道 | 老端不连 | 二期 |
| 12 | `KeyText`（IME/中文）/ `Displays`（第 n 屏） | 加消息 | 依赖 P-0 | 35 号 §8 / UI-19 |

**顺序理由**：承载层不先定，后面的通道/流设计全是空谈；而 P-0 必须在**任何新消息**之前，
否则第 3 步起就会让老端断连。

---

## 14. 传输实现方案（QUIC 主路 + TCP 兜底）

### 14.1 依赖（已确认在离线 registry 里，与 LDesk 同版本，环境验证过能编）

```toml
quinn      = { version = "0.11.12", default-features = false, features = ["runtime-tokio", "rustls-ring", "log"] }
rustls     = { version = "0.23.46", default-features = false, features = ["ring", "std", "tls12"] }
rustls-pki-types = "1.16"
rcgen      = { version = "0.13.2", default-features = false, features = ["pem", "ring"] }
tokio      = { version = "1.54.1", default-features = false, features = ["rt-multi-thread", "macros", "time", "sync", "net", "io-util"] }
ring       = "0.17.14"
```

### 14.2 运行时边界（**这是最大工程量点**）

现有被控端是 `std::thread` + 阻塞 IO 的 thread-per-connection（`agent.rs`）。QUIC 是 async 的。方案：

```
┌── tokio runtime（全局一个，2 worker 线程）──────────────┐
│  quinn Endpoint（UDP 21118）                            │
│  每条 QUIC 连接 → 每流一个 async task：                  │
│    async 读循环：读帧 → 解析 → std::sync::mpsc::Sender   │
│    async 写循环：Receiver<Vec<u8>> → write_all           │
└───────────────────────┬─────────────────────────────────┘
                        │ channel（std::sync::mpsc）
┌───────────────────────▼─────────────────────────────────┐
│ 业务层（保持现状的阻塞代码，不改成 async）                │
│  agent.rs 的 handle_request(...) —— 一个流一个线程       │
└─────────────────────────────────────────────────────────┘
```

- **业务逻辑一行不改**：`Request`/`Response` 的 match 分支原样复用，只是"从哪读、往哪写"被换掉。
- 抽象一个 trait，两条承载各实现一次：

```rust
pub trait ChannelIo {
    fn recv(&mut self) -> io::Result<Option<Vec<u8>>>;   // None = 流/连接结束
    fn send(&mut self, payload: &[u8]) -> io::Result<()>;
}
```

- TCP 兜底**不需要 async**：`rustls::StreamOwned<ServerConnection, TcpStream>` 是同步 API，
  直接塞进现有的 `std::thread` per-connection 模型，改动最小。

### 14.3 分阶段落地（每阶段可独立验收）

| 阶段 | 内容 | 验收 | 估算 |
|---|---|---|---|
| **A** | TCP + TLS 1.3（同步 rustls）+ `OPSD2` 魔数 + channel 前缀 | 双机连通、抓包无明文、现有 173 测试全绿 | 2–3 天 |
| **B** | QUIC 单流：control 流跑通握手 + 一个 `Frame` 请求 | 本机 QUIC 连通，帧能显示 | 3–4 天 |
| **C** | 四流分发（control/input/frame/file）+ token 入学 | UPD 上四条流并行；封 UDP 自动降级 TCP | 3–4 天 |
| **D** | 证书生成/TOFU 接进 `known_hosts`、禁 0-RTT、兼容矩阵 T1–T5 | §12 的 T1–T5 全绿 | 2 天 |

### 14.4 风险与对策（按严重度）

| # | 风险 | 后果 | 对策 |
|---|---|---|---|
| R1 | tokio 与现有阻塞模型混用导致死锁（async 里等 mpsc 被阻塞线程占满） | 连接卡死 | 业务层线程池上限固定 = 流上限；`mpsc` 用有界 channel，满即关流 |
| R2 | rustls 需要 `CryptoProvider` 显式安装（0.23 起） | 启动 panic | 启动时 `rustls::crypto::ring::default_provider().install_default()` 一次 |
| R3 | 自签证书被系统策略/杀软拦 | 建连失败 | 纯自签 + 自实现 verifier，不走系统根；文档写明 |
| R4 | 现场封 UDP 但**不返回 ICMP**（静默丢） | 3s 超时后才降级 | 降级超时按 §4.4 固定 3s；HUD 显示"正在尝试 TCP" |
| R5 | QUIC 流控窗口太小 | 500 MB 文件变涓流 | §9 的 `receive_window` 参数 + 实测 100 MB 吞吐 |
| R6 | 现有 `--frame-probe/--put-probe` 等 CLI 全依赖明文 TCP | 全部失效 | 阶段 A 就把 CLI 迁到新传输，不留旧路径 |

### 14.5 与现有代码的改动面

| 文件 | 现状 | 改动 |
|---|---|---|
| `infra/wire.rs` | 269 行，长度前缀 + JSON + 裸帧 | 加 `TcpTransport`/`QuicTransport` 两个 impl + 三态读（P-0） |
| `infra/agent.rs` | 903 行，thread-per-connection + `TcpListener` | 监听拆成 UDP(QUIC)+TCP；每条流用 `ChannelIo` 读写，业务分支不动 |
| `infra/client.rs` | 638 行，`TcpStream` 直连 | 加"先 QUIC 后 TCP"的连接器 + TOFU 校验 |
| `apps/opsdesk-client/main.rs` | 584 行 | `--legacy-tcp`、`--cacert/--cert`（可选）、4 个 probe 迁传输 |
| **新增** | — | `infra/tls.rs`（证书生成/加载/指纹）、`infra/transport/{quic.rs,tcp.rs}` |

**总改动量估计 1,800–2,200 行**（新增约 1,200，改约 700），分 4 个阶段、每阶段独立可交付。

---

## 附录 A：v1 现状基线（迁移起点，逐条对得上代码）

| v1 消息 | 通道 | 文件:行 |
|---|---|---|
| `Hello{public_b64, actor_host}` | 0 | `wire.rs:18-23` |
| `Challenge{nonce}` | 0 | `wire.rs:27-29` |
| `Auth{sig_b64}` | 0 | `wire.rs:33-36` |
| `Welcome::{Ok{control}, UnknownKey, Rejected{reason}}` | 0 | `wire.rs:40-47` |
| `InputEvent::{MouseMove, MouseButton, Wheel, Key}` | 0/1 | `wire.rs:51-60` |
| `Request::{PutStart, PutChunk, PutEnd, List, Ping, Frame, Input, InputFire, SetClipboard, GetClipboard, SendCad, Screenshot, Delete, Rename}`（14） | 0 | `wire.rs:64-94` |
| `Response::{Ok, Denied, Error, Accepted, Verified, Listing, Pong, Clipboard, Saved}`（9） | 0 | `wire.rs:98-117` |
| 原始帧 `w\|h\|len\|jpeg`；`w=h=0` = 错误帧 | 0（现） | `wire.rs:139-175` |

## 附录 B：变更登记表（改协议先在这里加一行）

| 日期 | 类型 | 变更 | 值/名称 | 兼容性 | 负责人 |
|---|---|---|---|---|---|
| 2026-11-15 | caps | 定义能力位 0–10 | 见 §3.2 | — | — |
| 2026-11-15 | channel | 定义通道 0–3 | 见 §2.1 | 老端不连 2/3 | — |
| 2026-11-15 | error | 定义错误码 0–10、20–25 | 见 §8 | 只增不改 | — |
| 2026-11-15 | 字段 | `Hello` 加 `proto_version/channel/caps` | u32/u8/u64，缺省 1/0/0 | 双向兼容 | — |
| 2026-11-15 | 字段 | `Welcome::Ok` 加 `proto_version/caps/host_fp_short` | 同上 | 双向兼容 | — |
| 2026-11-15 | 字段 | `PutStart` 加 `dir/conflict`；`Entry` 加 `mtime_ms`；`Accepted` 加 `skipped/final_name/error` | 见 §6.4 | 兼容（缺省=旧行为） | — |
| 2026-11-15 | 消息 | 新增 `Ping/Pong/Bye/Mkdir/GetStart/GetChunk/GetEnd/Displays`、`InputEvent::KeyText` | 见 §6 | 依赖 P-0 容错 | — |
| 2026-11-15 | **承载** | **QUIC 首选 + TCP 兜底**；ALPN `opsdesk/2` / `opsdesk/2-tcp`；TCP 魔数 `OPSD2\n` | 见 §2.1/§3.1 | **破版本（承载层）**，v1 明文需 `--legacy-tcp` | — |
| 2026-11-15 | 安全 | TLS 1.3 自签证书 + 客户端 TOFU；**禁 0-RTT 与会话恢复** | 见 §3.4 | 破版本 | — |
| 2026-11-15 | 消息 | `Welcome::Ok` 加 `session_id/token/token_ttl_s`；新增 `ChannelHello/ChannelWelcome` | 见 §4.2 | 新增字段兼容；新消息依赖 P-0 | — |
| 2026-11-15 | caps | 新增 bit11 `QUIC` | 见 §3.2 | 新增位兼容 | — |

> **登记规则**：一行一个变更；`值/名称`必须写死（不许"待定"）；兼容性必须写"双向兼容 / 依赖 P-0 / 破版本"之一。

---

## 附录 C：第 63 轮评审勘误与提案（2026-11-15）

> 来源：[`40-protocol-review-v2.md`](40-protocol-review-v2.md) + `docs/lessons/`（73 条 `文件:行` 证据）。
> **C.1 勘误随本附录生效**：这些是自相矛盾 / 算术不可达 / 静默数据损坏，不需要设计决策，实现按勘误执行。
> **C.2 提案未生效**：需批准；批准后逐条登记进附录 B，编号沿用 `R-xx`，并标注生效版本。

### C.1 勘误（立即生效，14 条）

| ID | 位置 | 原文（摘要） | 勘误（实现按此执行） | 依据 |
|---|---|---|---|---|
| E-01 | §0.1 G4 + §6.4 | 「500 MB 不发 base64；带宽利用率 ≥92%」却把 `PutChunk.data: Vec<u8>` 放在 JSON 里 | 文件数据**只能**走 channel 3 二进制；ch0 的 `PutChunk` 单块 >4 KiB 视为 `ProtocolError`；G4 只对 ch3 计算 | `serde_json` 对 `Vec<u8>` 输出十进制数组（工程无 `serde_bytes`），64 KiB 块实测变 234–262 KB（混合/全 0xFF）；明细 I22/I23 |
| E-02 | §0.1 G3 | 「输入事件延迟 <50ms」 | 在 `InputEvent` 增加 `ts_us` 之前，G3 标为**未验收**；判据改为 `inject_ts - event_ts` | 无时间戳不可测；明细 I06 |
| E-03 | §2.2 注 vs §12 C6 | 未知 channel「必须 drain 到流结束」 vs 「握手即拒」 | 握手阶段未知 channel → `ChannelRejected{ProtocolError}`；已建立流上的未知帧按 `len` 跳过并计数，单流上限 1 MiB/30s | 帧长权威 + 跳过，不无限 drain；明细 G07 |
| E-04 | §2.4 vs §4.1 | 「每个通道首条消息必须是 Hello」 vs 「TCP 一次挑战即可，不需要 ChannelHello」 | QUIC：每流 `ChannelHello`；TCP：每连接**一次** `Hello`，后续只带 `[u8 ch]`；删除 §2.4 该句 | 文本矛盾；评审 P0-10 |
| E-05 | §3.2 | bit3/7/8/9/10 标「实现后置位 / 二期置位」 | v2 验收、G4、§5 心跳、§10 续传依赖的位（3/7/8/9/10）**v2 必须置位**；其余推迟项从 v2 验收删除 | 与 §5/§10/§13/G4 冲突；见评审 P0-05 |
| E-06 | §3.2 bit11 | `QUIC` 位「✅ 总是」 | 仅当本端 UDP 监听可用且未 `--no-quic` 时置位；TCP 连接上该位无意义，收端不得据此判断 | 逻辑矛盾 |
| E-07 | §6.4 vs §6.6 | `Accepted` 一处带 `serde(default)`、一处不带 | 统一为 `Accepted{#[serde(default)] resume_offset, skipped, final_name, error}` | 同一消息两套 schema；见评审 P2-01 |
| E-08 | §9 | 「`receive_window` 单流 ≥8 MiB、连接级 ≥32 MiB」 | 删连接级数值（quinn 默认已是 `VarInt::MAX`）；改为 `stream_receive_window ≥ 8 MiB` | quinn-proto `src/config/transport.rs:366-368`；明细 T11 |
| E-09 | §3.4 vs §14.1 | 「TLS 1.3」 vs rustls features 含 `tls12` | 明确 `protocol_versions = [TLS13]`，禁止协商 1.2；或删除 `tls12` feature | 配置与条款不一致 |
| E-10 | §3.4 vs §13 序1 | 「v2 不再接受明文」 vs `--legacy-tcp` 过渡 | 明文仅允许回环或显式 `--i-understand-plaintext`；该连接 `caps` 清空所有写位；审计 `legacy_plaintext=true` | fail-closed；明细 G19、评审 P0-11 |
| E-11 | §4.1 | token「可被同一连接内多次使用，用完即弃」 | 写死：token 每个 `(session, channel)` **一次性**；同一流重试可复用至 TTL；跨 channel 必须新 token | 文本矛盾 |
| E-12 | §6.1 | `Frame` 在 ch0 请求、答复在 ch2，无关联 id | ch2 帧头必须带 `frame_id` 与 `request_id`；实现前 `Frame` 只允许在途 1 个 | 跨流无法关联；明细 M04、评审 P0-02 |
| E-13 | §3.2 vs §5 | `REQUIRED=0`「缺位不发」 vs 「`Ping` 必须已开始」 | `HEARTBEAT` 未置位时禁用判死逻辑，状态机相应放宽；§5 删除「Ping 必须已开始」 | 矛盾 |
| E-14 | §6.3 | `SetClipboard`「≤1 MiB，超出截断」 | 改为拒绝并回 `Error{code=27 ClipboardTooLarge}`；禁止静默截断 | 静默数据损坏；明细 I17 |

### C.2 提案（未生效，21 条）

| ID | 位置 | 现状 | 建议 | 依据 | 状态 |
|---|---|---|---|---|---|
| R-01 | §2.2/§6.1 | 客户端 250ms 拉一帧全屏 JPEG | 服务端推帧；ch2 帧头 `[fmt=2][codec][flags][frame_id][pts_us][capture_ms][encode_ms][rect_count][rects][len][bytes]`；`FrameRequest{monitor,rect,max_fps,max_bw_kbps,since_frame_id}` | M01–M04 | 待批准 |
| R-02 | §6.5 | 只有 `Ping{seq}` | `FrameAck{frame_id,recv_ts_us,decode_done_ts_us,queue_depth}`；`RequestKeyframe{reason}`；`VideoConfig{fps,bitrate,scale}` | M08–M11 | 待批准 |
| R-03 | §3.2/§6.1 | JPEG q70 写死 | `CodecCaps{codec,profile,chroma,max_w,max_h,max_fps,hw}` + `VideoReady`；H.264 硬编优先；回落链 `h264→vp9→mjpeg` | M05–M07/M13 | 待批准 |
| R-04 | §2.2 | 无脏区、无光标 | ch2 带 `rect_count`；新增 channel 4 `cursor`：`CursorShape` + `CursorPos`；帧头 `CURSOR_EXCLUDED` | M15–M19 | 待批准 |
| R-05 | §2.2/§6.2 | 输入走可靠流、只有 vk | 改 QUIC DATAGRAM；`InputBatch{seq,ts_us,monitor,events}`；`scan`(HID)/`mods`/`MouseMoveRel`/`KeyText.dead` | T05/T06、I01–I11 | 待批准 |
| R-06 | §6.2/§8 | `Input → Ok/Denied` | `InputStatus{seq,code}`；错误码 `26 InjectFailed` | I07/I08 | 待批准 |
| R-07 | §6.3 | 仅 UTF-8 text、截断 | `ClipItem{format,data}` + `seq/owner`；`CLIPBOARD_TEXT/RICH/FILES` 三位；文件剪贴板二期 | I14–I19 | 待批准 |
| R-08 | §6.4/§9/§10 | 文件块在 ch0、整文件 sha、无分页 | ch3 必置位；`Ack{received_upto}` 窗口 8；块级 digest（1 MiB/块）；`List{offset,limit}`；`ResumeHint` | I20–I25 | 待批准 |
| R-09 | §1/§4 | 断开即结束、token 60s | `ResumeTicket{session_id,nonce,exp_ms}` TTL 300s；`session_id`(host) 与 `conn_id` 解耦 | T16/T17、G15–G17 | 待批准 |
| R-10 | §3.1/§3.4/§4.2 | 双版本源、签名只签 nonce | `effective_ver=min(alpn,hello)` 且 `Welcome` 回写；`sig = ed25519(nonce‖session_id‖host_fp_short‖caps)`；token 绑定五元组 | T01–T04、G01–G03/G18 | 待批准 |
| R-11 | §3.2 | u64 位图、REQUIRED=0 | `caps_ext: Vec<Cap{id,ver,body}>`；每位 `since_ver`；`must_understand` 标记；`caps_ns` | G04–G07、T21 | 待批准 |
| R-12 | §8 | 一张平表、自由文本 reason | `ErrorClass{Retryable,NeedsUser,Fatal}` + `retry` + `need` + `help_url`；`reason` 仅 debug | G11–G14 | 待批准 |
| R-13 | §5/§11 | 「连续 8 条才断」 | 帧长权威：能定位就跳过并计数；只有长度/解析失败才断；`unknown_ratio>1%` 只告警 | G07–G09 | 待批准 |
| R-14 | §4.4/§5 | 未鉴权无配额 | `max_unauth_conns=64`、每 IP 8、`max_unauth_frame=128 KiB`、`login_grace=30s`；超限 `Busy` | T19/T20、G10 | 待批准 |
| R-15 | §6.5 | `Ping{seq}`/`Pong{seq}` | `Ping{seq,send_ts_ms}`/`Pong{seq,echo_ts_ms,rtt_ms,target_bitrate}`；`Stats{...}` 1s；`caps::STATS=14` | T22、G21 | 待批准 |
| R-16 | §2.1/§4.2 | 只有 direct 承载 | `Hello.carrier{0=direct,1=relay,2=lan}`、`relay_id`、`Welcome::Ok.endpoint_v6`、`caps::CARRIER=13`（只留位不实现） | G20 | 待批准 |
| R-17 | §6.1/§6.2 | `Displays{id,x,y,w,h,primary}`；坐标归一化 | `DisplayInfo` 加 `scale/orig_w/orig_h/online/cursor_embedded`；`FrameRequest.rect`；`InputEvent.monitor`，坐标改物理像素 | M22、I10–I13 | 待批准 |
| R-18 | §2.2 | 四通道无音频 | channel 5 `audio`：`AudioFmt{codec=0(opus),rate=48000,ch=2,frame_ms=10}` + 裸包；`caps::AUDIO=45` | M20 | 待批准 |
| R-19 | §2.1/§9 | TCP 兜底无降级契约 | TCP 模式：帧 ≤256 KiB、`frame_q=1`、fps/分辨率上限、文件并发 1、input 短写即 flush | T09、M17 | 待批准 |
| R-20 | §0.2/§2.3 | 「不做协议层压缩」作为全局禁令 | 只对 ch3 文件块（`payload ≥4 KiB && ratio <0.9`）、剪贴板、光标形状启用 zstd；视频永不走协议层压缩 | M23 | 待批准 |
| R-21 | §9/§14 | QUIC 参数不全且写反 | `stream_receive_window=8 MiB`、`initial_mtu=1200`、`keep_alive=15s`、`SO_RCVBUF=4 MiB`；BBR 显式启用 + 「30s p95>2×baseRTT 切 Cubic」；补 `max_concurrent_uni_streams`、`ack_frequency` | T10–T15 | 待批准 |

> 批准流程：`C.2` 一行 → 附录 B 一行（类型/值/兼容性/负责人）→ 改代码 → 兼容测试。未批准的提案**不得**在代码里先行实现（沿用 §11.5 第 3 条）。

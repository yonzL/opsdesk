# 协议对照：opsdesk vs LDesk（第 62 轮）

> 问题：我们的协议相对 LDesk 变了多少？LDesk 第一步就是设计协议，我们现在追它的协议值不值？
> 方法：只读对比 `D:\dev_ai\opsdesk\crates\opsdesk-ui\src\infra\wire.rs`（269 行）与
> `D:\dev_ai\LDesk\crates\ldesk-proto\src\lib.rs`（792 行）+ `ldesk-transport`。
> 每条带 `文件:行`。

---

## 0. 四条结论

1. **线格式 100% 换掉了**：LDesk = protobuf(prost) + QUIC/TLS 三流；opsdesk = JSON + 明文 TCP 双连接。
   两者**没有一个字节**兼容，但这不是浪费——`docs/27` 当时就写了"搬思路不搬实现"。
2. **消息模型约 2/3 同构**：控制/视频/文件三平面、挑战应答、`.part` 续传、冲突三档、单屏/所有屏，
   我们都有对应物；**缺 6 类消息**（版本号、caps、Ping/Pong、Bye/Reject 枚举、FileAccept、mtime）。
3. **LDesk 的协议不能当"已验证基线"用**：它的 `ControlMsg` oneof 只声明了 tags 1–12 却定义了 20 个变体
   （`proto/lib.rs:196` vs `:204-254`，prost derive 会拒编），`FileTask.op = PULL` 只有注释没有实现
   （`:575`），`caps` 只校验 1 位（`transport/lib.rs:519-528`）。**字段形状值得抄，实现不值得参考。**
4. **读完它的协议规格（`docs/06`，261 行）后结论更明确**：规格里最值钱的是**演进规则 / 状态机 / 背压表**这三节
   （与 protobuf、QUIC 无关），而消息表本身已经和它的代码互相漂移（见 §8）。我们照抄这三节即可，
   **并且必须先修一条自己的硬伤**：JSON 枚举遇到未知变体会让老端直接断连（§8.4）。

---

## 1. 逐层对照

| 维度 | LDesk | opsdesk | 变了吗 |
|---|---|---|---|
| 编解码 | protobuf（prost derive，`proto/lib.rs:195-254`） | JSON（serde）+ `u32 BE` 长度前缀（`wire.rs:120-132`） | **全换** |
| 帧上限 | 16 MiB，先判长度再分配（`proto/lib.rs:46,86`） | 32 MiB（`wire.rs:14`） | 数值改 |
| 传输 | QUIC（quinn+BBR）+ TCP `LDSK1` 兜底（`proto/lib.rs:12,43`） | 裸 TCP，一连接一用途 | **全换** |
| 连接/通道 | 1 条 QUIC 连接内 4 个逻辑通道：control/video/clipboard/file（`proto/lib.rs:53-56`） | **2 条 TCP 连接**：取帧连接 + 输入连接（`session/mod.rs:366-379`） | 换了手段，目的相同（隔离串帧） |
| 加密 | TLS 1.3 双向自签 ed25519 + SPKI 白名单 + 客户端 TOFU（`transport/lib.rs:184-208`） | 明文；应用层 ed25519 挑战应答（`wire.rs:18-47`） | **我们缺加密** |
| 身份 | 证书 + 指纹（DER 走位取 SPKI） | 公钥文件 + OpenSSH 风格指纹（`keys.rs:95-142`） | 等价 |
| 权限 | role/caps/policy **只有声明**（`transport/lib.rs:570,554-558`） | 服务端逐请求强制，监视密钥写操作 `Denied`（`agent.rs:161-195`） | **我们更强** |
| 版本协商 | `PROTO_VERSION=1` + ALPN 列表取第一个共同项（`proto/lib.rs:9,17`） | **无版本号** | 我们缺 |
| 能力协商 | `caps` 位：FORCE_IDR/CLIPBOARD_SEQ/FILE_RESUME/MULTI_MONITOR/VIDEO_ENVELOPE，`REQUIRED=VIDEO_ENVELOPE`（`proto/lib.rs:24-35`） | **无** | 我们缺 |
| 视频 | H.264 字节走 protobuf `VideoMsg.VideoFrame`，SPS/PPS 前置关键帧 | 裸帧通道 `u32 w \| u32 h \| u32 len \| JPEG`（`wire.rs:139-164`） | **全换** |
| 心跳 | 1s Ping、10s 判死、`Ping{seq,ts_ms}`（`proto/lib.rs:432`） | 无 | 我们缺 |
| 文件 | `FileOffer{id,name,size,sha256,resume_from,conflict}` → `FileAccept{resume_offset,error,skipped,final_name}` → `FileChunk` → `FileAck{received_upto}` → `FileDone{ok,code}`（`proto/lib.rs:668-626`） | `PutStart{name,size}` → `Accepted{received}` → `PutChunk{offset,data}` → `Ok` → `PutEnd{sha256}` → `Verified{sha256_match}`（`wire.rs:64-117`） | **形状几乎等价** |
| 列目录 | `FileItem{rel_path,size,is_dir,mtime_ms}` + 分页（`proto/lib.rs:560-569`） | `Listing(Vec<(String,bool,u64)>)`，**无 mtime**（`wire.rs:110`） | 我们少一列 |
| 下载方向 | `FileTask.op`: 0=PUSH / 1=PULL（`proto/lib.rs:575`）——**只有定义，无实现** | **无** | 两边都没有 |
| 拒绝语义 | `RejectReason` 11 个枚举 + `human()` 中文一句话（`proto/lib.rs:147-180`） | `Welcome::{Ok,UnknownKey,Rejected{reason}}` 3 个 | 我们粗 |
| 输入 | `KeyEvent{vk,scancode,pressed,unicode,modifiers}` / `PointerEvent{x,y,button,action,wheel_delta}`（`proto/lib.rs:388-413`） | `InputEvent::{MouseMove,MouseButton,Wheel,Key{vk,down}}`（`wire.rs:51-60`） | 等价，我们少 scancode/unicode |
| 高频输入 | 每事件一条 protobuf，无 fire-and-forget | **`InputFire` 只发不等**（`wire.rs:78-81`） | 我们更强 |
| 错误帧 | protobuf 正常消息 + `FileDone.error` | 独立错误帧约定 `w=h=0` + UTF-8 文本（`wire.rs:160-164`） | 我们更简单 |
| 代码量 | proto 711 行 + transport 2689 行（含 QUIC/TLS/续传/限速） | wire 247 行 + 少量帧工具 | 我们 1/10 |

---

## 2. 消息级映射

| LDesk 消息 | opsdesk 对应 | 状态 |
|---|---|---|
| `Hello{proto_version,client_id,codecs,max_fps,platform,caps}` | `Hello` + `Challenge` + `Auth`（`wire.rs:18-38`） | 拆分方式不同；**没有 version/caps/codecs** |
| `HelloAck{host_fingerprint,displays,policy,caps,alpn}` | `Welcome::Ok{control}`（`wire.rs:40-47`） | 我们只回"是不是控制" |
| `SessionRequest{role,display_id,fps,bitrate,codec}` | 会话窗意图（控制/监视）+ `Frame{monitor}` | 我们按请求带参数，不建会话对象 |
| `AuthOk{session_id,display,codec,fps,bitrate,keyframe_interval}` | `Welcome::Ok` | 我们无会话级参数协商 |
| `AuthReject{reason,detail}` | `Welcome::{UnknownKey,Rejected}` | 我们 3 个原因 vs 11 个 |
| `KeyEvent` / `PointerEvent` | `Request::Input{ev}` / `InputFire{ev}` | ✅ 等价 |
| `QualitySet{fps,bitrate,codec}` | 无（画质写死 q70） | ❌ 缺 |
| `ForceIdr{after_seq}` | 无（JPEG 无 IDR 概念） | 不需要（除非换 H.264） |
| `Ping{seq,ts_ms}` / `Pong` | 无；RTT 用一次 `Ping` 请求测（`Request::Ping`） | ⚠ 只在连接时测一次 |
| `Bye{reason,detail}` | 无（直接断 socket） | ❌ 缺 |
| `Stats{backend,fps,mbps}` | 无（HUD 本地猜） | ❌ 缺（36 号 P-8 已降为可选） |
| `VideoMsg{config,frame,eos}` | 裸帧通道 + 错误帧 | 换了封装 |
| `ClipText` / `ClipAck` | `SetClipboard` / `GetClipboard` → `Clipboard{text}` | ✅ 等价（LDesk 侧**没实现**，我们有） |
| `FileOffer{...,resume_from,conflict}` | `PutStart{name,size}` + `PutChunk{offset}` | 我们缺 sha256/conflict 字段（要补，P-2/P-9） |
| `FileAccept{resume_offset,error,skipped,final_name}` | `Response::Accepted{received}` | 我们缺 skipped/final_name/error |
| `FileChunk{task_id,rel_path,offset,data}` | `PutChunk{offset,data}` | ✅（我们靠连接绑定文件，无 task_id） |
| `FileAck{received_upto}` | 隐含在 `Response::Ok` | 我们更粗 |
| `FileDone{ok,size,error,code}` | `Verified{sha256_match}` | 我们只有 sha 结论 |
| `FileList{dir,offset,limit}` / `FileListResp` | `List{dir}` → `Listing` | 我们无分页 |
| `FileItem{rel_path,size,is_dir,mtime_ms}` | `(String,bool,u64)` | 我们少 mtime（P-11） |
| `FileTask{op=PULL,...}` | 无 | **两边都只有定义/都没有** |
| （无） | `Screenshot` / `SendCad` / `Delete` / `Rename` | 我们多 4 个运维动作，LDesk 没有 |

---

## 3. 差距清单：我们缺什么（按影响排序）

| # | 缺 | 影响 | 36 号里的编号 |
|---|---|---|---|
| 1 | **下载方向**（`Get`/`FileTask.op=PULL`） | 两栏传输的「← 下载」做不出来 | P-10 |
| 2 | **加密** | 明文可被嗅探/篡改（运维网也要防） | 无（二期） |
| 3 | **Ping/Pong 心跳** | 拔网线 10 秒内发现不了，会话窗不会自动重连 | P-7 |
| 4 | **版本号 + caps** | 客户端/被控端版本错配时行为不可预期；能力探测靠"试" | 新增建议 |
| 5 | **`.meta(size+sha)` / `FileAccept.resume_offset` 语义** | 同名不同文件会续出坏文件 | P-9 |
| 6 | **`List` 带 mtime / 分页** | 传输窗表头「修改时间」列做不出；大目录一次全回 | P-11 |
| 7 | **`RejectReason` 枚举 + `human()`** | 拒绝原因只能靠自由文本，UI 无法分类提示 | 新增建议 |
| 8 | **`Bye`** | 主动断开无理由，被控端日志只能看到 RST | 新增建议 |

我们比 LDesk 多的：**服务端强制角色**、**`InputFire` 只发不等**、**错误帧**、**照片级 `Screenshot`/`SAS`/`Delete`/`Rename` 四个运维动作**、
**`GetClipboard`（LDesk 声明了但没实现）**、**每连接一线程**（LDesk 串行 accept 曾导致第二连接连不上）。

---

## 4. 照 LDesk 协议重写要付多少

| 项 | 量 |
|---|---|
| 依赖 | `prost` + `prost-derive` + `quinn` + `rustls` + `ring`/`ed25519-dalek`（已有）≈ 新增 4 个 crate |
| 代码改写 | `wire.rs` 247 → 约 700（照 LDesk proto 规模）；`agent.rs` 903、`client.rs` 638 全部重写；4 个 `--*-probe` 重写 ≈ **2,500–3,000 行** |
| 测试 | 现有 173 个测试里约 40 个直接针对 JSON 帧/请求语义（`wire.rs` 7、`client.rs` 11、`agent.rs` 12、`push/transfer` 部分），要重写 |
| 收益 | 加密、H.264、多流、上限更严；**但** H.264 与 QUIC 与本次 UI 规范**没有一条判据相关** |
| 风险 | 明文→TLS 的调试成本高（LDesk 自己踩了"会话恢复绕过证书校验"48/50 次的坑） |

**结论：不迁 protobuf；承载层改为 QUIC 首选（2026-11-15 决策）。**
消息层保持 JSON——`docs/33` 的理由仍然成立（运维工具抓包可读），且 LDesk 的 proto 当前**编译不过**、
`transport` 里 0 测试，迁过去等于继承一个没人验过的基线。
但**承载层采纳你的决定**：TLS 1.3 + QUIC 主路 + TCP 兜底，依赖版本与 LDesk 完全一致
（离线 registry 已验证：quinn 0.11.12 / rustls 0.23.46 / rcgen 0.13.2 / ring 0.17.14 / tokio 1.54.1）。
落地细节、运行时边界、四阶段拆分与风险对策见 [`39-protocol-spec-v2.md`](39-protocol-spec-v2.md) §14。

---

## 5. 借"设计"不借"实现"：建议的协议 v2（仍是 JSON）

在一期/二期范围内，只补 6 件事，全部保持 JSON + TCP：

```text
1) 版本与能力
   Hello { proto_version: 1, caps: u64 }        // 客户端
   Welcome::Ok { control, proto_version, caps } // 服务端
   caps 位（照 LDesk 的语义，只声明用得上的）：
     VIEW=1<<0  INPUT=1<<1  FILE_PUT=1<<2  FILE_GET=1<<3
     CLIPBOARD=1<<4  SCREENSHOT=1<<5  SAS=1<<6  HEARTBEAT=1<<7
   REQUIRED = 0（一期不强制），但两端都收到 caps 后可据此隐藏按钮
2) 心跳
   Request::Ping / Response::Pong（1s 一次，10s 判死）
3) 文件（照 LDesk 的字段形状）
   PutStart { name, size, sha256, dir, conflict }   // conflict: 0覆盖/1跳过/2改名
   Accepted { resume_offset, skipped, final_name, error }
   PutEnd   { sha256 } -> Verified { ok, size, error_code }
4) 下载（新，LDesk 只有定义没有实现）
   GetStart { dir, name } -> GetInfo { size, sha256, mtime_ms }
   GetChunk { offset, len } -> Chunk { data }
5) 列目录补字段
   Listing(Vec<Entry{ name, is_dir, size, mtime_ms }>)
6) 主动断开 + 原因枚举
   Request::Bye { reason } / RejectReason 照抄 11 项（含中文 human()）
```

**改动量**：`wire.rs` 247 → 约 330 行，`agent.rs` 加 6 个分支（约 150 行），`client.rs` 加 4 个方法（约 80 行），
`state/*` 不用动。**173 个测试里只需新增约 12 个，不改老的**（因为是在 JSON 枚举上加变体，旧帧仍能解）。

---

## 6. 和 36 号规范的对应关系

| 36 号协议项 | 本文明细 | LDesk 有可参考字段吗 |
|---|---|---|
| P-1 `--bind 0.0.0.0` | 不是协议，是监听地址 | — |
| P-2 `PutStart.dir` | §5 第 3 条 | ✅ `FileTask.dest_dir`（`proto/lib.rs:579`） |
| P-3 `ResolvePath` | 我们没有；LDesk 也没有（它让客户端选相对路径） | ❌ 两边都要新加 |
| P-4 `List` 全盘 | §5 第 5 条 | ✅ `FileItem.rel_path` |
| P-5 `Mkdir` | 两边都没有 | ❌ 新加 |
| P-6 `Frame.monitor` 语义 | 已有 `Frame{monitor}`，只需 UI 放开 n>1 | 参考 `SessionRequest.display_id` |
| P-7 Ping | §5 第 2 条 | ✅ `Ping{seq,ts_ms}` |
| P-8 Stats | 已降为可选 | ✅ `Stats{backend,fps,mbps}` |
| P-9 `.meta` | §5 第 3 条 | ✅ `FileOffer.resume_from` + `FileAccept.resume_offset` |
| P-10 下载 | §5 第 4 条 | ⚠ 只有 `FileTask.op=PULL` 定义 |
| P-11 mtime | §5 第 5 条 | ✅ `FileItem.mtime_ms` |

---

## 7. 一句话回答你的问题

**变的是"怎么运"，没变的是"运什么"。** 三层封装（protobuf→JSON、QUIC→TCP、H.264→JPEG）全换了，
但业务消息模型有 2/3 能一一对上；真正的差距不在"我们不用 protobuf"，而在**四件 LDesk 设计到了我们没做**的事：
`caps` 能力协商、`Ping` 心跳、`FileAccept` 的续传应答、`FileItem.mtime`。
这四件补上（约 250 行、不动老测试），我们的协议在**工程完备度**上就超过 LDesk 的纸面设计了。

---

## 8. 再对一次"设计文档"（`docs/06-protocol-spec-v1.md`，261 行）

> 上面 §1–§7 对的是**代码**。读完 LDesk 的协议规格后补这一节：规格里有一部分是"设计意图"，
> 代码没实现；也有一部分规格已经落后于它自己的代码。**规格里最值钱的不是消息表，是 §5/§6/§8 三节。**

### 8.1 规格写了、代码没做

| 规格内容 | 规格位置 | 代码状态 |
|---|---|---|
| `DisplaySelect{display_id}`（切屏，Host 回 `AuthOk` 更新参数） | §4.1 | **不存在**（oneof 20 个变体里没有） |
| `ClipFiles`（文件剪贴板）+ `seq` 去重 | §4.3 | 只有 `ClipText/ClipAck`；`seq` 在 `ClipText` 里但没有去重逻辑 |
| `FileTaskDone{ok_count,fail_count}` / `FileAbort{reason}` | §4.4 | **不存在**（只有单文件级 `FileDone`） |
| `QualitySet.preset{FLUENT,BALANCED,SHARP}` | §4.1 | 结构里没有 `preset` 字段 |
| **会话状态机 5 态 + 每态超时**（NEW/HANDSHAKING/AUTHENTICATING/READY/STREAMING/CLOSING） | §5 | **代码里没有任何状态机**，auth 后就是 free-form |
| **背压表**（control 无界/video 2 帧丢最旧/clipboard 4 条/file 8 块真背压） | §6 | 只有视频侧"队列深度 2、满了丢" |
| **演进规则四条路**（加字段/加消息/加通道/升版本）+ 未知消息"忽略 + 计数，8 条才断" | §8.1–8.3 | `caps` 位有，但**没有未知消息容错** |
| **兼容矩阵测试**（新客户端 × 老服务端） | §8.6 | 自认没做 |

### 8.2 代码做了、规格没写（规格落后于代码）

| 代码事实 | 证据 | 规格里的说法 |
|---|---|---|
| `FileOffer{resume_from}` + `FileAccept{resume_offset,skipped,final_name}` 已经实现了续传握手 | `proto/lib.rs:668-703` | §8.6 还写着"文件通道没有 resume 握手，M2 再设计" |
| `FileTask.conflict` + `FileOffer.conflict` 两处都有冲突策略 | `proto/lib.rs:584,686` | §4.4 只有 `options ConflictPolicy` 一个 |
| `Hello/HelloAck` 都带 `caps u64` | `proto/lib.rs:323,342` | §4.1 的消息表里**漏了 caps 字段**（只在 §1 文字里提） |

→ 结论：**规格和代码漂移了**，谁也不能单独当基线。这也是我们不应该"照着 LDesk 重写协议"的第二个理由。

### 8.3 规格里最该抄进我们 v2 的三节（与 protobuf/QUIC 无关）

| 抄什么 | 为什么对我们有用 | 落到我们哪 |
|---|---|---|
| **§5 会话状态机 + 每态超时** | 我们现在是"握手完就随便发"，没有"等首帧 5s""心跳 10s"这类边界；断线检测无从下手 | `agent.rs` 加 `SessionState` + `client.rs` 加握手超时；对应 36 号 P-7 / UI-24 |
| **§6 背压表** | 我们是同步请求-响应，天然有背压，但**取帧连接没有"满了丢最旧"**（现在 250ms 同步取，慢了就累积） | 画面管线（35 号 G3） |
| **§8 演进规则** | 我们要加 P-2…P-11 一共 11 条变更，没有规则就会互相踩 tag/字段 | `wire.rs` 头部写规则；见 §8.4 的致命项 |

### 8.4 ⚠ 我们的 JSON 枚举**天生不兼容"加消息"**（这条最要紧）

LDesk 的 protobuf oneof 收到不认识的 tag → `body=None` → 忽略并计数（规格 §8.2）。
我们的 `read_frame` 是 `serde_json::from_slice::<T>()`（`wire.rs:178-192`），**未知变体直接反序列化失败**
→ 变成 `io::Error` → 连接直接断。也就是说：

> **今天只要给 `Request` 加一条 P-2/P-10 之外的新消息，旧版本客户端就会在收到它时断连。**

这跟"版本号/caps"是两件事：caps 只解决"要不要发"，解决不了"老端收到了怎么办"。最小修法（三行）：

```rust
#[derive(Deserialize)]
#[serde(tag = "type")]
pub enum Request {
    /* … 现有变体改写成 internally tagged 或保持 externally tagged …… */
    #[serde(other)]
    Unknown,                     // 老端收到新消息 → 落到这里 → 记日志、回 Error、不断连
}
```

或者更省事：`read_frame` 里对 `Response`/`Request` 的解析失败**不立刻断连**，先读掉这一帧、记一条
`unknown_message`、连续 8 条才断（正是规格 §8.3 的策略）。**这条必须在 P-2…P-11 之前做。**

### 8.5 修正后的 v2 清单（在 §5 基础上 +3 条）

> 这三条已经并进 [`39-protocol-spec-v2.md`](39-protocol-spec-v2.md)（协议规格 v2，唯一权威），
> 本文以后只作对照依据，不再作为实施依据。

1. **未知消息容错**（§8.4）——先做，否则后面每条变更都会断老端；
2. **会话状态机**（抄 §5 的 5 态与超时）；
3. **兼容矩阵测试**：留一组"旧版帧样本"（JSON 原文）做 fixture，断言新版能解析/忽略（LDesk 自认缺这条，我们别重复）。

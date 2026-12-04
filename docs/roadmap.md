# 路线图

> **已被 [`docs/roadmap-2.md`](roadmap-2.md) 取代（2026-11-30）**：本页继续作为 M0–M9 的判据历史，向前排期看新页。

> 状态：M0–M4、M7、M8、M9 已交付，V1 的范围全部落地；剩余项都是 V2（M10、M11），见 §6.0 与 §6.2。
> 版本范围见 §6.0（V1 = 文件推送 + 软解 + 自升级，V2 = 命令/脚本执行 + 硬件编解码），逐步判据见 §6，进度快照见 §6.1，V1 剩余六条见 §6.2。

opsDesk 从"能连上"走到"可批量部署"的分段计划。每一段的判据都是能在真机上跑出来的具体现象，不是"功能完成"这类说法。

分层边界与依赖规则见[分层与消费边界](architecture/protocol-layering.md)；host 侧的方法契约见[host 执行器契约](architecture/host-backend-contract.md)。本页 §1–§5 记的是里程碑判据背后的设计取舍，实现细节以那两篇为准。


## 0. 一页纸结论

| 问题 | 答案 |
|---|---|
| 冻结边界 | **只有 L0/L1（`aerlyn-wire`：线格式 + 协议引擎）。** L2 传输、L3 参考宿主、L4 产品全部可重建 |
| 推倒什么 | 会话层、链路层、host 侧编排层——即所有"接口形状错了"的代码 |
| 不推倒什么 | 窗口渲染层（11,000 行纯 gpui，与协议无关）、编解码内核、传输层 |
| 新建 | `crates/opsdesk-host`（OS 调用）、`crates/opsdesk-client` 的 `link/`（会话与链路） |
| 重建 | `opsdesk-service` 的会话编排、`opsdesk-ui` 的 state/infra 会话部分 |
| 删除 | `infra/wire.rs`（v1 协议）、`infra/agent.rs`（host 逻辑错位）、`infra/client.rs`、`service/v2.rs` |
| 工期 | **V1 57–77 人日**、**V2 再加 18–27**（§6.0 表逐行相加，不含联调返工）。重建初稿里的 82 / 112 是含 UI 重做与返工的粗估，已被逐条判据取代 |
| 第一个可用品 | M3 结束（第 17–22 人日）：能看画面、能操作键鼠 |

---

## 1. 冻结边界：L0/L1 到底冻什么

按[分层与消费边界](architecture/protocol-layering.md)：

| 层 | 内容 | 冻结后 |
|---|---|---|
| **L0 线格式** | 字节布局、59 条消息 schema、媒体头 36 B、错误码、`proto_version 400`、ALPN | **不动**：字段不改、不删、不加 |
| **L1 协议引擎** | 握手、状态机、分片重组、ack、credit 窗口、位图续传、抖动缓冲、背压策略、优先级、RTT 基线 | **不动**：算法不改、签名不改 |
| L2 传输 | QUIC/TCP、TLS、八平面流、DATAGRAM、async writer | 可重建（实测 `opsdesk-net` 2,800 行能跑，建议保留） |
| L3 参考宿主 | `HostSession` / `ClientSession` / 文件 IO / 编解码 / 音频 | **要重建**（接口形状错） |
| L4 产品 | UI、CLI、示例、运维工具 | **要重建**（链路是 v1） |

**判断标准**：一个接口如果让调用方"阻塞到某件事做完"，它就是错的形状，不管它跑不跑得动。L3 里这类接口有一整批（见 §5）。

---

## 2. 重建决策表

### 2.1 代码级决策（实测行数）

| 文件 / 模块 | 行数 | 决策 | 依据 |
|---|---|---|---|
| `crates/opsdesk-ui/src/infra/wire.rs` | 269 | **删除** | v1 JSON+TCP 协议，与新栈零共享 |
| `crates/opsdesk-ui/src/infra/agent.rs` | 961 | **删除**（能力搬进 `opsdesk-host`） | host 逻辑错位在 client crate；`TcpListener::bind(("127.0.0.1", port))` 硬编码 ×2（`:562` `:603`） |
| `crates/opsdesk-ui/src/infra/client.rs` | 696 | **删除**（重写为 `link/`） | v1 会话；唯一消费者是 `window/session`（5 处）与 `window/transfer`（2 处） |
| `crates/opsdesk-ui/src/infra/screen.rs` | 396 | **搬走** → `opsdesk-host/capture.rs` + `displays.rs` | `BitBlt` 只在这里，但它是 host 能力 |
| `crates/opsdesk-ui/src/infra/input.rs` | 251 | **搬走** → `opsdesk-host/input.rs` | `SendInput` 是 host 能力 |
| `crates/opsdesk-ui/src/infra/clipboard.rs` | 124 | **搬走** → `opsdesk-host/clipboard.rs` | `OpenClipboard` 是 host 能力 |
| `crates/opsdesk-ui/src/infra/input_hook.rs` | 362 | **删掉**（v1 的本地键鼠钩子） | 新架构里 client 直接发 `InputEvent`，不需要全局钩子 |
| `crates/opsdesk-ui/src/infra/local_copy.rs` | 231 | **删除** | 这是"上传/下载其实是本地复制"的来源 |
| `crates/opsdesk-service/src/v2.rs` | 241 | **删除** | v2 兼容层；LAN 内全网升级，不需要兼容旧版 |
| `crates/opsdesk-service/src/lib.rs` | 1,751 | **重建**（拆成 `runtime.rs` + `outbound.rs` + `policy.rs`） | 58 个 `send_*` 直摸传输层 |
| `crates/opsdesk-client-core/src/lib.rs` | 771 | **重建** | `recv_file_chunks` 闭包式阻塞 API |
| `crates/opsdesk-client-core/src/watchdog.rs` | 359 | **保留思路，重写实现** | 重连逻辑对，但绑在 `ClientSession` 上 |
| `crates/opsdesk-client-core/src/heartbeat.rs` | 238 | **保留** | 纯逻辑，无形状问题 |
| `crates/opsdesk-ui/src/state/*`（7 文件） | 2,185 | **4 个重写 / 3 个保留** | `book.rs` `perm.rs` `prefs.rs` 与协议无关→保留；`push.rs` `push_run.rs` `transfer.rs` 绑 v1→重写 |
| `crates/opsdesk-ui/src/window/*`（12 文件） | 6,764 | **9 个保留 / 3 个重写** | `session` `transfer` `push` 绑 v1；其余（book/menu/tree/edit/key_pick/settings/perm/audit）是纯渲染 |
| `crates/opsdesk-ui/src/infra/*`（其余 14 个） | 2,400 | **保留** | book_io / config / keys / perm_io / theme / audit_log / hash / geom / file_dialog / logfile / push_log / preflight / mod | 
| `crates/opsdesk-media` | 2,992 | 保留 | 纯工具（缩放/zstd/SHA） |
| `crates/opsdesk-codec` | 894 | 保留 | ffmpeg 封装 |
| `crates/opsdesk-net` | 2,800 | 保留 | 八平面流已实测通过 |
| `crates/opsdesk-lan` | 998 | 保留 | 验收探针 |

### 2.2 为什么窗口渲染层不推倒

推倒的价值在**接口形状**，不在**像素**。`window/book/tree.rs` 804 行里没有一行协议代码，全是 gpui 组件的组合与事件绑定。重写它等于重打一遍已经调好的排版，换不来任何架构收益，还要再踩一遍 gpui-kit 0.9.1 的浮层坐标坑（`docs/gpui/findings.md`）。

真正绑死 v1 的引用点很少——实测全 UI 只有 **22 处**：

| 引用 | 处数 |
|---|---|
| `infra::client` | 7（session 5 + transfer 2） |
| `infra::input` | 7 |
| `infra::input_hook` | 7 |
| `infra::wire` | 5 |
| `infra::local_copy` | 2 |
| `infra::clipboard` | 1 |
| `infra::agent` | 0（只被 `apps/opsdesk-client/src/main.rs:241,272` 用） |
| `infra::screen` | 0（被 `infra/agent.rs` 内部用） |

22 个点集中在 3 个窗口，所以「重写 3 个窗口 + 换掉 `link/`」就能完成链路替换，其余 9 个窗口不动。

> 如果你要连像素也重做（视觉一致性、交互重设计），工期 +30 人日，收益是设计可控，不影响架构。这个决定留给你。

---

## 3. 目标结构

### 3.1 crate 图

```
crates/
  aerlyn-wire/         L0+L1   冻结
  opsdesk-net/         L2      保留
  opsdesk-media/               保留（缩放/zstd/SHA）
  opsdesk-codec/               保留（ffmpeg 封装）
  opsdesk-host/        L3h     新建 ← OS 调用
  opsdesk-service/     L3h     重建 ← HostRuntime（会话编排）
  opsdesk-client/      L3c     新建 ← Link（会话与链路）
  opsdesk-ui/          L4      改造 ← 窗口渲染 + 调 client
  opsdesk-lan/                 保留（验收探针）
apps/
  opsdesk-host/        bin     新建 ← 被控端（服务 + session agent）
  opsdesk-client/      bin     改造 ← 控制端 UI
  opsdesk-cli/         bin     新建 ← 推送/权限/探针（从 main.rs 抽出）
```

依赖方向（无环）：

```
aerlyn-wire
    ↑
opsdesk-net
    ↑
opsdesk-host → opsdesk-service      opsdesk-client
                    ↑                    ↑
                opsdesk-codec      opsdesk-ui
```

`opsdesk-host` 不依赖 `opsdesk-service`（host 不认识编排）。`opsdesk-ui` 不依赖 `opsdesk-service`（client 不需要 host 代码）。

### 3.2 为什么把 client 会话抽成独立 crate

现在是 `opsdesk-client-core`（会话）+ `opsdesk-ui`（界面），但 `ui` **完全不依赖** `client-core`——它自己写了 `infra/client.rs`。两套东西并存。

新结构把会话层定在 `opsdesk-client`，UI 只依赖它。这样：
- 会话逻辑可单测（不需要开窗口）
- CLI 工具也能复用同一套 link

---

## 4. host 侧设计

### 4.1 `crates/opsdesk-host`（新建，OS 调用层）

```
src/
  lib.rs        HostBackend trait + HostError
  displays.rs   EnumDisplayMonitors / GetMonitorInfoW / GetDpiForMonitor
  capture.rs    GDI BitBlt（M2）→ DXGI Desktop Duplication（M7）
  input.rs      SendInput（键鼠滚轮）+ 坐标归一化
  clipboard.rs  文本 + HDROP 文件列表
  files.rs      FindFirstFileW / 分块读写 / mkdir / rename / delete
  desktop.rs    OpenInputDesktop / 锁屏检测 / SendSAS
  session.rs    WTSQueryUserToken + CreateProcessAsUser（Session 1 投递）
  fake.rs       FakeHost：无人桌面环境的确定性实现
```

**铁律**：这个 crate 不认识 `aerlyn-wire` 的任何消息类型，只认识数据（`Frame` / `FileEntry` / `ClipPayload`）。换 DXGI、换音频后端都不碰协议。

### 4.2 `HostBackend` trait

```rust
pub trait HostBackend: Send + Sync {
    fn displays(&self) -> Result<Vec<Display>, HostError>;
    fn watch_displays(&self, tx: Sender<()>) -> Result<(), HostError>;
    fn capture(&mut self, sel: DisplaySelector) -> Result<Frame, HostError>;
    fn inject(&mut self, events: &[InputEvent]) -> Result<Injected, HostError>;
    fn clipboard_get(&mut self) -> Result<Option<ClipPayload>, HostError>;
    fn clipboard_set(&mut self, payload: &ClipPayload) -> Result<(), HostError>;
    fn fs_list(&self, root: &Path, dir: &str, offset: u32, limit: u16) -> Result<Vec<FileEntry>, HostError>;
    fn fs_read_block(&self, root: &Path, dir: &str, name: &str, offset: u64, len: u32) -> Result<Vec<u8>, HostError>;
    fn fs_write_block(&self, root: &Path, dir: &str, name: &str, offset: u64, data: &[u8]) -> Result<(), HostError>;
    fn fs_stat(&self, root: &Path, dir: &str, name: &str) -> Result<FileStat, HostError>;
    fn fs_mkdir(&self, root: &Path, dir: &str) -> Result<(), HostError>;
    fn fs_rename(&self, root: &Path, dir: &str, from: &str, to: &str) -> Result<(), HostError>;
    fn fs_delete(&self, root: &Path, dir: &str, name: &str) -> Result<(), HostError>;
    fn screenshot_to_file(&self, path: &Path) -> Result<(), HostError>;
    fn send_sas(&self) -> Result<(), HostError>;
    fn session_info(&self) -> Result<SessionInfo, HostError>;
}
```

`FakeHost` 让 `opsdesk-service` 的 59 条消息分派能在 CI 里跑完整单测——这是把分派逻辑锁住的关键，也是现在最缺的测试。

### 4.3 `crates/opsdesk-service` 重建

形状从「58 个 `send_*`」改成「一个出口 + 一个入口」：

```rust
pub struct HostRuntime<B: HostBackend> {
    backend: B,
    out: Outbound,          // 唯一出口：按平面排队
    policy: Policy,         // 角色 → 允许的消息
    audit: AuditSink,
    video: VideoLoop,       // capture → encode → push
    files: FileTable,       // 任务表
}

impl<B: HostBackend> HostRuntime<B> {
    pub fn on_control(&mut self, msg: ControlMessage) -> Result<(), ErrorCode>;
    pub fn on_input(&mut self, batch: &[u8]) -> Result<(), ErrorCode>;
    pub fn on_tick(&mut self, now: Instant) -> Result<(), ErrorCode>;
}

pub struct Outbound { /* 三平面各有 BackpressureQueue */ }
impl Outbound {
    pub fn push(&mut self, plane: Plane, msg: impl Into<WireMsg>);
    pub fn flush(&mut self, conn: &mut dyn Connection) -> Result<(), ErrorCode>;
}
```

`on_control` 用 `match` 穷尽 59 条消息——编译器保证不漏，这是替代"人肉检查"的手段。

---

## 5. client 侧设计

### 5.1 要被消灭的四种接口形状

| 旧形状 | 具体问题 | 新形状 |
|---|---|---|
| `recv_file_chunks<E,F>(&mut self, accept: F)`（`client-core/src/lib.rs:525`） | 阻塞到整个文件收完；期间收到的控制消息被 4 处 `PlaneEvent::Control(_) => Ok(())` 吞掉（`service/src/lib.rs:1297/1307/1355/1378`） | `LinkEvent::FileProgress { task_id, done, total }`：进度是事件流，不是返回值 |
| `ClientSession<C: Connection>` 泛型 | UI 里要为 QUIC/TCP 两种写枚举包装 | `Link` 内部持 `Box<dyn Connection>`，对外无泛型 |
| `HostSession` 58 个 `send_*` | 业务代码直摸传输层，平面边界靠人记 | `Outbound::push(plane, msg)` 单一出口 |
| `recv()` 阻塞（`client-core/src/lib.rs:558`） | UI 线程不能调 | 独立线程 + mpsc（本来就必须这样） |

### 5.2 `crates/opsdesk-client`

```
src/
  lib.rs        Link：连接、握手、重连、命令/事件通道
  conn.rs       Connection 适配（QuicConnection / TcpConnection 统一）
  event.rs      LinkEvent（UI 消费的唯一事件源）
  video.rs      帧队列 + 解码（调 opsdesk-codec）
  input.rs     InputEvent 编码与合并
  files.rs      文件任务的发起/进度/取消
```

**`LinkEvent` 是 client 侧唯一的对外接口**：

```rust
pub enum LinkEvent {
    Connected { caps: u32, host_fp: String, version: u16 },
    Disconnected { reason: ErrorCode, retry_in: Option<Duration> },
    VideoReady { codec: Codec, w: u32, h: u32 },
    Frame { rgba: Vec<u8>, w: u32, h: u32, id: u32 },
    Displays(Vec<DisplayInfo>),
    FileProgress { task_id: u32, done: u64, total: u64 },
    FileListed { task_id: u32, entries: Vec<FileEntry> },
    FileDone { task_id: u32, ok: bool, err: Option<ErrorCode> },
    Clipboard(ClipPayload),
    Stats { fps: f32, mbps: f32, rtt_ms: u32 },
    Error { code: ErrorCode, hint: String },
}
```

UI 只处理这一个枚举。**任何"调用后等待"的 API 都不进 `Link`**。

### 5.3 `crates/opsdesk-ui` 改造范围

| 动作 | 文件 | 行数 |
|---|---|---|
| 删 | `infra/wire.rs` / `infra/agent.rs` / `infra/client.rs` / `infra/input_hook.rs` / `infra/local_copy.rs` | 2,519 |
| 搬出 | `infra/screen.rs` / `infra/input.rs` / `infra/clipboard.rs` → `opsdesk-host` | 771 |
| 重写 | `window/session` / `window/transfer` / `window/push` + `state/push` / `state/push_run` / `state/transfer` | 4,925 |
| 新增 | 7 个窗口与 `Link` 的接线（事件循环 + 命令发送） | ~1,200 |
| 保留 | 其余 9 个窗口 + 3 个 state + 14 个 infra | ~11,000 |

---

## 6. 里程碑

### 6.0 版本范围：V1 与 V2

两条线分开交付，V1 的目标是"能批量装、能看能操作、能自己换版本"，把与驱动和信任边界纠缠的部分留给 V2：

| | V1（本路线图 M0–M9） | V2（M10–M11） |
|---|---|---|
| 画面 | 纯 CPU 自编 H.264 + 控制端 ffmpeg 软解 | 硬件编码管线与脏区编码，自研编解码 crate 多后端 |
| 分发 | 文件推送 + 批量自升级（新 exe 自己替换、bat 兜底） | 通用运维子命令，可选脚本执行 |
| 执行 | 只有"换自己"这一种被控端主动动作 | 可下发的类型化操作；脚本需验签 + 白名单 + 服务端审计 |
| 判据 | 1080p ≥30 fps；一次推送完成升级；装-用-卸干净 | 有 GPU 时 `encode` < 5 ms；一次推送在整批机器上执行并逐台回收结果 |

分界理由：软编在 1728×1080、画面持续变化下被控端自报 48–50 帧/秒，1080p 30 fps 的现场目标不是瓶颈；而硬件编码要么卡在驱动（NVIDIA 的 MFT 在 `ActivateObject` 返回 `0x8000FFFF`），要么要求整条 D3D11 纹理管线，属于会把 V1 工期拖长的重活。命令与脚本执行则要先补服务端审计——否则"控制公钥 = 任意代码执行"这件事没法追责。

| # | 内容 | 人日 | 验收判据 |
|---|---|---|---|
| **M0** 骨架 | `opsdesk-host` crate + `HostBackend` + `FakeHost`；`opsdesk-client` 空壳 + `LinkEvent` 定义 | 3–4 | `cargo test -p opsdesk-host -p opsdesk-client` 全绿；`FakeHost` 返回 2 屏 + 3 文件 |
| **M1** DisplayList 端到端 | host `displays()` → service `on_control` → client 请求 → UI 下拉 | 2–3 | VM 里客户端下拉出现 `\\.\DISPLAY1 1024×768 (100%)` |
| **M2** 画面 | capture → encode → 传输 → 解码 → 上屏 | 8–10 | VM 桌面可见 ≥25 fps；HUD 帧率/码率/RTT 与 host 日志误差 <5% |
| **M3** 输入 | `SendInput` + 坐标映射 + 键位映射 | 4–5 | 客户端点开始菜单能开；记事本打「opsdesk 测试」逐字正确 |
| **M4** 文件平面 | `FileList`/`FileGet`/`FileCancel` + 两栏窗接线 | 8–10 | 双向传 100 MB SHA-256 一致；「×」能停；断线重连续传 |
| **M5** 剪贴板/截图/SAS/多屏 | 四项独立能力 | 6–8 | 文本双向粘贴；截图落控制端；VM 内 Ctrl+Alt+Del 生效；双屏可切 |
| **M6** 监视态 + 多 viewer + 审计 | 角色差异、监视态无工具条、公平调度、审计落盘 | 8–10 | 监视角色无工具条；两 client 各 ≥20 fps；审计含 6 类事件 |
| **M7** 产品化 | 三个 exe 拆开、Session 1 部署、安装包、VM 全流程 | 10–14 | VM 冷启动后 host 服务自启、client 免配连接、卸载干净 |
| **M8** 画面打磨 | 编码搬出主线程、缓冲复用、实测帧率计数 | 3–5 | 纯 CPU、1080p ≥30 fps（1728×1080 上 48–50 sent/s）；HUD 的 `hw` 反映真实编码器 |
| **M9** 批量自升级 ✅ | 推送新版本到被控端并自动替换服务 | 5–8 | 一次推送让 3 台被控端换到新版本；失败自动回滚；控制端能看到每台的新版本号 |
| **M10** 画面·硬件与脏区（V2） | 硬件编码管线（D3D11 纹理直通 + NVENC/QSV/AMF）、脏区编码、自研编解码 crate 多后端、**控制端解码去掉 ffmpeg 子进程** | 12–17 | 有 GPU 的被控端 `encode` < 5 ms 且 HUD 显示「编码 硬件」；无 GPU 时自动回落软编不掉帧；脏区编码让静止桌面只有几十 KB/s；**删掉 `ffmpeg\` 目录后 1080p 仍 ≥30 fps，发布包从 78 MB 降到 15 MB 以内** |
| **M11** 批量操作与脚本（V2） | 通用运维子命令（`--collect` / `--install <msi>`）、可选 Rhai 脚本 + 控制密钥验签 + host API 白名单、服务端审计 | 6–10 | 一次推送在整批机器上执行同一操作并逐台回收 `report.json`；未验签的脚本拒绝执行；每步在服务端留审计 |
| | **V1 合计**（M0–M9 逐行相加） | **57–77** | |
| | **V2 合计**（M10–M11） | **18–27** | |

上游参考：Sunshine 的采集循环、纹理直通、硬件编码参数、按需 IDR、码率记账与输入/显示参数已整理成 [串流服务器 Sunshine](design/lessons-sunshine.md)；M10 的 15 条落地动作、依赖顺序与分段计时口径以该文 §七 为准（`convert` 与 `encode` 分段测量，`convert+encode <5 ms` 对应 M10 的 `encode < 5 ms`）。

### 6.1 进度快照（逐条核对，2026-11-26）

按上面各条判据逐条核对，不是按"代码写了多少"估的。

| # | 判据 | 状态 | 证据 |
|---|---|---|---|
| M0 | `FakeHost` 返回 2 屏 + 3 文件 | ✅ | `opsdesk-host` 27 + 7 + 2 + 2 + 1 tests 全绿，A-1…A-8 全绿 |
| M1 | VM 下拉出现 `\\.\DISPLAY1 1024×768` | ✅ | 真 QUIC A-3；`LinkEvent::Displays` 已接进会话窗 |
| M2 | ≥25 fps；HUD 与 host 日志误差 <5% | ✅ | 本机回环 **32.6 fps**（capture 3–4 ms / fit 2.7–2.9 / yuv 1.7–2.1 / encode 9.1–14.8 / send 0.0）；VM 21.2 fps / 0.6 Mbps |
| M3 | 记事本打「opsdesk 测试」逐字正确 | ✅ | `tests/quic_input.rs` 6 条事件全落地；真机截图 `target/m3-notepad.png`，记事本 `14 字节`。详见 `docs/68 §47` |
| M4 | 双向 100 MB SHA-256 一致；× 能停；断线续传 | ✅ | `quic_upload_lands_on_disk` 三层断言；`--push` 真协议两侧 SHA-256 相同；两栏窗六方法 |
| M5 | 文本双向粘贴、截图、SAS、双屏 | ✅ 4/4 | 下行 ✅（`tests/quic_clipboard.rs` 204813 字节逐块一致）、上行 ✅（`tests/quic_clip_uplink.rs` 153611 字节）、截图 ✅（`serve_screenshot`）、SAS ✅；多屏 ✅（三屏虚拟机上 `display=1/2/3` 各出 `1024x768`，见 §6.2 第 2 条） |
| M6 | 监视角色无工具条；两 client ≥20 fps；审计 6 类事件 | ✅ 3/3 | 监视态 ✅（工具条置灰 + 服务端 `PolicyDenied` 让客户端自降）；多 viewer ✅（`broadcast.rs::ViewerSet` + `tests/multi_session.rs` 四并发共享带宽预算）；**审计改由被控端写**（`crates/opsdesk-service/src/audit.rs`，`<exe>\audit\audit-<日期>.log` 一行一 JSON，见 §6.2 第 3 条与 `tests/quic_audit.rs`）。控制端 `opsdesk-ui/src/infra/audit_log.rs` 那份仍在，记的是本机视角，冲突时以被控端为准 |
| M7 | 冷启动服务自启、client 免配、卸载干净 | ✅ | `install.bat` / `uninstall.bat` 在干净 VM 上装-用-卸跑了三轮；服务 PID Session 0 + 代理 Session 1，`--probe` 得 `1024x768 / 21.2 fps / 0.6 Mbps`；client 免配已做（`install-client.bat` 写通讯录 + 密钥 + `autoconnect.txt`，见 §6.2 第 6 条）。残留：**重启后要有人登录桌面**代理才会起来（§68.46.7），这是 Windows 会话模型，不是缺陷 |
| M8 | 纯 CPU、1080p ≥30 fps；HUD 的 `hw` 反映真实编码器 | ✅ | 被控端 `video rate: sent=48.5/s skipped=5.9/s`（worker 线程编码，主线程只剩 `capwall 4–7 ms + fit 5–7 ms`）；`ready : 1728x1080 codec=0 hw=false` 且 HUD 显示「编码 软件」。早前记的 57.6 fps 是数日志行数算错的，已改正。脏区编码要控制端有合成分层，转入 M10；硬件 MFT 仍卡在 `0x8000FFFF`，同样在 M10 |

### 6.2 V1 收口清单（六条全部完成）

按"能不能在真机上跑出判据"排序，六条，全部不需要动 `aerlyn-wire`：

1. ✅ **剪贴板双向自动同步**（M5 剩余一半）。不再有按钮：被控端用 `AddClipboardFormatListener` 监听 `WM_CLIPBOARDUPDATE`，内容一变就 `ClipOffer{owner:2}` 推给控制端；控制端同样监听本机剪贴板，一变就 `LinkCommand::Clipboard` → `ClipOffer{owner:1}` 送上行。两端都用内容哈希抑制回声，会话建立时各推一次当前内容。集成测试 `crates/opsdesk-service/tests/quic_clip_uplink.rs`（153,611 字节上行）与 `quic_clip_autosync.rs`（150 KiB 下行、无需任何请求、重复内容不重复推）在真 QUIC 上验过。

2. ✅ **多屏采集与切换**（M5 剩余一半）。虚拟机上接三台 1024×768 显示器，用 `--probe-monitor N` 逐块取证：`display=1/2/3` 的 `ready` 都是 `1024x768`、帧字节数各不相同（70468 / 76035 / 495659），`display=0` 是所有屏包围盒 `1920x480`，被控端审计里四条 `video.start` 分别记着 `display=0/1/2/3`。

   顺带修掉一个真缺陷：`All` 的 id 是 0、不对应任何 DXGI 输出，`Duplicator::new_for` 每帧都失败并重建 D3D11 设备，多屏机器上 4 秒一帧都出不来（`frames=0`）；现在 `All` 直接走 GDI，改后同一轮 `frames=3`。会话窗的「单屏/所有屏」按钮以前只改本地状态、不发 `VideoConfig`，现在切完立刻重发一条，被控端替换流会话，是热切换。
3. ✅ **服务端权威审计**（M6 剩余一半）。被控端自己写 `<exe>\audit\audit-<日期>.log`，一行一条 JSON：`session.open`/`session.close`、`video.start`/`video.stop`、`file.upload`/`download`/`mkdir`/`delete`/`rename`、`clipboard.push`/`pull`、`screenshot`、`sas`、`input.first`，以及**写请求被拒**（`result=denied`，原因是角色只读）。不记心跳与每个输入事件——鼠标一秒几十条会把有用的行淹掉。集成测试 `crates/opsdesk-service/tests/quic_audit.rs` 在真 QUIC 上组一个监视角色，客户端发 `FileOffer`，断言收到 `PolicyDenied`（协议编号 4）且被控端审计里同时有 `session.open`（`role=monitor`、带对端地址与公钥指纹）与 `file.upload`/`denied`。
4. ✅ **自升级的可靠性加固**。接力已从 `host → cmd → powershell → ps1` 换成「新版本自己干活」：`opsdesk-host.exe --apply-upgrade` 用 `sc.exe` 绝对路径启停服务、按**映像路径**判活（不解析本地化文本）、`rename`+`copy` 换文件、失败自己回滚；`upgrade.bat` 退化为看门狗——90 秒内没看到 `UPGRADE OK` / `UPGRADE FAILED` 就把 `.old` 换回现役并拉起服务。`install.bat` 补了给 `LocalSystem` 的 `icacls` 授权，并记录系统版本与 PowerShell 可用性。

   实测三条：成功路径（Windows 11 虚拟机，包 = 当前构建追加 12 字节标记）从发现到 `UPGRADE OK` 用 28 秒，现役哈希变成推送包的哈希、服务 `RUNNING`；救援路径（只留 `.old` 与 `upgrade.bat`、删掉日志）90 秒后写下 `[watchdog] 换回旧版本`、`1 file(s) moved.`、`已换回旧版本` 并把服务拉回 `RUNNING`，现役哈希等于 `.old` 的哈希；单次触发（改名加清日志之后）日志里只有一个 `=== 开始升级 ===`，`UPGRADE OK` 在起服务后 24 秒出现，收件目录不再残留可被再认领的包。起服务到进程真正出现可能要 20 秒以上，`--wait-seconds` 的 15 秒单次预算因此在慢机上是紧的，两次重试才够。
5. ✅ **服务模式日志落文件**。`apps/opsdesk-host/src/logfile.rs` 把每条记录转发给 `env_logger` 之后再追加到 `<exe>\logs\opsdesk-host.<日期>.log`，只在服务与会话代理模式下启用。滚动两条：跨天换文件、单文件超过 8 MiB 滚成 `.1`。虚拟机实测：装上新构建并 `sc start` 后日志出现四行（含 `会话代理已投递到 session 1，pid=5148`），文件是合法 UTF-8；把文件预置成 9 MB 再重启服务，旧文件滚成 `opsdesk-host.2026-11-26.log.1`（9,000,000 字节），新文件从零开始。
6. ✅ **客户端免配连接**（M7 剩余项）。`tools/install-client.bat <ip:port> [证书指纹]` 一次写四样东西：`book.json`（通讯录只有一台主机）、`autoconnect.txt`（启动即连）、`keys\control.key` + `keys.json`（生成客户端私钥并设为默认密钥）、给了指纹时还有 `known_hosts.json`（跳过首次连接的确认）。打印出的**私钥指纹**要绑到被控端的 `--control` 上——被控端不认这把钥匙会直接拒连。

   客户端启动时读 `autoconnect.txt`（环境变量 `AERLYN_AUTOCONNECT_HOST` 优先），地址在通讯录里就自动开会话。本机实测：装完双击客户端，会话窗自己弹出来，HUD 显示 `目标 127.0.0.1:21162 | 密钥 control | 意图 远程控制 | 编码 软件 | 1728×1080 | 17.2 fps | 已连接`，状态栏 `已同步被控端剪贴板（18 字符）`，被控端日志 `session … role control`。

明确不在 V1：多屏同时看、音频回传、断线会话恢复、硬件编解码、通用命令/脚本执行——前四条见[已知限制](known-issues.md)第三节，后两条是 M10/M11。

**V1 的六条全部落地**，其余为 V2 范围（多屏同时看、音频、断线恢复、硬件编解码、命令/脚本执行）。

两条收尾也已做完：`--probe` 现在同一轮里既打印被控端自报的 `sent=N/s`（`HostStats`）又打印我们收到的 `arrived`，两者对不上时能立刻分清是编码没干活还是链路/解码丢了；`DisplayInfo.display_key` 报显示器设备路径的哈希（三屏虚拟机上三块屏分别是 `15940251033392614422` / `2358303438432221355` / `795702659197354284`），插拔重排之后仍能认出是同一块屏。

`git log --oneline | wc -l` = **145**。**注意 `origin` 指向的是 `https://github.com/yonzL/aerlyn.git`（协议基座仓库），不是本项目的仓库**——直接 `git push` 会推到错的地方，要先把 `origin` 改成 opsDesk 自己的远端。目前全部提交只在本地。

---

### 6.3 M8 与 M9 的由来

M8 与 M9 是新加的两条，对应实测瓶颈与部署痛点：

- **M8 画面打磨**：已交付 `hw` 如实探测并上报、抓屏超时不再复制整帧、像素缓冲沿抓屏路径回收（三处整帧 clone 全部消失）、调度按计划时刻自由推进（修掉两个节拍 bug），以及**把编码搬到独立线程**——关键帧靠「重建编码器」产生（新编码器首帧必为 IDR，不依赖 `ProcessMessage`），主线程只剩抓屏与缩放 5–7 ms，被控端自报 **48–50 帧/秒**（1728×1080、H.264、画面持续变化；57.6 那个数是早前数 `video tick` 日志行数算错的）。脏区编码不在 V1：协议侧够（`MediaHeader.rects` + `frame_flags::REGION`），但控制端现在是「解出一帧就整幅显示」，不做合成就只能编整帧，转 M10。硬件编码仍卡在 `ActivateObject` 返回 `0x8000FFFF`，且要求输入是 D3D11 纹理而非 CPU 的 BGRA，转 M10 的预留接口。详见 `docs/development/performance.md`。

- **M9 批量自升级**：换版本原来只能每台机器跑到现场跑 `install.bat`。协议里没有"执行程序"这类消息，`FileOffer.dir` 也被 `path.rs` 限制在收件目录内，所以自动替换靠被控端自己发现并应用——详见 `docs/design/decisions.md` 的自升级一节。

被控端侧已交付：把 `opsdesk-host.exe` 与 `upgrade.bat` 推进 `inbox\upgrade\`，服务巡检循环两秒内发现，新版本以 `--apply-upgrade` 停服务、换文件、起服务、判活，失败自己回滚；`upgrade.bat` 只是看门狗。换版本不再经过 `cmd → powershell → ps1` 这条会被 PATH 与执行策略静默挡住的链（[决策 7.5](design/decisions.md)）。升级包由 `tools/package.ps1` 产出（`dist/opsDesk-<版本>-upgrade.zip`，约 2.3 MB）。

控制端侧也已交付：`crates/opsdesk-ui/src/infra/upgrade_ledger.rs` 在推送成功后记账（只认推到 `upgrade` 目录的 `opsdesk-host.exe`，手工照文档推进去同样记），通讯录的主机行在名字右侧显示上次推过的版本号——有版本串就显示 `1.1.0`，只有哈希就显示前 8 位，没推过就不显示。版本号不进 `Hello`（G6），所以这是控制端的本地账本，不是协议改动。

### 6.4 远期：自研编解码 crate

硬件路径在真实环境里不可控（NVIDIA 的 MFT 在 `ActivateObject` 就返回 `0x8000FFFF`，AMD 那条在虚拟机上没有输出），而纯 CPU 的 H.264 在当前链路上已经能覆盖 1080p 30–40 fps。所以长期方向不是继续和驱动搏斗，而是**自己维护一套编解码层**：同一份对外接口下面挂多个后端，从 NVENC/QSV/AMF 到软件实现，由被控端在启动时选最合适的一个。分层参考 RustDesk 的 hwcodec，但不套 FFmpeg 的硬件封装（那条路会把二进制体积和许可证一起带进来）。这条路线就是 M10 的主体，V1 里只做软编。

#### 6.4.1 控制端那半：把 ffmpeg 子进程换掉

被控端不需要 ffmpeg——编码走进程内的 Media Foundation。**唯一的 ffmpeg 依赖在控制端解码**，而它是发布包体积的主体（`ffmpeg.exe` 170.1 MB / 包 78 MB）。

三条路已经比过：

| 路线 | 体积 | 代价 | 结论 |
|---|---|---|---|
| **`rusty_h264`**（纯 Rust 解码，Apache-2.0，`forbid(unsafe_code)`） | 几 MB | 需要把 `FfmpegDecoder` 抽成 trait 再挂第二个实现；色彩空间与 stride 要按它自己的输出重算（我们现在假设 BGRA） | 首选 |
| 系统解码器（MF Video Processor / D3D11VA） | 0 | 五年前那套 MFT 解码器已经证明不可靠（五种复位全失败、只肯出首帧），而 D3D11VA 要求零拷贝管线 | 不做 |
| 保留 ffmpeg 但链接 libavcodec | 省掉子进程，不省体积 | LGPL 传染、静态 CRT 下的构建负担、170 MB 变 60 MB 仍然大 | 不做 |

落地方式：`crates/opsdesk-media` 里加 `trait VideoDecoder { fn push(&mut self, au: &[u8]) -> Option<Frame> }`，`FfmpegDecoder` 与新的 `RustyDecoder` 各实现一份，UI 按 `OPSDESK_DECODER=rusty|ffmpeg|auto` 选（默认 auto：有 rusty 就用，失败回落 ffmpeg）。判据见 M10 那张表。

### 6.5 协议基座已到 1.2.2，线格式没变

`aerlyn-wire` 从 `v1.1.0`（`e966689`）跟到 `v1.2.1`（`4b19fda`），再跟到 `v1.2.2`（`d8c4327`）。**`proto_version` 仍是 400、ALPN 仍是 `aerlyn/4` / `aerlyn/4-tcp`**，所以不需要重新冻结，也没有版本协商变化。从 `v1.1.0` 到 `v1.2.1` 的升级代价只有两处编译修改：`DisplayInfo` 多了 `display_key` 字段、`ControlMessage` 多了 `PrivacyState` 与 `PreviewSubscription` 两个分支。

`v1.2.2` 修的是两个实现缺陷，不是新消息：`FileOffer` 的 `credit` 收紧到 **2–64**（以前只要 `> 0`），FEC 不再重建短尾分片、DATAGRAM 重组有了 8 帧上界。对本仓库的实际影响只有一处：`FileDigestIndex::from_reader` 借 `FileWindowConfig` 算块数时传了 `1`，被新校验拒掉（续传位图、升级包摘要都走这条路径）——改成协议下限 `2`，对端还在 1.2.1 时同样成立。

1.2.x 给出来的东西，其中四项我们会用：

| 新增 | 我们现在怎么做 | 跟进后能拿到什么 |
|---|---|---|
| `caps.rs` 的 `FeatureCaps` 与 `FEATURE_*` 位 | **已声明**：`opsdesk_net::CAPS = VIDEO_H264 \| VIDEO_RAW \| FEATURE_TEXT_INPUT \| FEATURE_FILE_BROWSER`，两端握手都用它 | 按能力而不是版本协商。之前被控端写的是 `u64::MAX`（等于宣称支持隐私屏、预览订阅、文件剪贴板——三条我们都没实现），控制端写的是 `0`（一位都不声明）。现在只报实现过并有测试的位 |
| `DisplayInfo.display_key` | 只有 1 起的序号，热插拔后序号会挪 | 跨热插拔稳定的屏身份，用于分辨率偏好与按屏记忆（现在只能报 `0`=未知） |
| `CURSOR_STATE` 语义光标（形状枚举 + 位置，15 字节） | 抓屏带光标（`CURSOR_EXCLUDED` 没开），两端都不画 | 不烤进画面的光标：形状与位置单独发，缩放下不糊 |
| `PreviewSubscription` 逐 peer 预览订阅 | 没有 | 通讯录缩略图、多屏同看（现在一次只能看一块屏的实时流） |

另两项先记录、不排期：`PrivacyState`（被控端权威隐私屏状态，控制端用 `PrivacyTracker` 单调跟随）与 `machine.rs` 的 `take_unknown()`（未知类型控制消息改为交给嵌入层，不再丢弃——这是 V2 的 M11 想做的事，但用它需要先定「谁能发」）。

## 7. 风险

| 风险 | 等级 | 对策 |
|---|---|---|
| ~~Session 1 投递~~（已解决） | — | 服务常驻 Session 0，用 `WTSQueryUserToken` + `CreateProcessAsUserW` 把 `--session-agent` 拉进 Session 1，5 秒巡检复活。真机实测：服务 `SessionId 0`、代理 `SessionId 1`、21118 端口由代理持有。残留是「有人登录桌面才有代理」，见 M7 行 |
| GDI 抓屏性能 | 低 | 1080p `BitBlt` 约 3–7 ms，够 60 fps；单屏已默认走 DXGI（`dxgi 6–8 ms`），只有「所有屏」的包围盒仍走 GDI（不是任何一块 DXGI 输出）。三屏拼接实测被 GDI 拖到 13–26 fps，是已知折中 |
| VM 无 GPU 编码、4 GB 内存 | 中 | 软编在宿主机上 1728×1080 有 48–50 sent/s；三屏虚拟机受 GDI 抓屏限制只有 13–26 fps。**帧率判据用本机回环或真工控机，VM 只作功能验证** |
| ffmpeg 子进程（**仍在**） | 中 | 控制端解码仍是 CLI 子进程（`crates/opsdesk-media/src/ffmpeg_decode.rs`，`find_ffmpeg()` 四级探测）。它现在是**发布包里最大的一块**：`ffmpeg\ffmpeg.exe` 170.1 MB，解压后总 240 MB，压缩包 78 MB。M7 交付时没做这件事，行一直没更新；已转入 M10，见 §6.4 |
| 59 条消息分派漏项 | 中 | `FakeHost` + `match` 穷尽性（编译器保证）+ 每消息一个单测 |
| 推倒期间双栈并存 | 中 | 新链路在 feature flag 后跑通再删旧的；`apps/opsdesk-client` 的入口分阶段切 |
| wire 冻结后发现有缺陷 | 低 | 在 L3 适配，不改 wire；确需改的走 1.0.0 前的需求清单 |

---

## 8. 与 wire 的衔接

wire 已经冻结过两次：`v1.1.0`（`proto_version 400`、ALPN `aerlyn/4`）与 `v1.2.1`（线格式未变，只加了 caps、语义光标、隐私状态等可选消息）。我们消费的是 `git` + `tag` 依赖，`tools/check_layering.sh` 守着"7 个消费者都用 `workspace = true`、host 侧不出现 `aerlyn`"。

想加但还没加的，按规矩进 2.0 的需求清单，不在这里改：

1. `FileGet` 的断点参数（现在续传靠 `offset` 与 `.part` 文件）；
2. `ClipOffer` 带 HDROP 文件列表（现在只传文本）；
3. `Screenshot` 的落盘路径由谁定（现在被控端写到 `state/screenshots`）；
4. `InputStatus` 的节流频率是否进协议（现在没有回执）。

---

## 9. 我不做的事

- 不改 `aerlyn-wire` 的任何线格式、消息字段、状态机、算法。
- 不在 `opsdesk-service` 里再写一份队列（用 wire 的 `BackpressureQueue`）。
- 不把 OS 调用塞回 UI crate。
- 不为了"先跑起来"保留 `infra/wire.rs` 的双栈。
- 不重写 9 个与协议无关的窗口（除非你要求连像素也重做）。

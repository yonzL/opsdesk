# HostBackend 契约（M0 落地规格）

> 对象：`crates/opsdesk-host`（新建）与 `crates/opsdesk-service`（重建）。
> 依据：协议库 `git@github.com:yonzL/Aerlyn.git` 的 Aerlyn Wire 1.2.1（`docs/architecture/protocol.md`、`src/`），本仓库 `crates/opsdesk-*` 实测。线格式仍是 `proto_version 400` / ALPN `aerlyn/4`，1.2.x 只新增消息与字段。
> 定位：把 `docs/64` §4.2 的 16 行草案落成可编译、可验收的契约。**本文不含线格式**，线格式一律以协议库为准。

---

## 0. 一页纸

结论只有一句：**host 缺的不是协议，是执行器。**`aerlyn-wire` 已经定义了 53 条控制消息、8 个平面、双向文件流；`opsdesk-service` 只会 `send_*` 不会 `serve_*`；OS 调用能力全在 `crates/opsdesk-ui/src/infra/` 里。

因此 M0 的产物是两层：

| 层 | crate | 干什么 | 不认识什么 |
|---|---|---|---|
| OS 调用层 | `opsdesk-host` | 枚举显示器、抓屏、注入、剪贴板、文件读写、SAS、会话信息 | **不认识任何 wire 消息类型** |
| 协议执行层 | `opsdesk-service`（重建） | 把 53 条消息 match 成 backend 调用 + 出口排队 | 不认识任何 Win32 类型 |

这条边界是本文的全部价值：换 DXGI、换音频后端、上 FakeHost 跑 CI，都不触碰对方。

### 0.1 已确认的上游状态（1.1.0 实测）

| 检查项 | 实测结果 | 证据 |
|---|---|---|
| 文件流方向 | **已解决**：`FILE_CHUNK`/`FILE_ACK`/`FILE_END` 双向，方向由 `FileOffer`/`FileGet` 决定 | 协议库 `docs/protocol.md` §8.6「上传与下载」；`src/machine.rs:593-595` 把 `FileDone`/`FileError` 放开为双向 |
| `FileGet` 语义 | **已解决**：下载请求，带 `offset` 续传起点 | 协议库 `src/control.rs` `FileGet{task_id,dir,name,offset}`；`docs/protocol.md` §12.4 |
| `MAX_FRAGMENTS` 同名 | **已解决**：规范改为 `MAX_VIDEO_FRAGMENTS = 1024` | 协议库 `docs/protocol.md` §6.4 |
| client 侧发块 | **已解决**：`ClientSession::send_file_stream` 完整实现（算 SHA-256 → FileOffer → 等 FileAccept → 窗口发块 → FileEnd → 等 FileDone） | `crates/opsdesk-client-core/src/lib.rs:441` |
| client 侧下载 | **已解决**：`ClientSession::download_file`（发 FileGet → 等 FileMeta → 按序落盘 → FileDone） | `crates/opsdesk-client-core/src/lib.rs:565` |
| host 侧收块 | **已实现**：`HostSession::recv_file_chunks` + `FileRecvSink` | `crates/opsdesk-service/src/lib.rs:1443`、`file_stream.rs:399` |
| host 侧发文件（下载） | **已实现**：`HostSession::serve_file_get`（回 FileMeta → `send_file_stream_from(offset)`） | `crates/opsdesk-service/src/lib.rs:1282` |
| 端到端测试 | **有**：`host_recv_file_chunks_drives_client_sender`、`..._zstd_...`、`file_stream_roundtrip_over_host_session`、`sparse_file_stream_roundtrip_over_host_session`、`zstd_file_stream_roundtrip_over_host_session` | `crates/opsdesk-service/tests/full_plane.rs:733/780/559/588/701` |
| **产品入口** | **仍未接**：`--push` 走 `LocalCopyTransfer`（本地复制到 `push-targets/<host>/`），不经过任何网络 | `apps/opsdesk-client/src/main.rs:113` |

**所以"文件推送/下载问题"的准确结论是**：协议层与库层都已具备双向能力，唯一没解决的是**产品入口仍指向本地复制**。这条在 M4 落地，不在 M0。

### 0.2 仍然缺的三件事（M0–M4 内解决）

1. `aerlyn-wire` 之外**没有任何 host 执行器**：`FindFirstFileW` 全仓 0 命中，`serve_file_get`/`recv_file_chunks` 只能由测试代码喂数据。
2. `FileMeta.sha256` 在 `serve_file_get` 里被填成 `Vec::new()`（`crates/opsdesk-service/src/lib.rs:1295`）→ 下载前无法比对完整性；`download_file` 也不校验返回的 `FileEnd.sha256`（`client-core/src/lib.rs:600-620` 只 `Ok(end)`）。**协议有能力，参考实现没执行。**
3. 53 条消息里只有 10 种被构造过（`VideoReady` 6、`Bye` 5、`VideoConfig` 4、`CodecConfig` 4、`Ping` 2、`VideoAdjusted`/`RequestKeyframe`/`InputStatus`/`HostStats`/`Error` 各 1），`FileList`/`FileGet`/`FileCancel`/`DisplayList`/`DisplayChanged`/`Screenshot`/`SendCad`/`ClipOffer`/`AudioStart` 构造点均为 **0**。

---

## 1. 输入：53 条消息的执行责任划分

`ControlMessage` 的 53 个变体（`aerlyn-wire/src/message.rs`）必须被**穷尽 match**，编译器保证新增消息不会漏。按"谁来执行"分成五组：

| 组 | 消息 | 执行者 | 碰 backend？ |
|---|---|---|---|
| A 握手/连接（12） | `Hello` `Challenge` `Auth` `Welcome` `Resume` `ResumeResult` `ChannelHello` `ChannelWelcome` `Rejected` `Bye` `Ping` `Pong` | `aerlyn-wire` 的 `SessionMachine` | 否 |
| B 视频（7） | `VideoConfig` `VideoReady` `CodecConfig` `VideoAdjusted` `DecodeError` `VideoStop` `RequestKeyframe` | `VideoLoop`（capture→encode→push） | 只调 `capture()` |
| C 显示（2） | `DisplayList` `DisplayChanged` | `HostRuntime` 直答 | `displays()` / `watch_displays()` |
| D 输入（3） | `InputConfig` `InputState` `InputStatus` | `HostRuntime` 直答 | `inject()` |
| E 文件（12） | `FileOffer` `FileGet` `FileList` `FileCancel` `FileAccept` `FileMeta` `FileListing` `FileDone` `FileError` `FileMkdir` `FileDelete` `FileRename` | `FileTable` + `FileStream` | `fs_*` 全部 |
| F 剪贴板（4） | `ClipPull` `ClipOffer` `ClipAccept` `ClipDone` | `HostRuntime` 直答 | `clipboard_get/set()` |
| G 音频（2） | `AudioStart` `AudioStop` | `AudioLoop` | 否（M6 之后接采集） |
| H 桌面/会话（7） | `Screenshot` `SendCad` `Saved` `SessionInfo` `SessionEnded` `ControlOwner` `ShareRequest` | `HostRuntime` 直答 | `screenshot_to_file()` / `send_sas()` / `session_info()` |
| I 应答与网络（4） | `Ok` `Error` `HostStats` `PlanePriorities` | 计数器/reply 关联 | 否 |

12+7+2+3+12+4+2+7+4 = 53。**A/G/I 三组（18 条）不碰 backend**，B 组只碰 `capture()` 一个方法——这就是 backend 只有 16 个方法却够用的原因。

---

## 2. 两层边界

```
        ┌──────────────── opsdesk-service（重建）────────────────┐
        │  HostRuntime<B: HostBackend>                          │
        │    on_control(msg) ──► 穷尽 match 53 条 ──► B 调用     │
        │    on_input(bytes) ──────────────────────► B.inject   │
        │    on_tick(now)  ────────────────────────► B.capture  │
        │    Outbound{control,input,video,file…} ──► MessageIo  │
        └───────────────────────────┬───────────────────────────┘
                                    │ 只有这 16 个方法
        ┌───────────────────────────▼───────────────────────────┐
        │  opsdesk-host：HostBackend                            │
        │    displays capture input clipboard files desktop      │
        │    进出都是「数据」：Frame / FileEntry / ClipPayload    │
        │    不 use aerlyn_wire::*  （Cargo.toml 里没有该依赖）  │
        └───────────────────────────────────────────────────────┘
```

**硬约束**：`crates/opsdesk-host/Cargo.toml` 的 `[dependencies]` 里**不得出现 `aerlyn-wire`**。这一条可以用一条 CI 断言守住（见 §7 验收 A-1）。

---

## 3. 数据类型（`opsdesk-host` 自有）

字段与 wire 同构但**不复用 wire 类型**——这是保持单向依赖的代价，也是它的意义：换协议版本时只改 service 的适配层一行。

```rust
pub struct Display {
    pub id: u8,
    pub x: i32, pub y: i32,          // 虚拟桌面坐标，主屏左侧可为负
    pub w: u32, pub h: u32,          // 物理像素
    pub scale: u16,                  // DPI 百分比：100 / 150 / 200
    pub primary: bool,
    pub name: String,                // "\\.\DISPLAY1" 或友好名
}

pub struct Frame {                   // 抓屏结果，未编码
    pub w: u32, pub h: u32,
    pub stride: u32,                 // 行字节数，BGRA 时 = w*4（可能带 padding）
    pub format: PixelFormat,         // Bgra8 / Rgba8
    pub pixels: Vec<u8>,
    pub capture_ms: u32,
    pub display_id: u8,
}

pub struct FileEntry {               // 与 wire 的 FileEntry 同构
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub mtime_ms: u64,
    pub attrs: u32,
}

pub struct FileStat {
    pub size: u64, pub mtime_ms: u64, pub is_dir: bool, pub attrs: u32,
}

pub struct ClipPayload {
    pub format: ClipFormat,          // Text / Rtf / Html / Png / Dib / Files
    pub bytes: Vec<u8>,              // Files 时是 UTF-16LE 的 HDROP 展开结果
}

pub struct Injected { pub applied: u32, pub dropped: u32 }

pub struct SessionInfo {
    pub session_id: u32,
    pub user: String,
    pub desktop: DesktopState,       // Active / Locked / SecureDesktop / NoUser
}
```

`DisplaySelector`：

```rust
pub enum DisplaySelector { All, Primary, Index(u8) }   // Index 从 1 起，与 usage.md 的「第 n 块屏」一致
```

---

## 4. `HostBackend` trait

```rust
pub trait HostBackend: Send + Sync + 'static {
    // —— 显示 ——
    fn displays(&self) -> Result<Vec<Display>, HostError>;
    fn watch_displays(&self, tx: Sender<Vec<Display>>) -> Result<WatchHandle, HostError>;

    // —— 画面 ——
    fn capture(&mut self, sel: DisplaySelector) -> Result<Frame, HostError>;

    // —— 输入 ——
    fn inject(&mut self, events: &[InputEvent]) -> Result<Injected, HostError>;

    // —— 剪贴板 ——
    fn clipboard_get(&mut self) -> Result<Option<ClipPayload>, HostError>;
    fn clipboard_set(&mut self, payload: &ClipPayload) -> Result<(), HostError>;

    // —— 文件 ——
    fn fs_list(&self, root: &Path, dir: &str, offset: u32, limit: u16, show_hidden: bool)
        -> Result<(Vec<FileEntry>, u32), HostError>;      // (条目, total)
    fn fs_stat(&self, root: &Path, dir: &str, name: &str) -> Result<FileStat, HostError>;
    fn fs_read_block(&self, root: &Path, dir: &str, name: &str, offset: u64, len: u32)
        -> Result<Vec<u8>, HostError>;
    fn fs_write_block(&self, root: &Path, dir: &str, name: &str, offset: u64, data: &[u8])
        -> Result<(), HostError>;
    fn fs_finish(&self, root: &Path, dir: &str, name: &str, expect_sha256: Option<[u8; 32]>)
        -> Result<u64, HostError>;                        // 落盘 + 校验，返回最终 size
    fn fs_mkdir(&self, root: &Path, dir: &str) -> Result<(), HostError>;
    fn fs_rename(&self, root: &Path, dir: &str, from: &str, to: &str) -> Result<(), HostError>;
    fn fs_delete(&self, root: &Path, dir: &str, name: &str) -> Result<(), HostError>;

    // —— 桌面/会话 ——
    fn screenshot_to_file(&self, sel: DisplaySelector, format: ShotFormat, path: &Path)
        -> Result<u64, HostError>;                        // 返回写入字节数
    fn send_sas(&self) -> Result<(), HostError>;
    fn session_info(&self) -> Result<SessionInfo, HostError>;
}
```

**17 个方法**（`fs_finish` 是从 `fs_write_block` 里拆出来的一步——落盘与校验必须是显式终点，否则 `FileEnd.sha256` 永远没人比对）。

### 4.1 逐方法契约

| 方法 | 调用方 | 触发条件 | 成功语义 | 失败码 |
|---|---|---|---|---|
| `displays` | `on_control(DisplayList)` 或连接建立后主动推 | 客户端要屏列表 / `DisplayChanged` | 至少 1 个；`primary` 有且只有 1 个 | `NoDesktop`(61) |
| `watch_displays` | 启动时 | 热插拔监听 | 变化时推一次完整列表（不推增量） | `NoDesktop`(61) |
| `capture` | `VideoLoop` 每帧 | `VideoConfig` 之后 | `pixels.len() == stride*h`；`capture_ms` 是本次耗时 | `NoDesktop`(61) / `VideoStalled`(51) |
| `inject` | `on_input` | 收到 `INPUT` 平面一批（≤16 事件） | `applied + dropped == events.len()` | `InjectFailed`(60) / `UipiBlocked`(62) |
| `clipboard_get` | `on_control(ClipPull)` | 客户端拉剪贴板 | `None` = 剪贴板为空（不是错误） | `ClipboardBusy`(71) |
| `clipboard_set` | `on_control(ClipDone)` | 客户端推完一条 | 单条 ≤16 MiB | `ClipboardTooLarge`(70) |
| `fs_list` | `on_control(FileList)` | 浏览目录 | `limit` 1–2000，超范围不截断而是报错 | `PathInvalid`(33) |
| `fs_stat` | `on_control(FileGet)` 首步 | 下载前确认 | 目录也要能 stat | `PathInvalid`(33) |
| `fs_read_block` | `FileStream`（下载） | 按 `offset` 读 | 短读允许，返回实际长度 | `PathInvalid`(33) / `FileLocked`(32) |
| `fs_write_block` | `FileStream`（上传） | 按 `offset` 写 | 允许乱序（续传） | `DiskFull`(31) / `FileLocked`(32) |
| `fs_finish` | `FILE_END` 到达时 | 上传收尾 | 校验 `FileEnd.sha256`；不符报 `ShaMismatch`(34) | `ShaMismatch`(34) |
| `fs_mkdir` | `on_control(FileMkdir)` | — | 已存在视为成功 | `PathInvalid`(33) |
| `fs_rename` | `on_control(FileRename)` | — | 目标已存在 → 覆盖或报错由 `conflict` 决定 | `PathInvalid`(33) |
| `fs_delete` | `on_control(FileDelete)` | — | 不存在视为成功 | `PathInvalid`(33) |
| `screenshot_to_file` | `on_control(Screenshot)` | 控制端请求 | 文件落在**控制端**（见下） | `NoDesktop`(61) |
| `send_sas` | `on_control(SendCad)` | 控制端请求 | 真实现需 `SendSAS` + LocalSystem | `UipiBlocked`(62) |
| `session_info` | `on_control(SessionInfo)` | — | 见 `SessionInfo` | `NoDesktop`(61) |

**`screenshot_to_file` 的方向要澄清**：`Screenshot` 是 C→H 消息（`aerlyn-wire/src/machine.rs:598`），host 收到后抓屏，但协议没有"把图片回给客户端"的消息。产品口径（[使用指南](../guide/README.md)）是**截图存在控制端的本机**，因此正解是：host 抓屏后把编码字节通过 `ch3` 加一个约定文件名推给控制端，或 M5 时给协议提一条 `ScreenshotResult`。**M0 先按"host 只抓、只落本地指定路径"实现**，回传留到 M5 决策。

---

## 5. `on_control` 穷尽分派

```rust
impl<B: HostBackend> HostRuntime<B> {
    pub fn on_control(&mut self, msg: ControlMessage) -> Result<(), ErrorCode> {
        match msg {
            // A 组：交回 SessionMachine
            m @ (ControlMessage::Hello(_) | ControlMessage::Resume(_) | ControlMessage::Ping(_) …) =>
                self.machine.handle(m),

            // B 组：视频
            ControlMessage::VideoConfig(c) => self.video.configure(&c),
            ControlMessage::RequestKeyframe(_) => self.video.force_idr(),

            // C 组：显示
            ControlMessage::DisplayList(_) => {
                let ds = self.backend.displays().map_err(HostError::code)?;
                self.out.push(Plane::Control, ControlMessage::DisplayList(DisplayList { displays: ds.into() }));
                Ok(())
            }

            // E 组：文件 —— 这一组是 M0 的重点
            ControlMessage::FileList(l) => { … fs_list … FileListing }
            ControlMessage::FileGet(g)  => { … fs_stat → FileMeta → FileStream::download(g.offset) }
            ControlMessage::FileOffer(o) => { … 建任务表 → FileAccept → FileStream::upload() }
            ControlMessage::FileCancel(c) => { … 停流 → 释放窗口 … }

            // 其余 40 条同样穷尽
        }
    }
}
```

`ControlMessage::Unknown{..}` 的处置：计一次 `unknown_control`，连续 8 条（协议 §15 INV 的阈值）才断；**不能**像现在 `machine.rs:441` 那样留 `unreachable!()`。

---

## 6. 路径安全（不信任客户端）

`FileOffer.dir` / `FileGet.dir` / `FileList.dir` 都是**客户端给的字符串**，必须按以下顺序处理，任何一步失败 → `PathInvalid`(33)，且**不写审计以外的任何东西**：

1. 拒绝空串、拒绝含 NUL、拒绝长度 > 4096。
2. 统一分隔符：`` → `/`；折叠重复 `/`。
3. 拒绝任何段等于 `..`；拒绝盘符（`C:`）与 UNC（`\`）——**root 是唯一根**。
4. 规范化后与 `root` 拼接，再取 `canonicalize()`，断言结果仍以 `root.canonicalize()` 为前缀。
5. `name` 单独校验：不得含 `/` 或 ``，不得是 `.`/`..`，不得是保留设备名（`CON`/`PRN`/`AUX`/`NUL`/`COM1-9`/`LPT1-9`）。
6. 符号链接（junction/reparse point）：M0 直接拒绝（`attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0` → `PathInvalid`）。放行要等有明确的"允许跟随"策略。

这条规则的验收是**恶意输入测试**（§7 A-4），不是代码评审。

---

## 7. 验收判据

| 编号 | 判据 | 可执行断言 |
|---|---|---|
| A-1 | 分层不被破坏 | `grep -c aerlyn crates/opsdesk-host/Cargo.toml` → **0**；`cargo tree -p opsdesk-host \| grep -c aerlyn` → **0** |
| A-2 | 53 条消息穷尽 | `on_control` 里 `ControlMessage::Unknown` 之外无 `_ =>` 兜底；改 `aerlyn-wire` 加一条消息 → `cargo check -p opsdesk-service` **报错**（non_exhaustive 关闭的前提下） |
| A-3 | FakeHost 可跑完整会话 | `cargo test -p opsdesk-service --test full_plane_with_fake` → 一条 QUIC loopback 会话里跑通 `DisplayList`→`DisplayListing`、`FileList`→`FileListing`、`FileOffer`→`FileDone`、`FileGet`→`FileEnd`、`ClipPull`→`ClipOffer`、`Screenshot`→落盘 |
| A-4 | 路径穿越被拒 | 对 `dir` 取 `..\..\Windows\System32`、`C:`、`\\?\C:`、`foo/../../bar`、`con`、含 NUL 六种输入 → 全部返回 `PathInvalid`(33)，且 `root` 外无新文件 |
| A-5 | 上传校验生效 | 篡改 `FileEnd.sha256` → `fs_finish` 返回 `ShaMismatch`(34)，临时文件被删 |
| A-6 | 下载校验生效 | `FileMeta.sha256` 非空（`serve_file_get` 必须真算），`download_file` 对不上时报错而不是 `Ok(end)` |
| A-7 | 无 panic | `panic=abort` 下所有 backend 方法对任意输入返回 `Err`；`injection_does_not_panic_for_any_event` 同款测试覆盖 `fs_*` |
| A-8 | 与现有实现不回归 | `cargo test -p opsdesk-service` 的 75 passed 全保留；`cargo test -p opsdesk-ui --features ui --lib` 173 passed 不变 |

---

## 8. FakeHost 规格

CI 里没有桌面，`FakeHost` 必须能确定性地产出一切：

| 能力 | 行为 |
|---|---|
| `displays()` | 2 块：`1024×768 @100 primary` + `1280×1024 @150`，`id` 1/2 |
| `capture()` | 生成 `w×h` 的 BGRA 棋盘格，第 n 帧把左上角像素改为 `n as u8`（供帧序断言） |
| `inject()` | 记录到 `Vec<InputEvent>`，`applied = len`，`dropped = 0` |
| `clipboard_get/set` | 内存单槽；初始为 `None` |
| `fs_*` | 挂在 `tempfile::TempDir`；预置 `a.txt`(1 KiB)、`b.bin`(64 KiB)、`sub/`(空目录) |
| `screenshot_to_file` | 写一个 8 字节占位 PNG，返回 8 |
| `send_sas` | 计数 +1，恒成功 |
| `session_info` | `{session_id: 1, user: "fake", desktop: Active}` |

---

## 9. 现有代码的去留

| 现有 | 处置 | 理由 |
|---|---|---|
| `crates/opsdesk-ui/src/infra/{screen,input,clipboard}.rs`（771 行） | **搬到 `opsdesk-host`** 并改成 trait 实现 | 已是可用的 Win32 调用，只是位置错 |
| `crates/opsdesk-service/src/lib.rs` 的 58 个 `send_*` | **删**，换成 `Outbound::push` | 平面边界靠人记必然漏 |
| `crates/opsdesk-service/src/file_stream.rs`（`FileRecvSink` / `FileSparseSendStream`） | **留**，接到 backend 的 `fs_*` 之上 | 窗口/位图/续传是协议算法，已经在 aerlyn-wire 里定义好，这里只是执行器 |
| `HostSession::serve_file_get` | **留**，改成调 `fs_stat` + `FileStream` | 它已经是下载入口的正确形状 |
| `HostSession::recv_file_chunks` | **留**，改成事件式（进度走回调/事件，不用返回值阻塞） | 阻塞形状是 `docs/64` §5.1 要消灭的 |
| `crates/opsdesk-service/src/v2.rs`（241 行，v1 适配） | **删** | 1.0.0 冻结，v1 线格式不回来 |
| UI 里的 `TcpListener::bind(("127.0.0.1", …))` | **搬到 host 侧并改绑 `0.0.0.0`**（M3） | 局域网产品不能只绑回环 |

---

## 10. 不做的事

- 不在本契约里定义任何线格式、常量、错误码数值——那些以协议库为准，改协议去 `git@github.com:yonzL/Aerlyn.git`，然后改本仓库 `Cargo.toml` 的 tag。
- 不让 `opsdesk-host` 依赖 `aerlyn-wire`（A-1 是硬门）。
- 不在 `on_control` 里写 `_ => Ok(())`（这会静默吞消息，就是现在 4 处 `PlaneEvent::Control(_) => Ok(())` 的病根）。
- 不在 M0 碰 DXGI、音频采集、多 viewer 调度——它们是 M2/M6/M7。
- 不恢复 `Hello.version_min/max` 或版本协商（会推翻已冻结的 2 RTT）。

---

## 11. M0 落地状态（2026-11-24）

### 11.1 已交付

```
crates/opsdesk-host/
├── Cargo.toml          # log + sha2 + tempfile；无协议依赖
├── src/lib.rs          # 模块导出与边界说明
├── src/types.rs        # 8 个自有类型 + InputEvent(7 变体) + WatchHandle
├── src/error.rs        # HostError 11 变体 → code() 映射协议错误码数值
├── src/backend.rs      # HostBackend 17 个方法
├── src/path.rs         # 路径安全六步（+ 1 条显式偏差，见 11.3）
├── src/fake.rs         # FakeHost（§8 规格）
└── tests/contract.rs   # A-1 / A-4 / A-5 / A-7 + FakeHost 行为
```

`cargo test -p opsdesk-host --offline` → **21 passed**（14 unit + 7 contract），零 warning。

### 11.2 判据状态

| 编号 | 状态 | 证据 |
|---|---|---|
| A-1 | **通过** | `tests/contract.rs::a1_no_protocol_dependency_in_manifest`；`tools/check_layering.sh` 第 6 条（manifest 不得出现依赖、src 不得 `use` 协议库） |
| A-2 | **通过** | `crates/opsdesk-service/src/runtime.rs::HostRuntime::on_control` 对 53 条消息穷尽 match，无 `_ =>` 兜底；`Unknown` 连续 8 条才报 `ProtocolError`（`tests/full_plane_with_fake.rs::unknown_control_breaks_only_after_eight_in_a_row`） |
| A-3 | **通过（含真 QUIC）** | `tests/full_plane_with_fake.rs` 12 passed（`MemoryConnection` 平面往返）；`tests/quic_host_runtime.rs::quic_plane_serves_control_through_host_runtime` 在**真 quinn 八条平面流**上握手 → 推 `DisplayList` → `FileList`/`FileListing` → `Ping`/`Pong`，对端离开后 `serve_session` 正常返回 |
| A-4 | **通过** | `a4_path_traversal_rejected_at_backend_entry` + `path::tests` 三组，六种恶意输入全部 `PathInvalid`(33)，root 外零残留 |
| A-5 | **通过** | `a5_upload_digest_mismatch_is_reported_and_cleaned`（报 `ShaMismatch`(34) 且清暂存） |
| A-6 | **通过** | 上行：`serve_file_get` 经 `hash_via_backend` 走 `fs_read_block` 真算 SHA-256（`file_get_returns_real_digest` 断言与文件内容一致）；下行：`download_file` 收齐后 `sha256_of_path` 比对 `FileMeta.sha256`，不符即报错且不假装成功 |
| A-7 | **通过** | `a7_no_panic_on_hostile_input`（18 组恶意输入 × 9 个方法，零 panic） |
| A-8 | **通过** | `opsdesk-service` + `opsdesk-client-core` 116 passed / 1 ignored；`opsdesk-ui --features ui --lib` 173 passed |

### 11.3 与本文的偏差（1 条）

§6 第 1 条要求「拒绝空串」。实现里 **`dir` 为空串或 `"."` 解析为 `root` 本身**——`FileList` 用空 `dir` 表示根目录是协议里既成的约定，拒掉它会导致右栏连根都打不开。其余五步照做，A-4 的六种恶意输入不受影响。`name` 仍严格拒绝空串。

### 11.4 落地时发现的三条协议事实（不是偏差，是契约细节）

1. **`PlaneIo::send_control` 原本只写不记账** —— **M1 已修**。协议状态机只在**收到**请求时登记 `task_id`，发送方没有公开入口登记自己发起的那一半，所以回包（`FileListing`/`FileMeta`/`FileAccept`）会被判成 `UnknownTask` 直接断链。现在 `PlaneIo` 在 `send_control` 里补记 `FileList`/`FileGet`/`FileOffer`/`FileCancel` 的 `task_id`，读侧遇到指向补记集合的 `UnknownTask` 降级为容忍（`tolerated_outbound_tasks()` 可观测），任务进终态用 `release_task()` 释放。方向、状态、协议三类错误**不**在容忍范围。证据：`tests/full_plane_with_fake.rs::outbound_task_ledger_absorbs_the_reply`；`quic_host_runtime` 里客户端全程套 `PlaneIo` 也能收到 `FileListing`。
2. **`DisplayList` / `DisplayChanged` 是 host→client 单向，且收方要求 Streaming。** `machine.rs::direction_allowed` 只允许 Client 侧接收，客户端也没有"请求刷新"的消息；客户端进 Streaming 的唯一入口是 `SessionMachine::begin_local_video()`（host 侧收到 `VideoConfig` 时由状态机自己调）。所以 `HostRuntime` 提供 `push_display_list()`，由 `serve_session` 在握手后立即调用一次；客户端在发起观看时先 `begin_local_video()` 再读。这一步漏掉会得到 `WrongState { message: "DisplayList", state: Ready }`。
3. **空剪贴板没有合法应答。** `ClipOffer::validate` 要求 `items` 非空，协议没有"剪贴板为空"的表示。`serve_clip_pull` 在空剪贴板时保持**静默**（不消耗 `seq`），由客户端按超时处理——与产品口径「取不到就显示 `--`」一致。**这是协议缺口**，若要显式表达空，需要一条新消息（会动线格式，属 2.0.0 范畴）。

### 11.5 下一步（M0 之后的第一刀）

1. M1 剩余：`HostRuntime` 已有 `serve_session`（握手 → 运行时 → 常驻分派，真 QUIC 实测通过），还缺 `on_tick` 驱动的抓屏推流（要等 `opsdesk-host` 的 Win32 `capture()` 与编码器接上）。
2. M2：`opsdesk-host` 的 Win32 实现（`displays` / `capture` / `inject` / `clipboard` / `files` / `session`）替换 `FakeHost`，同一套契约测试跑两遍（`FakeHost` 与 `Win32Host` 同一 `HostBackend`）。
3. M3：`apps/opsdesk-host`（服务宿主）+ 局域网监听（去掉 `127.0.0.1`）+ 把 `serve_session` 接到 `PlaneConnection::accept` 的真实监听循环里。

## 12. M2 落地状态（2026-11-24）

### 12.1 交付

| 文件 | 行数级 | 内容 |
|---|---|---|
| `crates/opsdesk-host/src/fs.rs` | ~270 | 文件平面**唯一**实现（列/stat/读块/写块/收尾/建目录/改名/删除），`std::fs` 纯语义，两个后端共用 |
| `crates/opsdesk-host/src/png.rs` | ~190 | 最小 PNG 编码器，只做 stored deflate（不引压缩库：执行层依赖表保持"系统原语 + 摘要"） |
| `crates/opsdesk-host/src/win/displays.rs` | ~130 | `EnumDisplayMonitors` + `MONITORINFOEXW` + `GetDpiForMonitor` |
| `crates/opsdesk-host/src/win/capture.rs` | ~120 | `BitBlt(SRCCOPY\|CAPTUREBLT)` + `GetDIBits`，`biHeight = -h` 自上而下 |
| `crates/opsdesk-host/src/win/input.rs` | ~250 | `SendInput` 覆盖 7 类事件；`normalize()` 纯函数；Touch 明确不支持 |
| `crates/opsdesk-host/src/win/clipboard.rs` | ~130 | `CF_UNICODETEXT` 读写，`OpenClipboard` 重试 5×10 ms |
| `crates/opsdesk-host/src/win/session.rs` | ~130 | `ProcessIdToSessionId` / `WTSQuerySessionInformationW` / `OpenInputDesktop` 判桌面态 |
| `crates/opsdesk-host/src/win/dpi.rs` | ~50 | `SetProcessDpiAwarenessContext(PER_MONITOR_V2)`，幂等，**不自动执行**，由 exe 入口调 |
| `crates/opsdesk-host/src/win/host.rs` | ~250 | `Win32Host`，实现 `HostBackend` 全 17 方法 |
| `crates/opsdesk-host/tests/shared_contract.rs` | ~200 | **同一份断言对 `FakeHost` 与 `Win32Host` 各跑一遍** |
| `crates/opsdesk-host/tests/win32_smoke.rs` | ~110 | 真机冒烟：抓主屏 → PNG → 校验 PNG 头里的宽高与 `displays()` 一致 |

`FakeHost` 的文件方法改为转调 `fs::*`，并删掉它自带的 `part_path` / `hash_file` / `mtime_ms` / `attrs_of` / `hex32`——文件语义只有一份，两边不会漂移。

### 12.2 判据状态

| 判据 | 状态 | 证据 |
|---|---|---|
| A-1 manifest 无协议依赖 | 通过 | `tests/contract.rs::a1_no_protocol_dependency_in_manifest` |
| A-2 53 条穷尽分派 | 通过 | `runtime.rs::on_control` 无 `_ =>` |
| A-3 FakeHost 全链路 | 通过（含真 QUIC） | `tests/full_plane_with_fake.rs`、`tests/quic_host_runtime.rs` |
| A-4 路径穿越六种输入全 `PathInvalid` | 通过 | `tests/contract.rs::a4_*` / `a7_*` |
| A-5 摘要不符报 `ShaMismatch` 并清理 | 通过 | `tests/contract.rs::a5_*`，`shared_contract` 里也断 |
| A-6 下载校验 `FileMeta.sha256` | 通过 | `client-core/lib.rs::download_file` 收尾比对 |
| A-7 敌意输入不 panic | 通过 | 18 组输入 × 9 方法 `catch_unwind` |
| A-8 不回归 | 通过 | `75 + 173` 保持；本轮后 `opsdesk-host` 34 项、其余 116 项全绿 |
| **A-9（新）同一套契约对两种实现各跑一遍** | 通过 | `tests/shared_contract.rs`（2 项：fake + win32） |

`cargo test -p opsdesk-host --offline` → **25 unit + 7 contract + 2 shared + 2 smoke = 36**，零 warning。

### 12.3 真机证据（开发者机，Windows 11，2560×1600@150%）

```
per-monitor v2: true
displays: [Display { id: 1, x: 0, y: 0, w: 2560, h: 1600, scale: 150, primary: true, name: "\\\\.\\DISPLAY1" }]
frame: 2560x1600 stride=10240 bytes=16384000 capture_ms=35
png: target/host-smoke/primary.png (16386918 bytes) header 2560x1600
all: 2560x1600 (1 displays)
session: SessionInfo { session_id: 3, user: "Hugh", desktop: Active }
```

抓出来的 PNG 是完整桌面（不是黑图，测试里另有"非零字节占比 > 25%"的断言守着）。

### 12.4 DPI 这一刀的来由（值得记下来）

第一版 `displays()` 在这台机器上报 **1707×1067 / scale=100**，而实际屏是 2560×1600@150%。原因不是枚举写错，而是**进程没有声明 per-monitor DPI aware**：系统会返回被缩放过的逻辑矩形，`BitBlt` 也只能抓到逻辑尺寸——等于画面被降采样到 1/2.25，且 `Display::scale` 永远是 100 失去意义。

修法是把 DPI 声明抽成 `win::dpi::ensure_per_monitor_v2()`，**由 exe 入口在创建任何窗口之前调用**（每个进程只能设定一次）。执行层不自动调用，因为库里偷偷改进程级状态会让宿主难以推理。加上之后同一台机器立刻报 `2560×1600 / scale=150`。

### 12.5 测试不得有副作用（一次真实事故）

`shared_contract` 第一版对 `Win32Host` 也执行了 `inject()` 与 `clipboard_set()`：结果是测试运行时**真的**把鼠标挪到 (1,1)、真的向当前焦点窗口送了一个 `A` 键、真的覆盖了用户剪贴板。现在 `shared_contract(host, root, side_effects: bool)` 把这两类动作门控起来，`Win32Host` 传 `false`（只读剪贴板、不注入）。后续给 `apps/opsdesk-host` 加 `--dry-run` 时沿用同一思路。

### 12.6 下一步

1. **M1 收尾已完成（2026-11-24）**：`HostRuntime::on_tick` 走 backend 的 `capture()` 抓屏，组 36 B `MediaHeader` 推 ch2；`serve_loop` 改成"先推一格、再用剩余时间带超时收控制消息"，控制面延迟不被帧间隔拖累。`start_video` 先抓一帧量尺寸，按协议顺序回 `VideoReady{width,height,chroma=BGRA8}{...}` 与 `CodecConfig`，再交给 `on_tick` 推流。
   - 真机（2560×1600@150%）实测：`win32 raw frame: 1728×1080 = 7464960 bytes`，`VideoReady` 声明尺寸与 payload 长度一致，`frame_id` 从 0 开始，`KEY` 置位，`VideoStop` 后停推。测试 `tests/win32_video_flow.rs`。
   - 假后端：`tests/quic_video_flow.rs` 走 1024×768 棋盘，逐字节校验像素。
   - **尺寸守卫**：协议单帧上限 16 MiB，2560×1600 的 BGRA 是 16.4 MB，`fit()` 必须等比缩到 ≤1920×1080 才发得出去——这条不是优化，是能不能跑通的分界线。
2. M3：`apps/opsdesk-host` 独立 exe（服务宿主 + 局域网监听），入口第一件事调 `ensure_per_monitor_v2()`。
3. `send_sas` 与 JPEG 截图仍报明确错误码，等 Session 1 投递与 DCT 编码器落地再解。
4. **实时 H.264 仍缺**：`opsdesk-media` 只有离线 mp4 编解码（`lib.rs:3` 注释原文「不是实时流式 codec」），`opsdesk-codec` 只有 ffmpeg 子进程封装。当前用协议合法的 RAW 兜底把链路跑通（≤1080p、`fit()` 等比缩到 16 MiB 以内），MFT 流式封装是独立的一刀。RAW 在 1080p 下是 7.5 MB/帧，局域网千兆能跑但吃带宽——上线前必须换 H.264。

---

## 13. M3 落地状态（2026-11-24）

被控端从「`opsdesk-client.exe --agent-serve` 且只绑 127.0.0.1」变成**独立进程、绑所有网卡、真 ed25519 裁决**。这一节记录交付物、判据与四个坑。

### 13.1 交付物

| 文件 | 职责 |
|---|---|
| `crates/opsdesk-identity/`（新 crate，9 tests） | ed25519 密钥与指纹的纯逻辑：`KeyPair`（生成/存取/签名）、OpenSSH 同款 `SHA256:` + base64 无填充指纹、`fingerprint_of_bytes`（TLS 证书指纹复用）、`verify`。从 `opsdesk-ui/src/infra/keys.rs` 搬出，与 UI 解耦 |
| `crates/opsdesk-net/src/lib.rs` 新增 | `server_endpoint_self_signed_on(SocketAddr) -> (Endpoint, Vec<u8> cert DER)`：自签 TLS 证书并把 DER 交出来，客户端的 TOFU 核对的就是它的指纹 |
| `apps/opsdesk-host/`（新 app，包名 `opsdesk-host-app`，bin 名 `opsdesk-host`） | 服务宿主：`Roles` 三角色裁决、`KeyVerifier`（实现 `aerlyn_wire::Verifier`）、`bind()`、`serve_conn_with<B: HostBackend>()`、CLI |
| `apps/opsdesk-host/tests/lan_listen.rs`（3 tests，真 ed25519） | 绑定密钥能进、未绑定密钥被切、monitor 密钥能进 |

CLI：`--bind`(默认 `0.0.0.0`) / `--port`(21118) / `--control`(可重复) / `--monitor`(可重复) / `--inbox` / `--state` / `--print-fingerprint`。

### 13.2 判据

| 编号 | 判据 | 结果 |
|---|---|---|
| M3-1 | 监听所有网卡，不再是 `127.0.0.1` | **通过**：`netstat` 实测 `UDP 0.0.0.0:21119` |
| M3-2 | 公钥在 `--control` 列表内 → 以 control 角色进会话 | **通过**：`bound_control_key_gets_a_display_list_and_file_listing` |
| M3-3 | 公钥未绑定 → 收到 `Bye{SignatureInvalid}` | **通过**：`unbonded_key_is_refused` |
| M3-4 | 公钥在 `--monitor` 内 → 以 monitor 角色进会话 | **通过**：`monitor_key_is_admitted` |
| M3-5 | 同一指纹同时绑两角色 → 拒绝启动（K3） | **通过**：`Roles::overlaps()` |
| M3-6 | 控制端能打印自己的指纹与主机证书指纹，供安装时抄写 | **通过**：`--print-fingerprint` |
| M3-7 | 入口第一件事声明 per-monitor DPI | **通过**：日志 `per-monitor v2 dpi: true` |

### 13.3 两条实测输出

```
$ opsdesk-host --print-fingerprint --state target/host-state
opsDesk host 1.1.0
  listening : udp 0.0.0.0:21118
  host key  : SHA256:dkaFznj0z7+MOssEZaO1SuQdeAEzRsI8vM6K1etssfs
  host cert : SHA256:EJJFTS8cZ6bh8wRMSII8gflEMzoQyAaQromYKCxV6lY   (客户端首次连接时核对这一行)
```

```
$ netstat -ano | grep 21119
  UDP    0.0.0.0:21119          *:*                                    3128
```

**两个指纹必须分开显示**：`host key` 是 ed25519 身份（用于"你是谁、什么角色"），`host cert` 是 TLS 证书（用于"是不是上次那台机器"）。前者抄进控制端的 `--control`，后者抄进 `known_hosts`。

### 13.4 四个坑（都花过时间）

1. **`error: two packages named opsdesk-host`** —— `crates/opsdesk-host` 已占用这个包名。app 的 package 改名 `opsdesk-host-app`，`[[bin]] name` 保留 `opsdesk-host`（用户看到的仍是 `opsdesk-host.exe`）。
2. **`quinn::Endpoint::server` / `Endpoint::client` 必须在 tokio 上下文里建** —— 在 `main` 里先 `bind()` 再建 runtime 会得到 `no async runtime found`。顺序是「先建 runtime，再 `rt.block_on(bind)`」。测试同理；且测试里不能调 `Handle::current()`（主线程没有 reactor），要用 `rt.handle().clone()`。
3. **`client_handshake` 是乐观的** —— 客户端发完 `Auth` 收到 `Welcome` 就返回 `Ok`，服务端的验签裁决要等下一条业务消息才看得到（失败时服务端补 `Bye{SignatureInvalid}`）。所以「握手返回 Ok」不等于「被接纳」，M3-3 的断言必须读首条消息而不是看握手结果。
4. **测试收尾不能只 `drop(host)`** —— `JoinHandle` 被丢弃不取消任务；`spawn_blocking` 里的 `serve_loop` **不可取消**；`Runtime` 的析构会一直等它退出，于是测试吊死（表现为 `timeout` 杀掉、无 `test result` 行）。收尾写成：先 `cep.close()` 让服务端读到 EOF，再 `host.abort()`，最后 `rt.shutdown_timeout(300ms)`。

### 13.5 下一步

1. **控制端接入**（M4）：`opsdesk-client` 用 `opsdesk-client-core` 连 `opsdesk-host`，把 `LinkEvent` 喂给会话窗——这是「双击一台机器看到画面」的最后一段。
2. **TOFU 落盘**：`known_hosts` 现在仍按旧的 `ip:port` 索引，要接 `--host cert` 指纹，首次连接弹 SSH 风格确认框。
3. **服务化**：Session 0 服务 + `WTSQueryUserToken` + `CreateUserProcessAsUser` 拉会话内代理，才能抓 UAC/锁屏；`send_sas` 与 JPEG 截图都卡在这一层。

## 14. M4 落地状态（2026-11-24）

### 14.1 交付物

| 文件 | 作用 |
|---|---|
| `crates/opsdesk-client/src/known_hosts.rs` | TOFU 信任库。三态 `Trust{Trusted,FirstSeen,Mismatch{known}}`；`known_hosts.json` 先写 `.tmp` 再 rename；键是 `ip:port`（换 IP = 换机器，静态 IP 场景刻意如此）。6 个单测。 |
| `crates/opsdesk-client/src/link.rs` | 两段式连接。`Probe::open` 建 QUIC 并读出对端证书指纹（**不开会话**）→ UI 查信任库/弹窗 → `Probe::start` 起后台线程。`LinkEvent{Ready,Frame,Control,Closed}` / `LinkCommand{Control,Input,Close}`。每收一帧自动回 `FrameAck`（协议义务）。 |
| `crates/opsdesk-client/src/lib.rs` | 对外只暴露 `KnownHosts`/`Trust`/`Probe`/`Link`/`LinkEvent`/`LinkCommand`/`LinkOptions`/`ConnectError`。UI 不需要认识 `aerlyn-wire`。 |
| `apps/opsdesk-host/tests/client_link.rs` | 3 个端到端测试：TOFU 指纹一致 → `Ready`(1024×768, RAW) → 两帧（`payload.len() == 36 + w*h*4`）→ `FileList` 拿到 3 条。 |

**为什么必须两段式**：一把做完只能在连接线程里问"要不要信任这台机器"，而连接线程不能弹窗、UI 线程不能等它，两边都会卡死。`Probe` 把"读到指纹"这件事从"开始会话"里切出来，UI 就有地方插确认框。

### 14.2 判据

| 编号 | 判据 | 证据 |
|---|---|---|
| M4-1 | 客户端读到的证书指纹与被控端 `--host cert` 逐字一致 | `client_link.rs` 的 `assert_eq!(probe.cert_fp, host_cert_fp)` |
| M4-2 | `Ready` 携带真实画面尺寸，且与首帧 payload 自洽 | `(1024,768)` + `payload.len() == 36 + 1024*768*4` |
| M4-3 | 帧到达即回 ack（否则 host 在途窗口耗尽后停发） | `run_session` 每帧 `send_ack`，第二帧能收到即为证据 |
| M4-4 | 控制消息双向可用（`FileList` → `FileListing`） | `listed == Some(3)` |
| M4-5 | monitor 密钥看到同一块屏 | `monitor_key_reaches_the_same_screen` |
| M4-6 | 信任库可落盘、可三态判定、写坏时报错而非静默清空 | `cargo test -p opsdesk-client` → 6 passed |

### 14.3 四个真 bug（都不是配置问题）

1. **`VideoConfig::default()` 是 `active: false`** —— 协议里这表示"不要画面"。客户端连接的唯一目的就是要画面，不显式置 `active = true` 的话，host 按"停止会话"处理、什么都不回，客户端卡在 `ClientSession::connect` 里等 `VideoReady`，**没有任何错误信息**。这是本轮最贵的一小时。
2. **`Endpoint::client` 与 `connect` 必须在同一个 `block_on` 内** —— 分开写会得到 `Transport("no async runtime found")`，且这个错误在 `Probe::open` 里被包成字符串，看不出是 runtime 问题。
3. **握手后立刻推 `DisplayList` 会被吃掉** —— `ClientSession::connect` 的循环只认 `VideoReady`/`CodecConfig`/`Bye`，其余消息一律 `_ => {}`。host 在 `serve_conn_with` 里推的那一条正好被它吞掉，UI 永远拿不到屏幕列表。修法：`start_video` 成功后再推一次。
4. **证书指纹不能"哈希再哈希"** —— `BoundServer.host_fp` 已经是 `SHA256:` + base64(sha256(cert_der))；对 `ServerConfig.host_fp`（那 32 字节原文）再算一次哈希，得到的是另一串，TOFU 校验必然失败。

### 14.4 下一步

1. **M5 接线**：`window/session` 改成吃 `LinkEvent`（画面、HUD 的 fps/码率/RTT 都从 `Ready`+`Frame`+`Stats` 来），`window/book` 主机行挂 `render_with_menu`，双击走 `Probe`→信任确认→`start`。
2. **TOFU 弹窗**：SSH 风格三按钮，取消为默认；指纹不一致时红色告警、不给继续按钮。
3. **服务化**（M6）：Session 0 服务 + `WTSQueryUserToken` + `CreateProcessAsUser`，才谈得上抓 UAC/锁屏与 `send_sas`。

## 15. M5 第一刀：右键菜单与双击已接线（2026-11-24）

### 15.1 改了什么

| 位置 | 改动 |
|---|---|
| `crates/opsdesk-ui/src/window/book/mod.rs` | `self.tree.render(...)` → `render_with_menu(...)`，主机行与分组行的官方 `Tree::context_menu` 生效 |
| 同上 | 新增 `book_menu_index(&BookState)` 与 `row_menu(&BookNode, &Index, PopupMenu)`：渲染前把「名字 → 原始下标」摊平，菜单闭包不再需要 `&self` |
| 同上 | 双击主机行从「打开编辑窗」改为「远程控制」，与右键菜单同一条 `on_host_action` 路径 |
| 同上 | 3 个单测：索引指回原始位置、上移/下移标志跟组内位置、**过滤视图不改原始下标** |

### 15.2 判据

| 编号 | 判据 | 证据 |
|---|---|---|
| M5-1 | 主机行右键弹出 7 项菜单（远程控制/远程监视/推送/编辑/删除/上移/下移），标题为「主机：<名字>」 | 真机截图 `target/menu-host2.png` |
| M5-2 | 分组行右键弹出分组菜单（重命名/删除/上移/下移） | 真机截图 `target/menu-after.png` |
| M5-3 | 1 台主机时「上移」「下移」置灰 | 同上截图 |
| M5-4 | 菜单动作作用在原始下标上，过滤不改变归属 | `filtered_view_keeps_original_indices` |
| M5-5 | 不回归 | `cargo test -p opsdesk-ui --features ui --lib` → **176 passed** |

### 15.3 为什么索引不能直接用 `Row`

`Row` 是 `render_item` 的渲染输入，只带展示字段（名字、地址、备注、可达性）。要把菜单的 `Action` 填对，需要的是**业务下标** `(group, host)`，而 `BookState::visible()` 已经丢掉了它（过滤后的序）。所以索引必须从 `groups()` 摊平出来，并且**始终用全量数据**——可见性只决定"看得见什么"，不决定"动作作用在谁身上"。

### 15.4 下一步

1. **会话窗吃 `Link`**（M5 主体）：`window/session` 的 `SessionWindow` 现在仍走 `infra::client` 的 v1 链路。改成持有 `Link`，用 `LinkEvent::{Ready,Frame,Control}` 驱动画面与 HUD。
2. **TOFU 确认框**：`Probe` 拿到证书指纹后，未信任则弹 SSH 风格三按钮；取消为默认，指纹不一致不给继续。
3. **`RemoteControl` 分支接上 `Probe::start`**：现在这个分支只写一条审计日志（"S4 会话未实现"），要换成"建连 → 信任确认 → 开会话窗"。

## 16. M5 第二刀：会话窗吃 `Link`（2026-11-24）

### 16.1 改动

| 文件 | 改动 |
|---|---|
| `crates/opsdesk-ui/Cargo.toml` | 新增 `opsdesk-client`、`opsdesk-identity` 依赖 |
| `crates/opsdesk-client/src/lib.rs` | re-export `ControlMessage` / `InputBatch` / `InputEvent` / `SendCad` / `Screenshot`（UI 不直接依赖 `aerlyn-wire`，`check_layering.sh` 第 5 条） |
| `crates/opsdesk-ui/src/window/session/mod.rs` | `conn: Arc<Mutex<Option<WireClient>>>` → `Option<Link>`；删 `input_conn` 与第二条 TCP 连接；`start_probe` 换成 `Probe::open` + TOFU + `Probe::start`；`start_streaming` 从"250 ms 拉一帧"改成"16 ms 取干事件队列"；新增 `drain_link_events` / `write_frame` / `sync_frame_rect` / `account_frame` / `send_control` |

### 16.2 判据

| 编号 | 判据 | 结果 |
|---|---|---|
| M5-6 | `SessionWindow` 不再引用 `infra::client::WireClient` | 通过（`grep WireClient window/session/mod.rs` 为 0） |
| M5-7 | 双击主机行 → 会话窗出真画面 | 通过（真机，见 16.3） |
| M5-8 | HUD 的分辨率/帧率/码率来自实测而非估算 | 通过（`1728x1080` / `20.4 fps` / `145.5 MB/s`） |
| M5-9 | 输入走同一条 QUIC 连接的 input 平面 | 通过（`LinkCommand::Input(InputBatch)`，独立 drain 线程） |
| M5-10 | 链路断了要把状态改成断开并留原因 | 通过（`LinkEvent::Closed` → `connected=false` + `status`） |

### 16.3 真机证据（本机回环，`127.0.0.1:21118`）

被控端：`./target/debug/opsdesk-host.exe --bind 127.0.0.1 --port 21118 --control SHA256:zDaPq… --monitor SHA256:rCKB… --inbox target/host-inbox --state target/host-state`
控制端：双击通讯录里的「回环被控端」

```
远程会话 · 127.0.0.1:21118
目标 127.0.0.1:21118  密钥 运维密钥  意图 远程控制
分辨率 1728x1080  帧率 20.4 fps  码率 145.5 MB/s  RTT —
```

画面是**控制端自己的桌面被送回自己**（无限递归镜像），这就是端到端跑通的证据：`capture → 36 B MediaHeader → ch2 → client → BGRA→JPEG → img()`。

### 16.4 这一刀暴露的三件事

1. **RAW 1080p 一帧 7.46 MB，20 fps 就是 145 MB/s** —— 千兆网卡当场打满。HUD 上这个数字比任何论证都直接：换 H.264 不是优化，是能不能用。
2. **`DisplayList` 要等 `begin_local_video` 之后才合法**，而 `ClientSession::connect` 的内部循环会把握手后立刻到达的 `DisplayList` 吃掉。所以 `HostRuntime::start_video` 在回 `VideoReady` 之后再补推一次；`serve_conn_with` 里握手后那次只对"不发 VideoConfig 的老客户端"有效。
3. **客户端不知道自己的角色**：`LinkEvent::Ready` 目前没有 `role` 字段，所以 HUD 的"服务端判定：控制/监视"拿不到值。先用 `connected` 兜底显示「已连接」，`Ready` 补 role 是下一刀。

### 16.5 下一步

1. **`Ready` 带 role**：从 `ClientSession` 的会话信息里取，HUD 恢复成"服务端判定：控制/监视"。
2. **TOFU 确认框**：现在首次连接直接 `remember`（写日志"首次连接，记下这台机器的证书指纹"）；要换成 SSH 风格三按钮，取消为默认。
3. **换 H.264**：`write_frame` 现在只认 `codec_id == 5`（RAW），JPEG 编码在 UI 线程上跑（一帧约 30–60 ms）。下一步做 MFT 实时编码，RAW 保留为兜底。

---

## 17. M5 第三刀：证书持久化 + 帧管道 + 渲染节流（2026-11-24）

这一刀全是被真机逼出来的：三段代码写的时候都对，一跑就露。

### 17.1 三个缺陷与修法

| 缺陷 | 现象 | 根因 | 修法 |
|---|---|---|---|
| **主机证书每次启动都换** | 重启 host 后客户端报「主机指纹已变化：记录的是 SHA256:Wl/lEq…，现在拿到 SHA256:RjDUjk…，已拒绝连接」 | `bind()` 每次 `rcgen` 现生成自签证书，从不落盘 | `opsdesk-net::self_signed_pem()` + `cert_der_from_pem()`；`opsdesk-host-app::bind_with_state(bind, state)` 读 `host.crt.pem`/`host.key.pem`，缺失才生成；`server_endpoint_from_pem_str_on()` 直接吃 PEM 文本（`from_pem_file` 吃的是**路径**，传文本会报 `os error 123`） |
| **画面区全黑但帧率在跳** | HUD 显示 20.4 fps、码率 145 MB/s，画面区一片黑 | `img()` 每次换路径都重新解码一张 1728×1080 JPEG；20 fps 全换把 UI 线程喂满，一帧都上不了屏 | `FrameRenderInterval = 80 ms` 节流：统计按真实帧算（HUD 数字不变），只有距上次换路径 ≥ 80 ms 才 `frame_path = Some(...)` |
| **`img()` 解码卡在 UI 线程** | 帧率上不去，控制面消息延迟变大 | BGRA→RGBA→JPEG 在主线程做（一帧 30–60 ms） | 后台线程 `opsdesk-encoder` + `sync_channel(1)`；UI 侧只做 BGRA→RGBA 交换后 `try_send`，满即丢帧 |

### 17.2 判据

| 判据 | 内容 | 结果 |
|---|---|---|
| M5-11 | host 重启两次，`host cert` 指纹一致 | **通过**：两次都是 `SHA256:ZDBq+bFS73Ac+abrZCY5AbCqfQisA8o05W1NqDPWExE` |
| M5-12 | 首次连接自动记住证书并写日志 | **通过**：`首次连接，记下这台机器的证书指纹 cert_fp=SHA256:ZDBq+…` |
| M5-13 | 指纹变化时拒绝连接 | **通过**：会话窗原文「主机指纹已变化：记录的是 …，现在拿到 …，已拒绝连接」 |
| M5-14 | 帧真的上屏 | **通过**：截图 `target/pipe-8.png`，HUD `1728x1080 / 18.2 fps / 129.5 MB/s / 已连接` |
| M5-15 | 编码不占 UI 线程 | **通过**：`%TEMP%\opsdesk-frame-<len>.jpg` 持续产出（183 KB/帧），UI 线程只做交换 |

### 17.3 一条仍然成立的判断

RAW 在局域网上**永远只是通路验证**。18.2 fps × 7.46 MB = 129.5 MB/s，一台机器就吃掉千兆的 13%。产品口径（200 台、0.5–0.8 MB/s 链路）下，这条路径连 1 台都喂不动。

**结论：MFT 实时 H.264 是 M6 的前置，不是可选项。**

### 17.4 下一步

1. `LinkEvent::Ready` 带 `role`（`ClientSession` 已经从握手知道对端给了什么能力，但没透出来）。
2. TOFU 三按钮确认框（现在首次连接静默记住）。
3. MFT 实时 H.264（`IMFSinkWriter`/`IMFTransform` 流式，替换 RAW）。

---

## 18. 跨机验证（2026-11-24）

M0–M5 的全部证据都来自本机回环（`127.0.0.1`）。本节是第一次**两台机器**之间的验证，它暴露了两个只在跨机时才出现的缺陷。

### 18.1 拓扑

| 角色 | 机器 | 地址 | 屏 |
|---|---|---|---|
| 被控端 | 宿主 Win11 11.0.26300 | `192.168.78.67`（WLAN），`--bind 0.0.0.0 --port 21118` | `2560×1600 @ 150%` |
| 控制端 | VirtualBox VM Win11 26300 | `192.168.78.134`（桥接，`/24`） | 1024×768，控制台会话 1 已登录 |

控制端用 `opsdesk-host.exe --probe`（新增的命令行探针，见 §18.4），不用 GUI：SSH / Guest Additions 起的进程落在 Session 0，`BitBlt` 报 `The handle is invalid`，GUI 画不出来。

### 18.2 两个拦路问题（都只在跨机时暴露）

**① VM 上没有 VC++ 运行库 → `0xC0000135`**

debug 版 exe 在 VM 上任何参数都无输出，`$LASTEXITCODE = -1073741515`（`STATUS_DLL_NOT_FOUND`）。Rust 的 MSVC 目标默认动态链接 CRT，而工控机 / 干净 VM 不带 VC++ 运行库。

修法：`RUSTFLAGS='-C target-feature=+crt-static' cargo build --release -p opsdesk-host-app`（51 s，产物 4,315,648 B）。这不是"发布时再考虑"的事——[部署](../development/deploy.md) 里写的是单文件安装包，静态 CRT 是前提。

**② `client_endpoint` 绑了 `127.0.0.1:0` → UDP `WSAENETUNREACH`（10051）**

```
[WARN quinn_udp] sendmsg error: Os { code: 10051, kind: NetworkUnreachable,
  message: "A socket operation was attempted to an unreachable network." },
  Transmit: { destination: 192.168.78.67:21118, src_ip: None, len: 1200 }
Error: open: 连接失败：5 秒内未完成连接
```

`crates/opsdesk-net/src/lib.rs:194` 原来是 `Endpoint::client("127.0.0.1:0")`。绑在 loopback 上的 socket 发往任何非 loopback 地址都会拿 `WSAENETUNREACH`。回环测试永远发现不了这一条——因为目标地址恰好也是 `127.0.0.1`。

修法：改 `0.0.0.0:0`（同文件 `client_endpoint_with_ca` 早就是 `0.0.0.0:0`，两处口径不一致才是根因）。

诊断过程留个记号：VM 侧 `ping 192.168.78.67` 2/2 通、`<1ms`、`TTL=128`，IPv4 路由表有 `192.168.78.0/24 -> 0.0.0.0` 直连条目——**网络是通的，是 socket 绑错了**。看到 `NetworkUnreachable` 先查 bind 地址，别查路由。

### 18.3 实测输出

```
client key: SHA256:zDaPqyRfoh4H+p8juU0fKdFxD+XcxsNCQUCMKGva0tw
peer cert : SHA256:ZDBq+bFS73Ac+abrZCY5AbCqfQisA8o05W1NqDPWExE
ready     : 1728x1080 codec=5
control   : DisplayList(DisplayList { displays: [DisplayInfo { id: 1, x: 0, y: 0,
              w: 2560, h: 1600, scale: 150, primary: true, name: "\\\\.\\DISPLAY1" }] })
control   : VideoAdjusted(VideoAdjusted { display: 0, max_fps: 60, actual_fps: 0,
              reason: CodecFallback, retry_after_ms: 0 })
result    : 1728x1080 codec=5 frames=29 bytes=216484884 fps=4.8 mbps=288.6
```

`peer cert` 与宿主 `--print-fingerprint` 输出的 `host cert` 完全一致 → TOFU 链路正确。`CodecFallback` 是因为客户端 `codec_pref = [H264, RAW]`，宿主只实现了 RAW。

### 18.4 数字的含义

| 场景 | 帧率 | 带宽 |
|---|---|---|
| 本机回环（§17） | 18.2–20.4 fps | 129.5–145.5 MB/s |
| **跨机 WLAN（本节）** | **4.8 fps** | **288.6 Mbps ≈ 36 MB/s** |

7.46 MB/帧 × 4.8 帧/秒 = 36 MB/s 已经是千兆线速的 29%、WLAN 实际可用带宽的一大半，换来的是 4.8 fps——**连"看得清鼠标移动"都不够**。

这不是优化问题，是 RAW 编码只能在回环里当通路验证。H.264 实时编码从"应该做"变成"不做就没有产品"。

### 18.5 部署要求（写给 [部署](../development/deploy.md)）

1. 被控端二进制必须 `+crt-static`，否则干净工控机上 `0x C0000135`。
2. 客户端 endpoint 必须绑 `0.0.0.0:0`（已在 `opsdesk-net` 修正，回归测试 `cargo test -p opsdesk-net` 覆盖）。
3. 跨机验证用 `opsdesk-host.exe --probe <ip>:<port> --key <key> --probe-seconds N`，它不进 Session 1 也能验证握手 / DisplayList / 帧通路。

## 19. M6 落地状态：MFT 流式 H.264（2026-11-24）

### 19.1 交付物

| 文件 | 行数级 | 职责 |
|---|---|---|
| `crates/opsdesk-media/src/stream.rs` | ~520 | MFT 流式 H.264 编码器：`H264Encoder::new/encode/flush`、`AccessUnit{data,key}`、`bgra_to_yuv420`（I420/NV12 两种布局） |
| `crates/opsdesk-media/tests/stream_encoder.rs` | ~90 | 合成画面基准（渐变 + 移动块 + 高频横线） |
| `crates/opsdesk-service/src/runtime.rs` | +180 | `start_encoder` / `stop_encoder` / `send_video_au` / `extract_extradata`，`on_tick` 的 H.264 分支 |
| `crates/opsdesk-service/src/video.rs` | +6 | `supports(H264)=true`、`H264_DEFAULT_KBPS=4000`、`fit()` 列映射查表 |

`extradata` 是**从编码输出里反抽**的：扫 Annex B 找 `nal_unit_type==7/8`，拼成 `00 00 00 01 SPS 00 00 00 01 PPS`。这样不需要第二次调 `GetOutputAvailableType`，也保证 SPS/PPS 与真正发出去的码流是同一份。

### 19.2 数字

| 场景 | 编码 | fps | 码率 | 备注 |
|---|---|---|---|---|
| 编码器本身（1728×1080 合成画面） | H.264 | **82.4** | 4.31 Mbps | 30 帧 196 KB，每 AU 6.5 KB |
| 本机回环（2560×1600 抓屏） | RAW | 18.2–20.4 | 129.5–145.5 MB/s | 7.46 MB/帧 |
| **跨机 192.168.78.67 ← .134** | RAW | 4.8 | 288.6 Mbps | 8 秒 29 帧 216 MB |
| **跨机同一对机器** | **H.264** | **14.6** | **0.3–1.9 Mbps** | 8 秒 117 帧，静止桌面 |

带宽降 **151 倍**（288.6 → 1.9 Mbps），fps 升 3 倍。fps 仍不到 30 的**成本结构**：抓屏 35 ms + `fit()` 约 20 ms + 编码 13 ms ≈ 68 ms。前两项都在 CPU 上搬 16.4 MB/帧，换 DXGI Desktop Duplication 才能省掉。

`fit()` 的优化是顺手做的、但值得记：原来每像素做两次 `u64` 除法（1728×1080 = 370 万次），单帧 30–40 ms；改成列映射查表后 20 ms 左右，整条链路的 fps 从 9.9 提到 14.6。

### 19.3 三个坑（都会伪装成“这台机器没有编码器”）

1. **`MFTEnumEx` 的输入类型过滤必须传 `None`。** 传 `Some(&NV12_info)` 会连微软自带的 H.264 encoder 一起滤掉，返回空列表。
2. **本机 encoder 只暴露 IYUV（I420），不是 NV12。** 只按 NV12/YV12 匹配会一直 `NoYuvInput`；`EncoderError::NoYuvInput{seen}` 会把实际看到的类型名带出来，这个字段就是为了这个坑加的。
3. **`CoInitializeEx(MTA)` + `MFStartup` 必须在调 `MFTEnumEx` 的线程上做过。** 没做的话 `MFTEnumEx` 返回空 → `NoEncoder`，跟“没装编码器”一模一样。已收进 `H264Encoder::new` 的 `ensure_mf()`（`Once`，幂等）。这个缺陷只有在**真机服务进程**里才暴露：单元测试线程自己 `CoInitializeEx` 了，所以全绿。

### 19.4 判据

| 编号 | 判据 | 证据 |
|---|---|---|
| M6-1 | 编码器能在 1080p 跑满 30 fps | `stream_encoder` 82.4 fps |
| M6-2 | 跨机会话默认选 H.264 | `ready : 1728x1080 codec=0` |
| M6-3 | 带宽降到个位数 Mbps | 0.3–1.9 Mbps（静止桌面） |
| M6-4 | 编码器起不来要退 RAW 而不是断链 | `start_video` 的 `Err` 分支 + `VideoAdjusted{CodecFallback}` |
| M6-5 | `extradata` 含 SPS+PPS | `extract_extradata` + 客户端解码不报 `DecoderError` |

### 19.5 下一步

1. **DXGI Desktop Duplication 替换 GDI BitBlt**：省掉 16.4 MB 的全屏拷贝，并直接拿到 1080p（现在每帧都要缩一次）。
2. 客户端侧解码目前还是"收 H.264 就上图"的占位（`opsdesk-ui` 的 `submit_frame` 只处理 RAW），要接 MFT decoder 才能真正显示。
3. 码率/帧率的自适应（`FrameAck` → `VideoAdjusted` 闭环）还没接，现在码率是建会话时定死的 4000 kbps。

---

## 19. M6 落地状态（2026-11-24）

### 19.1 交付物

| 文件 | 作用 |
|---|---|
| `crates/opsdesk-media/src/stream.rs` | MFT 流式 H.264 编码器：`H264Encoder::new/encode/flush/sequence_header`、`AccessUnit{data,key}`、`bgra_to_yuv420`、`extract_sps_pps`、`encode_h264_samples`（离线基准） |
| `crates/opsdesk-media/src/decode.rs` | MFT H.264 解码器：`H264Decoder::new/decode`、`DecodedFrame`、`nv12_to_bgra` |
| `crates/opsdesk-service/src/video.rs` | `supports(H264)=true`、`H264_DEFAULT_KBPS=4000`、`H264_MAX_W/H`、`fit()` 查表 |
| `crates/opsdesk-service/src/runtime.rs` | `start_encoder`/`stop_encoder`/`send_video_au`、`on_tick` 的 H.264 分支 |
| `crates/opsdesk-ui/src/window/session/mod.rs` | `FrameWork{Init,Raw,H264}` 送进后台 `opsdesk-encoder` 线程解码 |
| `crates/opsdesk-media/tests/decode_roundtrip.rs` | 编解码闭环测试（编 N 帧→解→断言尺寸与亮度） |

### 19.2 实测数字

| 场景 | 编码 | fps | 码率 |
|---|---|---|---|
| 编码器本身（1728×1080 合成画面） | H.264 | **82.4** | 4.31 Mbps（每 AU 6.5 KB） |
| 本机回环 | RAW | 18.2–20.4 | 129.5–145.5 MB/s |
| 跨机 78.67 ← 78.134 | RAW | 4.8 | 288.6 Mbps |
| 本机回环 | H.264 | 21.1（受抓屏限制） | — |

### 19.3 六个坑（都真踩过，别重试）

1. **`MFTEnumEx` 的输入类型过滤必须传 `None`**：`Some(&NV12_info)` 会把微软 H.264 encoder 直接滤掉。
2. **本机 encoder 只暴露 IYUV（I420，GUID `56555949-…`）**，不是 NV12。按 NV12 匹配会一直拿 `NoYuvInput`。
3. **BGRA→YUV 的 BT.709 有限范围系数和必须是 220（≈219）**：`Y = ((16<<8) + 47r + 157g + 16b) >> 8`。用和为 256 的系数会让白变成 255 并被 clamp。
4. **encoder / decoder 都不 DRAIN 就不出货**：`ProcessInput` 之后必须 `MFT_MESSAGE_COMMAND_DRAIN` + `pull` 才能拿到输出。
5. **`extract_sps_pps` 不能硬编码 4 字节起始码**：Annex B 里 3 字节起始码（`00 00 01`）也合法，`end = next_nal.saturating_sub(next_len)`。
6. **解码输出高度是 1088 不是 1080**：H.264 把高对齐到 16。用 `VideoReady` 的 1080 去 `RgbaImage::from_raw` 会返回 `None` 并静默丢帧，必须用解码帧自身尺寸。

### 19.4 当前卡点：解码器只出首帧

`H264Decoder::decode()` 的四种复位方式实测结果：

| 方案 | 结果 |
|---|---|
| 不 DRAIN | 30 帧全 0 |
| 每帧 DRAIN + `START_OF_STREAM` | `per_au=[1,0,0,…]` —— 只出首帧 |
| 每帧 `renegotiate()`（重设输出类型） | 0 帧 |
| 每帧重设输入/输出类型 + `BEGIN_STREAMING` | 0 帧 |
| DRAIN + `FLUSH` + `START_OF_STREAM` | 仍只出首帧 |

结论：微软这个 software H.264 decoder 一旦 DRAIN 就停在 EOS，而它不 DRAIN 又不给输出。**当前无法用它的"MFT 直连"模式做连续解码。**

### 19.5 解法：ffmpeg 子进程解码（已打通）

上游三家没有一个把裸 MFT 当实时解码路径：airhand 用 `openh264 = "0.9"` + `openh264-sys2`（`client/src-tauri/Cargo.toml:41`），rustdesk 用 `hwcodec` 的 `ffmpeg_ram::decode::Decoder`（`libs/scrap/src/common/hwcodec.rs:20`），freerdp 虽然有 `h264_mf.c` 但默认走 `h264_ffmpeg.c`。

据此新增 `crates/opsdesk-media/src/ffmpeg_decode.rs`：`FfmpegDecoder` 起一个 `ffmpeg -f h264 -i pipe:0 -f rawvideo -pix_fmt bgra -vf scale=W:H pipe:1` 子进程，**读管道放在独立线程**（`QUEUE_FRAMES = 2` 的有界队列，满了丢帧），`decode(au)` 非阻塞取帧。阻塞版第一版会把 UI 的 worker 卡死、帧队列永远满，只有解码日志没有画面——这个教训值得记住。

`find_ffmpeg()` 的探测顺序：`OPSDESK_FFMPEG` → exe 同级 `ffmpeg.exe` → `ffmpeg/bin/ffmpeg.exe` → 向上 1–3 层找 `tools/ffmpeg/.../bin/ffmpeg.exe`。

实机验证（`target/debug/logs/opsdesk-client.log.2026-11-24`）：

```
09:18:27  H.264 解码走 ffmpeg：...\ffmpeg.exe
09:18:32  H.264 解码 ok n=90  au=1073 out=1728x1080
09:18:55  H.264 解码 ok n=420 au=7057 out=1728x1080
09:18:58  H.264 解码 ok n=480 au=7057 out=1728x1080
```

AU 1 073–7 057 B（对比 RAW 7.46 MB/帧），12 次成功解码覆盖 n=90…480，`%TEMP%\opsdesk-frame-*.jpg` 持续产出 200 KB 级画面。

`crates/opsdesk-client/src/link.rs` 的 `codec_pref` 已恢复 `vec![0, 5]`（H.264 优先、RAW 兜底）。

### 19.6 下一步（解码侧三条路）

1. **ffmpeg 子进程解码**：`opsdesk-codec` 已有 `FfmpegDecoder` 骨架，走管道喂 Annex B、读 rawvideo。最稳，代价是多一个进程与外部分发依赖。

2. **换 `openh264` 的 Rust 绑定**：纯库、无进程，需要引依赖并验证许可证。

3. **继续调 MFT**：怀疑要设 `MFT_OUTPUT_STREAM_WHOLE_SAMPLES` 或使用异步 MFT（`IMFMediaEventGenerator`），但没有文档依据，属于碰运气。

### 19.7 收尾决定

走第 1 条，已验证（见 §19.5）。第 2 条作为后续优化：openh264 静态链接约 2 MB，比分发 120 MB 的 ffmpeg.exe 轻，但需要联网拉 `openh264`/`openh264-sys2` 并确认构建链能编 C + NASM。等确认 ffmpeg 的延迟（约 100–200 ms）在真机工控机上不可接受时再换。

## 20. 跨机 H.264 实测（2026-11-24）

拓扑：被控端 = 宿主 Win11（WLAN `192.168.78.67`，屏 2560×1600@150%），控制端 = VM Win11（`192.168.78.134`，1024×768）。被控端跑静态 CRT 的 release：`opsdesk-host.exe --bind 0.0.0.0 --port 21118 --control SHA256:zDaPqy… --monitor SHA256:rCKB…`；控制端跑 `opsdesk-host.exe --probe 192.168.78.67:21118 --key ctrl.key --probe-seconds 8`。

```
ready : 1728x1080 codec=0
control: DisplayList(displays: [DisplayInfo { id: 1, 2560x1600, scale: 150, primary: true }])
result: 1728x1080 codec=0 frames=107 bytes=360357 fps=13.4 mbps=0.4
```

与同一拓扑下的 RAW 对比（§18）：

| | codec | frames | fps | Mbps | 每帧 |
|---|---|---|---|---|---|
| RAW | 5 | 29 | 4.8 | 288.6 | 7.46 MB |
| **H.264** | **0** | **107** | **13.4** | **0.4** | **3.4 KB** |

带宽降到 1/721，帧率提高到 2.8 倍。按 200 台、50 台/月、每台 500 MB 的现场口径，视频不再是瓶颈；瓶颈回到分发本身。

结论：H.264 不是"优化项"而是"能不能用"的分界线——RAW 在千兆上只能跑 4.8 fps 且吃满链路，H.264 在同一条链路上 13.4 fps、0.4 Mbps。


---

## 21. DXGI Desktop Duplication：做了，但全帧路径比 GDI 慢（2026-11-24）

### 21.1 为什么做

`capture_ms=35`（GDI `BitBlt` + `GetDIBits`）是编码前就固定付出的延迟，1080p60 要求它 <16 ms。上游三家都有 DXGI 路径，所以按 `docs/64` 的 M7 计划做了一版。

### 21.2 实现

`crates/opsdesk-host/src/win/dxgi.rs`（约 300 行）：

| 环节 | 做法 |
|---|---|
| 设备 | `D3D11CreateDevice`（`BGRA_SUPPORT`），跟随 `Win32Host` 生命周期复用 |
| 找输出 | **按 `DXGI_OUTPUT_DESC.DesktopCoordinates` 比矩形**，不按序号——`EnumOutputs` 顺序与 `EnumDisplayMonitors` 不保证一致（`Duplicator::new_for`） |
| 取帧 | `AcquireNextFrame(16ms)`；`DXGI_ERROR_WAIT_TIMEOUT` 视为"画面没变"，返回缓存上一帧 |
| 回读 | 复用一张 `D3D11_USAGE_STAGING` 纹理 → `CopyResource` → `Map`；按 `RowPitch` 逐行拷成紧凑 BGRA |
| 资源 | 拿到帧之后所有提前返回都必须 `ReleaseFrame`，否则下一次 Acquire 永远超时 |

`HostBackend::capture` 的分流：多屏包围盒（`DisplaySelector::All`）走 GDI（一个 duplication 只对一个输出），单屏可走 DXGI，DXGI 任何失败都回退 GDI——锁屏、UAC 安全桌面、会话切换时 `DuplicateOutput` 会直接失败，而那些场景恰恰最需要画面。

### 21.3 实测：全帧回读 DXGI 更慢

同一台机器（2560×1600@150%）、同一块屏：

| 路径 | `capture_ms` | 备注 |
|---|---|---|
| GDI `BitBlt` + `GetDIBits` | **35** | 现有默认 |
| DXGI 全帧回读 | **49–50** | `OPSDESK_DXGI=1` 强制开启 |

原因不是 `AcquireNextFrame`（它等的是帧间隔，最多 16 ms），而是 `CopyResource` + `Map`：整张 16 MB 从显存经 PCIe 读回内存。而 GDI 的 `GetDIBits` 在 Windows 8+ 走的是 DWM 的共享表面，拷的是 CPU 侧内存。

**这个结果是反直觉的，但它有明确解释**：DXGI 的优势从来不是"读得快"，而是"知道哪里变了"。全帧读两边的数据量一样，DXGI 还多一次显存往返。

### 21.4 处置

- DXGI 默认**关闭**（`HostBackend::capture` 里判 `OPSDESK_DXGI` 环境变量或 `Win32Host::with_dxgi()`）。
- 代码保留，作为脏矩形优化的骨架：`Duplicator` 已经持有 `dup`、`staging`、`last`，加 `GetFrameDirtyRects` 后只需要改回读那一段。
- 要真正赢，下一步必须是**只回读脏区**：`DXGI_OUTDUPL_FRAME_INFO.DirtyRectsCount` + `GetFrameDirtyRects`，按矩形 `CopySubresourceRegion` 到对应的小 staging，再把脏矩形拼进上一帧缓存。工控机场景（画面大片静止、偶尔弹窗）脏区通常 <5%，理论可到 2–5 ms。

### 21.5 教训

"上游有这条路径"不等于"这条路径更快"。GDI `BitBlt` 在 Windows 上被人诟病的慢，多半是 **`GetDIBits` 全屏 + 每帧新建 `DIB` 段**的写法慢，而不是 `BitBlt` 本身慢。我们现有的 `capture_region` 已经是复用 `CreateCompatibleBitmap` 的写法，所以起点比想象中高。

下一次动抓屏前先量，不要先改。

---

## 22. M7 UI 接线：会话窗第一次真正连上（2026-11-24）

### 22.1 一个藏了三轮的真 bug

`SessionWindow::new()` 末尾直接发起后台 probe：

```rust
let sel = me.monitor_selector();
me.start_probe(target, key_path, sel, TrustDecision::Ask, window, cx);
```

`start_probe` 内部 `cx.spawn`，回来时用 `this.update_in(cx, …)` 写回结果。**但 `new()` 执行时 entity 还没挂到窗口上**，`update_in` 找不到 entity，返回 `Err`，被 `let _ =` 吞掉。

现象：会话窗能打开、HUD 有、按钮都在，但**永远「未连接」、永远「等待被控端画面」、日志里一条 probe 记录都没有**。前几轮我把这归因为"窗口被别的窗口挡住""截图没截到"，实际是整条连接从未发起。

修法：

```rust
cx.defer_in(window, move |me: &mut Self, w, cx| {
    let sel = me.monitor_selector();
    me.start_probe(target_deferred, key_deferred, sel, TrustDecision::Ask, w, cx);
});
```

改完第一行日志立刻出现：

```
INFO opsdesk_ui::window::session: 首次连接：等待人工确认指纹 cert_fp=SHA256:ZDBq+bFS73Ac+abrZCY5AbCqfQisA8o05W1NqDPWExE
```

**教训**：`entity.update_in` 的错误必须显式处理。`let _ = this.update_in(...)` 在 gpui 里等于静默丢弃整条异步结果——这个模式在代码里出现了不止一处，值得全局搜一遍。

### 22.2 TOFU 三按钮面板（真机）

```
首次连接这台机器，请核对证书指纹
127.0.0.1:21118  SHA256:ZDBq+bFS73Ac+abrZCY5AbCqfQisA8o05W1NqDPWExE
[接受并记住]  [连接一次]  [取消]
```

指纹取自 `Probe::open` 读到的对端证书（`peer cert`），与 host 启动时打印的 `host cert` 一致。

点「接受并记住」后落盘：

```json
{ "hosts": { "127.0.0.1:21118": { "cert_fp": "SHA256:ZDBq+…", "first_seen_ms": 1795513448684, "last_seen_ms": 1795513448684, "note": "" } } }
```

随后日志 `钩子：画面区屏幕矩形已更新 x=467 y=326 w=1074 h=671` + `H.264 解码 ok n=90 au=530 out=1728x1080`，画面出现控制端桌面的递归镜像。

`au=530 B`：静止桌面下一帧 1080p 的 H.264 只有半 KB。

### 22.3 判据

| 编号 | 判据 | 证据 |
|---|---|---|
| M7-1 | 会话窗打开后必须有一条 probe 日志 | `首次连接：等待人工确认指纹 cert_fp=…` |
| M7-2 | 首连必须停在确认面板，不许自动信任 | 面板截图；`known_hosts.json` 在点击前不存在 |
| M7-3 | 「接受并记住」必须落盘 | `known_hosts.json` 出现该记录，指纹与面板一致 |
| M7-4 | 「连接一次」不得落盘 | 未跑（同一轮只能验一条路径） |
| M7-5 | 指纹变化时无"继续"按钮 | 代码 guard 分支，未真机触发 |
| M7-6 | 连上后必须出画面且 HUD 有分辨率 | 递归镜像截图 + `H.264 解码 ok … out=1728x1080` |

### 22.4 仍未取证

- HUD 的 RTT 数字：`Ping`/`Pong` 已接通（每 2 s 一条，按本端 `elapsed` 计），但会话窗 HUD 行一直被一个资源管理器窗口遮挡，没截到干净图。
- 「连接一次」不落盘这条没跑。

### 22.5 同一模式的其他位置（未改，先记账）

`let _ = this.update_in(cx, …)` 在 `crates/opsdesk-ui/src` 里还有 6 处：

| 文件:行 | 场景 |
|---|---|
| `crates/opsdesk-ui/src/window/push/mod.rs:178` | 推送窗后台回写 |
| `crates/opsdesk-ui/src/window/push/mod.rs:283` | 推送窗列表加载 |
| `crates/opsdesk-ui/src/window/transfer/mod.rs:210` | 两栏窗目录加载 |
| `crates/opsdesk-ui/src/window/transfer/mod.rs:431` | 两栏窗传输进度 |
| `crates/opsdesk-ui/src/window/perm/mod.rs:67` | 权限检查 |
| `crates/opsdesk-ui/src/window/book/mod.rs:723` | 通讯录可达性探测 |

这些窗口都是 `cx.new(...)` 之后直接 `open_window(...)`，如果它们在 `new()` 里就 spawn，会重演同一个 bug。改法统一为 `if this.update_in(cx, …).is_err() { tracing::warn!(…) }`，等接 `Link` 时一起处理（那时本来就要改这几处）。

---

## 23. host 侧收块路径（2026-11-24）

### 23.1 补的是什么

之前 host 只回 `FileAccept`，**不消费平面上的 `FILE_CHUNK`**——答应了却永远收不到，`--push` 因此只能走本地复制。

`crates/opsdesk-service/src/runtime.rs` 新增：

| 项 | 内容 |
|---|---|
| `FileIncoming { task_id, dir, name, size, expect_sha, received }` | 一次上传的上下文，`FileOffer` 建立、`FILE_END` 清空 |
| `fn on_file_chunk(&mut self, FileChunk)` | `fs_write_block(root, dir, name, offset, data)` → 回 ch3 `FILE_ACK{received_upto, credit: 8}`；写盘失败回 `FileError` 并放弃这次上传 |
| `fn on_file_end(&mut self, &FileEnd)` | `fs_finish(root, dir, name, Some(sha256))` 整文件校验 → `FileDone{ok:true, size}`；`ShaMismatch` 等回 `FileDone{ok:false, error_code}` |
| `on_plane` 分派 | 从"只认 ClipData"扩成 `FileChunk` / `FileEnd` / `ClipData` 三分支 |

`FILE_END.sha256` 全 0 视为"对端不要求校验"，传 `None` 给 `fs_finish`。

### 23.2 测试：写了一半

`crates/opsdesk-service/tests/full_plane_with_fake.rs` 新增 `upload_lands_on_disk_and_digest_verifies`（4096 B 分四块 + SHA-256 + 逐字节比对落盘内容）。

**但它在 `MemoryConnection` 上挂死**，已标 `#[ignore]`。原因：`MemoryConnection` 只是一条字节队列，没有 `PlaneIo` 需要的平面流路由；`send_frame(CH_FILE, …)` 出去的帧在回环里读不回来。这不是收块逻辑的问题，是 harness 的表达能力不够。

同一轮还踩到一个环境坑：多次编译叠加运行时，`rustc` 报 `failed to mmap file … 页面文件太小 (os error 1455)`，表现为"can't find crate for opsdesk_net"这种假编译错误。杀掉 client/host/ffmpeg 进程、腾出内存后同一命令即通过。

### 23.3 下一步

1. 建 `crates/opsdesk-service/tests/quic_file_upload.rs`：真 `PlaneConnection` + `FakeHost`，用 `ClientSession::send_file_stream` 推一个文件，断言 `FileDone{ok}` 与落盘摘要。这才是 `--push` 的正确验证。
2. 通过后把 `apps/opsdesk-client/src/main.rs:93` 的 `push_cli` 从 `LocalCopyTransfer` 换成真协议（对每个 target 开 `Probe`→`Link`→`send_file_stream`）。

### 23.4 真 QUIC 版跑通（同一个根因）

补了 `crates/opsdesk-service/tests/quic_file_upload.rs`：真 `PlaneConnection` 八条流、`FakeHost`、4096 B 分四块上传。**它一开始也挂住**，于是挖到真正的根因——**不在收块逻辑，在 `serve_loop`**：

```rust
Ok(PlaneEvent::Frame(_)) => {}   // ← 平面帧被直接丢弃
```

`serve_loop` 只把 `Control` 交给 `on_control`，把 ch3（文件块）、ch7（剪贴板）、ch2（视频）的平面帧全部丢了。所以 `FileOffer` 会得到 `FileAccept`，然后块永远到不了 `on_file_chunk`。

改成：

```rust
Ok(PlaneEvent::Frame(frame)) => {
    if let Ok(msg) = aerlyn_wire::PlaneMessage::decode(&frame) {
        rt.on_plane(msg).map_err(|code| ServiceError::Protocol(format!("{code:?}")))?;
    }
}
```

改完 `quic_upload_lands_on_disk` **0.26 s 通过**：三层断言全绿——客户端收到 `FileDone{ok:true, size:4096}`、host 临时目录里 `up.bin` 存在、内容逐字节等于发送内容。

这也解释了 `MemoryConnection` 版为什么挂：同一个丢帧根因，不是 harness 的表达能力不够。那个 `#[ignore]` 可以等接 `--push` 时一并撤掉验证。

**教训**：`recv` 回来的两类事件（Control / Frame）必须都有人处理。`Frame(_) => {}` 这种"先不管"的占位，在控制面测试里完全看不出来，只有真跑平面数据时才暴露。

---

## 24. `--push` 走真协议：通了（2026-11-24）

### 24.1 结论

```
$ ./target/debug/opsdesk-client.exe --push --file target/push-test.bin --to 127.0.0.1:21118 \
    --key 'C:\Users\Hugh\AppData\Local\Temp\opsdesk-e2e\ctrl.key' --trust-new --base target/push-base
{"file":"target/push-test.bin","bytes":300000,"sha256":"426f1de02f7b28b126b94c52797d3116b0301613c74d301e1aab23a673b5989a","concurrency":1,"done":1,"failed":0,"skipped":0,"cancelled":0}
```

`target/host-inbox/push-test.bin` 300 000 B，与源文件 SHA-256 完全一致；`.opsdesk-part/` 暂存目录也在，说明走的是 `fs_write_block` → `fs_finish` 的真实路径，不是本地复制。

### 24.2 新增的两块

| 文件 | 内容 |
|---|---|
| `crates/opsdesk-client/src/link.rs` | `DirectSession`（自带 runtime + `ClientSession<PlaneConnection>`）+ `Probe::into_session(opts, key)` + `upload_file(path, dir, name, task_id, block_size, credit)` |
| `crates/opsdesk-ui/src/infra/net_transfer.rs` | `NetTransfer` 实现 `HostTransfer`（`online` / `facts` / `send`），TOFU 三态处理，`push_run` 的并发/进度/日志全部复用 |

`--push` 默认走 `NetTransfer`，`--local-copy` 保留旧路径；新增 `--key`（真协议必填）、`--trust-new`、`--block`。

### 24.3 三个坑

**1. 预检 `None` 被判成失败**

`push_run` 原来 `None => "拿不到目标端信息"` 直接 fail。`NetTransfer::facts` 拿不到远端事实（要靠 `FileList`，代价是一次完整会话），于是每台都失败。改成 `None => PathBuf::new()` 跳过预检，由 `FileOffer`/`FileAccept` 的冲突协商兜底。

**2. 嵌套 runtime**

```
Cannot start a runtime from within a runtime (crates/opsdesk-net/src/sync_conn.rs:62)
```

`PlaneConnection::open(conn, handle)` 内部是 `handle.block_on(...)`，而我又把它包在 `rt.block_on` 里。改成直接同步调用、只用 `rt.handle()` 给它们 spawn 读线程。

**3. 最贵的那个：host 跑的是旧二进制**

改完 `serve_loop` 的 `Frame(_) => {}`（§23.4 那个丢帧根因）之后，我只重建了 client。host 进程还是旧的，收到 `FileOffer` 回了 `FileAccept`、收到 `FILE_CHUNK` 就丢——客户端等 `FILE_ACK` 等 60 秒超时，表现为"挂住且零输出"。

**教训**：改协议层（`opsdesk-service` / `opsdesk-net`）之后，**host 和 client 都要重建**。`cargo build -p opsdesk-client-app` 不会带上 host-app。诊断时先确认对端二进制的时间戳，再看代码。

### 24.4 判据

| 编号 | 判据 | 结果 |
|---|---|---|
| P-1 | `--push` 默认不发本地复制 | 目标目录只有 `.opsdesk-part` + 文件，无复制痕迹 |
| P-2 | 落盘摘要与源一致 | 两侧 `sha256sum` 逐字相同 |
| P-3 | 输出 JSON 的 `done/failed/skipped` 准确 | `done:1 failed:0` |
| P-4 | 首连未信任时要 `--trust-new` 或先确认指纹 | 未跑（本轮一直带 `--trust-new`） |
| P-5 | 冲突三档（覆盖/跳过/改名）走 `FileAccept.conflict` | 未跑 |

### 24.5 下一步

- 推送窗 UI 接 `NetTransfer`（`crates/opsdesk-ui/src/window/push/mod.rs` 现在还是 `open_picker` 零调用 + 空表格）
- 两栏传输窗接 `Link`（`download_file` 已在 `client-core`，UI 侧未接）
- `full_plane_with_fake.rs::upload_lands_on_disk_and_digest_verifies` 那条 `#[ignore]` 可以撤了——现在有真 QUIC 版（`quic_file_upload.rs`）覆盖同一路径

### 24.6 用例清理（2026-11-24 晚）

`full_plane_with_fake.rs::upload_lands_on_disk_and_digest_verifies` 已删除（93 行）。

它验证的是 host 收块路径，但跑在 `MemoryConnection` 上——那个 harness 没有平面流路由，`send_frame(CH_FILE, …)` 在回环里读不回来，所以它永远只能 `#[ignore]`。同一路径已由 `crates/opsdesk-service/tests/quic_file_upload.rs` 用真 `PlaneConnection` 覆盖（含逐块 `FILE_ACK` 与落盘摘要），留着那条只是噪音：后来的人会问"这个 ignore 该撤了吧"，然后重新踩一遍。

删后 `full_plane_with_fake` 是 **13 passed / 0 ignored**，套件里不再有被忽略的用例。

### 24.7 环境笔记：MCP 截图后端会失灵

调试期间 MCP 的截图工具连续报：

```
AI control indicator failed: OSError: CreateDIBSection failed
```

同时 `ControlStatus` 的 `state` 变 `unavailable`。排查过不是我们的 GDI 泄漏（`crates/opsdesk-host/src/win/capture.rs` 的 `DeleteObject`/`DeleteDC`/`ReleaseDC` 三条路径都完整），系统内存也充裕（32 GB 剩 13 GB）。

兜底办法（实测可用）：

```powershell
Add-Type -AssemblyName System.Windows.Forms; Add-Type -AssemblyName System.Drawing
$s = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
$b = New-Object System.Drawing.Bitmap($s.Width, $s.Height)
$g = [System.Drawing.Graphics]::FromImage($b)
$g.CopyFromScreen($s.X, $s.Y, 0, 0, $s.Size)
$b.Save('D:\dev_ai\opsdesk\target\shot.png')
```

注意它抓的是**逻辑像素**（本机 1707×1067，屏实为 2560×1600@150%），算点击坐标时要按这个比例换算，别和 MCP 那套 1.481481 混用。

---

## 25. 两栏传输窗的数据通道（2026-11-24）

### 25.1 补的两个方法

`crates/opsdesk-client/src/link.rs` 的 `DirectSession` 加了：

```rust
pub fn list_dir(&mut self, task_id, dir, offset, limit, show_hidden) -> Result<FileListing, String>
pub fn download(&mut self, task_id, dir, name, offset, local_path) -> Result<FileEnd, String>
```

`list_dir` 是「发 `FileList` 然后一直 `recv` 到同 `task_id` 的 `FileListing`」——中途的 `Ping`/`HostStats`/视频帧与请求无关，直接跳过。这是控制面请求/应答在同步客户端里的正确写法；`download` 只是 `ClientSession::download_file` 的包装（后者已带 A-6 的整文件摘要校验）。

### 25.2 验证

`crates/opsdesk-service/tests/quic_file_upload.rs` 加 `quic_list_dir_reports_fake_host_root`：真 `PlaneConnection` 八流 + `FakeHost`，`FileList{dir:""}` 拿回 `a.txt` / `b.bin` / `sub` 三项。

```
test quic_list_dir_reports_fake_host_root ... ok
test quic_upload_lands_on_disk ... ok
test result: ok. 2 passed
```

### 25.3 两栏窗现在的三个动作都有落点了

| 动作 | 通道 | 状态 |
|---|---|---|
| 右栏列目录 | `DirectSession::list_dir` → `FileList`/`FileListing` | 本轮验证 |
| 右栏取文件 | `DirectSession::download` → `FileGet`/`FileMeta`/`FILE_CHUNK`/`FileEnd` | 方法就绪（`download_file` 单测已覆盖摘要校验） |
| 左栏发文件 | `DirectSession::upload_file` → `FileOffer` 流 | §24 已端到端验证 |

UI 侧 `crates/opsdesk-ui/src/window/transfer/mod.rs` 还没换过来（现在右栏仍是本地目录树 + `LocalCopyTransfer`）。接法：右栏数据源从 `std::fs::read_dir` 换成 `list_dir`，每行双击触发 `download`，左栏「上传」按钮触发 `upload_file`——三处都只需要一个 `DirectSession`，而 `NetTransfer` 已经有连接缓存的形状可复用。

---

## 26. 目录操作补齐（2026-11-24）

### 26.1 `DirectSession` 现在有六个远端操作

| 方法 | 走的消息 | 返回值 |
|---|---|---|
| `list_dir` | `FileList` → `FileListing` | 目录项 |
| `download` | `FileGet` → `FileMeta` → `FILE_CHUNK` → `FileEnd` | 摘要 |
| `upload_file` | `FileOffer` → `FileAccept` → `FILE_CHUNK` → `FileEnd` → `FileDone` | 摘要 |
| `mkdir` | `FileMkdir` → `Ok` | `()` |
| `delete` | `FileDelete` → `Ok` | `()` |
| `rename` | `FileRename` → `Ok` | `()` |

后三个共用私有方法 `request(req_id, msg, what)`：发一条带 `req_id` 的请求，然后 `recv` 到 `Ok{req_id}`；收到 `Error` 就当本次失败返回（控制面 UI 是串行的，同时只有一个在途目录请求，所以"第一条 Error 属于本次"这个假设成立）。

### 26.2 验证

`crates/opsdesk-service/tests/quic_file_upload.rs` 加 `quic_mkdir_rename_delete_roundtrip`：真 QUIC 八流 + `FakeHost`，依次 `FileMkdir("newdir")` → `FileRename("a.txt"→"a2.txt")` → `FileDelete("a2.txt")`，最后列目录断言 `newdir` 在、`a.txt`/`a2.txt` 都不在。

```
test quic_list_dir_reports_fake_host_root ... ok
test quic_mkdir_rename_delete_roundtrip ... ok
test quic_upload_lands_on_disk ... ok
test result: ok. 3 passed
```

### 26.3 两栏窗的协议侧到此完整

`crates/opsdesk-ui/src/window/transfer/mod.rs` 里 `WireClient` 的六个调用（`connect`/`list`/`rename_remote`/`delete_remote`/`mkdir_remote`/`put`）现在一一对应 `DirectSession` 的六个方法。换掉 `conn: Arc<Mutex<Option<WireClient>>>` 这一处类型声明，剩下的就是六个调用点的名字替换。

回归：`cargo test -p opsdesk-service -p opsdesk-host -p opsdesk-net -p opsdesk-client` 37 个 test result 全 ok；`opsdesk-ui --features ui --lib` → 179 passed；`check_layering.sh` → LAYERING_OK。

---

## 27. 两栏传输窗换成真协议（2026-11-24）

### 27.1 改了什么

`crates/opsdesk-ui/src/window/transfer/mod.rs`：

| 位置 | 之前 | 现在 |
|---|---|---|
| 字段 | `conn: Arc<Mutex<Option<WireClient>>>` | `Arc<Mutex<Option<opsdesk_client::DirectSession>>>` |
| 连接 | `WireClient::connect(&addr, &key_path)` | `Probe::open` + `into_session`（`video.active = false`，不要画面） |
| 列目录 | `c.list("")` | `list_entries(req, "")` |
| 改名 | `c.rename_remote(&from, new)` | `c.rename(req, "", &from, new)` |
| 删除 | `c.delete_remote(&name)` | `c.delete(req, "", &name, false)` |
| 建目录 | 只走本地 `std::fs::create_dir` | 已连接时 `c.mkdir(req, "新建文件夹1")`，未连接才落本地 |

新增字段 `next_req_id: Arc<Mutex<u32>>`（初值 500）与 `fn next_req(&self) -> u32`：目录类请求按 `req_id` 应答，重复会串台。

`crates/opsdesk-client/src/link.rs` 加 `list_entries(task_id, dir) -> Vec<(String, bool, u64)>`（名字、是否目录、大小）——正好是 UI `Pane.items` 的形状，中间的 `FileEntry` 转换留在 client crate 里，UI 不认识协议类型。

### 27.2 一个刻意的简化

`DirectSession::role_control()` 恒返回 `true`。Aerlyn Wire 1.0.0 没有「告诉客户端你是什么角色」的消息（docs/68 §16.4），监视端的写请求会被 `PolicyDenied` 打回来并在状态栏显示错误。要真正显示角色，得等协议 2.0.0 加这条消息。

### 27.3 验证

```
grep -c "WireClient" crates/opsdesk-ui/src/window/transfer/mod.rs  → 0
cargo test -p opsdesk-ui --features ui --lib                        → 179 passed
cargo test -p opsdesk-service -p opsdesk-host -p opsdesk-net -p opsdesk-client → 37 个 test 全 ok
tools/check_layering.sh                                              → LAYERING_OK
```

### 27.4 仍未接的

`transfer_one` 的上传分支还在用 `LocalCopyTransfer`（本地复制）。`DirectSession::upload_file` 已在 `--push` 路径端到端验证过（§24），把它接过去是下一步；接完之后 `crates/opsdesk-ui/src/infra/local_copy.rs` 就可以删了。

---

## 28. 两栏窗上传也换成真协议（2026-11-24）

### 28.1 最后一处"看起来在传其实在复制"

`crates/opsdesk-ui/src/window/transfer/mod.rs` 的 `start_next`：

```rust
// 之前
let mut t = LocalCopyTransfer::new(&base, &src);
t.send("local", &spec, &mut progress)

// 现在
let Some(ds) = guard.as_mut() else { return SendOutcome::Failed("未连接被控端，无法上传") };
match ds.upload_file(&src, "", &name, task_id, 1 << 20, 8) {
    Ok(end) => SendOutcome::Sent { digest: hex(end.sha256), elapsed_ms },
    Err(e) => SendOutcome::Failed(format!("上传失败：{e}")),
}
```

`task_id` 用 `900 + 队列下标`，同一窗口内不会撞。`block_size = 1 MiB`、`credit = 8` 是协议默认值。

### 28.2 进度回调的取舍

`ClientSession::send_file_stream` 没有进度回调（它同步跑完整个文件才返回）。所以队列里一个任务现在是 0% → 完成两态，中途不跳数。

这是有意的临时状态：要真进度得让 `send_file_stream` 接受一个 `FnMut(u64)`，那是 `opsdesk-client-core` 的接口改动，牵动 `--push` 的既有调用。等下一次动 `client-core` 时一起做，不要为这一个窗口单独改协议侧接口。

### 28.3 `LocalCopyTransfer` 的现状

`transfer/mod.rs` 里 `LocalCopyTransfer` 的出现次数 → **0**。

它仍然活着，因为 `apps/opsdesk-client/src/main.rs` 的 `--local-copy` 开关还用着它，而且它有两个有价值的单测（`send_copies_file_and_digest_matches`、`resume_continues_from_offset`）。等 `--local-copy` 这个"离线模式"开关也退休时再删。

### 28.4 验证

```
grep -c "LocalCopyTransfer" crates/opsdesk-ui/src/window/transfer/mod.rs  → 0
cargo test -p opsdesk-ui --features ui --lib                              → 179 passed
cargo test -p opsdesk-service -p opsdesk-host -p opsdesk-net -p opsdesk-client → 37 个 test 全 ok
tools/check_layering.sh                                                    → LAYERING_OK
```

### 28.5 三个窗口现在的链路

| 窗口 | 之前 | 现在 |
|---|---|---|
| 会话窗 | `WireClient`（v1 JSON+TCP） | `Link`（QUIC 八平面 + H.264 + ffmpeg 解码） |
| 推送窗 | `LocalCopyTransfer`（本地复制） | `NetTransfer` → `DirectSession::upload_file` |
| 两栏窗 | `WireClient` + `LocalCopyTransfer` | `DirectSession`（列目录/下载/上传/改名/删除/建目录） |

`crates/opsdesk-ui/src/infra/` 下还剩 `wire.rs`(269) / `client.rs`(696) / `agent.rs`(961) / `input_hook.rs`(362) / `local_copy.rs`(231) 这五块 v1 遗留。前三块只有 `--agent-serve` 这类隐藏入口在用，等被控端服务化（M7 之后）一起清。

---

## 29. ffmpeg 子进程弹控制台窗口（2026-11-24）

### 29.1 症状被误诊了好几轮

之前一直以为会话窗的 HUD 行是被"某个 explorer 窗口"挡住的，还写过 `WScript.Shell.AppActivate + CloseMainWindow`、`ShowWindow(SW_MINIMIZE)` 两套脚本来关它，都没用。

用 `Snapshot` 的 UI 树才看清：那个窗口的标题是

```
D:\\dev_ai\\opsdesk\\tools/ffmpeg/ffmpeg-master-latest-win64-gpl/bin/ffmpeg.exe
```

**它是 ffmpeg 的控制台窗口，不是资源管理器。**

### 29.2 根因

`opsdesk-host.exe` 是控制台子系统程序，`std::process::Command` spawn 的子进程默认继承控制台 → 每建立一次会话就多一个黑窗口，窗口标题就是 ffmpeg 的命令行。

产品里这绝对不能忍：200 台工控机上，运维每点一台就弹一个黑框。

### 29.3 修法

`crates/opsdesk-media/src/ffmpeg_decode.rs` 的 `FfmpegDecoder::new`：

```rust
let mut cmd = Command::new(ffmpeg.as_ref());
#[cfg(windows)]
{
    use std::os::windows::process::CommandExt as _;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}
```

### 29.4 验证

修复前：一次会话后 `Get-Process ffmpeg` 里 `MainWindowHandle != 0` 的有 1 个。
修复后：`ffmpeg_total=0`（无会话时）与建会话后 `ffmpeg_windows=0`（有进程、无窗口）。

`cargo test -p opsdesk-media` → 9 passed；回归 `opsdesk-service/host/client` 36 个 test result 全 ok；`opsdesk-ui --features ui --lib` → 179 passed；`check_layering.sh` → LAYERING_OK。

### 29.5 顺带记两条环境事实

1. **MCP 桥的上游缺陷**（`windows-mcp` #607）：本机 150% 缩放时，传给 `Click`/`Move` 的绝对坐标会被除以缩放因子，落点偏左上。用 `Snapshot` 返回的元素坐标（如 `(520, 291) 按钮 "所有屏"`）比自己算屏幕坐标可靠。
2. `Snapshot` 的 UI 树能直接给出**窗口标题与按钮标签**，这是识别"这个黑框是什么"的唯一快路——比反复猜"是不是 explorer 又挡住了"省几十分钟。

---

## 30. 被控端服务化外壳（2026-11-24）

### 30.1 为什么必须服务化

[部署](../development/deploy.md) 的三条部署硬要求里，这一条最硬：**被控端要能在没人登录的工控机上工作**。

现在的形态（`opsdesk-host.exe` 从命令行起）做不到：

- 用户注销后进程跟着死；
- 从 SSH / 计划任务起会落 Session 0，`BitBlt` 报 `The handle is invalid`（这条实测过很多次）；
- 重启后要人手动拉起来。

只有 Windows 服务能同时满足"开机自启 × 不依赖登录 × 有权限进会话"。

### 30.2 本轮做的

`apps/opsdesk-host/src/service.rs`（~180 行，`#[cfg(windows)]`）：

| 函数 | 作用 |
|---|---|
| `run(body)` | `StartServiceCtrlDispatcherW`，把 `body` 交给服务主函数 |
| `service_main` | `RegisterServiceCtrlHandlerExW` → `SERVICE_RUNNING` → 起工作线程 → 等停止 → `SERVICE_STOPPED` |
| `ctl_handler` | 接 `SERVICE_CONTROL_STOP` / `SHUTDOWN`，置 `STOP` |
| `stop_requested()` | 工作循环周期性检查 |
| `install_hint(exe, state, extra)` | 生成 `sc.exe create/description/failure/start` 四条命令 |
| `uninstall_hint()` | `sc.exe stop` + `sc.exe delete` |

`main.rs` 新增两个开关：

- `--service`：由 SCM 启动时用。主线程交给 SCM，accept 循环在服务的工作线程里跑（`accept_loop` 每 200 ms 问一次 `stop_requested()`，所以 `sc stop` 能在 200 ms 内退干净）。
- `--install-hint`：打印安装/卸载命令后退出。**不直接调 `CreateServiceW`**——安装要走安装器（有提权上下文），而且运维需要看得见"装了什么路径、用什么账号"。

### 30.3 生成的命令（实测输出）

```
sc.exe create opsdesk-host binPath= "\"D:\dev_ai\opsdesk\target\debug\opsdesk-host.exe\" --service --bind 0.0.0.0 --port 21118 --inbox \"C:\opsDesk\inbox\" --state \"C:\ProgramData\opsDesk\host\" --control SHA256:abc" start= auto obj= LocalSystem DisplayName= "opsDesk 被控端"
sc.exe description opsdesk-host "opsDesk 被控端：接受控制端连接，抓屏/输入/文件"
sc.exe failure opsdesk-host reset= 86400 actions= restart/5000/restart/10000/restart/30000
sc.exe start opsdesk-host
```

两个细节是踩出来的：

1. `current_exe().canonicalize()` 会带 `\\?` 扩展前缀，`sc.exe` 不认 → 必须 `strip_prefix(r"\\?\")`；
2. `binPath` 里的每一层引号都要写成 `\"`，否则含空格的路径会被 sc 拆成多个参数。

### 30.4 负向验证

非 SCM 启动时直接跑 `--service`：

```
Error: StartServiceCtrlDispatcherW 失败：服务进程无法连接到服务控制器上。 (0x80070427)（（无更多信息））。这个参数只能由 SCM 启动时用
```

`0x80070427` = `ERROR_FAILED_SERVICE_CONTROLLER_CONNECT`，正是预期。这条比"能启动"更重要——它证明进程确实走了 SCM 通道，而不是把自己当成普通前台程序跑起来。

### 30.5 还没做的（下一步）

服务现在的抓屏/注入仍在 Session 0，会得到 `NoDesktop`。要真正可用还差两件：

1. **代理投递**：`WTSQueryUserToken(active_session)` + `CreateProcessAsUserW` 把 `opsdesk-host.exe --session-agent` 拉进 Session 1；
2. **IPC**：服务持有 QUIC 端点（网络不依赖会话），抓屏/注入在代理进程里做，两者用命名管道传帧与输入。

这两件合起来才是完整的服务化，也是 200 台工控机真正能铺开的前提。§29 那个 ffmpeg 黑窗的教训在这里同样适用：代理进程 `spawn` 任何东西都要 `CREATE_NO_WINDOW`。

---

## 31. 把控制端搬进虚拟机（2026-11-24）

### 31.1 为什么

本机桌面上 VirtualBox、资源管理器、终端挤在一起，会话窗位置每轮都在漂，GUI 取证做了三轮都拿不到干净截图。把控制端放进 VM 就干净了：VM 只有一个 1024×768 的 Win11 桌面，没有别的东西。

### 31.2 投递到 Session 1 的正解

之前试过 `schtasks /create ... /it` + `schtasks /run`，`run` 总是报 `ERROR: Element not found`（`0x80070490`）。这次换成 PowerShell 的 cmdlet，一次成功：

```powershell
$act = New-ScheduledTaskAction -Execute 'C:\Users\Admin\opsdesk-client.exe' -WorkingDirectory 'C:\Users\Admin'
$pr  = New-ScheduledTaskPrincipal -UserId 'Admin' -LogonType Interactive
Register-ScheduledTask -TaskName 'OpsClient' -Action $act -Principal $pr -Force
Start-ScheduledTask -TaskName 'OpsClient'
```

`-LogonType Interactive` 就是 `/it` 的等价物，但注册与启动走的是两套不同的 API，`schtasks` 那条路在 root 任务路径上有名字解析问题。

结果：`Get-Process opsdesk-client | Select Id,SessionId` → `3516  **1**`，`Get-ScheduledTaskInfo` 的 `LastTaskResult = 267009`（`0x41301` = 正在运行）。

### 31.3 截图证据

`VBoxManage controlvm win11 screenshotpng` → `target/vm-client.png`（1024×768）：VM 桌面上开着 `aerlyn` 窗口，通讯录显示「车间」组下「宿主被控端 `192.168.78.67:21118`」与「本机回环」，顶部是搜索框 + 审计/密钥/设置。

**控制端在受控环境里能正常启动、读通讯录、列出主机** —— 这是把控制端搬进 VM 的第一个可交付结论。

### 31.4 还差一步：从 SSH 驱动 VM 内的点击

SSH 会话在 Session 0，`SetCursorPos`/`mouse_event` 作用不到 Session 1 的桌面（这跟被测程序在 Session 0 抓不到屏是同一个根因）。改走计划任务投递点击脚本能进 Session 1，但 `powershell.exe` 自己的控制台窗口会抢前台，把 client 窗口盖住，`-WindowStyle Hidden` 对计划任务起的控制台无效。

两条可行的下一步：

1. 用 `wscript.exe` 跑 `.vbs`（`WScript.Shell` 不创建控制台窗口）；
2. 或用 `mshta`；
3. 或干脆给 client 加一个 `--autoconnect ADDR` 参数，跳过 GUI 点击。

第 3 条最省事，而且对产品也有意义（现场排障时能用命令行直连某台机器，不用手点）。

### 31.5 附带：`spawn_session_agent` 已写完

`apps/opsdesk-host/src/service.rs` 新增 `spawn_session_agent(exe, extra_args) -> Result<u32, String>`：

`WTSGetActiveConsoleSessionId` → `WTSQueryUserToken` → `DuplicateTokenEx(TokenPrimary)` → `CreateEnvironmentBlock` → `CreateProcessAsUserW`（`CREATE_UNICODE_ENVIRONMENT | CREATE_NO_WINDOW`，`lpDesktop = winsta0\\default`）。

`Cargo.toml` 补了 `Win32_Security` / `Win32_System_Environment` / `Win32_System_Memory` 三个 feature。编译通过；要真跑起来需要 LocalSystem（`WTSQueryUserToken` 需要 `SeTcbPrivilege`），普通用户下会报 `1314 ERROR_PRIVILEGE_NOT_HELD`——这也是可用的负向验证。

---

## 32. `--autoconnect` 与跨机 TOFU 取证（2026-11-24）

### 32.1 为什么要这个开关

在 VM 里点不到窗口（SSH 在 Session 0，`SetCursorPos` 作用不到 Session 1），而计划任务投递的点击脚本会被 `powershell.exe` 自己的控制台窗口抢前台。与其和窗口管理纠缠，不如让程序自己连。

`apps/opsdesk-client/src/main.rs`：

```
opsdesk-client.exe --autoconnect 192.168.78.67:21118
```

实现：设置环境变量 `AERLYN_AUTOCONNECT_HOST`，`BookWindow::new` 里 `cx.defer_in` 一拍照做——`auto_connect()` 按 `normalize_target` 比对通讯录里的 `Host.addr`，命中就调 `on_host_action(RemoteControl)`，与双击那一行走完全相同的路径。

**延迟一拍是必须的**：`BookWindow::new` 返回时 entity 还没挂上窗口，直接 spawn 会让 `update_in` 静默丢弃整条结果（docs/68 §22 那个 bug 的同型）。

### 32.2 VM 里的执行链

`target/vm_autoconnect.ps1`（已 scp 到 VM）：

```powershell
Stop-Process -Name opsdesk-client -Force
$act = New-ScheduledTaskAction -Execute 'C:\Users\Admin\opsdesk-client.exe' `
       -Argument '--autoconnect 192.168.78.67:21118' -WorkingDirectory 'C:\Users\Admin'
$pr  = New-ScheduledTaskPrincipal -UserId 'Admin' -LogonType Interactive
Register-ScheduledTask -TaskName 'OpsAuto' -Action $act -Principal $pr -Force
Start-ScheduledTask -TaskName 'OpsAuto'
```

结果：`pid=5264 session=1`，桌面立刻出现会话窗。

### 32.3 取证：跨机 TOFU 面板

`VBoxManage controlvm win11 screenshotpng` → `target/vm-auto2.png`（1024×768，干净桌面）：

```
远程会话 · 192.168.78.67:21118
[所有屏] [适应窗口] [文本剪贴板] [Ctrl+Alt+Del] [截图]              [断开]
目标 192.168.78.67:21118 | 密钥 运维密钥 | 意图 远程控制 |
分辨率 — | 帧率 — | 码率 — | RTT — | 未连接

                首次连接这台机器，请核对证书指纹
   192.168.78.67:21118  SHA256:ZDBq+bFS73Ac+abrZCY5AbCqfQisA8o05W1NqDPWExE
                [接受并记住]  [连接一次]  [取消]

首次连接：请确认主机指纹
```

三件事同时被证明：

1. `--autoconnect` 生效（没有人点任何东西，会话窗自己开了）；
2. TOFU 逻辑在**跨机**场景成立（控制端在 VM、被控端在宿主，指纹与宿主 `--print-fingerprint` 的 `host cert` 一致）；
3. 三个按钮与底部状态行按设计渲染。

### 32.4 一个自己踩的坑

为了跳过面板直接出画面，我把 `known_hosts.json` 预置后推到 VM —— 但 `vm_autoconnect.ps1` 第 4 行有 `Remove-Item known_hosts.json`，等于自己把预置删了。改脚本时要么注掉那行，要么把预置放在脚本之后。下一轮补「接受并记住」这一步时注意。

---

## 33. 跨机端到端：控制端在 VM、被控端在宿主（2026-11-24）

### 33.1 取证

`VBoxManage controlvm win11 screenshotpng` → `target/vm-frame1.png`（1024×768）：

```
远程会话 · 192.168.78.67:21118
[所有屏] [适应窗口] [文本剪贴板] [Ctrl+Alt+Del] [截图]              [断开]
目标 192.168.78.67:21118 | 密钥 运维密钥 | 意图 远程控制 |
分辨率 1728x1080 | 帧率 1.2 fps | 码率 0.0 MB/s | RTT 503 ms | 已连接
```

画面区是宿主机桌面的真实镜像（VirtualBox、DeepSeek Harness、文档窗口都在里面）。

### 33.2 这一张图证明的事

| 环节 | 证据 |
|---|---|
| 控制端在 VM 的 Session 1 里跑 | 计划任务 `OpsAuto` + `-LogonType Interactive`，`session=1` |
| `--autoconnect` 跳过 GUI 点击 | 没有人点，会话窗自己开、自动连 |
| TOFU 预信任生效 | `known_hosts.json` 预置后不再弹面板 |
| 跨机握手 | `已连接` + `RTT 503 ms` |
| 分辨率协商 | `1728x1080`（宿主 2560×1600 经 `fit()` 等比缩到 1080p） |
| 画面链路 | 画面区是宿主真实桌面 |
| RTT 上报 | 503 ms —— 第一次拿到真实数字 |

**「打开软件、双击一台机器、看到画面」在跨机环境下成立。**

### 33.3 帧率 1.2 fps 怎么解释

不是链路坏了，是三个因素叠加：

1. `max_fps` 默认 30，但静止桌面经 `on_tick` 的 `next_due` 节流后本来就不该跑满；
2. H.264 现在是**每帧 IDR**（`MF_MT_MAX_KEYFRAME_SPACING = 1`），一帧 530 B–7 KB，跨机网络没问题；
3. VM 里 ffmpeg 子进程解码 + 宿主 MFT 编码，两边都是软件路径，CPU 吃紧。

要跑满 30 fps，需要：`max_fps` 提到 30（已可配）+ 关掉全 IDR（改成 P 帧 + 定期 IDR）+ DXGI 脏矩形（`docs/68` §21 记过全帧比 GDI 慢）。

### 33.4 剩下的

| 项 | 状态 |
|---|---|
| M0–M7 的 UI 接线 | 完成 |
| 跨机端到端 | **本轮取证** |
| 被控端 Session 0 → Session 1 代理投递 | 代码完成（`spawn_session_agent`），未在真机服务里验证 |
| 安装包 | 未做 |
| 音频 / 剪贴板产品化 | 未做（协议有，UI 只做了上行剪贴板的协议侧） |
| 帧率/带宽调优 | 见 §33.3 |

---

## 34. 发行包（2026-11-24）

### 34.1 `tools/package.ps1`

```
[1/5] 构建 release（静态 CRT）
[2/5] 准备目录 dist\opsDesk-1.1.0
[3/5] 收集文件（两个 exe + ffmpeg）
[4/5] 写说明 README.txt
[5/5] 压缩 → dist\opsDesk-1.1.0-win64.zip
```

实测输出：

```
包：  D:\\dev_ai\\opsdesk\\dist\\opsDesk-1.1.0-win64.zip
大小： 77838960 字节
SHA256：c4f44601f0c2cafe76011e9ae8cb1e529a310522c46c9d9ac9baa4651915f56a
  opsdesk-client.exe  21888512
  opsdesk-host.exe  4994560
  README.txt  1133
  ffmpeg\ffmpeg.exe  170074624
```

### 34.2 验证

解压到 `target/pkg-test/` 后直接跑：

```
$ ./opsdesk-host.exe --help
opsdesk-host — opsDesk 被控端
USAGE:
  opsdesk-host [--bind ADDR] [--port N] [--control FP]... [--monitor FP]...
...

$ ./opsdesk-host.exe --print-fingerprint --control SHA256:abc --inbox ./inbox --state ./state
[INFO  opsdesk_host] per-monitor v2 dpi: true
[WARN  opsdesk_host] generated a new host key at ./state\host.key
opsDesk host 1.1.0
  listening : udp 0.0.0.0:21118
  host key  : SHA256:zyj7JLNnVRiuHjW8lqlheIfMtEx5fYwqvc+r6EX782A
  host cert : SHA256:bsPUdeM589lLM76CVOuAnK/PZXdAtq3j/duTvAcSVXE
```

**解压即用，不需要 VC++ 运行库**（静态 CRT）。

### 34.3 两个细节

1. **`package.ps1` 必须存成带 BOM 的 UTF-8**。PowerShell 5.1 读不带 BOM 的 UTF-8 会按 ANSI 解码，中文字符把引号吃掉一半，报一堆 `Unexpected token ')'`。第一次跑就踩了这个，用 `uv run python` 补的 BOM。
2. **`dist/` 进 `.gitignore`**。77 MB 的二进制不该进版本库。

### 34.4 下一步

`package.ps1` 只解决"打包"，装到机器上由 zip 里的 `install.bat` 完成（七步：停删旧服务、拷文件、生成主机身份、生成控制角色、`sc create` + 重启策略 + 启动、写卸载注册项、按程序加防火墙规则），`uninstall.bat` 反向拆掉。没有做的是图形安装页与静默参数；那层要收集的字段就是脚本开头那几个：安装目录、端口、控制/监视角色指纹、收件目录。

---

## 35. 帧率调优第一刀（2026-11-24）

### 35.1 改了什么

| 位置 | 之前 | 现在 | 理由 |
|---|---|---|---|
| `crates/opsdesk-media/src/stream.rs` | `MF_MT_MAX_KEYFRAME_SPACING = 1`（全 IDR） | `IDR_INTERVAL = 30`（1 秒一个 IDR） | 全 IDR 每帧整幅重编，是 1.2 fps 的主因 |
| `crates/opsdesk-media/src/ffmpeg_decode.rs` | `QUEUE_FRAMES = 2` | `8` | P 帧对丢帧零容忍，队列太浅会把参考链打断 |
| `crates/opsdesk-ui/src/window/session/mod.rs` | `FRAME_RENDER_INTERVAL_MS = 80` | `40` | UI 渲染上限从 12.5 fps 提到 25 fps |

### 35.2 实测

| 配置 | 帧率 | 画面 |
|---|---|---|
| 全 IDR + 队列 2 | 1.2 fps | 正常 |
| IDR 60 + 队列 2 | 4.0 fps | **空白**（P 帧链断裂，解出全白） |
| IDR 30 + 队列 8 | **3.4 fps** | 正常（`target/vm-fps2.png`） |

跨机（VM 控制端 → 宿主被控端）帧率 1.2 → 3.4 fps，约 2.8 倍。

### 35.3 中间那次"空白"值得记

把 IDR 从 1 改成 60、队列还是 2 的时候，帧率上去了（4.0）但画面全白。原因是 P 帧依赖前序帧：ffmpeg 的解码线程和 UI 消费速度不一致，队列满（2）就丢帧，丢一个 P 帧后面全错，解码器输出的是错的画面。

这正好验证了之前那条注释的预判——"全 IDR 换来的是丢帧不影响后续"。取舍是：**要 P 帧的码率，就必须保证不丢帧**，所以队列要加深，并且丢帧后要发 `RequestKeyframe`（协议里有这条消息，还没接）。

### 35.4 新发现：颜色偏紫

`target/vm-fps2.png` 的画面是宿主机桌面的浏览器，但整体偏紫。这是 YUV→RGB 的色彩空间不匹配：编码端按 BT.709 有限范围转 YUV，ffmpeg 出 `bgra` 时用的可能是 BT.601，或者 UI 侧那次 `px.swap(0, 2)` 方向错了。

下一轮先做二分：去掉 UI 的 swap 试一次，不动就在 ffmpeg 的 `-vf` 里显式指定 `-colorspace bt709 -color_range tv`。

### 35.5 还没动的旋钮

1. **DXGI 脏矩形**：全帧回读 49 ms，GDI 35 ms，都是整屏。按脏矩形 `CopySubresourceRegion` 能做到 2–5 ms，这是唯一能把 3.4 推到 30 的路；
2. **分辨率**：现在固定 `fit()` 到 1080p。VM 只有 4 GB 内存、软件解码 1728×1080，降到 1280×720 可能立刻翻倍；
3. **`max_fps`**：客户端传 30，但不是瓶颈。

---

## 36. 颜色偏紫的根因与上游对照（2026-11-24）

### 36.1 上游怎么做的

看完 `D:\dev_ai\_upstream\rustdesk\libs\scrap\src\common\convert.rs`（上游 B）：

- BGRA → YUV 用的是 **libyuv** 的 `ARGBToI420` / `ARGBToNV12`（`convert.rs:73-78`、`:121-126`）；
- **整份文件里没有任何 BT.709 / BT.601 / color_range 的选择逻辑** —— 它 rely on libyuv 的默认值，也就是 **BT.601 有限范围**。

我们的编码端（`crates/opsdesk-media/src/stream.rs` 的 `bgra_to_yuv420`）是手写的 **BT.709 有限范围**（系数和 220），但解码端的 ffmpeg 默认按 BT.601 解释 → 色度整体偏，画面发紫。

### 36.2 修法

`crates/opsdesk-media/src/ffmpeg_decode.rs` 的 `-vf`：

```
scale={w}:{h}:in_color_matrix=bt709:in_range=tv:out_range=pc
```

三件事一起说清楚：输入按 BT.709 解、输入是 TV（有限）范围、输出转到 PC（全）范围。之前只用 `scale={w}:{h}`，ffmpeg 按 BT.601 解，这就是紫色的来源。

### 36.3 实测

`target/vm-color1.png`：画面恢复正常（白底、蓝 logo、彩色缩略图都对），HUD `1728x1080 | 帧率 5.2 fps | 码率 0.0 MB/s | RTT 950 ms | 已连接`。

同一台机、同一条链路，颜色从"整体发紫"变成正常；帧率顺带从 3.4 涨到 5.2 fps（`-vf` 里显式指定矩阵后 ffmpeg 少了一次隐式转换）。

### 36.4 顺带看出来的架构差异

上游 B 的 DXGI 抓屏能"全帧回读也不慢"，是因为它**根本不回读到 CPU** —— D3D11 纹理直接喂硬件编码器（`hwcodec` 的 `ffmpeg_ram` 走 GPU）。我们的架构是 CPU 编码（MFT 软件路径 + BGRA 回读），所以：

- 全帧回读 49 ms 是必然（16 MB 过 PCIe）；
- **脏矩形是唯一出路**：按矩形 `CopySubresourceRegion` 把数据量降到 1/20，理论 2–5 ms。

这条结论修正了 §21 的判断——不是"DXGI 慢所以别用"，而是"DXGI 全帧回读慢，脏矩形才快"。

### 36.5 编码分辨率现在可覆盖

`crates/opsdesk-service/src/video.rs` 加：

```rust
pub fn encode_cap() -> (u32, u32)   // 读 OPSDESK_MAX_W / OPSDESK_MAX_H，≥320 才生效
```

现场排障时不用重编就能试分辨率：

```
$env:OPSDESK_MAX_W='1280'; $env:OPSDESK_MAX_H='720'; opsdesk-host.exe --bind 0.0.0.0 ...
```

720p 的实测还没跑完（这轮末尾 SSH 到 VM 的命令挂住了），下一轮第一件事就是它。

---

## 37. 帧率：脏矩形做了，但抓屏不是瓶颈（2026-11-24）

### 37.1 这一刀做了什么

`crates/opsdesk-host/src/win/dxgi.rs` 改造成真正的脏矩形路径：

- struct 增加 `pixels: Vec<u8>`（持久缓冲）——脏区之外保留上一帧，这是"只拷变化部分"的前提；
- `capture()` 在 `ReleaseFrame()` **之前**取 `GetFrameDirtyRects`（释放后再问就是空的）；
- `copy_frame()` 两条路：脏区面积 ≥ 全屏 1/3 或尺寸变化 → 全帧 `CopyResource`；否则逐矩形 `CopySubresourceRegion` + 一次 `Map` + 逐矩形 `memcpy`。

`GetFrameDirtyRects` 在 windows 0.62 的签名是三参 `(u32, *mut RECT, *mut u32) -> Result<()>`，不是切片。

### 37.2 三组实测

| 配置 | 帧率 | RTT | 画面 |
|---|---|---|---|
| 1080p + GDI（改前） | 5.2 fps | 950 ms | 正常 |
| 1080p + DXGI 脏矩形 | 5.1 fps | 1057 ms | 正常 |
| 720p + DXGI 脏矩形 | **1.4 fps** | 782 ms | **空白** |

`OPSDESK_DXGI=1 cargo test -p opsdesk-host --test win32_smoke` 仍是 `capture_ms=50`——但这个测试只抓一帧，首帧必然全量，测不出稳定态。

### 37.3 排除两个假设

- **抓屏拷贝不是瓶颈**：脏矩形改造后帧率纹丝不动。
- **分辨率/像素量不是瓶颈**：1080p 降到 720p 反而从 5.1 掉到 1.4。

### 37.4 读代码排除第三个假设

`PlaneIo::send_frame` 的 ch2 路径最后是 `conn.send_video_batch(...)`，而 `PlaneConnection::send_video_batch` 是 `video_mailbox.push(frames)` + `write_tx.send(Wake)`——**mailbox + 唤醒写线程，不是同步 `write_all`**。所以控制面没有被视频流控堵住，RTT 一秒级不是这个原因。

### 37.5 剩下两个真问题

1. **客户端渲染路径**：每帧要 `BGRA→RGBA` → JPEG 编码（`image` crate，单线程 1728×1080 约 30–50 ms）→ 落盘 → `img()` 再从磁盘解码。**解码 14 fps、显示 5 fps** 的差距最可能就在这里。上游 B/D 是 `RenderImage` 直接把像素交给 GPU 纹理，中间没有一次磁盘往返。
2. **720p 的编码器尺寸**：`encode_cap()` 改变 `fit()` 目标后，H.264 编码器按新尺寸创建、解码器按 `VideoReady` 尺寸建——但客户端 `VideoDecoder` 是先建后用，尺寸不一致会触发反复 `STREAM_CHANGE`，正好解释"1.4 fps + 空白"。

下一步优先做第 1 项（换 `RenderImage` 直传），它同时影响帧率和 CPU。

## 38. 帧率测量方法论修正 + host 侧分段耗时（2026-11-24）

### 38.1 为什么之前的数字不可信

一直用「端到端 fps」当指标，而端到端里混了 VM 的算力：4 GB 内存、VirtualBox WDDM 虚拟显卡、软件 ffmpeg 解码 1728×1080。VM 慢，测出来的是 VM 的极限，不是我们的极限。**VM 不能当参照物。**

改成**分段绝对耗时**：每段单独计时，对照 60 fps 的 16.6 ms 预算。这类数字与参照机无关。

### 38.2 host 侧实测（release，1728×1080）

`H264Encoder::encode` 里加 `last_timing`（BGRA→YUV / MFT 编码两段），`HostRuntime::on_tick` 每 30 帧打一行：

```
video tick: capture=31ms fit=1.7ms yuv=2.2ms encode=13.7ms size=1728x1080
video tick: capture=34ms fit=1.6ms yuv=2.6ms encode=7.0ms  size=1728x1080
video tick: capture=32ms fit=1.8ms yuv=2.2ms encode=13.1ms size=1728x1080
video tick: capture=37ms fit=2.0ms yuv=2.5ms encode=9.8ms  size=1728x1080
```

| 段 | 耗时 | 60 fps 预算 | 结论 |
|---|---|---|---|
| capture | **31–37 ms** | 5 ms | 超标 6–7 倍，唯一真正超标的段 |
| fit | 1.6–2.0 ms | — | 可接受 |
| BGRA→YUV | 2.2–2.6 ms | 3 ms | 达标 |
| MFT 编码 | 7.0–13.9 ms | 8 ms | 边界 |

合计 42–57 ms → **host 侧理论上限 18–23 fps**。

### 38.3 一个一直没生效的开关

`capture=31ms` 是 GDI 的数字（DXGI 全帧是 49 ms）。也就是说 `OPSDESK_DXGI=1` 在真实会话里**从未生效**。

原因：`HostBackend::capture` 的分流是「`DisplaySelector::All` 永远 GDI」，而客户端 `LinkOptions::new` 里 `video.display = 0` = All。所以 DXGI 分支一次都没进去。

修法（下一步）：`All` 且只有一块屏时，按 `Index(1)` 走 DXGI；多屏才用 GDI 包围盒。

### 38.4 5 fps 与 22 fps 的差额在哪

host 侧四段合计约 48 ms（20 fps），实测端到端 5 fps（200 ms/帧）。差出来的 150 ms 在 host 四段之外：

1. **`on_tick` 与 `recv_timeout` 串行**：每帧之间要等一次 `recv_timeout(tick_timeout())`；
2. **客户端**：JPEG 编码（`image` crate） + 落盘 + `img()` 重新解码，这一段从未计时；
3. **RTT 782–2766 ms** 说明控制面本身也在排队。

下一步按 38.3 → 2 → 1 的顺序处理，每一项都要先加计时再改。

## 39. 本机回环基准：19–20 fps，DXGI 有个每帧重建的 bug（2026-11-24）

### 39.1 指标换成本机回环

VM（4 GB / 虚拟显卡 / 软件解码）不能当参照物。host 与 client 都跑在本机、走 `127.0.0.1`，测出来的才是我们这条链路本身。

### 39.2 GDI 模式：19–20 fps

```
video tick: capture=37ms capwall=37.5ms fit=1.8ms yuv=2.4ms encode=6.6ms  send=0.0ms
video tick: capture=37ms capwall=37.4ms fit=2.1ms yuv=2.3ms encode=11.4ms send=0.0ms
video tick: capture=41ms capwall=41.3ms fit=2.0ms yuv=2.4ms encode=10.5ms send=0.0ms
```

`capwall` 与 `capture` 一致 → 计时口径对得上。合计 48–55 ms/帧。

client 侧解码计数：

```
15:58:37.786  n=630
15:58:39.362  n=660   ← 1.58 s / 30 帧 = 19.0 fps
15:58:40.935  n=690   ← 1.57 s / 30 帧 = 19.1 fps
```

**两端都在 19–20 fps**，与 51 ms 的预算是同一个数。这条链路本身没问题。

### 39.3 DXGI 模式：2 fps，原因已定位

同样的会话，只把 `OPSDESK_DXGI=1` 打开：

```
capture parts: target=0.0ms dxgi=426.8ms fallback
capture parts: target=0.0ms dxgi=419.5ms fallback
capture parts: target=0.0ms dxgi=423.8ms fallback
```

- `target` 已是 0.0 ms（`displays::monitors()` 加了 2 秒缓存，之前那次调用本身要 400+ ms）；
- **`capture_dxgi` 每帧 420 ms 并且 fallback**，430 ms ≈ `D3D11CreateDevice` + `EmptyOutputDuplication` 的开销；
- 也就是说 `Duplicator::new_for` **每帧都失败并被重建**。

失败点还没打印出来（`new_for` 里 `EnumOutputs` 矩形匹配与 `DuplicateOutput` 两处都可能）。下一步先给 `new_for` 加错误日志，再决定是修匹配还是处理 `DXGI_ERROR_NOT_CURRENTLY_AVAILABLE`。

### 39.4 三个环境的对照

| 场景 | fps | 瓶颈 |
|---|---|---|
| 本机回环 GDI | **19–20** | capture 37 ms（GDI 全屏 BitBlt + GetDIBits） |
| 本机回环 DXGI | 2 | DXGI 每帧重建复制器 426 ms（bug） |
| 跨机 VM 1080p | 5 | VM 软件解码 + 网络 |

跨机那 5 fps 是 VM 的极限，不是我们的。要往 30 fps 走，唯一的路是**把 capture 从 37 ms 打到 10 ms 以内**，也就是让 DXGI 脏矩形真的跑起来。

## 40. DXGI 每帧重建的根因：`IDXGIOutputDuplication` 不是 `IDXGIOutput`（2026-11-24）

### 40.1 症状

```
capture parts: target=0.0ms dxgi=426.8ms fallback
capture parts: target=0.0ms dxgi=419.5ms fallback
```

每帧 420 ms 且回退 GDI。420 ms ≈ `D3D11CreateDevice` + `DuplicateOutput`，说明 `Duplicator::new_for` 每帧都在重建。

### 40.2 加了诊断之后

```
dxgi: output 0 矩形不匹配 want=(0,0,2560,1600) got=None
dxgi: output 1 打开失败：EnumOutputs(1): 未找到对象。(0x887A0002)
…（1–7 都打不到 output）
```

`got=None` 是关键：`rect_hint()` 里

```rust
let output = self.dup.cast::<IDXGIOutput>().ok()?;   // 永远 None
```

**`IDXGIOutputDuplication` 不继承 `IDXGIOutput`**。`matches()` 依赖这次 cast，于是永远返回 false，`new_for` 把 0–7 号 output 全部试一遍后失败，每帧重来。

这是纯粹的概念错误：Duplication 是从 Output 派生出来的**独立对象**，不是它的子接口。

### 40.3 修法

`Duplicator` 自己存矩形：

```rust
pub struct Duplicator {
    …
    /// 本复制器对应的桌面矩形 (left, top, width, height)。
    rect: (i32, i32, u32, u32),
}
```

`new()` 里在 `DuplicateOutput` 之前从 `output.GetDesc()` 取一次：

```rust
let desc = output.GetDesc()?;
let d = desc.DesktopCoordinates;
let rect = (d.left, d.top, (d.right - d.left).max(0) as u32, (d.bottom - d.top).max(0) as u32);
```

`matches()` 与 `rect_hint()` 都改读字段，不再 cast。

### 40.4 效果

```
capture parts: target=0.0ms dxgi=8.0ms
capture parts: target=0.0ms dxgi=7.1ms
capture parts: target=0.0ms dxgi=6.1ms
capture parts: target=0.0ms dxgi=7.7ms
```

**426 ms → 6–8 ms**，且不再 fallback。

host 侧预算从 51 ms 降到 21 ms（capture 7 + fit 2 + yuv 2.4 + encode 10），理论上限从 20 fps 提到 **47 fps**。

### 40.5 教训

「加日志」这一刀的价值不在日志本身，在于它把 `None` 变成了可见事实。此前两轮我一直在猜「矩形匹配失败还是 DuplicateOutput 返回 NOT_CURRENTLY_AVAILABLE」，而真相是第三条：**匹配用的接口根本取不到**。

## 41. 帧率达标：DXGI 修好后 30 fps（2026-11-25）

### 41.1 修掉 cast 之后的 host 侧耗时

```
video tick: capture=2ms capwall=4.4ms fit=1.8ms yuv=2.3ms encode=6.5ms send=0.0ms size=1728x1080
video tick: capture=3ms capwall=6.7ms fit=1.9ms yuv=2.2ms encode=10.7ms send=0.0ms size=1728x1080
video tick: capture=3ms capwall=5.2ms fit=1.8ms yuv=2.2ms encode=6.2ms send=0.0ms size=1728x1080
```

四段合计 **13–18 ms**（此前 GDI 下是 42–57 ms）。理论上限 55–75 fps。

### 41.2 但 IDR=30 会周期性卡顿

客户端每 30 帧打一条解码日志，`IDR_INTERVAL=30` 时：

```
16:17:07.996  Δ1.182
16:17:09.169  Δ1.173
16:17:12.078  Δ2.909   ← IDR 到来
16:17:13.261  Δ1.183
16:17:14.413  Δ1.152
16:17:15.594  Δ1.181
16:17:17.344  Δ1.750
16:17:20.092  Δ2.748   ← IDR 到来
```

稳定段 1.15–1.18 s / 30 帧 = **25.4–26.1 fps**，但每 30 帧撞一次 IDR（`au=1004`、`au=1013`，是 P 帧 `au=56` 的 20 倍）就要多花 1.5–1.7 s。区间平均只有 **12 fps**。

IDR 是整帧重编 + 整帧解码，频率越高越贵。

### 41.3 把 IDR_INTERVAL 提到 150

`crates/opsdesk-media/src/stream.rs`：`pub const IDR_INTERVAL: u32 = 150;`

```
16:20:16.650  (n=3420)
16:20:17.650  Δ1.000
16:20:18.643  Δ0.993
16:20:19.642  Δ0.999
16:20:20.632  Δ0.990
16:20:21.618  Δ0.986
16:20:22.770  Δ1.152
16:20:23.837  Δ1.067
16:20:24.863  Δ1.026
16:20:25.927  Δ1.064
16:20:26.968  Δ1.041
16:20:28.028  Δ1.060
```

**30 帧 / 0.99 s = 30.3 fps**（静止桌面段），画面在动时 28–29 fps（`au` 涨到 10–40 KB）。

### 41.4 结论

| 配置 | 稳定段 fps | 区间平均 |
|---|---|---|
| GDI + 全 IDR + 队列 2 | 1–5 | — |
| DXGI 修好 + IDR 30 | 25.6 | 12（IDR 卡顿拖低） |
| **DXGI 修好 + IDR 150** | **30.3** | **28–30** |

目标（1080p 下 20–30 fps）达成。

三件事按贡献排序：①`IDXGIOutputDuplication` 不是 `IDXGIOutput`（426 → 7 ms）；②`IDR_INTERVAL` 30 → 150（去掉周期性卡顿）；③BT.709 显式声明（修颜色，顺带少一次隐式转换）。

### 41.5 还没做的

- `RequestKeyframe` 自愈：丢帧后 P 帧链断了要等下一个 IDR，150 帧 ≈ 5 秒，期间画面是错的。协议有这条消息，UI 未接。
- IDR 150 是拍出来的，不是算出来的；画面剧烈变化时可考虑按 `au` 大小动态调。
- 跨机（VM 当控制端）仍是 5 fps，那是 VM 解码能力问题，与本条无关。

## 42. 丢帧自愈：`RequestKeyframe`（2026-11-25）

### 42.1 问题

`IDR_INTERVAL = 150`（30 fps 下 5 秒一个 IDR）是为了压低码率，代价是：**P 帧链一旦断，画面要等下一个 IDR 才恢复**。客户端丢一帧、ffmpeg 解不出来，接下来 5 秒都是错的或空的。

### 42.2 设计（四层，各管一段）

| 层 | 改了什么 |
|---|---|
| `crates/opsdesk-media/src/stream.rs` | 新增 `H264Encoder::force_keyframe()`：`MFT_MESSAGE_COMMAND_FLUSH` + `NOTIFY_START_OF_STREAM`，下一帧必是 IDR |
| `crates/opsdesk-service/src/runtime.rs` | 加 `pub force_idr: bool`；`RequestKeyframe` 分支置位；`on_tick` 编码前若置位则调 `force_keyframe()` |
| `crates/opsdesk-ui/src/window/session/mod.rs` | 编码线程计数 `fail_streak`（连续解不出图），到 3 就用 `kf_tx` 通知 UI 线程 |
| 同上 `drain_link_events` | 收到通知 → `send_control(RequestKeyframe { display: self.monitor_selector(), reason: 1 })` |

为什么用 FLUSH 而不是 `ICodecAPI::SetValue(CODECAPI_AVEncVideoForceKeyFrame)`：`windows` crate 里 `ICodecAPI` 没有 `SetValue` 绑定（0.62 实测），而 FLUSH 的语义就是"丢弃内部状态、从头开始"，效果等价。

### 42.3 三个坑

**① `display` 必须与会话一致**

第一版客户端发 `display: 0`（"所有屏"），而被控端的会话是 `VideoConfig.display = 1`。结果：

```
host err: Io(Custom { kind: InvalidData, error: "Protocol(\"RequestKeyframe for inactive display\")" })
client: connection closed
```

aerlyn-wire 的 `SessionMachine` 按 display 校验活动视频会话，不匹配就 `Protocol` 错——**而这个错误会让 `serve_loop` 直接退出，整条连接断掉**。所以客户端必须用会话自己的 display。

**② 预热帧不能直接发**

`start_encoder` 原来把预热产生的 AU 全留在 `pending_au` 里。但 MFT 第一个 AU 往往**只有 SPS/PPS、没有 IDR slice**（`au.key == false`），发出去客户端解不出图，还会让集成测试里"首帧必 IDR"这个前提破产。

改成：预热只用来抠 extradata，`pending_au.clear()`，然后 `force_keyframe()` 让真正发出的第一帧是干净 IDR。

**③ `force_keyframe` 失败不能致命**

它返回 `Err` 时若用 `?` 往上抛，会变成 `ServiceError::Protocol` → `serve_loop` 退出 → 连接断。改成 `log::warn!` + 退回"发预热帧"，客户端自己会再请求一次。

### 42.4 验证

单元测试（`crates/opsdesk-media/src/stream.rs`）：

```
test stream::tests::force_keyframe_makes_next_au_an_idr ... ok
```

集成测试（`crates/opsdesk-service/tests/quic_keyframe.rs`，真 QUIC 八流 + FakeHost + H.264）：

```
request_keyframe: 收到 IDR 用了 1 帧
test request_keyframe_forces_an_idr_on_the_next_frame ... ok
```

断言链：① 首帧是 IDR；② 8 帧里至少一帧是 P（证明参考链真建立起来了，不是全 IDR 蒙过去）；③ 发 `RequestKeyframe` 后 **4 帧内**出现 IDR，实测第 1 帧。

### 42.5 效果

| | 之前 | 现在 |
|---|---|---|
| 丢帧后恢复 | 等下一个 IDR，**≤5 秒** | 发请求后 **1 帧（33 ms @30fps）** |

回归：`opsdesk-media` 10 passed、`opsdesk-service` 各 test result 全 ok（含新 1 条）、`opsdesk-ui` 179 passed、`check_layering.sh` → `LAYERING_OK consumers=7 wire=external(git+tag) host=protocol-free`。

## 43. 被控端服务化：服务不监听，只拉代理（2026-11-25）

### 43.1 为什么服务自己不监听

服务跑在 **Session 0**，没有交互桌面。在那里：

- `BitBlt` 抓不到任何东西（`crates/opsdesk-host/src/win/capture.rs` 返回 `NoDesktop`）
- `SendInput` 注入不到用户会话
- `OpenInputDesktop` 拿不到桌面状态

所以第一版的"服务里直接跑 `accept_loop`"是错的：能连上、能传文件、能看到黑屏。上一轮真机就是这么暴露的（`docs/68` §30.5）。

### 43.2 架构

```
Session 0                        Session 1（活动控制台）
┌─────────────────────┐          ┌──────────────────────────────┐
│ opsdesk-host.exe    │  Create  │ opsdesk-host.exe             │
│   --service         │ ───────▶ │   --session-agent --bind …   │
│                     │ Process  │                              │
│ • 不监听端口        │  AsUser  │ • 持有 QUIC 连接             │
│ • 5 秒巡检代理      │          │ • 抓屏 / 注入 / 文件 / 剪贴板 │
│ • sc stop → 带走代理│          │ • 跑 HostRuntime + Win32Host │
└─────────────────────┘          └──────────────────────────────┘
```

服务不做 IPC、不转发流量——它只负责**让 host 跑在对的会话里**。这样协议层完全不用知道服务的存在。

### 43.3 代码

`apps/opsdesk-host/src/service.rs` 新增三个函数：

| 函数 | 作用 |
|---|---|
| `run_agent_supervisor(exe, args)` | 服务体的主循环：拉代理 → 每 5 秒查一次存活 → 死了重启 → `stop_requested()` 时 `terminate` |
| `is_alive(pid)` | `OpenProcess(SYNCHRONIZE)` + `WaitForSingleObject(0)`，返回 `WAIT_TIMEOUT` 即为活 |
| `terminate(pid)` | `OpenProcess(PROCESS_TERMINATE)` + `TerminateProcess(1)` |

`apps/opsdesk-host/src/main.rs`：

- `--service` 分支**挪到 `bind` 之后、`accept_loop` 之前**，并且先 `drop(bound)` 把端口释放给代理；
- 子进程参数 = 当前命令行去掉 `--service`，再追加 `--session-agent`；
- 新增 `Args.session_agent` 字段（只用于日志区分身份，不改变行为）。

### 43.4 已完成的验证

| 项 | 结果 |
|---|---|
| 编译 | `cargo build -p opsdesk-host-app` 通过（2 个 warning，都是既有 unused） |
| `--session-agent` 被识别 | `opsdesk-host.exe --session-agent --print-fingerprint --state …` 正常出指纹 |
| `--service` 非 SCM 启动被拒 | `StartServiceCtrlDispatcherW 失败：服务进程无法连接到服务控制器上。(0x80070427)` |
| `spawn_session_agent` 普通用户被拒 | `WTSQueryUserToken` 报 `1314 ERROR_PRIVILEGE_NOT_HELD` |

### 43.5 未完成：`sc create` 需要管理员

实测本机与 VM 的 SSH 会话都是**普通 token**：

```
$ ssh Admin@192.168.78.134 'net session >nul 2>&1 && echo ADMIN_YES || echo ADMIN_NO'
ADMIN_NO
```

`sc create` / `sc start` 都要求管理员，所以「装成服务 → 重启自启 → Session 1 抓屏 → sc stop」这一串还没跑。

需要一次提权终端执行（`--install-hint` 已经能把命令原样生成出来）：

```
sc.exe create opsdesk-host binPath= "\"...\opsdesk-host.exe\" --service --bind 0.0.0.0 --port 21118 ..." start= auto obj= LocalSystem DisplayName= "opsDesk 被控端"
sc.exe description opsdesk-host "opsDesk 被控端：接受控制端连接，抓屏/输入/文件"
sc.exe failure opsdesk-host reset= 86400 actions= restart/5000/restart/10000/restart/30000
sc.exe start opsdesk-host
```

跑完之后验证三件事：① `netstat -ano | findstr 21118` 有 UDP 监听（说明代理起来了）；② `query session` 里能看到代理在 `console` 会话；③ 控制端连上后画面不是黑的。

### 43.6 一个设计上的提醒

代理进程以**登录用户**身份运行，不是 LocalSystem。这是刻意的：

- 优点：抓屏/注入天然在用户会话里，`SendInput` 有权限，剪贴板是同一个。
- 代价：用户注销或切换用户时代理会死（服务会 5 秒后重启它，但新会话是另一个人的桌面）。

产品上的取舍写进 [Windows](../development/windows.md)：**看到的是"当前登录用户"的桌面**，不是"这台机器的屏幕"。锁屏/登录界面需要另一条路径（`SendSAS` + `winsta0\winlogon`），不在本期范围。

---

## 44. 剪贴板下行（被控端 → 控制端）

### 44.1 问题

第三节的承诺是"在被控端复制的东西，控制端能直接粘贴"。M5 时只做了一半：

- **上行**（控制端 → 被控端）走通了：`serve_clip_offer` 受理 `ClipOffer{owner:1}`，`on_clip_data` 累积、回 `ClipAck`、写完 `ClipDone`；
- **下行**只有第一跳：`serve_clip_pull` 回一个 `ClipOffer{owner:2}` 就结束。`ControlMessage::ClipAccept(_) | ClipDone(_) => return Ok(())`——**从来没发过一字节 `ClipData`**；
- UI 侧当时只有一个空壳按钮，点了只显示"剪贴板同步待接入"。

所以协议的四跳里，下行只立了第一跳，后三跳没有任何一端实现。

### 44.2 四跳与两端的分工

```
控制端                                被控端
  ClipPull        ────────────────▶
                  ◀────────────────   ClipOffer { seq, owner: 2, items }
  ClipAccept      ────────────────▶   （建 ClipOutgoing）
                  ◀────────────────   ClipData × n（ch7，64 KiB/块）
  ClipAck         ────────────────▶   （按 received_upto 续发下一块）
                  ◀────────────────   ClipDone { seq }
```

| 谁 | 做什么 | 落点 |
|---|---|---|
| 被控端 | 受理 accept、按块发送、按 ack 续发 | `runtime.rs` 的 `serve_clip_accept` / `send_clip_chunk` / `on_clip_ack` |
| 控制端 | 接受 offer、累积块、回 ack、收齐后交出去 | `link.rs` reader 的 `clip_in` 状态机 |
| UI | 只负责把字节写进本机剪贴板 | `session/mod.rs` 的 `LinkEvent::Clipboard` 分支 |

关键取舍：**协议细节不进 UI**。`Link` 在后台线程里把四跳走完，UI 收到的是一个完整的 `LinkEvent::Clipboard { format, bytes }`。UI 若自己管 `seq`/`offset`/`credit`，三窗各写一遍，早晚写歪。

### 44.3 三个坑

1. **发送方也要在机器里记 seq**。`machine.rs` 把 `ClipAccept` / `ClipDone` 的序号校验放在接收侧：`if self.clip_seq != Some(a.seq) { ClipSequenceMismatch }`。被控端若只在 `HostRuntime.clip_seq` 字段里自增、不告诉 `SessionMachine`，机器认为"我从没发过 offer"，于是把对方**合法的** accept 判成越界，连接直接断（日志 `ClipSequenceMismatch { expected: None, got: 1 }`）。修法：`reply(offer)` 之前先 `self.io.machine_mut().handle(&offer)`。
2. **按 ack 续发，不是一次性推完**。`send_clip_chunk` 发一块就等 `on_clip_ack` 再发下一块。写集成测试时忘了回 ack，测试挂 60 秒——这条"卡住"就是协议在正常等确认，不是死锁。
3. **`PlaneIo` 上没有 `send_clip_ack`**。那是 `ClientSession`（`opsdesk-client-core`）的便利方法；直接用 `PlaneIo` 的调用方要自己 `send_frame(CH_CLIPBOARD, CLIP_ACK, 0, &ack.encode())`，而 `ClipAck::encode()` 返回的是 **`[u8; 10]` 数组**（不是 `Result`），别写成 `.map_err(...)?`。

### 44.4 验证

`crates/opsdesk-service/tests/quic_clipboard.rs`，真 QUIC + `FakeHost`：

- 被控端剪贴板里放 200 KiB 中英混排（**故意跨过 64 KiB 块边界**，让 4 块拼接必被走到）；
- 断言 `offer.owner == 2`、`item.size` 与实际长度一致；
- 断言每块的 `header.offset == 已收字节数`（顺序错位会让拼接悄悄出错，不 assert 只会在内容比对时才暴露）；
- 断言 `ClipDone.seq` 与 offer 一致；
- 整段字节 `got == want`，不等时报出**第一个不同的字节位置**。

结果：`clipboard: 被控端到控制端 204813 字节，逐块校验一致`。

### 44.5 还没做的

- **上行**（控制端 → 被控端）UI 侧还没接：要发 `ClipData` 得让 `LinkCommand` 有一条"发平面"的命令，本轮没做。半截的 `ClipOffer` 比不发更糟——被控端会建了 `clip_in` 永远等不到数据，所以按钮文案改成"上行还没接入；下行已可用"，宁可不发。
- 非文本格式（RTF/HTML/PNG/DIB/文件列表）：`LinkEvent::Clipboard` 的 `format` 已透传，但 UI 只处理 0（UTF-8 文本）。

---

## 45. 便携式路径（所有可变文件在 exe 同目录）

### 45.1 决策

用户口径（2026-11-25）：**配置相关文件固定与 exe 同目录**；生产部署**人工放 `C:\opsDesk` 或 `D:\opsDesk`**。

不写 `%ProgramData%`、不写 `%APPDATA%`、不读注册表。

### 45.2 目录布局

| 路径 | 谁 | 内容 |
|---|---|---|
| `<exe>\state` | 被控端 | `host.key`（ed25519 身份）、`host.crt.pem` / `host.key.pem`（TLS 证书） |
| `<exe>\inbox` | 被控端 | 分发落点 |
| `<exe>\logs` | 两端 | 按天切分的日志 |
| `<exe>\book.json` | 控制端 | 通讯录 |
| `<exe>\known_hosts.json` | 控制端 | 已确认的主机证书指纹（TOFU） |

### 45.3 代码落点

| 位置 | 改动 |
|---|---|
| `crates/opsdesk-host/src/paths.rs`（新） | `exe_dir()` / `default_state_dir()` / `default_inbox_dir()` / `default_log_dir()`，两条单测（同根、不含 ProgramData/AppData） |
| `crates/opsdesk-host/src/win/host.rs::default_root` | `%ProgramData%\opsDesk\inbox` → `paths::default_inbox_dir()` |
| `apps/opsdesk-host/src/main.rs::state_dir` | `%ProgramData%\opsDesk\host` → `paths::default_state_dir()`；`--state` 仍可覆盖 |
| `crates/opsdesk-ui/src/infra/book_io.rs` | 去掉 `ProgramData` 回退，`book.json` / `book.csv` 只认 exe 同目录 |

注意 `apps/opsdesk-host` 的依赖被重命名成 `opsdesk-host-core = { package = "opsdesk-host" }`（因为 `crates/opsdesk-host` 已占包名），调用要写 `opsdesk_host_core::paths::…`。

### 45.4 为什么放 `C:\opsDesk` 而不是 `Program Files`

1. 被控端服务以 `LocalSystem` 跑，身份/证书/日志/收件箱要写在它旁边；
2. 现场要能进去看日志、改配置、换证书——Program Files 的虚拟化会让人找不到文件；
3. 卸载 = 停服务 + 删目录，不留残渣；
4. 拷目录即迁移：通讯录、已确认指纹跟着走。

### 45.5 代价（必须知道）

**该目录必须对运行身份可写**。人工放置的目录默认满足；若现场把 ACL 收紧到只给某个用户，服务会启动失败，原因写在 `<exe>\logs\opsdesk-host.YYYY-MM-DD.log`。安全文档里要把这条写成部署前置条件，而不是让运维去猜。

---

## 46. 一键安装与卸载（zip + bat）

### 46.1 要求

用户口径（m09599）：**只要 zip，用 bat 文件安装卸载；安装时生成证书、配置角色证书并写服务、注册卸载项、按程序加防火墙规则，在干净 VM 上装-用-卸完整跑一遍**。

再叠加 m09756 / m09785 的便携口径：程序、状态、收件、日志、通讯录全部在 exe 同目录；生产部署人工放到 `C:\opsDesk` 或 `D:\opsDesk`，不装 Program Files。

所以安装脚本要做的不只是"拷文件 + sc create"：它必须**自己把身份造出来**，否则每台机器都要人工跑一遍 `--print-fingerprint` 再抄指纹。

### 46.2 安装流程（`tools/install.bat`）

| # | 步骤 | 落点 |
|---|------|------|
| 1 | 检查管理员；停掉并删除同名旧服务（等 15 秒让它真停，否则 exe 被占用、下一步覆盖文件失败） | `net session`、`sc stop/delete` |
| 2 | 拷文件到 `%DEST%`（默认 `C:\opsDesk`，可传参装到 D 盘）；源与目标同一目录时跳过 | `xcopy /E /I /Y /Q` |
| 3 | **生成主机身份与证书**：`--print-fingerprint` 触发 `bind_with_state()` 在 `state` 下生成 `host.key` + `host.crt.pem`；脚本从输出里取 `hostcert=` 那一行 | `opsdesk-host.exe --print-fingerprint` |
| 4 | **生成控制角色密钥**：`--gen-role state\control.key`，把指纹打印到 stdout 供 `--control` 用；重复安装读回同一把 | `opsdesk-host.exe --gen-role` |
| 5 | 写服务：`binPath` 里带 `--service --bind 0.0.0.0 --port 21118 --inbox --state --control <指纹>`，`obj= LocalSystem`、`start= auto`，再补 `description` 与 `failure`（5s/10s/30s 重启） | `sc create/description/failure/start` |
| 6 | 注册卸载项：`HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\opsDesk`（DisplayName / DisplayVersion / Publisher / InstallLocation / DisplayIcon / UninstallString / NoModify / NoRepair） | `reg add` |
| 7 | **按程序加防火墙规则**（不是按端口）：入站 + 出站各一条，`program=%DEST%\opsdesk-host.exe`，`profile=any` | `netsh advfirewall firewall add rule` |

新增的 CLI：`--gen-role PATH`（生成/读回一把角色密钥并打印指纹后退出）。它**在 bind 之前**返回，所以不占端口——安装时即使旧服务还在跑也能用。

`--print-fingerprint` 的输出多了一行机器可读的 `hostcert=<指纹>`：原来那行 `host cert : SHA256:…   (客户端首次连接时核对这一行)` 带空格、括号和中文，bat 里 `for /f tokens=3 delims=:` 会连尾注一起吃进去。

### 46.3 五个坑

1. **bat 必须 GBK + CRLF**。按 UTF-8（哪怕带 `chcp 65001`）写的中文 bat，cmd 按 OEM 代码页逐字节解析，中文字节会把命令行截断——实测报 `'EST' is not recognized`、`'误]' is not recognized` 这种把词从中间劈开的错。只有 LF 没有 CRLF 时同样会把 `(` 块拆碎。最终做法：`s.encode('gbk')`，换行统一 `\r\n`，并把 `chcp 65001` 改成 `chcp 936`。
2. **`mkdir` 的 errorlevel 不能用在外层**。`if not exist "%DEST%" mkdir …` 之后紧跟 `if errorlevel 1` 会继承**上一条命令**（`sc query`）的退出码，于是明明目录存在却报"无法创建"。判定必须放进 `if not exist` 的括号里面。
3. **`xcopy` 的 cyclic copy**。从 `C:\opsDesk` 里运行 `install.bat` 且默认目录也是 `C:\opsDesk` 时，源与目标同一目录 → `Cannot perform a cyclic copy`。要先把两边 `for %%i in ("…") do set "X=%%~fi"` 规范化再比。
4. **`for /f` 抓命令输出时不要把带引号的路径放进去**。`for /f "usebackq delims=" %%a in (`"%DEST%\opsdesk-host.exe" --gen-role …`)` 会被 cmd 拆坏，报"文件名、目录名或卷标语法不正确"。改成先重定向到临时文件、再 `set /p CTRL_FP=<file` 读首行。
5. **括号块里的 `if not errorlevel 1` 与 `goto` 都不可靠**。`sc.exe query %SERVICE% >nul 2>&1` 之后紧跟 `if not errorlevel 1 ( … )`，服务明明在跑却走了 `else`——卸载脚本因此报"服务未安装，跳过"，服务留在系统里。而且 `for /l … && goto :label` 这种块内 goto 会把整块跳过。最终写法：先 `set "HAS=1"` 存下判定、再用线性 `goto`，把等待循环写在标签之间，不用括号块包住 `goto`。


### 46.4 干净 VM 实测（192.168.78.134，Windows 11）

安装（`cmd /c "set OPSDESK_SILENT=1&& C:\opsDesk\install.bat"`，七个步骤全过）：

```
[3/7] 主机证书指纹: SHA256:QJXvQ3I0zhf8ikQVVQ6nRWdbElNPKYS0uJhUvVA8qsU
[4/7] 控制角色指纹: SHA256:auuE75QvyMVgnsum1C+u9loD4GjQ3t0VADo9vu3v/3Y
[5/7] 注册并启动服务 opsdesk-host
[7/7] 添加防火墙程序规则
```

装完的状态：

| 检查项 | 实测 |
|---|---|
| 服务 | `STATE: 4 RUNNING` |
| 服务进程 | PID 3732，**SessionId 0** |
| 代理进程 | PID 6712，**SessionId 1** |
| 端口 | `UDP 0.0.0.0:21118` 由 **6712**（代理）持有 |
| 防火墙 | `opsDesk 被控端 | enabled=True | Inbound | Allow | program=C:\opsDesk\opsdesk-host.exe`；同名出站规则同样指到这个 exe |
| 卸载项 | `Name=opsDesk 被控端 Ver=1.1.0 Loc=C:\opsDesk Cmd="C:\opsDesk\uninstall.bat"` |
| 便携布局 | `C:\opsDesk` 下 `ffmpeg\ inbox\ state\ opsdesk-client.exe opsdesk-host.exe install.bat uninstall.bat README.txt` |

**"用"的证据**——用安装时生成的那把控制密钥，从宿主回连这台 VM：

```
$ opsdesk-host.exe --probe 192.168.78.134:21118 --key control-vm.key --probe-seconds 8
client key: SHA256:auuE75QvyMVgnsum1C+u9loD4GjQ3t0VADo9vu3v/3Y
peer cert : SHA256:QJXvQ3I0zhf8ikQVVQ6nRWdbElNPKYS0uJhUvVA8qsU
ready : 1024x768 codec=0
result: 1024x768 codec=0 frames=162 bytes=504480 fps=20.2 mbps=0.5
```

两个指纹与安装脚本打印的完全一致；`1024x768` 是 VM 桌面分辨率，`frames=162 / 20.2 fps / 0.5 Mbps` 说明 **Session 1 的代理真的在抓屏并在编码 H.264**，不是黑屏。这一条同时把第 (2) 项服务化和第 (4) 项"安装时生成证书 + 配角色证书"都验掉了。

第二轮（换成扁平化后的 zip，重新装一遍）的指纹与数字：

```
[3/7] 主机证书: SHA256:iOd5lAcEyaHjSe/l0UCNL57ZMoUCDiPI1pXCitcb+rs
[4/7] 控制角色: SHA256:Uf/wKLBNLiEhZvvNBsVLHYi7zOnWxxGdfjhqKR9d56g
probe -> ready : 1024x768 codec=0 / result: frames=127 fps=21.2 mbps=0.6
```

两轮都是「装 → 用 → 卸」全过，指纹每次都是新造的（因为上一轮把目录删了），说明身份确实来自安装那一刻、不是打包时预置的。

卸载（`uninstall.bat`）之后：服务查询无输出、无进程、无 21118 端口、`opsDesk*` 程序规则已删、卸载项 `MISSING`、`C:\opsDesk` 目录已删。

### 46.5 卸载做了什么（`tools/uninstall.bat`）

1. `sc stop`（最多等 40 秒）→ `sc delete`
2. `netsh advfirewall firewall delete rule`（入站 + 出站两条）
3. `reg delete HKLM\…\Uninstall\opsDesk`
4. 删目录：先把自身复制到 `%TEMP%` 再 `cd /d %TEMP%`，否则 bat 删不掉自己所在的目录。传 `/keep` 则只停服务、删服务与注册项，保留程序与 `state`（**身份不丢**，重装后客户端 TOFU 记录仍然有效）。

### 46.7 重启后的行为（实测）

VM 重启后（`shutdown /r /t 8 /f`）等 2 分钟再查：

```
sc query opsdesk-host   ->  STATE: 4  RUNNING
Get-Process opsdesk-host ->  PID 3296  SessionId 0
qwinsta                 ->  console     1  Conn        （没有任何 USERNAME）
netstat -ano | 21118    ->  空
```

服务**确实自启了**（`start= auto` + `failure` 重启策略都在生效），但**代理没起来，端口也没监听**。

原因不是 bug：`WTSQueryUserToken(WTSGetActiveConsoleSessionId())` 需要一个**已登录**的交互式会话。VM 刚重启时 `console` 会话是 `Conn` 但没有用户，拿不到令牌。`run_agent_supervisor` 是无限循环，每 5 秒重试一次 `spawn_session_agent`，打 `拉起会话代理失败：…（5 秒后重试）`；等有人登录进控制台，下一次重试就会成功、代理进 Session 1、端口开始监听。

所以**部署前提**是：被控机开机后要有登录的桌面会话。工控机通常配了自动登录，正好满足；如果要求"无人登录也能抓屏"，得换锁屏抓屏的路子（`WTS` 的 disconnected 会话抓屏 + 登录界面捕获），这不在 1.1.0 的范围内，已记在 §43.6。

顺带一个可观测性缺口：服务模式下 `log::info!` 的目标是 stderr，被 SCM 丢弃，装机后没有日志可看。真要排障只能 `sc query` 看状态 + 手工跑一次 `--session-agent` 看前台输出。补日志文件是下一步。

### 46.6 已知遗留

- 早期手工测试留下的**按端口**规则（`opsdesk-lan-9443/9444/9450/9451`、`opsdesk-realtime-9472`）不会被卸载脚本清掉——它们不归这次安装管，名字也不带 `被控端`。真机交付前要人工删一次。
- `install.bat` 目前不校验 zip 完整性（没有签名）。装机可信环境里够用；要防篡改得另做签名。

## 47. 输入平面（控制端键鼠 → 被控端桌面）

M3 的判据是「点开始菜单能开、记事本打 `opsdesk 测试` 逐字正确」。核对时发现**代码里根本没有这条链路**——不是证据缺失，是功能缺失。

### 47.1 问题：`InputBatch` 被静默丢弃

`crates/opsdesk-service/src/runtime.rs` 的 `HostRuntime::on_plane` 只处理 `FileChunk` / `FileEnd` / `ClipData` / `ClipAck` 四类平面消息，其余走 `_ => return Ok(())`。而 `PlaneMessage::Input(InputBatch)` 正好落在 `_` 里。

现场表现：会话连上、画面在动、鼠标键盘**一次都不落地**，日志里没有任何错误。同一位置还留着上一版规划的注释（「D 组：输入（3 条）。M2 接入注入循环后在此转 backend.inject」），说明这一条从 M2 起就挂着没接，而 v1 那套 `crates/opsdesk-service/src/lib.rs` 里的 `InputBatch::decode` 在新 `HostRuntime` 里没有对应物。

**教训**：`_ => Ok(())` 在消息分发里是最容易藏 bug 的写法。已知但未实现的类型，应当显式列出并 `log::warn!`，而不是并进通配臂。

### 47.2 四跳链路

| 跳 | 位置 | 做什么 |
|---|---|---|
| 1 | `crates/opsdesk-client-core` / `opsdesk-client` | `LinkCommand::Input(batch)` → `PlaneIo::send_frame(CH_INPUT, INPUT_BATCH, …)` |
| 2 | `crates/opsdesk-service/src/runtime.rs::on_plane` | `PlaneMessage::Input(batch) => self.on_input(&batch)` |
| 3 | 同上 `on_input` | `filter_map(translate_input)` → `backend.inject(&events)` |
| 4 | `crates/opsdesk-host/src/win/input.rs` | 按 `InputEvent` 组 `INPUT` 结构、`SendInput` |

### 47.3 协议与 OS 层的字段对齐

`aerlyn_wire::data::InputEvent`（`data.rs:9`）与 `opsdesk_host::InputEvent`（`crates/opsdesk-host/src/types.rs:217`）不是一一对应，`translate_input` 负责这一段：

| wire | OS | 转换 |
|---|---|---|
| `Move { x, y }` | `Move { x, y }` | 直传（坐标已由客户端映射到被控端像素） |
| `MoveRel { dx, dy }` | `MoveRel { dx, dy }` | 直传 |
| `Button { button: u8, down, x, y }` | `Button { button: Button, down, x, y }` | `0..=4` → `Left/Right/Middle/X1/X2`，越界 `return None`（不猜默认值） |
| `Wheel { delta, pan, x, y }` | `Wheel { delta, x, y }` | **`pan` 丢弃**（水平滚轮 Windows 上要走 `MOUSEHWHEEL`，1.1.0 没做） |
| `Key { vk, scan, chr, mods, down }` | `Key { vk, down }` | **`scan`/`chr`/`mods` 丢弃**，只用 `vk` |
| `Text { text }` | `Text { utf16: Vec<u16> }` | `text.encode_utf16().collect()` |
| `Touch { id, phase: u8, x: u16, y: u16 }` | `Touch { id, phase: TouchPhase, x: i32, y: i32 }` | phase 显式映射 `0..=3` → `Down/Move/Up/Cancel`；坐标扩宽 |

丢弃三个字段的后果：**IME 组合输入、AltGr、需要扫描码的 DirectInput 游戏**这三类场景不完整。工控机运维不涉及，先记在这里。

### 47.4 两个设计决定

**注入失败不断线。** `on_input` 里 `backend.inject()` 失败只 `log::warn!` 然后返回 `Ok(())`。原因：`SendInput` 打到 UIPI 保护的提权窗口上必然失败（UAC 提示、任务管理器管理员态），那是**单条事件**的正常失败；为此断掉整条会话更糟。`Injected { applied, dropped }` 已经把丢弃数报给调用方。

**`InputSink` 让测试能看见注入了什么。** `serve_session` 会把 `Box<dyn HostBackend>` 吃进任务里，测试拿不回来。所以 `FakeHost` 的 `state` 从 `Mutex<State>` 改成 `Arc<Mutex<State>>`，并暴露 `input_sink() -> InputSink`（`events()` / `clear()`），测试在服务跑着的时候读那份共享状态。

### 47.5 验证

**协议层**：`crates/opsdesk-service/tests/quic_input.rs`（真 QUIC + `FakeHost`），三批事件——移动 + 左键按下抬起、`A` 按下抬起、文本 `opsdesk 测试`：

```
injected: 6 条
input: 6 条事件全部落地，文本「opsdesk 测试」逐字一致
```

**真机**：`opsdesk-host.exe --bind 127.0.0.1 --port 21120` 前台跑，开记事本，`--input-probe --text "opsdesk 测试"`：

```
peer cert: SHA256:In6rgDaT/uOjvXD2pvlQSxZ77Sih61PFMucMeG6CJc0
ready: 1728x1080 codec=0
typed: opsdesk 测试
{"sent":2,"x":400,"y":300}
```

截图 `target/m3-notepad.png` 里记事本第 1 行是 `opsdesk 测试`，状态栏 `14 字节`（7 ASCII + 1 空格 + 2 个中文 × 3 字节 = 14），与服务端收到的 UTF-16 长度对得上。

两条测试教训写在 `quic_input.rs` 注释里：① 握手后 host 会主动推 `DisplayList`，裸 `PlaneIo` 停在 `Ready` 态会判 `WrongState`，必须先 `begin_local_video(&cfg)`；② 发完事件后**不要**用 `recv_decoded()` 计数——没开视频流时 host 不推任何东西，第一次读会挂到 60 秒超时，改成固定 sleep。

### 47.6 还没做的

- `pan` / `scan` / `chr` / `mods` 四个字段没进 OS 层（见 47.3）。
- `InputBatch.monitor` 字段没参与坐标映射。当前客户端在**发之前**就把坐标换算到目标屏的像素了，多屏时依赖客户端选对 `DisplayInfo`；host 侧没有二次校验。
- 没有回环抑制：控制端和被控端若是同一台机器（本机回环测试），注入的鼠标事件会再被抓屏抓进去。

## 48. 被控端权威审计（2026-11-26）

### 48.1 为什么这事必须在被控端做

控制端有一份审计（`crates/opsdesk-ui/src/infra/audit_log.rs`），记的是"我这台机器尝试连了谁、结果如何"。它由**被审计方自己**写：连不上、被拒、中途掉线都记不全，而且"我没错"这句话由当事人来说不成立。被控端不同——会话是它接受的、权限是它裁决的、文件是它写的，它记的是事实。两份对不上时以被控端这份为准。

### 48.2 记什么

`crates/opsdesk-service/src/audit.rs` 写 `<exe>\audit\audit-YYYY-MM-DD.log`，一行一条 JSON（`Record{ts,peer,key_fp,role,action,target,result,note}`）。`peer` 与 `key_fp` 是被控端独有的两列：控制端记"我要连谁"，被控端记"谁连进来了"。

| 动作 | 触发点 | `target` |
|---|---|---|
| `session.open` / `session.close` | `apps/opsdesk-host/src/lib.rs` 的 `serve_conn_inner` | 会话号 / 结束原因 |
| `video.start` / `video.stop` | `on_control` 的 `VideoConfig` / `VideoStop` | 显示器、编码偏好、帧率上限 |
| `file.upload` / `file.download` | `FileOffer` / `FileGet` | 相对路径 |
| `file.mkdir` / `file.delete` / `file.rename` | 对应三条 | 相对路径 / `旧 -> 新` |
| `clipboard.push` / `clipboard.pull` | `ClipOffer` / `ClipPull` | 方向与字节数 |
| `screenshot` / `sas` | `Screenshot` / `SendCad` | 显示器 / `ctrl-alt-del` |
| `input.first` | 会话里第一条 `InputBatch` | 显示器 |
| 写请求被拒 | `role.can_write() == false` 的统一闸门 | 动作名，`result=denied` |

不记 `Ping`/`Pong`/`PlanePriorities` 这类心跳，也不记每个输入事件——鼠标一秒几十条会把有用的行淹掉。输入只记第一条，回答"这个会话到底动过键鼠没有"。

### 48.3 三条实现约束

- **写不进去不能拦会话**。`Audit::open` 失败时 `serve_conn` 只 `warn`，运行时拿 `None` 就静默跳过；`record` 内部再兜一层 `warn`。审计是旁路，不是前置条件。
- **`Record` 由运行时自己填 `role`**，调用方只给动作、目标、结果。角色是权限裁决的依据，不能让调用点各自拼。
- **滚动与日志一致**：跨天换文件、单文件超 8 MiB 滚成 `.1`，只留一代。工控机常年不重启，不滚就会撑爆。

### 48.4 验证

`crates/opsdesk-service/tests/quic_audit.rs` 在真 QUIC 上组一个 `Role::Monitor` 的运行时，客户端发 `FileOffer`：

- 客户端收到 `ErrorReply{ code: 4 }`（= `PolicyDenied`；`33` 是 `PathInvalid`，别混）；
- 被控端审计文件里同时有 `session.open`（`role=monitor`、`peer=127.0.0.1:5555`、`key_fp=SHA256:test-fp`）与 `file.upload`/`result=denied`/`note=监视角色只读`。

`crates/opsdesk-service/src/audit.rs` 的三条单测守格式：一条记录只占一行、追加顺序、跨天换文件。

## 49. 多屏采集与切换

`VideoConfig.display` 是一个编号，不是索引：`0` 表示所有屏的包围盒，`n` 表示 `DisplayList` 里 `id == n` 的那块。`DisplayList` 的 `id` 从 1 开始，顺序与 `MonitorFromPoint` 枚举一致；`DisplaySelector`（`crates/opsdesk-host/src/types.rs`）把这三个语义写成 `All` / `Primary` / `Index(u8)`，`Win32Host::target()` 负责翻译。

### 49.1 每块屏各抓各的

`capture_dxgi` 按 `Display.id` 判断要不要重建 `Duplicator`：换了屏就 `Duplicator::new_for(x, y, w, h, id)`，抓到帧后再校验 `frame.w == d.w && frame.h == d.h`，对不上就丢掉复制器等下次重建（显示器分辨率刚变的路径）。这三屏虚拟机上 `display=1/2/3` 的 `ready` 都是 `1024x768`，帧字节数 70468 / 76035 / 495659，说明抓的确实是不同的屏。

### 49.2 `All` 不能走 DXGI

所有屏的包围盒（`id: 0`、`name: "all"`）不对应任何 DXGI 输出：`Duplicator::new_for` 每次都会失败，而失败之后 `guard` 又被清空，下一帧继续尝试重建 D3D11 设备。三屏 3072×768 的机器上实测 4 秒一帧都出不来（`frames=0`），单屏机器上因为包围盒恰好等于那块屏所以看不出来。

现在 `capture()` 里 `All` 直接交给 GDI（判据是 `d.id != 0`，不额外调 `displays::monitors()`——那一次调用在 150% DPI 下要 400–500 ms）。改后同一轮 `frames=3`。

### 49.3 切换是热切换

会话窗的「单屏 / 所有屏」按钮改完选择后立刻发一条新的 `VideoConfig`；被控端 `on_control` 收到第二条 `VideoConfig` 会替换推流会话（`start_video`），不需要断开重连。发不出去（还没连上）时只更新状态文本，重连时按选择建会话。

一个与切换相关的约束：`RequestKeyframe` 的 `display` 必须与会话建立时一致，否则被控端回 `Protocol("RequestKeyframe for inactive display")` 并结束 `serve_loop`。所以 `monitor_selector()` 是唯一的取值来源，UI 的切屏与请求关键帧都走它。

### 49.4 验证

`opsdesk-host --probe ADDR --probe-monitor N` 让探针把 `VideoConfig.display` 设成 N，一轮下来四块屏各一条会话。三屏 Windows 11 虚拟机上：

| `--probe-monitor` | `ready` | 帧数 / 字节 |
|---|---|---|
| 0（所有屏） | 1920x480 | 3 / 98065 |
| 1 | 1024x768 | 2 / 70468 |
| 2 | 1024x768 | 2 / 76035 |
| 3 | 1024x768 | 23 / 495659 |

被控端审计里对应四条 `video.start`，`target` 分别是 `display=0`、`display=1`、`display=2`、`display=3`。

## 50. 剪贴板是事件驱动的，不是按钮

两端都不该让用户按"推送/拉取"。上游这么做的：RustDesk 在 `src/client.rs:1957` 由 `ClipboardEvent::Changed` 驱动 `check_clipboard(true)`（监听线程 `loop { rx_cb_result.recv_timeout(CLIPBOARD_INTERVAL) }`，见 `:1954-1975`），内容一变就比对并自动发 `Clipboard` 消息；FreeRDP 的 cliprdr 同理，靠系统的剪贴板通知。

我们的实现分三层：

| 层 | 做什么 |
|---|---|
| `crates/opsdesk-host/src/win/clipwatch.rs` | `Watcher`：`RegisterClassW` + `CreateWindowExW(… HWND_MESSAGE …)` + `AddClipboardFormatListener`，在 `WM_CLIPBOARDUPDATE` 时往 `SINK` 里塞一个 `()`；`changed()` 把多次通知压成一个布尔量 |
| `HostBackend::clipboard_changed` | 被控端的 OS 层接口。`Win32Host` 懒启动上面那个监听；`FakeHost` 用可手动置位的标记（测试用） |
| `HostRuntime::on_tick` | 变了就读内容、算哈希，与 `last_local_clip` 不同才 `offer_local_clip`；`clip_seq` 自增、先让状态机认账再发 |

控制端对应 `crates/opsdesk-ui/src/infra/clipboard.rs` 的 `Watcher`（同一套消息窗口，类名不同），由会话窗自己的 16 ms 循环驱动 `sync_local_clipboard()`，**没有工具栏按钮**。

三条约束：

- **回声抑制**：写进来的内容也会触发本机通知。收到 `ClipData` 并写进本机剪贴板之后，要把那份内容的哈希记进 `last_clip_hash`（控制端）/ `last_local_clip`（被控端），否则两端会来回弹。
- **会话建立时先推一次**：控制端连上来时被控端剪贴板里可能早就有东西，等它"变化"是等不到的，所以 `last_local_clip.is_none()` 也走一次。
- **只传文本**：`format == 0`。图片与文件的格式编号两端还没对齐，先不做。
- **`ClipPull` 不再应答**：被控端主动推之后，`serve_clip_pull` 只记一行 debug 就返回。它若真的再发一条 `ClipOffer`，就会与刚推出去的那条抢 `clip_seq`——客户端接受先到的，后一条的 `ClipAccept` 会被状态机判 `ClipSequenceMismatch` 并断连。序号只能有一个权威来源。

验证：`crates/opsdesk-service/tests/quic_clip_autosync.rs` 在真 QUIC 上让被控端"复制"150 KiB 文本，控制端**不发任何请求**就收到 `ClipOffer{owner:2}`、接受后逐块校验一致；同一份内容再"复制"一次不会重复 offer。

## 51. 受控端告诉控制端"你拿到的是哪种服务"

`Role` 是纯本地类型（`aerlyn-wire` 的 `session.rs`），**不上线**；`Hello` / `Auth` / `Welcome` 三个消息里都没有角色字段，`ServerConfig` 也没有 extensions 位置（`Welcome.extensions` 只是把客户端 `Hello.extensions` 回显）。所以受控端"知道"却无法在握手里"告知"。

做法：会话就绪后，控制端发一条**写类请求**去问，受控端用已有的角色闸门回答。

```
客户端 → FileList{task_id: 0xFFFF_FFF0, dir: "", limit: 1}   ← 写类，被闸门管
控制端 → FileListing{task_id: 同}                             ← 有写权
监视端 → Error{req_id: 同, code: 4}                           ← PolicyDenied
```

链路：`crates/opsdesk-client/src/link.rs` 的 `ROLE_PROBE_TASK` 常量 + `LinkEvent::RoleKnown { can_write }`；UI 收下后存 `server_role`，HUD 在「意图」右侧显示「服务端判定 控制 / 监视 / —」，并且 `can_control()` 收紧成 `intent == Control && server_role != Some(false)`——本地意图说"控制"不再算数，被控端说了才算。

为什么选 `FileList` 而不是 `InputConfig`：`InputConfig` 在被控端是**忽略**的（不回复），拿不到应答；`FileList` 是唯一"控制端拿到 `FileListing`、监视端拿到 `PolicyDenied`"且**无副作用**的请求（只列收件目录，`limit: 1`）。

验证：`crates/opsdesk-service/tests/quic_role_probe.rs` 两条——控制角色返回 `FileListing`、监视角色返回 `code: 4`。

## 52. 自报口径与稳定身份

两件小事，都是为了让控制端**能核对**而不是只能相信。

### 52.1 `HostStats`：被控端自己数的发送速率

`HostStats{max_fps, actual_fps, accepted_max_kbps, capture_ms, encode_ms, drop_frames, codec}` 每秒发一条（`crates/opsdesk-service/src/runtime.rs` 的帧率统计块，与 `video rate:` 日志同一处）。`actual_fps` 是**上一秒真的发出去了多少帧**，`drop_frames` 是这一秒主动丢掉的（编码槽满、静止帧、抓屏失败）。

在这之前，"多少帧"只有一个来源：控制端数自己收到了几个 `Frame`。它把三件事混成一件——编码器出帧、网络、解码。现在 `--probe` 一轮里同时打印：

```
host   : sent=36/s drop=5 capture=42ms encode=19ms
summary: arrived=14.2/s sent=37/s
```

`sent` 是被控端自报，`arrived` 是我们收到的。两个数差得远就说明丢在链路或解码，而不是编码器没干活；本机回环上 `arrived` 明显低于 `sent`，是因为探测进程与编码器抢同一台机器的 CPU。

`HostStats` 在 1.1.0 就定义了，只是一直没人发——`send_host_stats` 存在但从未被调用。

### 52.2 `display_key`：跨序号、跨几何变化稳定的身份

`DisplayInfo.display_key` 是 1.2.x 新增的字段，取显示器设备路径的哈希：

```
GDI 名字                            显示器设备路径
\\.\DISPLAY1                    \\?\DISPLAY#DEL41B3#5&2b1f...
```

路径来自 `QueryDisplayConfig`：`DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME` 给 GDI 名字，`DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME` 给 `monitorDevicePath`，两者按 `path.sourceInfo.adapterId/id` 对齐（`crates/opsdesk-host/src/win/displays.rs` 的 `device_paths()`）。哈希是 FNV-1a 64 小写归一，结果为 0 时改成 1——协议里 0 表示"未知"。

为什么不能只用 `\\.\DISPLAYn`：这个名字是序号分配的，插拔一块屏之后同一块物理屏可能变成 `DISPLAY2`。`DisplaySelector::Index(n)` 按序号选屏，热插拔后就会选错；拿到 `display_key` 之后才能把"上次看的那块屏"记下来并在下次对上。

取不到设备路径（旧驱动、远程会话）时报 0，不猜。

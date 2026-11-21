# HostBackend 契约（M0 落地规格）

> 对象：`crates/opsdesk-host`（新建）与 `crates/opsdesk-service`（重建）。
> 依据：协议库 `git@github.com:yonzL/Aerlyn.git` 的 Aerlyn Wire 1.1.0（`docs/protocol.md`、`src/`），本仓库 `crates/opsdesk-*` 实测。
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

**`screenshot_to_file` 的方向要澄清**：`Screenshot` 是 C→H 消息（`aerlyn-wire/src/machine.rs:598`），host 收到后抓屏，但协议没有"把图片回给客户端"的消息。产品口径（`newdocs/usage.md`）是**截图存在控制端的本机**，因此正解是：host 抓屏后把编码字节通过 `ch3` 加一个约定文件名推给控制端，或 M5 时给协议提一条 `ScreenshotResult`。**M0 先按"host 只抓、只落本地指定路径"实现**，回传留到 M5 决策。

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
2. 统一分隔符：`\` → `/`；折叠重复 `/`。
3. 拒绝任何段等于 `..`；拒绝盘符（`C:`）与 UNC（`\\`）——**root 是唯一根**。
4. 规范化后与 `root` 拼接，再取 `canonicalize()`，断言结果仍以 `root.canonicalize()` 为前缀。
5. `name` 单独校验：不得含 `/` 或 `\`，不得是 `.`/`..`，不得是保留设备名（`CON`/`PRN`/`AUX`/`NUL`/`COM1-9`/`LPT1-9`）。
6. 符号链接（junction/reparse point）：M0 直接拒绝（`attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0` → `PathInvalid`）。放行要等有明确的"允许跟随"策略。

这条规则的验收是**恶意输入测试**（§7 A-4），不是代码评审。

---

## 7. 验收判据

| 编号 | 判据 | 可执行断言 |
|---|---|---|
| A-1 | 分层不被破坏 | `grep -c aerlyn crates/opsdesk-host/Cargo.toml` → **0**；`cargo tree -p opsdesk-host \| grep -c aerlyn` → **0** |
| A-2 | 53 条消息穷尽 | `on_control` 里 `ControlMessage::Unknown` 之外无 `_ =>` 兜底；改 `aerlyn-wire` 加一条消息 → `cargo check -p opsdesk-service` **报错**（non_exhaustive 关闭的前提下） |
| A-3 | FakeHost 可跑完整会话 | `cargo test -p opsdesk-service --test full_plane_with_fake` → 一条 QUIC loopback 会话里跑通 `DisplayList`→`DisplayListing`、`FileList`→`FileListing`、`FileOffer`→`FileDone`、`FileGet`→`FileEnd`、`ClipPull`→`ClipOffer`、`Screenshot`→落盘 |
| A-4 | 路径穿越被拒 | 对 `dir` 取 `..\..\Windows\System32`、`C:\`、`\\?\C:\`、`foo/../../bar`、`con`、含 NUL 六种输入 → 全部返回 `PathInvalid`(33)，且 `root` 外无新文件 |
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

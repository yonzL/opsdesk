---
type: research
title: LDesk 画面链路考古（采集 → 编码 → 传输 → 渲染）
status: active
date: 2026-11-15
source_repo: D:\dev_ai\LDesk
readonly: true
---

# LDesk 画面链路：采集 → 编码 → 传输 → 客户端渲染

> 方法：只读 `D:\dev_ai\LDesk`，不编译、不改上游；每条结论给 `文件:行`（相对 `D:\dev_ai\LDesk`）。
> 与 `docs/` 内的里程碑报告交叉核对，冲突处一律以**源码为准**并在正文注明。
> 标记说明：`✅ 已确认`（源码直读）/ `🟡 需真机验证`（源码能推出但未实测）/ `❌ 未找到`。

---

## 一、结论摘要

1. **采集：DXGI Desktop Duplication 为主，GDI 兜底，没有 WGC。** 一条专用线程独占"采集+编码"，DXGI 初始化失败就整体回退 GDI；DXGI 运行中 `ACCESS_LOST` 走"重建 duplication"而不是回退（`capture/pipeline.rs:138-163`、`capture/dxgi.rs:76-112`、`capture/dxgi.rs:216-233`）。
2. **编码：Media Foundation H.264 MFT，硬编优先、软编兜底，输入 NV12。** 关键参数是 4 Mbps 均值 / 6 Mbps 峰值、GOP=20（=1 秒）、B 帧=0、LowLatency=1、BT.709 有限范围；**每个关键帧前手工前置 SPS/PPS**，让码流自包含（`encode/mf.rs:15-16`、`encode/mf.rs:250-295`、`pipeline.rs:176-181`、`pipeline.rs:229-237`）。
3. **传输：QUIC 单向流上一帧一条 `VideoMsg::Frame`，不做应用层分片。** 靠 QUIC 自身可靠流保证完整，消息体是 `[u32 BE len][protobuf]`，单帧上限 16 MiB；`seq`/`pts_ms`/`keyframe` 三个字段配 `ForceIdr{after_seq}` 做关键帧请求，**丢帧只发生在采集侧**（有界队列深 2，满了 `try_send` 丢弃），不在传输侧重传（`ldesk-proto/src/lib.rs:46`、`ldesk-transport/src/lib.rs:326-331`、`pipeline.rs:29-32/238-243`）。
4. **客户端渲染：`RenderImage`（不是 `img(path)`），像素缓冲是 BGRA，通道顺序一处都不许动。** `nv12_to_bgra` 的输出直接塞进 `RenderImage::new([Frame::new(...)])`；LDesk 曾在这里多写了一次 `swap(0,2)` 导致红蓝互换，删掉即修好（`ldesk-ui/src/session_window.rs:313-318`、`docs/12-m3-progress.md:390-402`）。
5. **HUD 全是"上报值"，不是猜的**：采集后端名称由被控端每秒一次 `VideoMsg::Feedback` 带过来；编解码器只在 `VideoConfig` 里发一次；帧率/码率由被控端按 ~1 秒窗口用 `frames_sent`/`bytes_sent` 增量算；RTT 是客户端自己做 1 Hz Ping/Pong（`ldesk-transport/src/lib.rs:736-778`、`:1776-1813`）。**多显示器切换在源码里 ❌ 未找到实现**（`display_info()` 硬编码 1920×1080 单屏）。

---

## 二、源码证据表

### 2.1 问题 1：采集用什么？为什么？有没有回退？

| 结论 | 证据（文件:行） |
|---|---|
| 模块定位写死"GDI（M2 基线）与 DXGI（M2 主路径）"——**没有 Windows Graphics Capture (WGC)** | `crates/ldesk-host/src/capture/mod.rs:1-3` |
| DXGI 优先 → 失败回退 GDI，回退分支带里程碑编号（D-M3-2：回退必须保留） | `crates/ldesk-host/src/capture/pipeline.rs:138-163` |
| 回退是"启动时一次性决定"，运行中不再换后端；后端名写进 `backend_name` 供 HUD 读 | `capture/pipeline.rs:139-163`、`capture/pipeline.rs:103-107` |
| 判据（airhand）：`LastPresentTime == 0` = 只动了鼠标；`AccumulatedFrames == 0` = 没有新帧合成 → 都当"无变化" | `crates/ldesk-host/src/capture/dxgi.rs:1-10`、`:92-97` |
| `AcquireNextFrame` 超时 `DXGI_ERROR_WAIT_TIMEOUT` → `Ok(None)`（不是错误） | `capture/dxgi.rs:80-81` |
| `DXGI_ERROR_ACCESS_LOST`（改分辨率/切安全桌面）→ 重建 duplication，本帧当"无变化" | `capture/dxgi.rs:82-87`、`:148-168` |
| 释放顺序（rustdesk）：**先 `Unmap` 再 `ReleaseFrame`**，资源引用先 drop | `capture/dxgi.rs:99-107`、`:142-143` |
| `DuplicateOutput1`（`IDXGIOutput5`，只请求 `B8G8R8A8_UNORM`）失败 → 回落 `DuplicateOutput` | `capture/dxgi.rs:216-233` |
| `RowPitch` 可能 > `w*4`，必须逐行拷 | `capture/dxgi.rs:136-141`、`:258-267` |
| GDI 兜底：`GetDC(NULL)` + `BitBlt(SRCCOPY)` 到**复用**的 top-down 32bpp DIBSection；注释写明"重建会慢到不可用" | `crates/ldesk-host/src/capture/gdi.rs:1`、`:46-98`、`:100-123` |
| GDI 只 `SRCCOPY`，**不**用 `CAPTUREBLT`（上游注释自认会让光标闪；光标走独立通道） | `capture/gdi.rs:104-115`、`docs/08-m2-upstream-notes.md:42` |
| GDI 读像素前必须 `GdiFlush()`（GDI 批处理延迟，否则读到上一帧/半帧） | `capture/gdi.rs:116-117` |
| 采集线程任何 GDI 调用前先设 `DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2`，否则 150% 下拿到虚拟化尺寸 | `capture/gdi.rs:16-21`、`docs/09-m2-pipeline-report.md:54` |
| 为什么要专用线程：MF MFT 与 GDI DC 都有线程/公寓亲和性，tokio 工作线程上建编码器会 `CoInitialize 未调用 (0x800401F0)` | `capture/pipeline.rs:1-6`、`:126-131`、`docs/09-m2-pipeline-report.md:73-75` |

### 2.2 问题 2：编码用什么？关键参数？分辨率策略？

| 结论 | 证据 |
|---|---|
| Media Foundation H.264 编码 MFT；常量 `FPS=20`、`BITRATE=4_000_000` | `crates/ldesk-host/src/encode/mf.rs:15-16` |
| 枚举只按**输出类型**过滤（`in=None`），因为硬件编码器枚举期可能不报输入类型 | `encode/mf.rs:34-54` |
| 硬编优先（`MFT_ENUM_FLAG_HARDWARE\|SORTANDFILTER`），逐个 `ActivateObject` 试；全失败回落软编 | `encode/mf.rs:161-216` |
| 软编枚举**必须** `SYNCMFT\|LOCALMFT`，用 `ALL` 会把硬编又选回来（"software" 名不副实） | `encode/mf.rs:190-201` |
| 异步 MFT 要在**自己的属性存储**上置 `MF_TRANSFORM_ASYNC_UNLOCK=1` | `encode/mf.rs:250-256` |
| `MF_LOW_LATENCY = 1`；`CODECAPI_AVLowLatencyMode = true` | `encode/mf.rs:257`、`:262` |
| 码率控制：硬编按 `LowDelayVBR → CBR → Quality(75)` 顺序试，软编 `LowDelayVBR → Quality → CBR`；每个模式都要过"1 进 1 出"探针 | `encode/mf.rs:218-236`、`:263-287` |
| 码率：`AVEncCommonMeanBitRate = 4 Mbps`、`MaxBitRate = 4 Mbps × 1.5 = 6 Mbps` | `encode/mf.rs:288-289` |
| **B 帧 = 0**（不关的话编码器攒 5~6 帧才吐一个样本，1 进 1 出就断了）；`GOP = FPS = 20`；`QualityVsSpeed=60`；CABAC 开 | `encode/mf.rs:290-294` |
| 输出类型先设：H.264 / `MF_MT_AVG_BITRATE=4M` / `FRAME_SIZE=pack(w,h)` / `FRAME_RATE=pack(FPS,1)` / High profile / Progressive | `encode/mf.rs:297-311` |
| 输入类型后设：NV12 / `MF_MT_DEFAULT_STRIDE = w` / `MFNominalRange_16_235`（与自己的 BGRA→NV12 一致） | `encode/mf.rs:313-327` |
| 调用序列：`FLUSH`（软编会返回 E_FAIL，忽略）→ `BEGIN_STREAMING` → `START_OF_STREAM` | `encode/mf.rs:334-343` |
| **1 进 1 出探针**：6 帧黑图，每帧都必须吐样本，否则该配置判死（"编码器在攒帧"） | `encode/mf.rs:375-407` |
| 上采样时间戳：`10_000_000 / FPS` 为一个 duration，`frame_idx * dur` | `encode/mf.rs:455-457` |
| 关键帧判定用 `MFSampleExtension_CleanPoint`（不是自己扫 NAL） | `encode/mf.rs:527-529` |
| 流中途 `MF_E_TRANSFORM_STREAM_CHANGE` → 重取输出类型后重试 | `encode/mf.rs:545-556` |
| **SPS/PPS 是带外的**（`MF_MT_MPEG_SEQUENCE_HEADER`），不前置到关键帧就"抓下来的码流没法独立解码"；实现为每个关键帧前拼一份 | `encode/mf.rs:96-111`、`pipeline.rs:176-181`、`pipeline.rs:229-237` |
| 分辨率策略：**原分辨率，不做缩放/降采样**。DXGI 用 `DesktopCoordinates` 的宽高，GDI 用 `GetSystemMetrics(SM_CXSCREEN/CYSCREEN)` | `capture/dxgi.rs:47-51`、`capture/gdi.rs:23-32` |
| ❌ 未找到：任何按带宽/CPU 自动降分辨率、动态改码率、动态改 fps 的代码（`QualitySet` 协议消息存在但服务端未处理） | `ldesk-proto/src/lib.rs:415-423`；`ldesk-transport/src/lib.rs` 内无 `Ctl::QualitySet` 分支 |
| 🟡 分辨率变化后 `pipeline` 的 `w/h` 不更新（DXGI `rebuild` 只改 `c.w/c.h`，`capture_loop` 仍用启动时的 `w,h` 和对应大小的 `nv12` 缓冲）——改分辨率后可能错行/错位 | `capture/dxgi.rs:159-166` vs `capture/pipeline.rs:135`、`:183`、`:216` |

### 2.3 问题 3：帧怎么切分传输？分片/序号/丢帧/背压？

| 结论 | 证据 |
|---|---|
| 视频通道是**单向 QUIC 流**；先发 `ChannelHello{channel=VIDEO}`，再发一条 `VideoMsg::Config`，之后全是 `Frame` | `ldesk-transport/src/lib.rs:596`、`:645-666` |
| 消息信封：`VideoMsg{ oneof: Config/Frame/Eos/Feedback }` —— 加信封的理由是"老客户端会把新消息当帧解，轻则丢帧重则解码出错" | `ldesk-proto/src/lib.rs:471-499` |
| 帧结构：`VideoFrame{ seq:u64, pts_ms:u64, keyframe:bool, data:Vec<u8> }` | `ldesk-proto/src/lib.rs:517-527` |
| 分帧格式 `[u32 BE len][protobuf]`；单帧上限 `MAX_FRAME_LEN = 16 MiB`；解码前先判上限（禁止"先分配再判断"） | `ldesk-proto/src/lib.rs:46-49`、`:83-109` |
| **应用层不分片**：一帧 = 一次 `write_all`，整条 protobuf 消息写进 QUIC 流 | `ldesk-transport/src/lib.rs:326-331`、`:721-728` |
| 发送节奏由 `tokio::time::interval(1000/fps)` 驱动；每 tick 从帧源取一帧 | `ldesk-transport/src/lib.rs:672`、`:691-697` |
| 帧源取帧带预算 `interval`，静屏返回 `None` 就 `continue`（不发空帧） | `ldesk-transport/src/lib.rs:699-716` |
| **丢帧策略在采集侧**：帧队列 `sync_channel(queue.max(1))`，`queue=2`（"留一帧在途，落后就丢"）；队列满时 `TrySendError::Full` → **直接丢弃，绝不排队（延迟优先）** | `capture/pipeline.rs:29-32`、`:238-243`、`apps/ldesk-service/src/main.rs:174` |
| 静屏保活：DXGI 无新帧时**每 500ms 用缓存帧重发一次**，否则新接入的观众要等画面变化才看到东西 | `capture/pipeline.rs:192-215` |
| 关键帧请求要"立刻兑现"：静屏时也用缓存帧出一帧；且**先看需求、真正发出帧才消费标志**，避免请求被静屏空转吞掉 | `capture/pipeline.rs:192-198`、`:217-223` |
| 客户端侧"只取最新"：UI 通道 `std::sync::mpsc::channel`，每 16ms 把所有积压帧**排空只留最后一帧** | `ldesk-ui/src/session_window.rs:437-462` |
| 编码→传输之间**没有**任何跳帧/丢帧；丢帧只发生在采集侧队列。收到的每个 `f.data` 都原样转给解码线程（`tokio::sync::mpsc::unbounded_channel`） | `ldesk-transport/src/lib.rs:1872-1874`；`ldesk-ui/src/session_window.rs:298`、`:309-322` |
| 背压不在应用层：QUIC 流控 + BBR 拥塞控制；keep_alive 1s、idle 15s | `ldesk-transport/src/lib.rs:247-253` |
| `ForceIdr{after_seq}` 是**独立控制消息**，不是"重启视频服务"；服务端置 `force_at` + 直接调帧源 `request_keyframe()` | `ldesk-proto/src/lib.rs:425-429`、`ldesk-transport/src/lib.rs:786-795` |
| TCP 兜底也走真实帧源，但 ❌ **不发 `VideoConfig`、不发 `Feedback`、`ForceIdr` 只计数不真正请求关键帧**（`let _ = force_at;`） | `ldesk-transport/src/tcp.rs:148-198`、`:212-214` |

### 2.4 问题 4：客户端怎么把帧变成可见画面？BGRA 还是 RGBA？有没有 swizzle？

| 结论 | 证据 |
|---|---|
| 数据流：`QUIC 帧 --frame_channel--> 解码线程(MF) --> NV12->BGRA->RGBA --> UI 通道`，UI 每 16ms 轮询 | `ldesk-ui/src/session_window.rs:1-11`、`:437-462` |
| 解码线程：`Decoder::open()` → 逐帧 `dec.decode(&data)` → 每帧 `nv12_to_bgra` → 直接把 `bgra` 当 `rgba` 交给 UI 通道 | `session_window.rs:297-324` |
| **通道顺序：BGRA，不 swizzle。** 源码注释："`RenderImage` 是 **BGRA** 语义（gpui-kit assets.rs:61），这里**绝不能**再 swap(0,2)，否则红蓝互换（D1 红桌面显示成蓝的，实测踩到）" | `session_window.rs:315-318` |
| 该"BGRA 语义"在依赖树里可核实：`gpui-pre 0.3.12 src/assets.rs:42` → `/// A cached and processed image, in BGRA format` | `C:\Users\Hugh\.cargo\registry\src\...\gpui-pre-0.3.12\src\assets.rs:42` |
| 用的**不是** `img(path)`，而是复用句柄的 `img(Arc<RenderImage>)`：每帧 `self.image = Arc::new(RenderImage::new([Frame::new(buf)]))` | `session_window.rs:140-148`、`:217-227` |
| 踩坑记录：第一版在解码线程多做一次 `px.swap(0,2)` → 红蓝互换；修法是删掉那次 swap，"文档注明 BGRA 语义就等于不要动通道顺序" | `docs/12-m3-progress.md:390-402`、`:824-829` |
| 依赖语义：`RenderImage::new` 吃 `impl Into<SmallVec<[Frame;1]>>`，必须传数组 `[frame]` | `docs/session-2026-11-12-gpui-feasibility.md:165` |
| 每次都新建 `RenderImage` 会拿新 `ImageId`，sprite atlas 不回收 → 实测 1.5 GB/s、13 秒 22 GB；正确做法是复用 1~2 张图（`drop_image` 或双缓冲） | `docs/03-m0-report.md:81-90`、`docs/02-requirements.md:183` |
| 🟡 但产品代码**仍在每帧新建** `RenderImage`（`session_window.rs:144`），与上面那条纪律相反；长跑是否有内存问题 需真机验证 | `session_window.rs:140-148` vs `docs/02-requirements.md:183` |
| 解码器细节：输出类型必须从 `GetOutputAvailableType` 里挑 NV12（自己拼类型会 `MF_E_ATTRIBUTENOTFOUND`）；`STREAM_CHANGE` 要重取类型并更新尺寸 | `crates/ldesk-host/src/decode/mf.rs:82-99`、`:189-198` |
| 尺寸从 `MF_MT_FRAME_SIZE` 取（高 32 位=宽，低 32 位=高） | `crates/ldesk-host/src/decode/mod.rs:6-21` |

### 2.5 问题 5：HUD 每一项从哪来、怎么算？

HUD 字符串本体（被控端/编解码/帧率/码率/RTT 五项一次拼出）：

```rust
// crates/ldesk-ui/src/session_window.rs:176-179
format!(
    "{}  |  采集 {}  编解码 {}  帧率 {:.1}fps  码率 {:.2}Mbps  RTT {:.1}ms  {}",
    st.transport.clone(), st.backend.clone(), st.codec.clone(), st.fps, st.mbps, st.rtt_ms, st.note.clone()
),
```

| HUD 项 | 数据源与算法 | 证据 |
|---|---|---|
| **采集后端** | 被控端 `CapturePipeline::backend()` 返回 `DXGI(DuplicateOutput1)` / `GDI` → 映射成 `CaptureBackend::Dxgi/Gdi` → 塞进 `VideoMsg::Feedback`（**走视频流，不走控制流**，理由注释："帧一定到得了客户端"）→ 客户端映射回 `"DXGI"`/`"GDI"` → `SessionInfo.backend` → `st.backend` | `capture/pipeline.rs:103-107`；`ldesk-transport/src/lib.rs:752-770`；`:1845-1864`；`session_window.rs:406-408` |
| **编解码器** | 只在会话建立时的 `VideoConfig.codec` 里发**一次**，客户端映射 `Codec::H264 → "H.264"` | `ldesk-transport/src/lib.rs:653-666`；`:1569-1591`；`session_window.rs:403-405` |
| **帧率** | 被控端：每秒用 `frames_sent` 增量 / 实测秒数；客户端：UI 自己按 **1 秒窗口**数 `frames_since`（**不采用** `SessionInfo.fps`） | `ldesk-transport/src/lib.rs:737-745`；`session_window.rs:162-171` |
| **码率** | 被控端：`(bytes_sent 增量 × 8) / secs / 1000` → kbps；客户端 `kbps/1000` → Mbps 显示 | `ldesk-transport/src/lib.rs:740-744`；`:1861` |
| **RTT** | 客户端 1 Hz `Ping{seq,ts_ms}`，服务端原样回 `Pong`；只有 `seq` 匹配才算样本 → 实时推给 UI；断开时用 `report.rtt_p50()` | `ldesk-transport/src/lib.rs:1776-1781`；`:1793-1813`；`:378-384`；`session_window.rs:412-414` |
| **上报节奏** | 每 ≥1 秒一次 `Feedback`，与帧**共用视频流**（注释：控制流在极端时序下会丢消息） | `ldesk-transport/src/lib.rs:736-778` |
| 侧记 | Ping 间隔从 20 ms 改成 1 s 才测得到 RTT（原实现每 20ms 覆盖 `pending`，`rtt_samples=0`） | `docs/12-m3-progress.md:38` |
| 侧记 | 控制消息必须由**独立任务**读：放在 `select!` 分支里会随 20fps 循环反复取消，半读的帧被丢弃（"Stats 永远收不到"就是这么来的） | `ldesk-transport/src/lib.rs:676-689`、`:1667-1682` |
| 🟡 TCP 兜底路径既无 `VideoConfig` 也无 `Feedback`，HUD 的采集/编解码会一直是初始值 `"?"`，帧率/码率只在断开后由 `report` 补一次 p50 | `ldesk-transport/src/tcp.rs:145-198`、`session_window.rs:279-284` |

### 2.6 问题 6：多显示器怎么处理？

| 结论 | 证据 |
|---|---|
| 服务端上报的显示器信息是**硬编码** `id=0, 1920x1080, primary=true` | `ldesk-transport/src/lib.rs:859-869` |
| DXGI 只取**第一个 attached 且可 cast 的输出**，不枚举、不切换 | `crates/ldesk-host/src/capture/dxgi.rs:171-188` |
| 采集线程里没有"按显示器选择"的参数；`CapturePipeline::start(fps, queue)` 签名里没有显示器 | `capture/pipeline.rs:30`、`:119-125` |
| 客户端 `SessionRequest.display_id` 恒为 0；`desired_fps`/`bitrate` 也是写死 20/4000 | `ldesk-transport/src/lib.rs:1527-1539` |
| 能力位定义了 `MULTI_MONITOR`（bit3），但**没有任何实现使用它** | `ldesk-proto/src/lib.rs:29-30`；全仓无 `caps::MULTI_MONITOR` 的使用点 |
| 需求侧是"要做的"（V7：切换当前屏；S4：单屏/所有屏），实现 **❌ 未找到** | `docs/02-requirements.md:187`、`docs/25-decisions.md:29`、`docs/26-session-ui-baseline.md:12/26` |
| 对比：**opsdesk 反而已经有** `EnumDisplayMonitors` + 包围盒/单屏选择（见第四节） | `crates/opsdesk-ui/src/infra/screen.rs:14-41`、`:144-198` |

> 结论：这一项 LDesk 是**需求有、代码没有**。给 opsdesk 的建议恰恰相反——把已有的选择器接进新的"推流会话"里，而不是照抄 LDesk。

### 2.7 问题 7：有没有"首帧必须 IDR"这类坑的注释？

有，三处，且都写明了原因与修法：

| 结论 | 证据 |
|---|---|
| 服务端**会话一建立就 `request_keyframe()`**："客户端没有 IDR 就解不出任何画面，等它 2 秒后发 ForceIdr 会让用户先看到一段黑屏" | `ldesk-transport/src/lib.rs:587-594` |
| 静屏 + 关键帧请求必须用缓存帧立刻兑现，"实测过 4.3s 的恢复时间，正是这个原因" | `capture/pipeline.rs:192-198` |
| 关键帧请求"先看需求、不急着消费"，否则会被静屏空转吞掉 | `capture/pipeline.rs:196-198`、`:217` |
| 实战记录：会话开始发的是 P 帧 → 客户端永远黑屏，`keyframes: 0`；修法两条：① 会话建立即强制 IDR ② 编码器首帧输出必须是 IDR | `docs/12-m3-progress.md:162-195`（尤其 `:178-186`） |
| `ForceKeyFrame` 补上之前，`ForceIdr` 要等自然 GOP 边界（GOP=20=1s），实测 553 ms → 补上后 102 ms | `encode/mf.rs:462-478`、`docs/09-m2-pipeline-report.md:69-71` |
| MF 侧做法是 `ICodecAPI::SetValue(CODECAPI_AVEncVideoForceKeyFrame, 1)`；不支持的编码器返回错误，由调用方决定是否退化为等 GOP 边界 | `encode/mf.rs:465-469` |
| SPS/PPS 不前置到关键帧，码流无法独立解码（这也是"首帧黑屏"的第二个原因） | `encode/mf.rs:96-111`、`pipeline.rs:176-181` |
| 客户端侧还有一条：`ForceIdr` 的 `after_seq` 用来做去重（"丢一帧→请求→又丢→又请求"会打出 IDR 风暴，设计上要求去重） | `docs/lessons/codec-qos.md:376-377`；实现见 `ldesk-transport/src/lib.rs:786-794` |

---

## 三、可直接照搬的代码片段

### 3.1 采集→编码主循环（专用线程 + 有界队列丢帧 + 关键帧即时兑现）

```rust
// crates/ldesk-host/src/capture/pipeline.rs:126-131  COM 必须在采集线程初始化
#[cfg(windows)]
unsafe {
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
}
```

```rust
// crates/ldesk-host/src/capture/pipeline.rs:138-163  DXGI 优先 / GDI 兜底
let mut backend = match DxgiCapturer::new() {
    Ok(c) => {
        let (dw, dh) = c.size();
        w = dw; h = dh;
        let api = c.api;
        log::info!("capture backend: DXGI({api}) {w}x{h}");
        *backend_name.lock().unwrap() = format!("DXGI({api})");
        Backend::Dxgi(c)
    }
    Err(e) => {
        log::warn!("DXGI 不可用（{e}），回退 GDI");
        match gdi::Capturer::new(w, h) { /* ... */ }
    }
};
```

```rust
// crates/ldesk-host/src/capture/pipeline.rs:189-250  主循环（原文，节选保留全部关键判断）
while !stop.load(Ordering::Relaxed) {
    let t0 = Instant::now();

    // 先"看"需求，不急着消费：这一轮如果没有可发的帧（静屏且没有缓存帧），
    // 请求要留给下一次，否则关键帧请求会被静默吞掉。
    let pending_key = key_req.load(Ordering::Relaxed);
    let stride = backend.stride();
    let frame = match backend.grab(8) {
        Some(b) => {
            rc_last.clear();
            rc_last.extend_from_slice(b);
            rc_last_at = Instant::now();
            true
        }
        None => {
            !rc_last.is_empty()
                && (pending_key || rc_last_at.elapsed() >= Duration::from_millis(500))
        }
    };
    if !frame {
        std::thread::sleep(spf.min(Duration::from_millis(8)));
        continue;
    }
    bgra_to_nv12(&rc_last, stride, w as usize, h as usize, &mut nv12);
    let want_key = key_req.swap(false, Ordering::Relaxed);
    if want_key {
        match enc.force_keyframe() {
            Ok(()) => log::info!("forced keyframe"),
            Err(e) => log::warn!("force keyframe failed: {e}"),
        }
    }
    if let Err(e) = enc.submit(&nv12) {
        log::warn!("encode failed: {e}");
        std::thread::sleep(spf);
        continue;
    }
    if let Some((keyframe, data)) = enc.take_frame() {
        let frame = if keyframe && !seq_header.is_empty() {
            let mut v = Vec::with_capacity(seq_header.len() + data.len());
            v.extend_from_slice(&seq_header);
            v.extend_from_slice(&data);
            (true, v)
        } else {
            (keyframe, data)
        };
        match tx.try_send(frame) {
            Ok(()) => {}
            // 队列满 = 网络跟不上：丢这一帧，绝不排队（延迟优先）
            Err(TrySendError::Full(_)) => {}
            Err(TrySendError::Disconnected(_)) => return,
        }
    }

    let el = t0.elapsed();
    if el < spf {
        std::thread::sleep(spf - el);
    }
}
```

### 3.2 DXGI：判据 + 释放顺序 + 逐行拷

```rust
// crates/ldesk-host/src/capture/dxgi.rs:80-107
match unsafe { self.dup.AcquireNextFrame(timeout_ms, &mut info, &mut res) } {
    Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(None),
    Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
        // 分辨率/会话/安全桌面变化：重建 duplication，这一帧当作没变化
        log::info!("DXGI ACCESS_LOST，重建 duplication");
        self.rebuild()?;
        return Ok(None);
    }
    Err(e) => return Err(format!("AcquireNextFrame: {e}")),
    Ok(()) => {}
}

// 只动鼠标（LastPresentTime==0）或没有新帧合成（AccumulatedFrames==0）→ 无变化
if info.LastPresentTime == 0 || info.AccumulatedFrames == 0 {
    drop(res);
    let _ = unsafe { self.dup.ReleaseFrame() };
    return Ok(None);
}

let copy = self.copy_frame(res.as_ref());
// 纹理/资源引用必须在 ReleaseFrame 之前丢掉
drop(res);
let rel = unsafe { self.dup.ReleaseFrame() };
```

```rust
// crates/ldesk-host/src/capture/dxgi.rs:130-143  staging → Map → 逐行拷 → Unmap
self.ctx.CopyResource(dst, &src);
let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
self.ctx.Map(dst, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
{
    let pitch = mapped.RowPitch as usize;
    let row_bytes = self.w as usize * 4;
    let base = mapped.pData as *const u8;
    copy_rows(base, pitch, row_bytes, self.h as usize, &mut self.pixels);
}
// 先 Unmap 再 ReleaseFrame（顺序不能反）
self.ctx.Unmap(dst, 0);
```

```rust
// crates/ldesk-host/src/capture/dxgi.rs:216-233  DuplicateOutput1 → DuplicateOutput
let formats = [DXGI_FORMAT_B8G8R8A8_UNORM];
if let Ok(o5) = output1.cast::<IDXGIOutput5>() {
    match o5.DuplicateOutput1(device, 0, &formats) {
        Ok(d) => return Ok((d, "DuplicateOutput1")),
        Err(e) => log::warn!("DuplicateOutput1 失败（{e}），回落 DuplicateOutput"),
    }
}
let d = output1.DuplicateOutput(device).map_err(|e| format!("DuplicateOutput: {e}"))?;
Ok((d, "DuplicateOutput"))
```

### 3.3 GDI 兜底：复用 DIBSection + GdiFlush

```rust
// crates/ldesk-host/src/capture/gdi.rs:59-75  top-down DIB：负高度 → 内存行序与屏幕一致，每个像素直接就是 BGRA
let bi = BITMAPINFO {
    bmiHeader: BITMAPINFOHEADER {
        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: w as i32,
        biHeight: -(h as i32),
        biPlanes: 1,
        biBitCount: 32,
        biCompression: 0, // BI_RGB
        /* ... */
    },
    bmiColors: [RGBQUAD::default()],
};
```

```rust
// crates/ldesk-host/src/capture/gdi.rs:100-123  每帧只 BitBlt，不重建
#[inline]
pub fn grab(&self) -> Result<&[u8], String> {
    unsafe {
        BitBlt(self.hdc_mem, 0, 0, self.w as i32, self.h as i32,
               Some(self.hdc_screen), 0, 0, SRCCOPY)
            .map_err(|e| format!("BitBlt 失败: {e}"))?;
        // GDI 批处理是延迟的：不 flush 可能读到上一帧/半帧
        let _ = GdiFlush();
        Ok(std::slice::from_raw_parts(self.bits, self.stride * self.h as usize))
    }
}
```

### 3.4 编码器参数（这一块是"照抄就行"的核心）

```rust
// crates/ldesk-host/src/encode/mf.rs:250-257
let is_async = attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0;
if is_async {
    attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
}
let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
```

```rust
// crates/ldesk-host/src/encode/mf.rs:288-294
set(&CODECAPI_AVEncCommonMeanBitRate, VARIANT::from(BITRATE));
set(&CODECAPI_AVEncCommonMaxBitRate, VARIANT::from(BITRATE * 3 / 2));
// 关 B 帧：不关的话编码器攒 5~6 帧才吐一个样本，1 进 1 出就断了
set(&CODECAPI_AVEncMPVDefaultBPictureCount, VARIANT::from(0u32));
set(&CODECAPI_AVEncMPVGOPSize, VARIANT::from(FPS));
set(&CODECAPI_AVEncCommonQualityVsSpeed, VARIANT::from(60u32));
set(&CODECAPI_AVEncH264CABACEnable, VARIANT::from(true));
```

```rust
// crates/ldesk-host/src/encode/mf.rs:462-478  按需关键帧
pub fn force_keyframe(&mut self) -> Result<(), String> {
    use windows::Win32::Media::MediaFoundation::{ICodecAPI, CODECAPI_AVEncVideoForceKeyFrame};
    use windows::Win32::System::Variant::VARIANT;
    let api: ICodecAPI = self.xform.cast().map_err(|e| format!("ICodecAPI cast: {e}"))?;
    unsafe {
        api.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &VARIANT::from(1u32))
            .map_err(|e| format!("force keyframe: {}", err_code(&e)))
    }
}
```

```rust
// crates/ldesk-host/src/encode/mf.rs:375-396  1 进 1 出探针（选 MFT 的门槛）
fn probe(&mut self) -> Result<(), String> {
    /* 6 帧 limited-range 黑图 */
    for i in 0..n {
        let (ns, _b) = self.submit(&blank)?;
        got += ns;
        if i > 0 && ns == 0 {
            return Err(format!("探针第 {i} 帧无输出（编码器在攒帧，不是 1 进 1 出）"));
        }
    }
    if got != n {
        return Err(format!("探针 {n} 进 {got} 出，不是 1 进 1 出"));
    }
    /* FLUSH + BEGIN_STREAMING + START_OF_STREAM 重置流状态 */
}
```

### 3.5 客户端解码线程（BGRA 直通，不 swizzle）

```rust
// crates/ldesk-ui/src/session_window.rs:297-324
// ---- 解码线程：H.264 -> NV12 -> BGRA -> RGBA ----
let (h264_tx, mut h264_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
let stats_dec = stats.clone();
std::thread::spawn(move || {
    let mut dec = match ldesk_host::decode::mf::Decoder::open() { /* ... */ };
    while let Some(data) = h264_rx.blocking_recv() {
        match dec.decode(&data) {
            Ok(frames) => {
                for (w, h, nv12) in frames {
                    let mut bgra = vec![0u8; (w * h * 4) as usize];
                    ldesk_host::convert::nv12_to_bgra(&nv12, w as usize, h as usize, &mut bgra);
                    // RenderImage 是 **BGRA** 语义（gpui-kit assets.rs:61），
                    // 这里**绝不能**再 swap(0,2)，否则红蓝互换（D1 红桌面显示成蓝的，实测踩到）。
                    let rgba = bgra;
                    let _ = ui_tx.send((w, h, rgba));
                }
            }
            Err(e) => log::warn!("decode failed: {e}"),
        }
    }
});
```

### 3.6 UI：16ms 轮询 + 只取最新 + `img(Arc<RenderImage>)`

```rust
// crates/ldesk-ui/src/session_window.rs:437-462
// 每 16ms 取一次最新帧：UI 通道是"只取最新"，避免画面越拖越久
cx.spawn(async move |this, cx| loop {
    cx.background_executor().timer(Duration::from_millis(16)).await;
    let ok = this.update(cx, |view: &mut SessionView, cx| {
        let mut latest: Option<(u32, u32, Vec<u8>)> = None;
        loop {
            match view.rx.try_recv() {
                Ok(f) => latest = Some(f),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => break,
            }
        }
        if let Some((w, h, rgba)) = latest {
            view.push_rgba(w, h, rgba);
            cx.notify();
        }
    }).is_ok();
    if !ok { break; }
}).detach();
```

```rust
// crates/ldesk-ui/src/session_window.rs:140-148
fn push_rgba(&mut self, w: u32, h: u32, rgba: Vec<u8>) {
    let Some(buf) = ImageBuffer::from_raw(w, h, rgba) else { return };
    self.image = Arc::new(RenderImage::new([Frame::new(buf)]));
    self.w = w;
    self.h = h;
    self.frames_since += 1;
}
```

```rust
// crates/ldesk-ui/src/session_window.rs:222-226
img(self.image.clone())
    .object_fit(ObjectFit::Contain)
    .size_full(),
```

### 3.7 被控端 1 Hz Feedback（HUD 的真值来源）

```rust
// crates/ldesk-transport/src/lib.rs:736-778
if last_stats.elapsed() >= Duration::from_secs(1) {
    let (fps_now, kbps) = {
        let s = stats.lock().unwrap();
        let secs = last_stats.elapsed().as_secs_f64().max(0.001);
        (
            ((s.frames_sent - stats_mark_frames) as f64 / secs) as u32,
            (((s.bytes_sent - stats_mark_bytes) as f64 * 8.0) / secs / 1000.0) as u32,
        )
    };
    /* stats_mark_* 复位 */
    last_stats = Instant::now();
    let backend = opts.source.as_ref()
        .map(|src| src.lock().map(|g| g.backend()).unwrap_or_default())
        .unwrap_or_default();
    let backend_enum = if backend.starts_with("DXGI") { CaptureBackend::Dxgi as i32 }
        else if backend == "GDI" { CaptureBackend::Gdi as i32 }
        else { CaptureBackend::Unknown as i32 };
    let st = Stats { fps: fps_now, bitrate_kbps: kbps, encode_ms: 0,
                     capture_backend: backend_enum, queue_depth: 0 };
    // 走视频流：帧一定到得了客户端（控制流在极端时序下会丢消息）
    let fb = VideoMsg { body: Some(video_msg::Body::Feedback(st)) };
    match write_msg(&mut send_v, &fb).await { /* ... */ }
}
```

### 3.8 客户端：帧分发 + 实时 RTT

```rust
// crates/ldesk-transport/src/lib.rs:1840-1874
frame = read_msg::<VideoMsg>(&mut recv_v, &mut vbuf) => {
    let Ok(msg) = frame else { lost = true; break };
    let f = match msg.body {
        Some(video_msg::Body::Frame(f)) => f,
        Some(video_msg::Body::Feedback(st)) => { /* 推 SessionInfo 给 HUD */ continue; }
        _ => continue,
    };
    report.frames += 1;
    report.bytes += f.data.len() as u64;
    // UI 需要边收边解边画：把原始 H.264 实时转出去
    if let Some(tx) = opts.frame_channel.as_ref() {
        let _ = tx.send(f.data.clone());
    }
    /* dump_h264 / keyframe 计数 / idr_recovery_ms */
}
```

```rust
// crates/ldesk-transport/src/lib.rs:1793-1810  只认 seq 匹配的 Pong
Some(Ctl::Pong(p)) => {
    last_pong = Instant::now();
    if let Some((seq, at)) = pending {
        if seq == p.seq {
            let rtt = at.elapsed().as_secs_f64() * 1000.0;
            report.rtt_ms.push(rtt);
            pending = None;
            // 实时推给 UI（HUD 的 RTT）
            if let Some(tx) = opts.info_channel.as_ref() {
                let _ = tx.send(SessionInfo { codec: String::new(), backend: String::new(),
                    width: 0, height: 0, fps: 0, mbps: 0.0, rtt_ms: rtt as f32 });
            }
        }
    }
}
```

---

## 四、与 opsdesk 现状差异

opsdesk 现状（读码确认）：**GDI `BitBlt`+`CAPTUREBLT` → JPEG q70 → 一次请求/一次响应（拉模型）→ 落 `.jpg` 临时文件 → `img(path)` 渲染**。

| 维度 | LDesk | opsdesk 现状 | 证据 |
|---|---|---|---|
| 采集 | DXGI Desktop Duplication 主 + GDI 兜底；静屏 500ms 保活 | 只有 GDI `BitBlt`；`CAPTUREBLT` 抓分层窗口；**每帧新建/释放 DC+Bitmap**（`CreateCompatibleBitmap` + `GetDIBits`，多一次全量拷贝） | LDesk `capture/dxgi.rs`、`capture/pipeline.rs:139-163`；opsdesk `infra/screen.rs:62-131` |
| DPI | 启动即 `PMv2` | ❌ 没有 `SetProcessDpiAwarenessContext`（全仓未找到） | LDesk `capture/gdi.rs:16-21`；opsdesk `infra/screen.rs` 无相关调用 |
| 编码 | MF H.264 硬编优先，4 Mbps，GOP 20，NV12，SPS/PPS 随关键帧 | JPEG q70（`Request::Frame`），另有一条 q85 截图路径 | LDesk `encode/mf.rs`；opsdesk `infra/agent.rs:381-395`、`:357-363` |
| 传输模型 | 服务端**推**：单向 QUIC 流 20fps，`VideoMsg` 信封 + `seq/keyframe` + `ForceIdr` | 客户端**拉**：`Request::Frame{monitor}` → 响应裸帧；250ms 一轮 ≈ 4 fps | LDesk `ldesk-transport/src/lib.rs:696-778`；opsdesk `infra/client.rs:222-234`、`window/session/mod.rs:408-432` |
| 分片/上限 | 整帧一条消息，上限 16 MiB | `write_frame_pixels` 裸帧（宽/高 + payload），无 `seq`、无关键帧概念 | LDesk `ldesk-proto/src/lib.rs:46`；opsdesk `infra/wire.rs`（`write_frame_pixels`/`read_frame_pixels`） |
| 丢帧/背压 | 采集侧队列深 2，满即丢；UI 16ms 只取最新 | 无队列：同步请求/响应，慢就整条链路慢；`refresh_frame` 阻塞在 UI 定时器里 | LDesk `capture/pipeline.rs:29-32/238-243`、`session_window.rs:437-462`；opsdesk `window/session/mod.rs:434-460` |
| 渲染 | `img(Arc<RenderImage>)`，BGRA 直通，**不 swizzle** | `img(path)` 读**磁盘 JPEG**，靠"文件名带 `jpg.len()`"强制重解码 | LDesk `session_window.rs:140-148/217-227/315-318`；opsdesk `window/session/mod.rs:447-453/707-719` |
| 通道顺序 | BGRA（`nv12_to_bgra` 输出直接用） | 走 JPEG，解码器内部 RGB，**不涉及 swizzle**，但也就没有"零拷贝"可能 | LDesk `session_window.rs:315-318`；opsdesk `infra/screen.rs:204-226` |
| HUD 项 | 采集后端 / 编解码 / 帧率 / 码率 / RTT | 分辨率 / 帧率 / 码率(MB/s) / RTT / 服务端判定角色；**无采集后端、无编解码器** | LDesk `session_window.rs:176-179`；opsdesk `window/session/mod.rs:605-669` |
| 帧率算法 | 1 秒窗口计数（被控端）/ 1 秒窗口（客户端 UI） | `1.0 / dt`，dt = 单帧抓取耗时 → 是"帧间隔倒数"，抖动大且不代表真实帧率 | LDesk `session_window.rs:162-171`；opsdesk `window/session/mod.rs:442-457` |
| 码率单位 | Mbps（`bytes_sent × 8 / secs / 1e6`） | MB/s（`jpg.len()/1MiB / dt`）——**量纲不同，别直接对比数字** | LDesk `session_window.rs:177-178`；opsdesk `window/session/mod.rs:643/458` |
| RTT | 1 Hz Ping/Pong，取 seq 匹配样本，p50 落报告 | 握手 `rtt()` + 一次 Ping，只取一次值 | LDesk `transport/lib.rs:1776-1813`；opsdesk `window/session/mod.rs:177/214` |
| 多显示器 | ❌ 未实现（硬编码 1920×1080 单屏） | ✅ 已有 `EnumDisplayMonitors` + 包围盒/单屏 `region_for` | LDesk `transport/lib.rs:859-869`；opsdesk `infra/screen.rs:14-41/144-198` |
| 首帧 IDR | 会话建立即 `request_keyframe()`，静屏也兑现；SPS/PPS 随关键帧前置 | 无此概念（JPEG 每帧自包含，天然无 IDR 问题） | LDesk `transport/lib.rs:587-594`、`capture/pipeline.rs:192-198`；opsdesk 无 |

> 顺带一处 opsdesk 文档与代码不一致：`infra/screen.rs:7-8` 注释写"已知限制：只抓主屏"，但 `capture_selected` 已支持 0=所有屏 / n=指定屏（`screen.rs:188-198`）。改这轮的时候顺手把注释改对。

---

## 五、给 opsdesk 的改造建议（按性价比排序）

### P0：不换编码器就能拿到的确定性收益

1. **把 250ms 拉模型改成 16ms UI 轮询 + "只取最新"。**
   现状 `refresh_frame()` 在 UI 定时器里同步阻塞（`window/session/mod.rs:434-460`），一次网络往返就卡住整帧 UI。改成"一个后台线程/任务持续取帧 → `std::sync::mpsc` 通道 → UI 每 16ms `try_recv` 排空只留最后一帧 + `cx.notify()`"（照 `session_window.rs:437-462`）。**收益：UI 不再被网络抖动拖住，帧率上限从 4fps 抬到"网络能到多少就是多少"。成本：一处。**
2. **`img(path)` → `img(Arc<RenderImage>)`，去掉磁盘中转。**
   现在每帧 `std::fs::write` + `rename`（`window/session/mod.rs:447-453`）既写盘又靠 `jpg.len()` 当版本号（**两帧同大小就命中缓存、画面不动**）。改成 `image::load_from_memory(&jpg)` → `ImageBuffer` → `RenderImage::new([Frame::new(buf)])` 直接喂 `img()`。**收益：去掉每帧两次磁盘 IO + 修掉"同大小帧不刷新"的 bug。** 注意 `RenderImage` 是 **BGRA 语义**（`gpui-pre-0.3.12/src/assets.rs:42`）：如果走 `image` 解码拿到的是 RGBA，**必须且只能在这里 swizzle 一次**——这是 opsdesk 独有的一步，LDesk 因为是 NV12→BGRA 所以不需要。
3. **HUD 补两项"采集后端 / 编解码器"，并把帧率改成窗口计数。**
   在 `Response`/`frame` 协议里各加一个字段（或复用一帧元数据头）：`backend: "GDI"`（后续 `DXGI(...)`）、`codec: "JPEG-q70"`/`"H264"`；帧率改成 `frames_since / 1s` 而不是 `1.0/dt`；码率改 Mbps 并标注单位。**收益：HUD 不再"猜"，且与 LDesk 的口径一致，后续换成 H.264 时 HUD 一行不用改。成本：低。**

### P1：把采集从"够用"变成"能跑 20fps"

4. **GDI 采集改成"建一次、复用"的 DIBSection 写法，并补 `set_dpi_aware()`。**
   现在每帧 `CreateCompatibleDC`/`CreateCompatibleBitmap`/`GetDIBits`/`Delete*`（`screen.rs:62-131`），每帧额外一次全量拷贝 + 上下翻转风险。照 `capture/gdi.rs:46-123`：`GetDC(NULL)` 一次、`CreateDIBSection`（`biHeight = -h`，top-down，像素直接是 BGRA）一次、之后每帧只 `BitBlt` + `GdiFlush()`。**收益：LDesk 实测 GDI 采集 26.8ms/帧 → 复用后是"上 DXGI 的主要理由"，这一步至少砍掉 DC/位图创建开销。另加 DPI 感知，否则 150% 缩放下抓到的是 1707×1067 的虚拟化画面（`docs/09-m2-pipeline-report.md:54`）。成本：中低，纯替换 `capture_region` 的 Windows 实现。**
5. **加 DXGI 采集后端（可开关，失败回退现有 GDI）。**
   直接把 `capture/dxgi.rs` 整体搬过来：`DuplicateOutput1(B8G8R8A8_UNORM)` → 失败 `DuplicateOutput`；`WAIT_TIMEOUT`/`LastPresentTime==0`/`AccumulatedFrames==0` 都当"无变化"；`ACCESS_LOST` → 重建；**先 `Unmap` 再 `ReleaseFrame`**；`RowPitch` 逐行拷。**必须同时补两条 LDesk 没做好的事**：① 分辨率变化后**重建编码/下游缓冲**（LDesk 的 `pipeline` 在这里有 stale `w/h` 隐患，见 2.2 表最后一行）；② 静屏 500ms 用缓存帧保活（`pipeline.rs:192-215`），否则"静屏没帧"会让新接入的客户端一直黑屏。**收益：采集 26.8ms → 个位数 ms，20fps 才有余量。成本：高（新文件 ~270 行 + 一份真机验证）。**
6. **多显示器切换接进推流会话（opsdesk 已经领先，别丢）。**
   `region_for` / `EnumDisplayMonitors` 已有（`screen.rs:14-41/144-198`），只需把 `monitor_selector()`（`window/session/mod.rs:400-406`）在**会话建立时**传给 agent，并在切换时重建采集器 + 重置帧尺寸。**顺带把 `screen.rs:7-8` 那条过期注释改对。**

### P2：换掉 JPEG 这条链路（收益最大、代价也最大）

7. **升级到 H.264（MF）+ 推模型 + `ForceIdr`。** 移植顺序建议：
   ① `convert.rs` 的 `bgra_to_nv12`（整数、BT.709 有限范围，与编码器 `MFNominalRange_16_235` 对齐）；
   ② `encode/mf.rs`（**保留 1 进 1 出探针**与"B 帧=0/GOP=FPS/LowLatency"三件套，否则会攒帧）；
   ③ 协议加 `seq/pts_ms/keyframe` + `ForceIdr{after_seq}` + 每秒 `Feedback{backend,fps,kbps}`；
   ④ 客户端 `decode/mf.rs` + `nv12_to_bgra` → `RenderImage`。
   **必须一并抄的三条坑**：**首帧必须 IDR**（会话建立即 `request_keyframe()`，别等 2 秒后的 ForceIdr）；**SPS/PPS 前置到每个关键帧**（否则码流不能独立解码）；**静屏也兑现关键帧请求**（LDesk 实测不这么做会 4.3 秒恢复）。**收益：1080p 从 JPEG 的 ~200–500 KB/帧降到十几 KB/帧，20fps 才真正可行。成本：最高，建议单独立项。**
8. **`RenderImage` 复用纪律（若走 P2，这条会立刻变成硬约束）。**
   LDesk 产品代码每帧新建 `RenderImage`（`session_window.rs:144`），而其 M0 实测结论是"新建 → 新 `ImageId` → atlas 永久留 8.3MB tile → 1.5GB/s、13 秒 22GB"（`docs/03-m0-report.md:81-90`、`docs/02-requirements.md:183`）。opsdesk 现在每帧 `img(path)` 由 gpui 自己管缓存，反而躲过了这个雷。**改 `RenderImage` 之前先把"固定 2–3 张图环形复用 + `drop_image`"一起设计，并加一条 10 分钟 RSS 压测断言。**
9. **别抄的地方**：LDesk 的多显示器（未实现）、TCP 兜底的 `ForceIdr`（只计数不生效，`tcp.rs:212-214`）、`VideoConfig` 里硬编码的 `1920x1080`（`transport/lib.rs:656-663`，与真实分辨率不符，HUD 分辨率不可信）。

---

## 附：本次考古的边界

- 只读：未修改 `D:\dev_ai\LDesk` 任何文件，未编译、未运行。
- 所有 `文件:行` 均在本机树上逐条打开核对过；上游 `docs/` 的说法与源码冲突时以源码为准（已在 2.2、2.4 各标一处）。
- 标注 `🟡 需真机验证` 的两条：DXGI 分辨率变化后 pipeline 的 stale `w/h`；每帧新建 `RenderImage` 的长跑内存。
- `❌ 未找到`：多显示器切换实现、应用层帧分片、动态分辨率/码率自适应、服务端对 `QualitySet` 的处理。
- LDesk 不是 git 仓库（`git status` 报 not a repository），因此"只读"以"未执行任何写操作"为准。
- 第四节的 opsdesk 行号取自本轮取证时刻；`crates/opsdesk-ui/src/window/session/mod.rs` 正被其他人改动，引用前请以函数名（`refresh_frame` / `start_streaming` / `monitor_selector`）定位。

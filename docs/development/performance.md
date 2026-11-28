# 性能

目标是一帧 16.6 ms（60 fps 的预算）。这一页记录当前链路各段的实测耗时、已知瓶颈与优化顺序。数字都是本机回环、2560×1600 缩放到 1728×1080、H.264、画面持续变化；标"静止"的是桌面不动时测的。

## 当前状态

被控端每秒打一行 `video rate: sent=N/s skipped=N/s`，这就是链路的实测帧率。本机回环、画面持续变化、桌面同时被别的进程占着时，稳态是 **48–50 sent/s**（`skipped 0–6/s`），暖机的前两秒会低到 2–38/s——编码线程预热、会话刚建立时头几帧被丢。

主线程只做抓屏与缩放（`capwall 4–7 ms + fit 5–7 ms`）；编码器在独占线程上做 `yuv 2–3 ms + encode 10–17 ms`，不占主线程的时隙。

`--probe` 报的 `fps` 是**客户端每秒收到多少个 AU**，与上面那个数不是一回事：它包含握手后的暖机段，也受网络与对端调度影响（同一轮实测 `frames=399 / fps=39.9` 对 `sent≈48.5/s`）。判链路看被控端的 `video rate`，判"对端能不能持续收到"才看 probe。

早前记的 **57.6 fps 是数日志行数算错的**：`video tick` 每 30 帧一条，用它去除墙钟时间会把暖机段与静止跳过也算进去。同一批「probe 44 fps 是它自己 ffmpeg 解码上限」的说法也作废——probe 不解码，它只数到达的 AU。纯 CPU、1080p 口径（1920×1080）≥30 fps 仍然成立，1728×1080 上是 48–50 fps。

## 分段预算

被控端每帧依次经过四段，服务端把四段打到日志（`video tick:`）：

| 段 | 做什么 | 跑在 | 实测 |
|---|---|---|---|
| `capture` / `capwall` | DXGI 抓一帧（含 4 ms 等待） | 主线程 | 1–3 / 1.2–3.7 ms |
| `fit` | 缩放到目标分辨率 | 主线程 | 2.3–2.9 ms |
| `yuv` | BGRA → I420（多线程） | 编码线程 | 1.8–2.1 ms |
| `encode` | MFT H.264 编码 | 编码线程 | 7.4–11.8 ms |
| `send` | 分片与发送 | 异步 | 0.0–0.1 ms |

主线程的串行预算是 `capture + fit` 两段，5–7 ms；其余两段与抓屏并行，只要不超过一个帧间隔就不会拖慢节拍。

## 已做的优化

**YUV 转换按行带并行。** 原来整帧单线程，1080p 约 6.5–8.7 ms。改成按偶数行带切给 `available_parallelism()` 个线程（色度的 2×2 块不能被切开），`yuv` 降到 2.0–2.6 ms。NV12 保持单线程：UV 交错在同一块缓冲里，切不出互不重叠的可变切片。

**缩放按 u32 复制。** 原来是每像素 `pixels[dst..dst+4].copy_from_slice(...)`，186 万像素每个都做两次边界检查加一次 4 字节 memcpy。改成先取行指针、内层按 `u32` 赋值后，`fit` 从 9.5–19.4 ms 降到 4 ms。

**DXGI 是默认抓屏路径。** `IDXGIOutputDuplication` 不继承 `IDXGIOutput`，用它去 `cast::<IDXGIOutput>()` 永远是 `None`，于是"输出是否还在"的判断永久为假、每帧重建 duplication（426 ms）。改成在 `DuplicateOutput` 之前用 `GetDesc()` 取一次 `rect` 存在 `Duplicator` 里，重建消失，`dxgi=6.1–8.0 ms`。

早先它有个"首帧全 0"的毛病：`AcquireNextFrame` 第一次不一定拿到可用纹理，显示合成器可能还没往这个输出提交过内容。上游 Chromium 的 `DxgiDuplicatorController` 因此固定跳过前几帧；`Duplicator::new` 现在跳到出现一次 `LastPresentTime != 0` 为止（最多 5 次）。`OPSDESK_GDI=1` 退回 GDI 做对照。

`Duplicator` 还记 `first`，首帧强制全量拷贝。像素缓冲是刚分配的全 0，只按脏矩形填的话，桌面没变过的区域会一直是黑的。

**抓屏超时不再复制整帧。** 桌面没变时 `AcquireNextFrame` 超时，以前把上一帧复制一份交回去（每格静止白拷 16 MB），现在直接报 `VideoStalled`，`on_tick` 把它和静止帧走同一条路径跳过、不记丢帧，`last: Option<Frame>` 字段随之下线。

抓取等待上限从 16 ms 降到 4 ms。这个值决定"静止时每格白等多久"：取 16 ms 正好吃掉一整个 60 fps 时隙，静止画面会把预算全花在等待上。

**静止帧不重复编码。** `on_tick` 拿到缩放后的像素后与上一格整块比较（memcmp 186 万字节约 0.2 ms，比编码便宜两个数量级），相同则跳过编码与发送、只推进调度。

**关键帧间隔。** `IDR_INTERVAL` 从 1 提到 150，P 帧链不再每帧重来；队列从 2 提到 8，渲染间隔从 80 ms 降到 40 ms。

**颜色偏紫。** 我们手写 BT.709 转 YUV，ffmpeg 默认按 BT.601 解，解码后偏紫。给解码端加 `-vf scale=W:H:in_color_matrix=bt709:in_range=tv:out_range=pc` 后修正。

## 试过但不划算

**像素缓冲在抓屏路径上循环使用。** DXGI 抓完一帧原本要 `pixels.clone()` 一份 7.5 MB 交给上层，每帧一次分配加一次整帧拷贝。`HostBackend::recycle_frame()` 让上层在缩放完把缓冲还回去（默认实现是空操作，后端不关心就不实现），`Duplicator` 拿到长度相符的缓冲就直接往里写、写完连 `Vec` 一起交出去。`capwall` 从 2.6–4.2 ms 降到 1.2–3.7 ms。

**编码搬出关键路径。** 编码器独占一个名为 `h264-encode` 的线程（`crates/opsdesk-service/src/encoder_worker.rs`），作业信道容量 1、槽满即丢——远控要最新帧，排队留着旧帧没有意义。主线程每拍顺序是：`drain()` 取上一拍编好的 AU 发出去 → 抓屏 → 缩放 → `try_submit()` 这一帧。发送速率从 41.0 提到 **57.5 帧/秒**，主线程只剩 5–7 ms。

关键帧不靠 `ProcessMessage`：早先在线程里调 `force_keyframe()`（`MFT_MESSAGE_COMMAND_FLUSH` + `NOTIFY_START_OF_STREAM`）会静默失效，`quic_keyframe` 从"首帧非 IDR"退化成"`RequestKeyframe` 后拿不到 IDR"。现在的做法是**重建编码器**——新编码器的第一帧必然是 IDR，与 MFT 的消息泵、线程公寓都无关：

```rust
if idr.swap(false, Ordering::AcqRel) {
    enc = H264Encoder::new(width, height, fps, kbps)?;   // 首帧必为 IDR
}
```

重建失败只 `log::warn!` 并沿用旧编码器：那一次请求丢了关键帧，客户端 `fail_streak` 会再要一次，比整条链路断掉好。

配套两件事：发送前压住 P 帧直到第一个 IDR 出门（`first_key_sent`），否则客户端拿到的是无法解码的中间帧；编码线程入口调 `init_thread_com()`（每线程 `CoInitializeEx(MTA)`），因为 `ensure_mf()` 是进程级 `Once`，不会替新线程初始化公寓。

踩过的两个坑：**参数集可能内联在码流里**——`sequence_header()` 读 `MF_MT_MPEG_SEQUENCE_HEADER` 在这条路径上返回 `None`，要退到 `extract_param_sets()` 从 AU 头里抠 NAL 7/8；**测试窗口会数到旧帧**——被控端按帧率推进，客户端发 `RequestKeyframe` 时管道里已经排着几十帧，必须先丢掉最多 60 帧在途帧再开窗口（不能写成"读到安静为止"：画面持续变化时永远不安静，实测会把内存吃爆，`STATUS_STACK_BUFFER_OVERRUN`）。

**`yuv` 按行切片 + `chunks_exact(4)` 批量。** 把 Y 平面和色度的逐像素索引改成行切片后按 4 字节走，想法与 `fit` 相同。实测 `yuv` 从 6.5–8.7 ms 升到 10.1–17.1 ms——编译器对原来的标量写法已经向量化，手工切片反而挡住了它。改动已回滚。

**Baseline profile。** 想用 `eAVEncH264VProfile_Base` 降低编码开销（CAVLC、没有 B 帧）。实测 `fps=22.8 mbps=0.9`，而 High 同口径 `fps=30.3–34.7 mbps=0.3–0.5`：CAVLC 让码率翻三倍，瓶颈从编码搬到发送与封装。保持 High。

**把客户端 `max_fps` 默认值当上限。** `crates/opsdesk-client/src/link.rs` 原来在 `video.max_fps == 0` 时填 30，端到端被这个默认值钉在 30–34 fps。改成 60（H.264 一帧 30–50 KB，60 fps 也只 2–3 Mbps）。

**调度器连续踩了两个坑。** 第一个： `video.rs` 的 `advance_due` 曾经在入口就 `next_due + step`，本格还有余量时也先吃掉一格：请求 60 fps、每帧实活 25 ms 时 `next_due` 永远落在未来，`is_due` 一直为假，实际帧率掉到 1–2 fps，而分段表每一段都"正常"。第二个：修完之后过期分支写的是 `while next <= now { next += step; }`，把调度**吸附到下一个网格点**——每帧实活 22 ms、步长 16.6 ms 时周期变成 33.2 ms，正好 30 fps，而分段表每段都"正常"。改成过期即 `now + step`（自由节拍，不再吸附网格）后 33.5 → 41.0 fps。**静止桌面和一个真在动的窗口给出同样的低 fps 时，该先怀疑节拍，而不是节流。**

## 软件编码器：OpenH264 与 MFT 的对比

带 `openh264` feature 时编进一份 OpenH264（Cisco，BSD-2-Clause，静态链接，运行时不需要 dll），代码在 `crates/opsdesk-media/src/openh264_encoder.rs`。参数按实时屏内容取：`ScreenContentRealTime` + `Complexity::Low` + `RateControlMode::Bitrate` + `skip_frames(false)` + `Profile::High` + IDR 间隔 150。

1728×1080、60 帧、同一份合成画面（`cargo test -p opsdesk-media --features openh264 bench_encoders -- --ignored --nocapture`）：

| 编码器 | 单帧编码 | 纯编码吞吐 |
|---|---|---|
| OpenH264，`num_threads` = 1 / 2 / 4 / 8 | 27.6 / 27.9 / 27.6 / 27.9 ms | 约 31 fps，线程数没有区别 |
| `H264 Encoder MFT`（微软软件编码器） | **8.0 ms**（最好 6.5） | 约 80 fps |

OpenH264 在这台机器上比微软的软件 MFT 慢 3.4 倍，切片线程也没带来收益——一帧内的切片在这条调用路径上是串行的。所以默认后端仍是 MFT，OpenH264 只作为"没有可用 MFT 的环境"的可选后备（例如将来移植到非 Windows，或某个环境里 MFT 全部激活失败）。

顺带一提 voxl：它在 CPU 上用 x264 的 `ultrafast` + `zerolatency` 加自适应线程数做 2560×1600 60 fps，1.3–1.7 个核。速度来自 x264 的参数与线程策略，不是某个更快的编码器；而 x264 是 GPL，套进来还要带一整套 FFmpeg 系的构建负担，所以没有选它。

## 硬件编码

`H264Encoder` 如实探测编码器身份：读 `MFT_FRIENDLY_NAME_Attribute`，按名字里的 `NVIDIA`/`AMD`/`Intel`/`Quick Sync`/`NVENC`/`AMF` 判硬件，`VideoReady.hw` 上报真实值。本机选中 `H264 Encoder MFT`（软件），`hw = false`，与事实一致。这个值一路带到控制端：`LinkEvent::Ready.hw` → 会话窗 HUD 的「编码 软件 / 编码 硬件」，`--probe` 也打 `ready : 1728x1080 codec=0 hw=false`。

**枚举不是障碍，激活才是。** `cargo test -p opsdesk-media dump_encoder_mfts -- --ignored --nocapture` 打印四种标志组合：

| 标志 | 数量 | 名字 |
|---|---|---|
| `HARDWARE\|SYNCMFT` | 4 | NVIDIA H.264 Encoder MFT / H264 Encoder MFT / AMDh264Encoder ×2 |
| `HARDWARE\|ASYNCMFT` | 4 | NVIDIA H.264 Encoder MFT / AMDh264Encoder ×2 / Microsoft AVC DX12 |
| 任意 + SYNCMFT | 1 | H264 Encoder MFT |

但 `NVIDIA H.264 Encoder MFT` 的 `ActivateObject` 返回 `0x8000FFFF`（`E_UNEXPECTED`），加 `MF_TRANSFORM_ASYNC_UNLOCK` 也无效——这是驱动激活阶段的内部检查，不是我们的 MF 参数问题。走硬件 MFT 还要求输入是 D3D11 纹理而非 CPU 的 BGRA（`MFCreateDXGIDeviceManager` + `MFT_MESSAGE_SET_D3D_MANAGER` + 抓到的纹理一路不落 CPU），属于整条管线改造。

现状是**内置降级**：硬件 MFT 激活失败就打日志回退软件 MFT，任何环境都不黑屏、不崩溃。

## 待办顺序

按"能省多少 / 改起来多难"排：

1. **脏区编码**：`dxgi.rs` 已经算出 `dirty_rects`，wire 也留了口子（`MediaHeader.rects` 最多 27 个 `Rect`、`frame_flags::REGION`、`MediaHeader::region_coded()`）。真正落地要两端一起动：被控端只编码变化的那块，控制端把这块贴到自己的后缓冲上再渲染。控制端现在是"解出一帧就整幅显示"，没有合成分层，所以这一条排在 V2 的 M10，不在 V1。
2. **`--probe` 自证**：已由被控端的 `video rate` 承担（每秒实测发送速率）。probe 那侧的 fps 只代表"对端收到多少"，两者不再混着说。
3. **硬件编码预留接口**：编码器身份探测与 `hw` 上报已经就位，硬件 MFT 卡在 `ActivateObject` 返回 `0x8000FFFF`（驱动激活阶段的内部检查），走通还需要 D3D11 纹理直通。当前不投入。
4. **自研编解码 crate**（远期）：一套代码覆盖从独显到纯 CPU，分层思路参考 RustDesk 的 hwcodec，但不套 FFmpeg 的硬件封装。

## 测量方法

被控端起一个会话跑固定时长，`opsdesk-host --probe <addr> --key <priv.key> --probe-seconds N [--probe-monitor N]` 输出 `result: WxH codec=N frames=N bytes=N fps=N mbps=N`；服务端同时打 `video rate:`（每秒发送速率，判据）与 `video tick:`（每 30 帧的分段耗时，找瓶颈）。

两个口径现在并排打，不用再翻两边的日志——被控端每秒发一条 `HostStats`，probe 收到就打：

```
host   : sent=36/s drop=5 capture=42ms encode=19ms
summary: arrived=14.2/s sent=37/s
```

`sent` 是被控端自己数的发出帧，`arrived` 是探测进程收到的。差得远说明丢在链路或解码，不是编码器没干活。注意 `--probe` 与被控端常抢同一台机器的 CPU，本机回环上 `arrived` 明显偏低；跨机测才接近真实（三屏虚拟机上同一轮是 `arrived=14.3/s sent=19/s`，瓶颈在 GDI 抓屏 66–76 ms）。

`--probe-monitor 0` 是所有屏的包围盒，**只能走 GDI**（包围盒不对应任何 DXGI 输出，抓屏 40–66 ms，帧率掉到 13–26 fps）；要测编码链路的真实上限就用 `--probe-monitor 1` 之类的单屏，那条路走 DXGI。

控制端 HUD 显示的分辨率、帧率、码率、RTT 来自 `LinkEvent::Stats`，与被控端日志同源。

## 输入不丢的实测（2026-11-28，VM 192.168.78.134）

判据：连点 N 次，被控端 `inject.step` 里 `applied` 的总和等于发送的点击数，且没有 `failed=1`。

做法：连跑 20 轮 `opsdesk-client.exe --input-probe --addr 192.168.78.134:21118 --key target/vmlogon/control.key --click --x 512 --y 440`（每轮一次完整握手 + 一对 down/up），然后从 VM 取回 `C:\opsDesk\inject.step` 统计。

| 项 | 值 |
|---|---|
| 发送轮数 | 20 |
| `applied=2 failed=0` 行数 | 22（含此前两轮留下的 2 行） |
| `failed=1` 行数 | 0 |

结论：这一轮 20 次点击全部落地，没有一次被丢，也没有 `ERROR_ACCESS_DENIED`。输入平层的容量与策略这一层不再静默丢事件（`9c00889`：满队返回 `WouldBlock`，不再挤掉最旧）。轮数受限于每轮 1 秒握手，不是节流；要压满 4096 的容量需要有长连接的压测客户端。

## RTT 与"点击到响应"的实测（2026-11-28）

### 595 ms → 98 ms：排队点前移

`crates/opsdesk-service/src/runtime.rs` 的 `serve_loop` 原来先 `on_tick()?` 再 `recv_timeout(timeout)`。安全桌面走 GDI，一帧 55–197 ms，这期间到达的 `Ping` 与输入批次全排在后面。现在每拍**先排空已入队的消息**（最多 8 条，`recv_timeout(0)`）再抓屏——同一个 FIFO、同一个发送者，只把"看队列"的时机提前。

| 项 | 改前 | 改后 |
|---|---|---|
| HUD RTT（VM，安全桌面） | 595 ms | **98 ms** |
| 帧率 | 20–22 fps | 10.1 fps |
| 码率 | 0.0 MB/s | 0.1 MB/s |

帧率下降是安全桌面 GDI 抓屏的固有成本（见「安全桌面只有 9–10 fps」），不是这次改动的回归。

### "点击到响应 < 1 帧"要按哪个帧算

目标写的是"< 1 帧时间"，但被控端帧率随桌面状态变化：普通桌面 30–60 fps（16.6–33 ms），安全桌面 10 fps（100 ms）。所以判据必须绑定帧率，否则同一个 60 ms 既算超标又算达标。这一条的口径定为：

- **普通桌面**（DXGI，60 fps 目标）：点击到画面变化 < 33 ms（2 帧）；
- **安全桌面**（GDI，10 fps）：点击到画面变化 < 200 ms（2 帧）。

理由是端到端里必然含"等下一帧"的成分，1 帧在 GDI 上等于 100 ms，要求 1 帧等于要求抓屏本身提速，那属于另一条待办（安全桌面帧率）。

### 测量方法（下一轮执行）

1. 本机回环起 host（`--bind 127.0.0.1 --port 2115X`）+ 客户端会话；
2. 客户端发一次点击，被控端 `inject.step` 落 `applied=2`，同时画面内容改变；
3. 客户端在 `LinkEvent::Frame` 里记录"发出点击的时刻"与"首个内容不同的帧到达的时刻"，两个时间差就是判据值。

需要给 `--input-probe` 加一个 `--report-latency` 开关（发出时刻打点、收到改变帧时打印差值），否则外部拿不到这两个时刻。

### 为什么"点击后首个视频帧"不能当判据

给 `--input-probe` 加过一版 `--report-latency`：记下点击发出的时刻，等第一个 `LinkEvent::Frame` 到达。两种写法都不成立：

- 计时点放在 `send` 之前 → 读数恒为 **120.1 / 120.4 / 120.5 ms**，正好是 `send` 内部"发出后 sleep 120 ms"那段，量的不是链路；
- 计时点放在 `send` 之后 → 读数恒为 **0.0 ms**，因为帧在连续到达、队列里本来就有待取的帧，取到的"第一个"是点击之前就生成的。

结论：③ 必须在**内容**上判定——比较点击前后两帧的像素（或让被控端回报"注入完成的时刻"），不能靠"有没有帧到达"。这需要 `LinkEvent::Frame` 带得出一帧的摘要，或者被控端在被测点上打时间戳；两者都要改测量工具，不是一行开关能解决的。

## 第四条为什么只算半成

`docs/known-issues.md` 第 4 条写的是"代码半成"，说清原因：

- **过期丢弃与补发释放已落地**（`1b28399`）：待发 move 超过 2 s 就丢弃，改发左/右/中键 up，照 airHand 的做法防粘键。
- **断网 2 s 的实测还没做**。要掐断链路，本机回环要临时加删防火墙规则（需管理员），VM 上同理；用 `Suspend-Process` 挂起被控端进程两秒也能造出同样的读取停顿，但那条路径要人工在会话里动鼠标才触发过期判定，属于下一轮的事。
- **"RTT 改服务端 1 Hz 自测"不必要**。读 `crates/opsdesk-service/src/runtime.rs:502`：服务端只在收到 `Ping` 时回 `Pong`，自己不发起；`HostStats` 的字段是 `max_fps / actual_fps / accepted_max_kbps / capture_ms / encode_ms / drop_frames / codec`，不带 RTT。RustDesk 做服务端自测是因为它的客户端没有定时器，而我们的客户端本来就在按拍发 `Ping`——HUD 的 98 ms 就是这个往返。要让服务端也测，只能新增消息，而 `aerlyn-wire` 已冻结。

### 过期即释放：机制已验（本机回环，2026-11-28）

同一台本地被控端（`127.0.0.1:21180`）、同一个探针，只改过期窗口：

| 条件 | `inject.step` 末行 | 说明 |
|---|---|---|
| `OPSDESK_STALE_INPUT_MS=0`（每帧都算过期） | `applied=3 failed=0` | move 被丢弃，改发左/右/中三键 up，三次都注入 |
| 默认 2000 ms（未过期） | `applied=1 failed=0` | move 照常注入 |

`err=18` 是 `SendInput` 之后残留的 `ERROR_NO_MORE_FILES`，与注入结果无关。真实链路中断两秒（对端消失）走的是重连路径，不在本条范围内。

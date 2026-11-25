# 性能

目标是一帧 16.6 ms（60 fps 的预算）。这一页记录当前链路各段的实测耗时、已知瓶颈与优化顺序。数字都是本机回环、2560×1600 缩放到 1728×1080、H.264、画面持续变化；标"静止"的是桌面不动时测的。

## 当前状态

`fps = 41.0`（`--probe` 端到端，492 帧 / 12 秒，1.6 Mbps），分段 `capwall 3.7–4.7 ms + fit 2.6–2.7 ms + yuv 2.1–2.2 ms + encode 7.4–12.5 ms`，串行 16–22 ms。**编码是唯一还压在关键路径上的单段**，其余三段加起来不到一帧预算的三分之二。纯 CPU、串行链路在 1080p 下稳定超过 30 fps，这是当前的交付口径。

## 分段预算

被控端每帧依次经过四段，服务端把四段打到日志（`video tick:`）：

| 段 | 做什么 | 实测 | 占 16.6 ms 的比例 |
|---|---|---|---|
| `capture` / `capwall` | DXGI 抓一帧（含 4 ms 等待） | 3–4 / 3.7–4.7 ms | 约 22–28% |
| `fit` | 缩放到目标分辨率 | 2.6–2.7 ms | 16% |
| `yuv` | BGRA → I420（多线程） | 2.1–2.2 ms | 13% |
| `encode` | MFT H.264 编码 | 7.4–12.5 ms | **45–75%** |
| `send` | 分片与发送 | 0.0–0.1 ms（异步） | — |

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

**编码搬到独立线程。** 两次尝试、两次回退。做法是编码器独占一个 `h264-encode` 线程、作业信道容量 1、槽满丢帧，主线程只剩 `capwall + fit` 约 9 ms，被控端发送计数到 **59.0–61.9 帧/秒**（`--probe` 只报 44 fps，是它自己 ffmpeg 软件解码的上限）。问题出在关键帧：编码器在编码线程里建之后，`quic_keyframe` 从"首帧非 IDR"退化成"`RequestKeyframe` 后 4 帧内没有 IDR"，四条路都试过——把 `force_idr` 的清除挪到投递成功之后、给首帧加"无 IDR 就重编同一帧"的闸门、给编码线程补 `CoInitializeEx(MTA)`（`ensure_mf()` 是进程级 `Once`，新线程的公寓从未初始化，`ProcessMessage` 会静默失效）、把 IDR 请求从作业里挪到 `Arc<AtomicBool>` 避免随丢帧一起丢——全部无效。改成"主线程建好编码器再交给编码线程"也走不通：`H264Encoder` 内部有裸指针，不是 `Send`。串行链路下 `force_keyframe` 稳定可靠，进了独立线程就失效，根因未定位。实现留在 `target/m8-threading.patch`；要重启这条路，先给编码器一个可跨线程的封装，并且解决"线程与 MFT 消息泵"的绑定关系。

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

`H264Encoder` 如实探测编码器身份：读 `MFT_FRIENDLY_NAME_Attribute`，按名字里的 `NVIDIA`/`AMD`/`Intel`/`Quick Sync`/`NVENC`/`AMF` 判硬件，`VideoReady.hw` 上报真实值。本机选中 `H264 Encoder MFT`（软件），`hw = false`，与事实一致。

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

1. **脏区编码**：`dxgi.rs` 已经算出 `dirty_rects`，但上层仍按整帧编码。要用起来得让编码器按矩形编码，MFT 这条路要重做。
2. **让 `--probe` 能只计数不解码**：现在它用 ffmpeg 子进程软件解码，44 fps 是它自己的上限，不能自证链路。
3. **硬件编码预留接口**：编码器身份探测与 `hw` 上报已经就位，硬件 MFT 卡在 `ActivateObject` 返回 `0x8000FFFF`（驱动激活阶段的内部检查），走通还需要 D3D11 纹理直通。当前不投入。
4. **自研编解码 crate**（远期）：一套代码覆盖从独显到纯 CPU，分层思路参考 RustDesk 的 hwcodec，但不套 FFmpeg 的硬件封装。

## 测量方法

被控端起一个会话跑固定时长，`opsdesk-host --probe <addr> --key <priv.key> --probe-seconds N` 输出 `result: WxH codec=N frames=N bytes=N fps=N mbps=N`；服务端同时打 `video tick:` 分段耗时。两端数字差 5% 以内才算链路没丢帧。

控制端 HUD 显示的分辨率、帧率、码率、RTT 来自 `LinkEvent::Stats`，与被控端日志同源。

# 性能

目标是一帧 16.6 ms（60 fps 的预算）。这一页记录当前链路各段的实测耗时、已知瓶颈与优化顺序。数字都是本机回环、`--release` 构建、2560×1600 缩放到 1728×1080、H.264、画面持续变化；标"静止"的是桌面不动时测的。

## 分段预算

被控端每帧依次经过四段，服务端把四段打到日志（`video tick:`）：

| 段 | 做什么 | 实测 | 占 16.6 ms 的比例 |
|---|---|---|---|
| `capture` | DXGI 抓一帧 | 3–4 ms（`capwall` 5.6–6.3 ms 含等待） | 约 20% |
| `fit` | 缩放到目标分辨率 | 2.7–2.9 ms | 17% |
| `yuv` | BGRA → I420（多线程） | 1.7–2.1 ms | 11% |
| `encode` | MFT H.264 编码 | 9.1–14.8 ms | **55–89%** |
| `send` | 分片与发送 | 0.0–0.1 ms（异步） | — |

四段串行约 22–30 ms，对应实测 `fps=32.6`。**编码仍是最大单项**，但已经落进整帧预算之内。

静止桌面的数字不同：画面没有变化时跳过编码，只每 2 秒补一帧保持链路有流量。本机造不出完全静止的桌面，实测 10 秒 `frames=27`（时钟与光标在动），上限是 5 次编码。

## 已做的优化

**YUV 转换按行带并行。** 原来整帧单线程，1080p 约 6.5–8.7 ms。改成按偶数行带切给 `available_parallelism()` 个线程（色度的 2×2 块不能被切开），`yuv` 降到 1.7–2.1 ms，配合下面几项把整条链路从 `fps=13.3` 推到 `32.6`。NV12 保持单线程：UV 交错在同一块缓冲里，切不出互不重叠的可变切片。

**缩放按 u32 复制。** 原来是每像素 `pixels[dst..dst+4].copy_from_slice(...)`，186 万像素每个都做两次边界检查加一次 4 字节 memcpy。改成先取行指针、内层按 `u32` 赋值后，`fit` 从 9.5–19.4 ms 降到 4.1–6.6 ms。

**DXGI 现在是默认抓屏路径。** `IDXGIOutputDuplication` 不继承 `IDXGIOutput`，用它去 `cast::<IDXGIOutput>()` 永远是 `None`，于是"输出是否还在"的判断永久为假、每帧重建 duplication（426 ms）。改成在 `DuplicateOutput` 之前用 `GetDesc()` 取一次 `rect` 存在 `Duplicator` 里，重建消失，`dxgi=6.1–8.0 ms`，静止帧还直接复用上一帧。

早先它有个"首帧全 0"的毛病：`AcquireNextFrame` 第一次不一定拿到可用纹理，显示合成器可能还没往这个输出提交过内容。上游 Chromium 的 `DxgiDuplicatorController` 因此固定跳过前几帧；`Duplicator::new` 现在跳到出现一次 `LastPresentTime != 0` 为止（最多 5 次）。之后抓屏测试不再出黑图，DXGI 成了默认，`OPSDESK_GDI=1` 退回 GDI 做对照。

顺带修掉一个真 bug：`Duplicator` 现在记 `first`，首帧强制全量拷贝。像素缓冲是刚分配的全 0，只按脏矩形填的话，桌面没变过的区域会一直是黑的。

**静止帧不重复编码。** `runtime.rs` 的 `on_tick` 拿到缩放后的像素后与上一格整块比较，相同则跳过编码与发送、只推进调度；每 `STILL_RESEND`（2 秒）仍补发一帧，免得链路上长时间没有帧。本机造不出真正静止的桌面（任务栏时钟与光标一直在变），所以实测只能给上限：像素不变时编码调用不超过 5 次 / 10 秒。同一台机器上画面持续变化时是 32.6 fps。

**关键帧间隔。** `IDR_INTERVAL` 从 1 提到 150，P 帧链不再每帧重来；队列从 2 提到 8，渲染间隔从 80 ms 降到 40 ms。

**颜色偏紫。** 我们手写 BT.709 转 YUV，ffmpeg 默认按 BT.601 解，解码后偏紫。给解码端加 `-vf scale=W:H:in_color_matrix=bt709:in_range=tv:out_range=pc` 后修正。

## 试过但不划算

**`yuv` 按行切片 + `chunks_exact(4)` 批量。** 把 Y 平面和色度的逐像素索引改成行切片后按 4 字节走，想法与 `fit` 相同。实测 `yuv` 从 6.5–8.7 ms 升到 10.1–17.1 ms，慢了 50% 以上——编译器对原来的标量写法已经向量化，手工切片反而挡住了它。改动已回滚，`crates/opsdesk-media/src/stream.rs` 与 `crates/opsdesk-codec/src/frame.rs` 保持原样。

## 待办顺序

按"能省多少 / 改起来多难"排：

1. **硬编与 `hw` 上报**：`runtime.rs` 里 `hw: false` 是写死的，`encode` 9–15 ms 仍是最大单项。换成硬件 MFT 才能把它压到几毫秒，并把 HUD 的 `hw` 标成真实值。
2. **去掉三处整帧 clone**：`dxgi.rs` 里静止复播、`last` 保存、返回时各一次。静止跳过之后前两处只在画面变化时触发，收益变小。
3. **脏区编码**：`dxgi.rs` 已经算出 `dirty_rects`，但上层仍按整帧编码。要用起来得让编码器按矩形编码，MFT 这条路要重做。

## 测量方法

被控端起一个会话跑固定时长，`opsdesk-host --probe <addr> --key <priv.key> --probe-seconds N` 输出 `result: WxH codec=N frames=N bytes=N fps=N mbps=N`；服务端同时打 `video tick:` 分段耗时。两端数字差 5% 以内才算链路没丢帧。

控制端 HUD 显示的分辨率、帧率、码率、RTT 来自 `LinkEvent::Stats`，与被控端日志同源。

# 性能

目标是一帧 16.6 ms（60 fps 的预算）。这一页记录当前链路各段的实测耗时、已知瓶颈与优化顺序。所有数字都是本机回环、`release` 之外没有做特殊编译优化之外的默认 `--release` 构建，分辨率 2560×1600 缩放到 1728×1080，H.264，画面持续变化；标注为"静止"的数字是桌面不动时测的。

## 分段预算

被控端每帧依次经过四段，服务端把这四段打到日志（`video tick:`）：

| 段 | 做什么 | 实测 | 占 16.6 ms 的比例 |
|---|---|---|---|
| `capture` | DXGI 或 GDI 抓一帧 | 4 ms（`capwall` 7.8 ms 含等待） | 24% |
| `fit` | 缩放到目标分辨率 | 5.0–6.0 ms | 30% |
| `yuv` | BGRA → I420 | 8.3 ms | 50% |
| `encode` | MFT H.264 编码 | 28.4 ms | **171%** |
| `send` | 分片与发送 | 0.0 ms（异步） | — |

四段串行约 46 ms，对应实测 `fps=12.2`。**编码是唯一超过整帧预算的单段**，其余三段加起来才刚够一帧。

静止桌面的数字不同：DXGI 超时时直接复用上一帧，编码器也拿不到新画面，实测 30.3 fps。这个数字不代表交互时的表现。

## 已做的优化

**缩放按 u32 复制。** 原来是每像素 `pixels[dst..dst+4].copy_from_slice(...)`，186 万像素每个都做两次边界检查加一次 4 字节 memcpy。改成先取行指针、内层按 `u32` 赋值后，`fit` 从 9.5–19.4 ms 降到 5.0–6.0 ms。

**DXGI 不再每帧重建。** `IDXGIOutputDuplication` 不继承 `IDXGIOutput`，用它去 `cast::<IDXGIOutput>()` 永远是 `None`，于是"输出是否还在"的判断永久为假、每帧重建 duplication（426 ms）。改成在 `DuplicateOutput` 之前用 `GetDesc()` 取一次 `rect` 存在 `Duplicator` 里，重建消失。

**关键帧间隔。** `IDR_INTERVAL` 从 1 提到 150，P 帧链不再每帧重来；队列从 2 提到 8，渲染间隔从 80 ms 降到 40 ms。

**颜色偏紫。** 我们手写 BT.709 转 YUV，ffmpeg 默认按 BT.601 解，解码后偏紫。给解码端加 `-vf scale=W:H:in_color_matrix=bt709:in_range=tv:out_range=pc` 后修正。

## 待办顺序

按"能省多少 / 改起来多难"排：

1. **`yuv` 按 u32 批量**（`crates/opsdesk-codec/src/frame.rs`）：现在是标量 BT.601 逐像素、每帧 4 次分配。目标 3 ms 内。
2. **默认启用 DXGI**：`crates/opsdesk-host/src/win/host.rs` 现在是 `self.force_dxgi || env OPSDESK_DXGI`，默认走 GDI。DXGI 的价值不在全帧更快（`CopyResource` + `Map` 是 16 MB 走 PCIe 回读，比 GDI 慢），而在知道哪里变了；脏区信息已经在 `dxgi.rs` 里算出来但没有被上层用。
3. **静止帧不重复编码**：`crates/opsdesk-service/src/runtime.rs` 的 `on_tick` 不区分新帧与旧帧，桌面不动时仍在编码同一张图。
4. **去掉三处整帧 clone**：`dxgi.rs` 里静止复播、`last` 保存、返回时各一次。
5. **硬编与 `hw` 上报**：`runtime.rs` 里 `hw: false` 是写死的，编码 28.4 ms 是最大单项；换成硬件 MFT 是唯一能进 16.6 ms 的路。

## 测量方法

被控端用 `--probe` 起一个会话跑固定时长，输出 `result: WxH codec=N frames=N bytes=N fps=N mbps=N`；服务端同时打 `video tick:` 分段耗时。两端数字差 5% 以内才算链路没丢帧。

控制端 HUD 显示的分辨率、帧率、码率、RTT 来自 `LinkEvent::Stats`，与被控端日志同源。

## 历史基线

下面两份是旧 `apps/opsdesk-realtime` 链路（ffmpeg/libx264）的记录，与当前的 `opsdesk-service` + MFT 编码器不是同一套代码，数字不可直接对比，保留它们只为查当时的结论。

- [E2E 1080p60](perf-e2e-1080p60.md)
- [五编码对照](perf-five-codec.md)

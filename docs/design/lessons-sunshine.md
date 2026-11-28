# 上游考古 · Sunshine 串流服务器（M10 参考）

> **对象**：[Sunshine](https://github.com/LizardByte/Sunshine) `master` 快照，2026-11-27，75,132 行 C++，无 `.git`。
> **为什么读**：M10 要从采集一直做到硬件编码、发送与脏区，Sunshine 是同问题域里唯一能读到完整 Windows 实现的开源串流服务器；它踩过的坑正好是我们接下来要踩的。
> **规模**：已确认 **97 条**（采集 22 · 编码 25 · 传输 26 · 输入与服务 24）+ 需真机 **27 条**；其中 18 条由我在本机树上逐行复核，其余来自四路只读考古。
> **只读边界**：未编译、未运行、未修改上游；结论全部来自源码阅读与既有实测，标注「需真机」的条目没有在本机验证过。
> **基线注意**：这份快照包含尚未随正式版发布的 Virtual HID Broker 分支（`src/platform/virtualhid_input.cpp`、`docs/getting_started.md:592-614`），所以输入域结论针对的是这份快照，不代表 Sunshine 发布版行为。
> **行号约定**：路径均相对快照根；同一条证据里以 `:` 开头的行号，指前一个文件的续行范围。

---

## 一、先看结论（12 条）

| # | 结论 | 关键证据 | 对 M10 的动作 |
|---|---|---|---|
| 1 | 采集循环的正确骨架是「先幂等释放上一帧 → 200 ms 阻塞抓取 → 超时后不带锁睡 10 ms」，不是紧凑轮询，也不是 `INFINITE` | `src/platform/windows/display_base.cpp:150-156`、`:320-337` | 照抄；这是静止工控桌面下不饿死编码线程的全部秘密 |
| 2 | 上游**从不读** DXGI 的 dirty/move rects，每帧整帧处理；脏区在 Sunshine 里是空白 | `src/platform/windows/display_vram.cpp:1377-1493`；全树 grep `DirtyRect` 0 命中 | M10-B 自己做，没有可抄的实现 |
| 3 | 光标是合成进画面的，因为 Moonlight 客户端只会放视频；opsDesk 有自己的 gpui 控制端，应反过来做独立通道 | `src/platform/windows/display_vram.cpp:1495-1506`、`src/platform/windows/display.h:218-225` | 服务端抓屏关光标，控制端本地叠加；鼠标移动 → 0 视频字节 |
| 4 | 「纹理直通」的真相是两次全屏 draw（Y/UV）到 NVENC 注册的纹理，不是把 DDA 纹理直接交给 SDK | `src/platform/windows/display_vram.cpp:494-549`、`src/nvenc/nvenc_d3d11_native.cpp:31-71` | M10-C 按此实现，判据必须拆成 `convert` 与 `encode` 两段计时 |
| 5 | 上游对静止桌面的做法是「按 `framerate/2` 重复编码上一帧」；这能压字节，但白烧 GPU/CPU，且与脏区目标混在一起 | `src/video.cpp:2741`、`:2781-2812` | 改成 1–2 fps 保活帧；静止判据与脏区判据分开测 |
| 6 | 运行中编码失败 = 整个会话结束，**没有任何热切换**；软编回落只发生在启动探测 | `src/stream.cpp:2213`、`src/video.cpp:2808-2811` | 这是 M10「无 GPU 自动回落软编不掉帧」的最大缺口，必须自建 |
| 7 | 上游是无限 GOP + 客户端按需请求 IDR/RFI；对没有 RFI 的后端（QSV/AMF/MF）一次丢包就花屏到下一次请求 | `src/video.cpp:2350`、`src/stream.cpp:1221-1238`、`src/nvenc/nvenc_base.cpp:744` | 保留按需 IDR；补参考链缺口触发的 RFI/IDR，并给无 RFI 后端 10 s 兜底 |
| 8 | 码率记账：FEC 与音频都从客户端给的码率里**扣**，且固定预留控制流；不是「在码率之外多发」 | `src/rtsp.cpp:1219-1228`、`src/stream.cpp:1739` | ABR 预算显式拆成视频/音频/冗余/控制/包头，控制平面固定预留 |
| 9 | 显示参数改动整套是「无返回值 → 失败每 5 s 重试 → 不阻断串流 → 退出回滚 → 启动先清残留」，但回滚绑在**应用关闭**而非会话结束 | `src/display_device.h:87-99`、`src/display_device.cpp:47`、`src/stream.cpp:2312` | 抄工程结构，回滚改绑会话结束；工控默认不改分辨率 |
| 10 | 采集异常全部归一化成 `Reinit` 往上抛，重建前等所有 display 引用归零 | `src/platform/windows/display_base.cpp:266-270`、`src/video.cpp:1976-1999` | 采集对象设计成可整条丢弃重建 + 引用栅栏；重建期给客户端「冻结」而不是黑屏 |
| 11 | 安全桌面上游没有正确处理：只有 `E_ACCESSDENIED` 分支和无限 reinit，没有锁屏状态上报 | `src/platform/windows/display_base.cpp:431-436`、`src/platform/windows/misc.cpp:247-253` | 自己做状态机；`E_ACCESSDENIED` 是「当前桌面不可抓」的状态，不是断线理由 |
| 12 | 上游的 HID 驱动、手柄、7 端口、mDNS、LAN 明文、4 位 PIN 都是它的生态包袱，不是可借鉴设计 | `docs/getting_started.md:596-614`、`src/config.cpp:818`、`src/nvhttp.h:53` | 整块不抄，见 §九 |

---

## 二、采集与显示（22 条）

| # | 真相（含坑） | 证据 | 对 opsDeskV2 的采纳 |
|---|---|---|---|
| C01 | 每轮循环第一件事是释放上一帧，成功才 `AcquireNextFrame`；`ReleaseFrame` 返回 `INVALID_CALL` 视为「已释放」记 warning 放行，析构再兜一次。多数 DDA 示例反着来，一旦漏 release 就永久 `INVALID_CALL`，表现为「采集线程活着但没帧」 | `src/platform/windows/display_base.cpp:150-156`、`:203-210`、`:221-223` | 照抄；采集对象 RAII，`acquire()` 入口幂等释放一次，`INVALID_CALL` 映射为「无需处理」，`ACCESS_LOST` 映射为重建 |
| C02 | 新 pacing group 起始用 200 ms，组内命中 deadline 用 0 ms；timeout 分支必须不带锁 `sleep_for(10ms)`。原因是 `AcquireNextFrame` 全程持一把不公平的 D3D11 设备锁，静止桌面会 100% 持锁饿死编码线程，让编码器重建从零点几秒恶化到几秒 | `src/platform/windows/display_base.cpp:308`、`:320-327`、`:337` | 照抄。这是 M10 最容易翻车的一处，静止 HMI 是工控常态 |
| C03 | 采集 timeout 时 `frame_captured=false`，图像不上抛；编码侧 pop 超时后仍编码上一帧 | `src/video.cpp:1924-1937`、`:2781-2812` | 采信机制、不采信频率，见 §一 第 5 条与 E19 |
| C04 | 全仓不使用 DXGI dirty/move rects：`DXGI_OUTDUPL_FRAME_INFO` 只读 `LastPresentTime`/`LastMouseUpdateTime`/`AccumulatedFrames`/`PointerShapeBufferSize`，`pDirtyRects` 一次没取，`copy_src_to_img` 永远整屏。源码没有解释 | `src/platform/windows/display_vram.cpp:1377-1379`、`:1489-1493` | M10-B 自研。最省的第一步不是像素比对，而是 `AccumulatedFrames==0 && LastMouseUpdateTime==0` 判断「完全没变」直接不出帧 |
| C05 | vram 路径每帧至少一次全屏 `CopyResource`：不画光标 1 次，画光标 2 次（复制到 surface 再 blend 光标）。原因是必须先 `ReleaseFrame` 才能继续，而图像池纹理要跨设备共享给编码器 | `src/platform/windows/display_vram.cpp:1484-1506` | 先照做（简单稳定）；「持有帧期间同步编码」省掉 copy 列为 M10-C 之后优化项 |
| C06 | 走显存还是回读由**编码器 hwdevice 类型**隐式决定：`D3D11VA → dxgi`（vram），`NONE → system`（ram），不是用户配置；`capture` 只选 ddx/wgc | `src/platform/windows/display_base.cpp:1035-1046`、`src/video.cpp:4101-4121` | 采集后端与编码后端做成两个独立枚举：软编+回读、硬编+直通、硬编失败回退软编+回读 |
| C07 | 共享纹理三件套：`SHARED_NTHANDLE \| SHARED_KEYEDMUTEX` + `CreateSharedHandle` + 编码器侧 `OpenSharedResource1`，靠 `AcquireSync(0,INFINITE)`/`ReleaseSync(0)` 同步；`img->data` 只是等于纹理指针的占位，不是像素缓冲 | `src/platform/windows/display_vram.cpp:1976-2012` | M10-C 照此实现。opsDesk 的 `img->data` 现在被软编当 BGRA 用，必须在类型上区分 `Cpu(Vec<u8>)`/`Gpu(SharedTexture)` |
| C08 | 回读路径只支持 `B8G8R8A8_UNORM`/`B8G8R8X8_UNORM`，格式集里根本没有 FP16，所以软编/回读在架构上拿不到 HDR | `src/platform/windows/display_ram.cpp:442-444`、`src/platform/windows/display_vram.cpp:2030` | 把 HDR 从 V2 范围删掉，并写明理由（格式集不含 FP16），而不是「暂时没做」 |
| C09 | 优先 QI `IDXGIOutput5` 走 `DuplicateOutput1` 传候选格式列表，失败重试 2 次（先同步桌面 + 200 ms），**故意不回落** `DuplicateOutput`（怕与模式切换竞争落到次优格式）；`R10G10B10A2` 被明确拒绝，因为它只是 clamp DWM 的 scRGB FP16 | `src/platform/windows/display_base.cpp:88-97`、`src/platform/windows/display_vram.cpp:2032-2034` | SDR 只传 `{B8G8R8A8_UNORM}`；不要为了「以后 HDR」传 FP16，否则要配套 linear→sRGB shader |
| C10 | 光标合成进画面，不是独立通道；关键设计是「没有新桌面帧但光标动了」时在缓存帧上重画光标再输出，所以鼠标移动不等 `AcquireNextFrame` | `src/platform/windows/display.h:218-225`、`src/platform/windows/display_vram.cpp:1495-1506`、`src/platform/windows/display_ram.cpp:381-383` | 反向做：独立光标通道（shape + pos + visible），控制端叠加。代价是采集必须关光标合成，否则重影 |
| C11 | 光标 shape 只在 `PointerShapeBufferSize > 0` 时重建，位置只在 `LastMouseUpdateTime != 0` 时更新，可见性为假时完全不 blend | `src/platform/windows/display_vram.cpp:1377-1378`、`:1419`、`src/platform/windows/display_ram.cpp:270-282` | 独立通道照抄缓存策略；位置只在真的变化时发（DDA 会重复给同一位置） |
| C12 | 「隐藏光标」是进程级全局变量，客户端按键翻转，没有 per-session 控制；WGC 下只能整体关 `IsCursorCaptureEnabled` | `src/input.cpp:469-473`、`src/globals.cpp:10` | 一旦光标独立成通道，服务端就永不合成光标；每个控制端自己决定看不看，天然 per-session |
| C13 | 采集节拍 = 客户端 fps 的 deadline + 事件驱动，不是 vsync；`adjust_client_frame_rate()` 只能**降**不能升（注释：升会导致客户端积帧、延迟上升） | `src/platform/windows/display_base.cpp:240`、`:285-289`、`:307-308` | 固定 fps + 事件等待即可；约束照抄：采集速率不得超过发送速率，编码输入队列 1–2 帧，满了丢最旧 |
| C14 | 静止桌面下循环是 `snapshot(0ms)` 立刻 timeout（作废 group）→ `snapshot(200ms)` 阻塞 → `sleep(10ms)`，约每 210 ms 醒一次（≈4.7 Hz） | `src/platform/windows/display_base.cpp:295`、`:337` | 照抄。不要为省电把超时加到 1 s，否则「点一下鼠标」的最坏出帧延迟变成 1 s |
| C15 | 改显示参数无返回值，注释写明「transient issues，每 5 秒重试，即使串流已开始」；回滚无限重试，显示器被拔则设置留在持久化文件；恢复失败强制启用所有显示器防黑屏；启动先 `try_once` 清崩溃残留，析构再兜一次 | `src/display_device.h:87-99`、`src/display_device.cpp:47`、`:834`、`:873` | 整套抄结构。工控机分辨率错了可能导致 HMI 触摸校准失效或操作员看不到按钮 |
| C16 | 只有第一个会话能改显示配置（`session_count()==0`），后续会话继承当前状态 | `src/nvhttp.cpp:1428-1435` | 抄；并且工控默认不改（显式开关，默认关） |
| C17 | 「自动改分辨率」还要求客户端带 `enable_sops`（Optimize game settings），否则只 warning 不改 | `src/display_device.cpp:420-461` | 不抄隐式依赖；改分辨率必须是「被控端本地开关 + 控制端显式请求」 |
| C18 | 每帧查 `factory->IsCurrent()`（HDR/GPU 变化会让它 false）；尺寸或格式变化直接 `reinit`；外层先 raise reinit，再 `while (display_wp->use_count() != 1) sleep_for(20ms)` 等引用归零，然后 `disp.reset()` 重新枚举。注释：某些后端每设备只允许一个采集会话 | `src/platform/windows/display_base.cpp:266-270`、`src/platform/windows/display_vram.cpp:1435-1437`、`src/video.cpp:1976-1999` | 采集层设计成「异常一律 Reinit」，重建要有引用栅栏（Arc 计数或编码线程显式 ack） |
| C19 | 锁屏/安全桌面只有「枚举时 E_ACCESSDENIED 放弃」与「运行期 ACCESS_LOST/WAIT_ABANDONED → reinit」，没有桌面名判断、没有锁屏状态上报；客户端只会看到画面冻住 + 日志刷 reinit | `src/platform/windows/display_base.cpp:431-436`、`:165-168`、`src/platform/windows/misc.cpp:247-253` | 自建状态机 `Capturing/DesktopSwitched/Locked/NoDisplay`；连续 N 次 access lost + 桌面名非 `Default` 判锁屏，指数退避探测 |
| C20 | 一屏一个 duplicator，没有跨屏拼接；`env_width/height` 只用于绝对鼠标坐标映射；切屏靠 F1–F13 触发全量 reinit | `src/platform/windows/display_base.cpp:490`、`src/input.cpp:458-460` | 工控基本单屏，不做拼接；多屏做「每屏一个采集器 + tab 切换」，第二采集器预创建 |
| C21 | 采集线程一开始就 `SetThreadExecutionState(ES_CONTINUOUS \| ES_DISPLAY_REQUIRED)`，退出恢复；注释：不这么做会陷入「休眠→reinit→唤醒」死循环；枚举失败还会 `Sleep(500)` 等显示器上电 | `src/platform/windows/display_base.cpp:254-258`、`:563-567` | 照抄，但只在有活动会话时持有，平时不阻止工控机息屏 |
| C22 | 双显卡上用 MinHook 伪造 `D3DKMT_GPU_PREFERENCE_STATE` 阻止 DXGI 的 output reparenting（注释直说 breaks DDA）；NVIDIA+HAGS 时 GPU 线程优先级从 REALTIME 降到 HIGH | `src/platform/windows/display_base.cpp:449-455`、`:484`、`:694-696` | 不抄 hook（杀软与 200 台维护都不可接受）；按 LUID 显式选连着显示器的 GPU 建设备；线程优先级不要 REALTIME |

**本域最高价值 5 条**：C02+C14 的采集骨架、C07 的共享纹理三件套、C10 的反向光标结论、C15 的显示参数工程规则、C18 的 reinit 归一化 + 引用栅栏。

---

## 三、编码与编码循环（25 条）

| # | 真相（含坑） | 证据 | 对 opsDeskV2 的采纳 |
|---|---|---|---|
| E01 | 编码器优先级是编译期固定数组 `nvenc → quicksync → amdvce → mediafoundation → software`，逐个真实探测，失败删除，不按 GPU 性能评分 | `src/video.cpp:1603-1622` | 用同一机制，顺序按现场机型分布定死；禁止用厂商/型号查表决定后端 |
| E02 | 探测会真实建 display + encode session、编一张 dummy 图，且**首包必须是 IDR**，H.264/HEVC 再查 SPS/VUI | `src/video.cpp:3321-3371` | 自检三件事：真编一帧、必须 IDR、必须能被自己的解码器解出来；`0x8000FFFF` 这类失败要在自检阶段暴露并落软编 |
| E03 | 探测参数是 1080p60 / **1000 kbps** / 1 切片 / 1 参考帧，成功后缓存；GPU 变化用 `DXGIFactory::IsCurrent()` 失效重探 | `src/video.cpp:3433-3434`、`:3672-3674` | 探测直接用现场参数（1080p60 + 4–6 Mbps + 实际 GOP/RFI）；缓存键含 GPU LUID + 驱动版本 + 会话类型 |
| E04 | Win11 24H2 起「没有活动显示设备」时探测会锁死/搞坏 DXGI 与显示设备，源码要求至少一个 output 的 `m_info` 非空，否则拒绝探测 | `src/video.cpp:51-78` | 与「服务在活动会话里拉起 agent」配套：先确认有活动桌面，没有就报「环境不可用」，不要重试 |
| E05 | 选中的编码器与参数只出现在日志（含一条 `NvEnc: created encoder ...` 汇总行），服务端没有 HUD、没有查询接口；HUD 是客户端自己算的 | `src/video.cpp:3876`、`src/nvenc/nvenc_base.cpp:558-560` | opsDesk 自己 export 后端枚举 + 实际参数结构体；日志保留同风格汇总行，200 台排障时最值钱 |
| E06 | 运行中编码失败 = 会话结束：`videoThread` 用 fail_guard 包住 capture，一返回就 `session::stop`；async 循环 encode 失败直接 `return` | `src/stream.cpp:2213`、`src/video.cpp:2808-2811` | 必须自建：失败冒泡到会话状态机 → 清 in-flight → 重建软编 → 请求 IDR → 无缝续流（可接受 <1 s 冻结，不接受掉线） |
| E07 | NVENC preset 默认 p1（1–7，越高越慢），tuning 硬编码 `ULTRA_LOW_LATENCY`，不暴露 | `src/nvenc/nvenc_config.h:31-32`、`src/nvenc/nvenc_base.cpp:641-642` | 采用 p1 + ULL；preset 作为高级开关，不给 tuning 选择 |
| E08 | B 帧、重排、lookahead 全禁：`frameIntervalP=1`、`zeroReorderDelay=1`、`enableLookahead=0`、`lowDelayKeyFrameScale=1`；软编同样 `max_b_frames=0` | `src/nvenc/nvenc_base.cpp:258-263`、`src/video.cpp:2335-2336` | B 帧数设为不可配置的 0；把「零重排」写进 encode<5 ms 的前提条件 |
| E09 | 默认 two-pass = quarter_resolution（吃 CUDA core），AQ 关、minQP 关、weighted prediction 关 | `src/nvenc/nvenc_config.h:34-47`、`src/nvenc/nvenc_base.cpp:265-274` | 先 `two_pass=disabled`、`AQ=false` 量 encode 是否 <5 ms，达标后再逐个打开重量；延迟硬指标、画质软指标 |
| E10 | async depth 实际是 1：提交一帧 → 等 event（超时 100 ms）→ 取码流；`enableEncodeAsync` 取决于 event handle | `src/nvenc/nvenc_base.cpp:644`、`:757-764` | 抄「深度 1 + 每帧等待 + 超时护栏」，但超时按现场改 20–30 ms；超时必须报错而不是无限阻塞 |
| E11 | 参考帧 H.264/HEVC 5、AV1 8，但 list0 固定 1（大 DPB 只为 RFI fallback）；split-frame 交给驱动；intra refresh 默认关，开则 period=300/cnt=299；H.264 `sliceMode=3` 按 `slicesPerFrame` 切 | `src/nvenc/nvenc_base.cpp:291-299`、`:329-341`、`:363-364`、`src/nvenc/nvenc_config.h:65` | 不做 RFI 时 `numRefFrames=1`；`slicesPerFrame=1`，只有现场丢包明显才 4 切片；intra refresh 不开（5 s 周期只带来码率抖动） |
| E12 | 只有 CBR；VBV 默认 = 一帧预算（`bitrate/fps`），可按 `vbv_percentage_increase` 放大，默认 0；filler data 默认关（注释：mainly for testing） | `src/nvenc/nvenc_base.cpp:260`、`:275-281`、`src/nvenc/nvenc_config.h:38` | 必须改：1080p60@4 Mbps 单帧只有 8.3 KB，IDR 会被压扁；VBV 给 1.5–2 帧，允许 IDR 瞬时超预算 |
| E13 | 码率上限是 `min(bitrate, max_bitrate)`；软编另有缓冲放大规则：slices>1 或 HEVC 时 `rc_buffer_size = bitrate/((fps*10)/15)`（≈1.5 帧），注释：缓冲太小 libx264 会严重掉质量 | `src/video.cpp:2501-2502`、`:2517-2534` | 现场 `max_bitrate=6400` 夹住；HUD 显示夹之后的值；软编回落路径照抄 1.5× 缓冲 |
| E14 | 没有 GOP/idr_period 配置项；NVENC `gopLength` 与 `idrPeriod` 都是无限；IDR 只有两个来源：开播 raise、客户端请求。只有标 `FIXED_GOP_SIZE` 的后端（MF）用 120 帧固定 GOP | `src/nvenc/nvenc_base.cpp:258`、`:362`、`src/config.cpp:711-798`、`src/video.cpp:2344` | 不照抄无限 GOP：保留按需 IDR；给无 RFI 后端加 10 s 兜底 IDR；现有 `IDR_INTERVAL=150`（60 fps 下 2.5 s）可保留作兜底，但不要用缩短 GOP 代替按需恢复 |
| E15 | 客户端请求 IDR/RFI 链路完整：`IDX_REQUEST_IDR_FRAME`/`IDX_INVALIDATE_REF_FRAMES(first,last)` → raise → 编码循环 `request_idr_frame()`；NVENC `FORCEIDR`；不支持 RFI 的后端打日志后退化为 IDR | `src/stream.cpp:1221-1238`、`:2411-2412`、`src/video.cpp:2775-2777`、`src/nvenc/nvenc_base.cpp:744` | 协议补两条控制消息（REQ_IDR / INVALIDATE_REFS），RFI 优先、不可用直接 IDR；「请求了但没给」要当错误上报 |
| E16 | RGB→NV12/P010 由 GPU 像素着色器完成，NVENC 输入就是渲染目标：`convert()` 填色彩矩阵常量缓冲后两次 `Draw`（Y/UV），NVENC 侧 `nvEncRegisterResource`。NV12/P010 才是真零拷贝 | `src/platform/windows/display_vram.cpp:494-549`、`:570-591`、`src/nvenc/nvenc_d3d11_native.cpp:31-71` | M10-C 照此实现；`convert`（shader）与 `encode`（NVENC）分两段计时，否则 <5 ms 不可比 |
| E17 | 10-bit 4:4:4 走 CUDA interop，每帧多一次 `cuMemcpy2D`（非零拷贝）；HDR PQ 只有 P010/R16_UINT/Y410 有 shader，NV12/AYUV 会回落线性 | `src/nvenc/nvenc_d3d11_native.cpp:31-71`、`src/nvenc/nvenc_d3d11_on_cuda.cpp:101-215`、`src/platform/windows/display_vram.cpp:155-165` | 不引 CUDA、不做 4:4:4、不做 HDR；`dynamicRange` 固定 0，避免格式组合爆炸 |
| E18 | 采集/编码默认分线程：采集 critical、编码 high，图像池 12 张，`capture_ctx_queue`/`encode_session_ctx_queue` 均 30 深；池满只复用 `use_count()==1` 的图，满则 `sleep_for(1ms)` | `src/video.cpp:1821`、`:1873-1915`、`:4056`、`:760`、`:3206` | 线程模型照抄（采集 critical、编码 high、中间一个 event），池降到 4–6 张、队列降到 3–5；按显存预算算（NV12 1080p≈3.1 MB/张） |
| E19 | 静止桌面靠「采集不上抛 + 编码 pop 超时复用上一帧」继续以 `framerate/2` 的最低帧率编码，注释理由是「避免静态内容出现画质问题」 | `src/video.cpp:2740-2743`、`:2781-2792` | 机制可用、频率不可用：`minimum_fps_target` 定 1–2 fps；补一条上游没有的「长时间无新帧」心跳/判活 |
| E20 | 没有单帧编码时间预算或超时：全树无 encode_ms/encode_time/frame_time_budget，只有 pop 的 `max_frametime`；慢就是慢，慢只会让队列涨 | `src/video.cpp:2742-2743`、`:2783` | 自己做计时（QPC 或 GPU timestamp 包住 convert+encode）；加「超预算就降参/切软编」护栏 |
| E21 | 分辨率/格式/GPU 变化 → `capture_e::reinit` → 整个编码器 session 销毁重建，旧帧全丢；重建前等引用归零；异步 teardown 用 detached jthread 规避 NVENC 卡死 | `src/platform/windows/display_base.cpp:269-271`、`src/video.cpp:1435-1450`、`:3215-3254`、`:2730-2736` | 重建做成一等事件：客户端显示「重建中/冻结」而非黑屏，完成立刻 IDR；码率变化不触发重建；重建失败落软编而不是结束会话 |
| E22 | 服务端没有 fps/编码耗时统计；只有每帧 `frame_size_logger` 与 `frame_processing_latency`（0.1 ms 粒度写进 RTP 头）。fps 口径是「编码/发送」，与网络无关；发送侧没有丢帧逻辑，慢链路只让队列和延迟涨 | `src/nvenc/nvenc_base.cpp:794`、`src/stream.cpp:1672-1683` | HUD 三行：编码 fps（编码器出口）、发送 fps/码率（socket 写成功后计数）、队列深度 + 端到端延迟；「到达」只能靠客户端回执算 |
| E23 | NVENC 最低驱动 456.71；按 `NvEncodeAPIGetMaxSupportedVersion` 动态选 SDK 绑定（11.0/12.0/13.0/13.1）；dll 强制 `LOAD_LIBRARY_SEARCH_SYSTEM32`，拷到 exe 目录无效 | `src/nvenc/nvenc_dynamic_factory.cpp:20-28`、`:48-119`、`src/nvenc/nvenc_version.h:16-55` | 运行期探测 API 版本再选绑定，不编译期钉死；驱动太老给可执行文案，自检记录实际 SDK 版本 |
| E24 | 能力不足分两种：可静默降级的（async/RFI/AQ/two-pass）与硬失败的（分辨率/10bit/444）；MF 是最后兜底，不支持按需 IDR、只吃 NV12 8-bit、没有 fallback options | `src/nvenc/nvenc_base.cpp:203-225`、`src/video.cpp:1228-1288`、`:2537-2561` | 降级清单记进 HUD「实际参数」，让「为什么没到 5 ms」可解释；MF 不放主路径 |
| E25 | 编码侧完全没有 dirty rect/局部编码；每帧固定成本 = DXGI 复制 → 2 次全屏 draw → 全帧 NVENC；全 src 树 `DirtyRect \| MoveRect \| pDirtyRects` 0 命中 | 同 C04；`src/platform/windows/display_vram.cpp:494-549` | 见 C04：先用 `AccumulatedFrames==0` 省掉整帧，再做 tile 级比对 |

**本域最高价值 5 条**：E06/E21 会话内回落与重建、E14 无限 GOP 的不可照抄、E12 单帧 VBV、E16 的 shader 直通与分两段计时、E19 静止桌面的正确频率。

---

## 四、传输 / QoS / 音频（26 条）

> 基线限制：`moonlight-common-c` 未随快照 vendored（`src/compat/moonlight.h` 只有一行 include），`RTP_PACKET`/`NV_VIDEO_PACKET`/`FLAG_*` 等常量字面值无法在本树核对，涉及数值的结论只采信本树可见的 `static_assert` 与公式。

| # | 真相（含坑） | 证据 | 对 opsDeskV2 的采纳 |
|---|---|---|---|
| N01 | 每包固定 32 字节私有头（RTP 12 + 4 reserved + NV 16），`static_assert` 钉死；头是逐包插入的，不是每帧一个帧头；payload = blocksize - 32 | `src/stream.cpp:323`、`:1690` | 抄结构不抄尺寸：每帧一个帧描述头放在该帧首个 QUIC STREAM 帧里，不逐包重复（1424 字节包下每包 2.2% 是纯浪费） |
| N02 | 包长完全由客户端 ANNOUNCE 决定且无缺省值，服务端只单向收紧；没有 PMTU 探测；<500 警告、>1456 提示 jumbo frame | `src/rtsp.cpp:1135`、`src/config.h:40` | 不抄：两端自家代码，由服务端按 `conn.path.mtu()` 与码率算 payload 上限并回报控制端 |
| N03 | 每包带 `frameIndex`、`streamPacketIndex = (lowseq+x)<<8`（低 8 位给 FEC）、`multiFecFlags`、块号/总块数、`FLAG_CONTAINS_PIC_DATA`、首包 `FLAG_SOF`、末包 `FLAG_EOF`；帧头 `frameType` 区分 P/IDR/intra-refresh/ref-invalidation | `src/stream.cpp:1773`、`:113` | `FrameAck` 必须带 `(frame_index, 已收字节/位图, last_complete_frame)`，并区分「IDR 缺包」与「P 帧缺包」；视频平面只需单调 `frame_index` |
| N04 | 每帧独立成 RS 块：`data_shards = 25500/(100+F)`、`parity = ceil(D*F/100)`、块数 = `ceil(总包数/D)`；F 默认 20，是服务端配置不是客户端参数 | `src/stream.cpp:873`、`src/config.cpp:819` | 不抄 20% FEC：4–6.4 Mbps 没有余量，等于把视频砍到 3.2–5.1 Mbps；QUIC 包级重传在 LAN 是 1–3 ms，优于等块齐 |
| N05 | FEC 三个硬上限：块计数 2 bit、最多 4 块，超了整帧放弃保护；单块 ≥1024 包直接 error（10-bit 包索引）；所以大 IDR 帧最先失去保护 | `src/stream.cpp:1695`、`:1706`、`:1724` | 若引入冗余，必须按帧类型给预算：大帧先降分辨率/切片，不要像上游那样在关键帧上悄悄关保护 |
| N06 | 客户端可要求「最少校验包数」，服务端抬高 parity 并反算百分比写进每包 fecInfo | `src/stream.cpp:884-887` | 抄约束但换成整帧重传：<8 KB 的小帧（脏区帧）不值得发 RS |
| N07 | FEC 带宽是从用户码率里反推扣掉的：先 `bitrate /= 100/(100-F)`，再扣音频（最多 20%），再扣 500 kbps（最多 10%，给包头与控制流）；注释明确「实际码率由我们自己算」 | `src/rtsp.cpp:1219-1228` | 最该抄的记账法：ABR 目标 = 视频 + 音频 + 冗余 + 控制/心跳 + 包头，且控制平面固定预留；500 kbps 对我们是 128–256 kbps 实测定 |
| N08 | 音频 FEC 固定 1:1 冗余，块尾立刻逐包发，无 pacing；为兼容 Nvidia 还 memcpy 了 OpenFEC 的 parity 矩阵 | `src/stream.cpp:1943`、`:2019` | 不抄：Opus 48 kHz 单声道 32–64 kbps + in-band FEC（10–20%），100% 冗余在 200 台上是 2 倍真实成本 |
| N09 | FEC 恢复必须等整块到齐，恢复延迟下限 = 该块最后一个包到达时间；没有提前发校验、没有跨块交错 | `src/stream.cpp:1816`、`:1740` | 不把块级 FEC 当主恢复手段；若做，块必须跨帧交错 |
| N10 | 恢复完全外包给客户端：无限 GOP + 按需 IDR/RFI（`IDX_REQUEST_IDR_FRAME`/`IDX_INVALIDATE_REF_FRAMES`）；RFI 区间超过 DPB 时 NVENC 返回 false 转 IDR | `src/video.cpp:2350`、`src/stream.cpp:1222`、`src/nvenc/nvenc_base.cpp:744`、`:826` | 整段抄语义：按需 IDR + 区间 RFI；照抄「区间 ≥ ref_frames_in_dpb 就转 IDR」的判断，否则无效 RFI 空转 |
| N11 | 丢包统计只打印不动作：`IDX_LOSS_STATS` 解析三个 int32 后只有 verbose 日志；码率只在 ANNOUNCE 设一次，运行期无重配路径；没有 NACK/RTX/重传 | `src/stream.cpp:1205-1238`、`src/video.cpp:2501` | 不抄「只统计不动作」：把 `(loss, rtt, frame_ack 排队延迟)` 接到 ABR PID；降码率先降量化/帧率再降分辨率 |
| N12 | 节拍单位是「80% 的千兆」＝约 800 Mbps，不是帧间隔：`packets_in_1ms = 1Gbps*80%/1000/blocksize/8`，1424 字节包下约 70 包/ms，一帧在 1–2 ms 内 burst 完 | `src/stream.cpp:1739`、`:1853` | 抄公式形状、换常数：`token_bucket = min(1.5×ABR, 链路实测)`，一帧按 token 匀速铺；burst 上限不超过下游队列深度 |
| N13 | 批量发送两道保险：64 KB 一批 + 最多 64 包；失败 verbose 记「Falling back to unbatched send」并逐包发；Windows 用 `WSASendMsg` + `UDP_SEND_MSG_SIZE`（USO） | `src/stream.cpp:1746`、`src/platform/windows/misc.cpp:1543` | 抄上限（Windows 上 >64 KB 的批会绕过 SNDBUF、进 Other I/O）；抄失败回落，不能整帧失败 |
| N14 | 只有视频 socket 设 1 MB 发送缓冲，音频没设；设置失败只打 error 不阻断 | `src/stream.cpp:2059-2062` | 部分抄：QUIC 单 socket 无法按平面设，但 `SO_SNDBUF` 必须至少放得下一个最大 IDR 帧，否则大帧在内核被丢，表现成「每隔几秒卡一下」 |
| N15 | 没有新帧时按 `framerate/2` 重复编码上一帧，包头写 `frame_processing_latency=0` 标 Dupe | `src/video.cpp:2741-2743`、`src/stream.cpp:1807` | 不抄默认值：与脏区目标冲突；只在 1–2 fps 保活时发，并保留「重复帧」标记语义 |
| N16 | 丢包/拥塞时服务端唯一动作是「什么都不做」，等客户端请求 IDR；会话停止只在心跳超时（10 s）或 ENet DISCONNECT | `src/stream.cpp:1357` | 结论一致但路径要改：服务端必须能被 ABR 重配编码器（`rc_max_rate` 热改），Sunshine 没有这个接口 |
| N17 | 两级背压：采集→编码是单槽 event，`raise` 直接覆盖（永远拿最新帧）；编码→发送走全局队列，溢出策略是 **`clear()` 整队再 push**（深度在 `mail` 库里，本树只能确认策略） | `src/thread_safe.h:428-438`、`src/stream.cpp:1612` | 采集端照抄单槽；发送端不抄 `clear()`：拥塞时丢到最近一个 IDR 起点为止，否则控制端拿到残帧花屏 |
| N18 | 编码器侧唯一防突发手段：`rc_buffer_size = bitrate/fps`（VBV=1 帧）、`max_b_frames=0`；NVENC 不支持多参考帧时强制 `list0=1` | `src/video.cpp:2527`、`src/nvenc/nvenc_base.cpp:279` | 抄 VBV=1 帧作默认，给 IDR 开 2–3 帧例外；`vbvBufferSize` 与 `vbv_percentage_increase` 做成可调 |
| N19 | 两套时钟、无 RTCP/NTP：视频 RTP 时间戳是 90 kHz、音频是 1 ms 且逐包 `+= packetDuration`；两条流各自从 0 开始，服务端不发布共同起点 | `src/stream.cpp:1822`、`:1981` | 不抄：会话建立时交换共同单调时钟基准（被控端 `Instant` + RTT/2 补偿），音视频带同一 `media_ts` |
| N20 | 音频优先级高于视频（DSCP `QOSTrafficTypeVoice` vs `AudioVideo`），且音频不排队：每包立刻 send、校验包块尾立刻跟发 | `src/platform/windows/misc.cpp:1763`、`src/stream.cpp:1975` | 方向抄、实现别抄：音频独立 QUIC stream + 固定最小带宽配额，不能无节流洪泛；目标是「音频可丢包但不断流，视频丢帧但不丢参考链」 |
| N21 | 线程清单：每会话 capture(critical)/encode(high)、audio 采集(MMCSS Pro Audio)/encode(high)，广播侧 recv/video/audio(high)/control(critical, 150 ms 迭代)；停止顺序 raise → stop 队列 → `io_context.stop()` → close socket → join；`join()` 起 10 s 看门狗，超时 `debug_trap()` 自杀（注释：NVENC+HAGS 会死锁编码线程） | `src/stream.cpp:2294-2303`、`:2094` | 抄线程划分/优先级/「先 close socket 再 join」/控制线程独立节拍；不抄 `debug_trap()`：单会话强制回收 + 上报，不许带走全进程 |
| N22 | 包队列是进程级全局单例：`video_packets`/`audio_packets` 在 Global mail，多会话共享一个 32 深队列 | `src/globals.h:47`、`src/stream.cpp:1612` | 不抄：八平面中任何平面都不能做成进程全局，`FrameAck` 与 ABR 状态必须 per-connection |
| N23 | 协商是「客户端全权决定 + 服务端单方面裁剪」且没有回落：codec 被禁直接 400，不换 codec；HDR 不被支持只 warning 并静默降 SDR，客户端不知道 | `src/rtsp.cpp:1264`、`src/video.cpp:177` | 服务端保留最终裁剪权，但回落必须显式：协商响应带「最终生效参数 + 降级原因」，HUD 可见 |
| N24 | 多处 32 位计数器会回绕：90 kHz 视频时间戳 13.26 h、1 ms 音频 49.7 天、24 位包索引约 23 h、控制流 32 位 seq 作 IV 低 4 字节 | `src/stream.cpp:1822`、`:1981`、`:586` | 统一 u64 单调微秒作 `media_ts`，u64 IV 计数；`FrameAck` 帧号 u64 或带显式重置位 |
| N25 | 换 IP：新式 ping 按 payload 找会话并用当前源地址刷新 peer endpoint；旧式 4 字节 PING 与控制流 legacy 分支按 IP 绑定 | `src/stream.cpp:1519`、`:700` | 抄「按会话 token 匹配 + 每次 ping 刷新 peer 地址」；IP 只作路由线索、不作身份 |
| N26 | 默认明文：RTSP 仅在客户端 corever≥1 时加密，LAN 媒体 `ENCRYPTION_MODE_NEVER`，媒体「鉴权」只是 RTSP 下发的 16 字节 ping payload + 4 字节 session id；只有输入流永远加密 | `src/config.cpp:812`、`src/nvhttp.cpp:526`、`src/stream.cpp:1247` | 不抄「LAN 内信任」：QUIC TLS 已覆盖媒体平面，删掉「媒体是否加密」配置项；身份靠双向证书 |

**本域最高价值 5 条**：N07 码率记账、N10 按需 IDR/RFI、N17 发送端不要 `clear()`、N20 音频优先但要有配额、N21 停止路径。

---

## 五、输入 / 会话 / 运维（24 条）

| # | 真相（含坑） | 证据 | 对 opsDeskV2 的采纳 |
|---|---|---|---|
| I01 | 绝对鼠标的归一化基准是**虚拟桌面**（`SM_CXVIRTUALSCREEN`），并把目标 output 的 `DesktopCoordinates` 减去虚拟桌面原点（left/bottom 可能为负） | `src/platform/windows/display_base.cpp:489-491`、`:544-547` | 注入坐标系定为虚拟桌面坐标；offset 服务端算好随首帧下发，客户端只发 0..1 |
| I02 | 画面→屏幕是三段复合：`fmin` 等比缩放 + 居中 letterbox + 旋转/DPI（`scalar_tpcoords`）；注释自承是 trial and error 拼出来的 | `src/video.cpp:2826`、`:2843`、`src/input.cpp:874` | 服务端下发 `{offset_x, offset_y, scalar, rotation, scalar_tpcoords}`，客户端零计算；我们现在缺后两段 |
| I03 | 绝对坐标模式下左键**抬起**人为延迟 10 ms，让紧随的右键按下先到，避免浏览器先响应左键；相对模式用哨兵关闭 | `src/input.cpp:958-1022`、`:812-815` | 抄语义做成能力位：按下立即注入，仅左键抬起进 8–10 ms 延迟槽，且只在绝对模式启用 |
| I04 | 相对鼠标没有任何光标约束：全树 `ClipCursor \| SetCursorPos \| SetCapture \| ShowCursor` 0 命中，只发相对增量 | `src/platform/virtualhid_input.cpp:900-913` | 不指望 OS 锁光标；需要时控制端本地渲染光标，服务端绝不 `ClipCursor`（会污染被控机本地使用者） |
| I05 | Windows 输入是双路径：HID（libvirtualhid，付费 license，驱动）优先，失败回落 SendInput；但**绝对定位与 Unicode 文本永远走 Windows 注入** | `docs/getting_started.md:592-614`、`src/input.h:74` | 不引 HID 驱动与 license，只保留 SendInput 单路径；代价写进约束：注入只能落到调用线程当前桌面（必须由控制台会话内的代理注入） |
| I06 | 键码语义：`0x8000` 前缀决定取值宽度；`always_send_scancodes` 默认 true；scan code 模式的撤销/剪切/复制/粘贴（0x7A–0x7D）会归一成 0x0100–0x0103；extended 只在按下时记录、抬起复用 | `src/input.cpp:1237`、`:1301`、`src/platform/virtualhid_input.cpp:397` | 键事件固定四元组 `(scancode, vk, extended, pressed)`；服务端保存按下时 extended，抬起不信客户端；不自造键码 |
| I07 | 断线释放三层：`input::reset()` 取消 repeat 与左键延迟 → `task_pool.push(reset_input_state)` 串行执行 → 释放的是 `map_keycode()` 之后的目标键（否则被重映射的修饰键会卡住）；会话 join 超 10 s `debug_trap()` | `src/input.cpp:2364`、`src/stream.cpp:2317`、`:2299` | 三层抄，补第四层服务侧 watchdog：代理被强杀时没有任何进程内 reset，服务必须主动清理 |
| I08 | 热键只有 Ctrl+Alt+Shift+F1..F13（切显示器）与 N（切光标），其余（Alt+Tab/Win/Ctrl+Alt+Del）全部透传；全树无 `SendSAS`/`VK_DELETE` 特判 | `src/input.cpp:462-467`、`:1296` | 拦截表做成显式能力位，默认空；Ctrl+Alt+Del 明确不支持，UI 不提供该按钮 |
| I09 | 文本、组合键、自动重复是三套独立机制：`NV_UNICODE` 整串 `type_text(UTF-8)`；`send_key_and_modifiers()` 临时补按客户端没按住的修饰键、发完立即抬起；重复由服务端定时器做，500 ms 延迟 / 40.16 ms 周期 | `src/platform/virtualhid_input.cpp:1014`、`src/config.cpp:855-857` | 文本单独一种帧类型（UTF-8 整串），不做键码翻译；重复放服务端 40 ms 级；不做左右修饰键重映射 |
| I10 | 手柄整块是驱动 + 付费 license + 装后重启的负担；ViGEmClient.cpp 直接编进主程序，虚拟设备按客户端身份常驻，只有 `terminate_gamepads()`/进程终止才销毁 | `cmake/compile_definitions/windows.cmake:80`、`src/platform/windows/input.cpp:262`、`docs/getting_started.md:614` | 整块砍掉，连 `controller` 能力位都不留；工控现场无手柄，保留只增加驱动版本管理与 license 成本 |
| I11 | 抓屏前必须 `syncThreadDesktop()`（`OpenInputDesktop(DF_ALLOWOTHERACCOUNTHOOK)` + `SetThreadDesktop`）；枚举模式遇 `E_ACCESSDENIED` 直接放弃（注释：重试无用），非枚举模式失败才 sleep 200 ms 重试 | `src/platform/windows/misc.cpp:248`、`src/platform/windows/display_base.cpp:433-436` | 每次抓屏前同步桌面；`E_ACCESSDENIED` 当「当前桌面不可抓」的状态上报「锁屏/安全桌面中」，不当致命错误 |
| I12 | `syncThreadDesktop()` 函数末尾 `CloseDesktop(hDesk); return hDesk;` —— 返回的是已关闭句柄；所有调用点都忽略返回值，bug 一直没暴露 | `src/platform/windows/misc.cpp:263-265` | 不抄签名：返回 `std::optional<desktop_info_t>`（含桌面名），句柄 RAII |
| I13 | 服务拉起用户进程：`CheckTokenMembership(WinLocalSystemSid)` 判身份 → `WTSQueryUserToken` → UAC Limited 换 `TokenLinkedToken` → `CreateProcessAsUserW`，标志含 `CREATE_BREAKAWAY_FROM_JOB`；**取不到用户令牌就直接失败**，绝不降级用 SYSTEM 启动 | `src/platform/windows/misc.cpp:1038`、`:1063` | 与「服务只拉会话代理」同构；必带 BREAKAWAY_FROM_JOB（否则服务重启连带杀代理）；取不到令牌要有错误码回控制端 |
| I14 | 安全桌面/锁屏/切换用户在源码里没有任何特殊处理：没有 `SendSAS`、没有 `WTSEnumerateSessions`、没有桌面切换事件订阅；无活动控制台会话时明确拒绝在用户配置下启动命令 | `src/platform/windows/misc.cpp:331` | 写进产品契约：不承诺安全桌面输入；UAC 弹窗只能「看得见、点不了」，UI 如实显示状态 |
| I15 | 显示模式默认完全不切（`configuration_option = disabled`）；即使开启，自动/手动分辨率还要求客户端 `enable_sops`，否则只 warning 不改；刷新率取 `session.fps` | `src/config.cpp:786`、`src/display_device.cpp:436-475` | 默认不改；要改必须三重显式：控制端请求 + 服务端能力位 + 回滚计划 |
| I16 | 回滚绑「应用关闭」而非断线：最后一个会话结束时 `revert = config_revert_on_disconnect`（默认 false），只有没有应用在跑才强制回滚；否则等 `proc_t::terminate()`。崩溃恢复靠 `display_device.state` 在 `main()` 极早期先 revert | `src/stream.cpp:2312`、`src/main.cpp:186`、`docs/configuration.md:1398` | 反过来：回滚严格绑会话结束；状态落盘，服务启动即恢复；回滚失败上报并持续重试不退避 |
| I17 | 7 个端口、5 个方向的固定偏移表：base 47989，HTTP 0/HTTPS -5/Web +1/RTSP 21/视频 9/控制 10/音频 11；合法 port 范围 1019..65514 | `src/config.cpp:1934`、`src/nvhttp.h:53`、`src/stream.h:19-21` | 不抄；单 UDP/QUIC 端口是结构性优势：200 台 = 1 条程序级防火墙规则 + 1 个端口 |
| I18 | 没有配置热重载：`saveConfig` 用提交的 JSON 逐项写、整份覆盖；唯一即时生效的是 apps.json 与用户凭据；其余改完要 `platf::restart()`，活动会话会断 | `src/confighttp.cpp:1650`、`:2103`、`:1322` | 200 台必须「下发 + 逐台 ack + 灰度」；凡要重启才生效的参数，UI 显式标注「需重启会话代理」 |
| I19 | Web 暴露面：`origin_web_ui_allowed` 默认 `lan`，来源分级；无用户名重定向 `/welcome`；Basic 用 `sha256(password+salt)`；改配置校验 CSRF。但 mDNS 在 `main()` **无条件**发布，upnp 默认 false | `src/confighttp.cpp:660`、`:1622-1660`、`src/main.cpp:472`、`src/config.cpp:1947` | 来源分级只作纵深防御；发现面默认关闭（我们本来就是静态 IP 清单）；每个写操作走能力位校验，等价于 CSRF |
| I20 | 日志：保留 5 份轮转、`auto_flush(true)`（注释点名服务模式重要）、`make_exception_suppressor()`（否则单次 I/O 错误杀死后台线程，之后所有日志静默消失） | `src/logging.h:44`、`src/logging.cpp:168-172` | 三条全抄；审计日志另存 append-only，不被运行日志轮转吃掉 |
| I21 | 串流开始改一批系统级状态：`DwmEnableMMCSS(true)`、`NtSetTimerResolution(0.5ms)`、`SetPriorityClass(HIGH)`、WLAN media streaming、无鼠标时开 Mouse Keys；停止时逐项撤销。被强杀时前三项随进程恢复，**Mouse Keys 会留在开启状态** | `src/platform/windows/misc.cpp:1217`、`:1236`、`:1262` | 抄 timer/priority/MMCSS；不抄 Mouse Keys；所有系统级改动 RAII 恢复 + 代理启动时做残留自检（常年不重启，这条比上游更重要） |
| I22 | 输入队列无上限（`push_back` 前无长度检查，每轮最多处理 32 包）；`retained_input_state().inputs` 按客户端 session_id 常驻，只有进程终止才清 | `src/input.cpp:2332`、`:2290`、`:2513` | 队列设上限（256 包/1 MB）超限丢最旧并计数上报；身份表加 TTL + 上限（64 条/30 天），会话结束释放句柄与虚拟设备 |
| I23 | 应用/脚本语义：Job Object 管进程树；默认 auto-detach、wait-all、exit-timeout 5 s；优雅退出 = 枚举组内顶层窗口 post `WM_CLOSE`，超时才 terminate；启动注入 `SUNSHINE_CLIENT_*` 环境变量；`elevated` 走用户提权令牌，无 UAC 弹窗 | `src/platform/windows/misc.cpp:1438`、`src/process.cpp:832`、`docs/app_examples.md:352` | M11 直接复用：Job Object + WM_CLOSE 先礼后兵 + 5 s 强杀 + `OPSDESK_SESSION_*` 环境变量 + 登录用户提权令牌执行 |
| I24 | LAN 媒体默认不加密；配对是 4 位 PIN + 32 hex 盐单次 SHA-256 派生 AES-128（无 KDF 拉伸，10⁴ 次哈希空间）；只用于交换证书，之后靠客户端证书；证书要求「恰好一条 enabled 记录」 | `src/config.cpp:818`、`src/crypto.cpp:325-338`、`src/nvhttp.cpp:363` | 不抄「LAN 内信任」：媒体已走 QUIC TLS，删掉「是否加密媒体」的配置项；配对码若做，6 位 + 5 min TTL + 一次性 + KDF 拉伸；证书轮换自己补（重叠期双证书滚动） |

**本域最高价值 5 条**：I16 回滚绑会话、I01+I02 虚拟桌面与三段映射、I11 同步桌面 + `E_ACCESSDENIED` 是状态、I07 三层释放 + 服务侧 watchdog、I05+I10 砍掉 HID 与手柄。

---

## 六、与 Sunshine 相反的决定

| 上游做法 | 出处 | opsDeskV2 的决定 | 理由 |
|---|---|---|---|
| 静止桌面按 `framerate/2` 重复编码 | `src/video.cpp:2741-2792` | 1–2 fps 保活帧 | 0.5–0.8 MB/s 上 30 fps 重复帧是纯成本；低频保活足够区分「静止」与「卡死」 |
| 运行中编码失败即结束会话 | `src/stream.cpp:2213` | 会话内重建软编并续流 | M10 判据明确要求「无 GPU 自动回落软编不掉帧」 |
| 无限 GOP，恢复全靠客户端 | `src/video.cpp:2350` | 按需 IDR/RFI + 无 RFI 后端 10 s 兜底 | 我们的控制端不保证有 Moonlight 级别的重排/恢复逻辑 |
| 发送队列溢出 `clear()` 整队 | `src/thread_safe.h:433` | 丢到最近 IDR 起点 | `clear()` 会留下残帧，控制端花屏到下一个 IDR |
| 光标合成进视频 | `src/platform/windows/display_vram.cpp:1495-1506` | 光标独立通道，控制端叠加 | 控制端是自家 gpui 程序；鼠标移动 0 视频字节 |
| 回滚显示参数绑「应用关闭」 | `src/stream.cpp:2312` | 绑「会话结束」 | 工控 HMI 常驻不退出，一次会话就能把产线分辨率永久改掉 |
| 客户端「Optimize game settings」决定改分辨率 | `src/display_device.cpp:420-461` | 被控端显式开关 + 控制端显式请求 | 隐式依赖现场无法排查 |
| 7 端口、mDNS 无条件广播、LAN 明文 | `src/nvhttp.h:53`、`src/main.cpp:472`、`src/config.cpp:818` | 单 QUIC 端口、发现默认关、媒体走 TLS | 200 台部署与证书身份模型 |
| 10 s 看门狗 `debug_trap()` 自杀 | `src/stream.cpp:2294-2303` | 按会话强制回收 + 上报 | 一个卡死会话不能带走全进程 |
| 4 位 PIN + 单次 SHA-256 派生 | `src/crypto.cpp:325-338` | 6 位 + TTL + 一次性 + KDF 拉伸 | 10⁴ 次哈希不构成防爆破 |

---

## 七、M10 落地清单

按依赖排序。观察指标与 [roadmap](../roadmap.md) 的 M10 目标一致，未写到的以本节为准。

| 序 | 动作 | 依据 | 观察指标 |
|---|---|---|---|
| 1 | 采集循环改成「幂等释放 → 200 ms 阻塞 → 超时 10 ms 睡眠 → 0 ms 试探」 | C01/C02/C14 | 静止 10 min 无「有线程无帧」；采集线程 CPU 占用可测 |
| 2 | 采集异常归一化 `Reinit` + 引用栅栏 + 重建期客户端「冻结」提示 | C18/E21 | 切分辨率/拔插显示器后 3 s 内恢复出帧，客户端不黑屏 |
| 3 | 采集层实现「完全没变不出帧」（`AccumulatedFrames==0 && LastMouseUpdateTime==0`） | C04 | 静止桌面 **<10 KB/s**（先不引入 tile 比对） |
| 4 | 光标独立通道：服务端抓屏关光标，shape/pos/visible 走控制平面 | C10–C12 | 鼠标移动时视频字节为 0；无重影 |
| 5 | 会话内软编回落状态机：失败 → 清 in-flight → 重建 → IDR | E06/E21 | 硬编初始化失败或运行中失败，会话不断、<1 s 内恢复 |
| 6 | 编码自检：真编一帧 + 首包 IDR + 自解码校验；缓存键含 LUID/驱动/会话类型 | E02/E03/E04 | 无活动桌面时不探测，直接报「环境不可用」 |
| 7 | 分两段计时 `convert`/`encode`，HUD 分别显示 | E16/E20/E22 | `convert+encode <5 ms` 才算达标，HUD 标口径 |
| 8 | NVENC 参数：p1 + ULL、B 帧 0、zero reorder、VBV 1.5–2 帧、`two_pass=disabled` 起步 | E07–E12 | 先测 <5 ms，再逐个开 AQ/two-pass 重量 |
| 9 | 按需 IDR + 参考帧失效（RFI）+ 无 RFI 后端 10 s 兜底 | E14/E15/N10 | 丢包恢复不重建编码器；IDR 请求有应答校验 |
| 10 | 发送端拥塞策略：丢到最近 IDR 起点，不清整队；token bucket 按 ABR 铺包 | N12/N13/N17 | 慢链路下控制端无残帧/花屏；控制平面心跳不断 |
| 11 | ABR 预算拆分 + 控制平面固定预留 + 编码器 `rc_max_rate` 热改 | N07/N11/N16 | 视频占满时输入/心跳延迟不劣化；码率可在线下调 |
| 12 | 脏区（第二优先级）：tile 比对或 `GetFrameDirtyRects`，先只支持单矩形全屏 | C04/E25 | 小区域高频变化（滚动/闪烁）带宽显著下降；`MediaHeader.rects` 已具备 |
| 13 | 显示参数改动默认关；开启时落盘 + 会话结束回滚 + 启动先 revert | C15–C17/I15/I16 | 强杀/断电后下次启动恢复原分辨率；回滚失败持续重试 |
| 14 | 安全桌面状态机 + UI 三态（可交互/仅可视/不可视） | C19/I11/I14 | 锁屏时停止 reinit 风暴，控制端看到明确文案 |
| 15 | 会话级保活显示器（有会话才 `ES_DISPLAY_REQUIRED`） | C21 | 会话结束立即释放，不改变工控机原有息屏策略 |

---

## 八、需真机验证（合并 27 条，按场景）

| # | 场景 | 要测什么 | 影响 |
|---|---|---|---|
| V1 | 锁屏/UAC/无人登录/切换用户 | `AcquireNextFrame` 返回序列、`OpenInputDesktop` 拿到的桌面名、是否黑帧 | 决定锁屏状态机的判定阈值与 UI 文案 |
| V2 | 静止桌面 10 min | 采集线程 CPU、编码线程长尾延迟、去掉 10 ms sleep 的对照 | 确认 C02 在 Intel 核显工控机上是否同样必要 |
| V3 | 回读路径 1080p60 | CPU 占用与帧率上限（两次全屏搬运） | 决定软编路径能否维持 1080p30，M10-C 优先级 |
| V4 | 双显卡/混合显卡 | adapter LUID 与 output 所属 GPU 是否一致；不一致时 DDA 是否失败 | 决定是否需要「按 LUID 选 adapter」（C22 的替代方案） |
| V5 | 复制屏/虚拟显示器/显示器断电（DPMS off） | 能否同时 duplicate、断电屏上是超时还是 access lost | 决定是否必须写明「接显示器或 HDMI dummy plug」 |
| V6 | WGC 兜底（Win10 LTSC 2019/2021） | 黄框、`MinUpdateInterval` 可用性、最低支持版本 | 决定 WGC 能否作为 DDA 失败兜底 |
| V7 | p1+ULL 在目标 GPU 的耗时 | convert 与 encode 分段；低端核显全屏 draw 占比 | 校准 <5 ms 判据 |
| V8 | 4–6 Mbps + 单帧 VBV | IDR/场景切换的糊度；`vbv_percentage_increase` 50 vs 100 | 定默认 VBV 余量 |
| V9 | 静止桌面重复帧码率 | NVENC/QSV 各测 1/10/30 fps 三档的实际 KB/s | 定保活频率与 M10-B 判据 |
| V10 | 30 天长跑 | 输入队列峰值、句柄数、虚拟设备数、RSS 日采样 | 定队列上限与 TTL，阈值触发代理重启 |
| V11 | 200 台并发/慢链路 | 队列相互影响、看门狗、控制平面延迟 | 验证 per-connection 状态与 ABR 预留 |
| V12 | `0x8000FFFF`（M8 遗留） | Session 0/无活动桌面/缺 DXGI device manager/MFT 本身，四者定位 | 决定硬件 MFT 是否仍值得走 |
| V13 | 崩溃/断电后显示参数恢复 | `taskkill /F`、蓝屏、断电三态；设备拔掉的 pending | 校准我们自己的落盘恢复 |
| V14 | 客户端丢包后请求 IDR 的节奏 | 花屏时长与恢复时间 | 决定 10 s 兜底 IDR 是否够 |

---

## 九、明确不适用

| 做法 | 出处 | 为什么不抄 |
|---|---|---|
| MinHook 伪造 `D3DKMT_GPU_PREFERENCE_STATE` 修 DDA | `src/platform/windows/display_base.cpp:449-484` | 注入 `win32u.dll` 未文档化 thunk，杀软必拦、200 台无法维护；改按 LUID 选 adapter |
| HDR / scRGB FP16 / Rec.2020 / P010 全链 | `src/platform/windows/display_vram.cpp:2025-2047`、`src/platform/windows/display_base.cpp:773-839` | 工控 100% SDR；回读格式集无 FP16；引入 FP16 牵出整套 shader |
| CUDA interop / 10-bit 4:4:4 | `src/nvenc/nvenc_d3d11_on_cuda.cpp:101-215` | 每帧多一次 `cuMemcpy2D`，SDR 8-bit 桌面纯负担 |
| intra refresh（period=300） | `src/nvenc/nvenc_base.cpp:329-341` | 5 s 刷新周期对运维台无意义，只带来码率抖动 |
| 20% 块级 FEC + 音频 1:1 冗余 | `src/stream.cpp:873`、`:1943` | 4–6.4 Mbps 没有余量；等块齐的恢复延迟劣于 QUIC 重传 |
| 800 Mbps 固定节拍常数 / 客户端定包长 / 无 PMTU | `src/stream.cpp:1739`、`src/rtsp.cpp:1135` | 与现场差两个数量级；两端自家代码应由服务端按 `conn.path.mtu()` 决定 |
| 进程级全局包队列 / 128 客户端 ENet 上限 / 按 IP 绑旧会话 | `src/globals.h:47`、`src/network.cpp:236`、`src/stream.cpp:700` | 我们是 1:1 直连、八平面；会话标识必须是密钥派生 token |
| 10 s 看门狗 `debug_trap()` 崩溃 | `src/stream.cpp:2294-2303` | 按会话隔离故障，不做进程级自杀 |
| 32 位 RTP 时间戳/包索引/IV 计数 | `src/stream.cpp:1822`、`:1981`、`:586` | 工控连续开机 30 天，统一 u64 |
| Virtual HID Broker / ViGEm / 手柄全套 | `docs/getting_started.md:592-614`、`cmake/compile_definitions/windows.cmake:80` | 付费 license + 驱动版本 + 装后重启 + 设备残留，收益为零 |
| 7 端口 + 5 方向 / 无条件 mDNS / Web 账号-Basic-CSRF | `src/nvhttp.h:53`、`src/main.cpp:472`、`src/confighttp.cpp:660` | 单 QUIC 端口、静态 IP 清单、公钥身份 |
| 4 位 PIN + 单次 SHA-256 | `src/crypto.cpp:325-338` | 10⁴ 次哈希不构成防爆破 |
| Mouse Keys / F1–F13 热键拦截表 / 改分辨率依赖客户端标志 | `src/platform/windows/misc.cpp:1262`、`src/input.cpp:462-467`、`src/display_device.cpp:420-461` | 改系统设置易残留；运维台不该吃功能键；隐式依赖无法排查 |
| 「安全桌面输入」的任何承诺（含 SendSAS） | `src/input.cpp:462-467`（只认 F1–F13/N）；全树 grep `SendSAS` 0 命中 | 契约明确不承诺，UI 如实显示桌面状态 |
| 多会话 sync 采集 / split-frame / weighted prediction / filler data | `src/video.cpp:2984-3165`、`src/nvenc/nvenc_config.h:30-66` | 一对一场景不需要；默认全关是合理值，不暴露给现场 |
| 队列 30 深 / 图像池 12 张 | `src/video.cpp:1821`、`:4056` | 把延迟藏在队列里；我们用 3–5 / 4–6 |

---

## 十、取证方法与边界

- 四路只读子代理并行：采集与显示、编码与编码循环、传输/QoS/音频、输入/会话/运维；每条要求「现象 → 源码真相 → `文件:行` 证据 → 对 opsDeskV2 采纳」，并区分已确认与需真机。
- 本人复核过的条目（行号在快照上逐行确认）：C01/C02/C03/C04/C05/C07/C09/C14/C18/C21、E08/E12/E13、N01/N07/N12、I03/I24，以及 `docs/getting_started.md` 的 Virtual HID 段落与 CMake 的 libvirtualhid/ViGEm 引用。
- 未覆盖：`moonlight-common-c` 未 vendored，凡依赖其常量字面值的结论（32 字节头、每包 2.2% 开销、FEC 分片常量）只见于本树的公式与 `static_assert`；客户端侧解码/重排/HUD 全在树外。
- 本快照是开发分支（project VERSION 0.0.0，含未发布的 Virtual HID 分支），行号会随上游变动；引用时以条目编号（C/E/N/I）为准，行号只作当时定位。

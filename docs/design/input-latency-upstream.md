# 输入与响应：三家上游的实现，以及对我们的结论

对象：`_upstream/rustdesk`（HEAD 23e5bb4）、`_upstream/airhand`、`_upstream/crossdesk-mcp`，只读考古。
问题：opsDesk 的会话"点了没反应、打字不跟手"。下面按"它们怎么解决同类问题"组织，每条给证据位置，最后落到我们自己要改的地方。

## 1. 输入事件从哪里来：所有人都不用低层钩子采集鼠标

| 上游 | 鼠标 | 键盘 | 证据 |
|---|---|---|---|
| RustDesk | Flutter 指针事件 | Flutter 按键事件（`WH_KEYBOARD_LL` 只用来抢系统热键） | `flutter/lib/models/input_model.dart:1899`、`:2233`；`src/platform/windows.cc:803` |
| airHand | 前端 DOM 事件（canvas 上） | 同左，`keydown/keyup` + `blur` 时 `releaseAll` | `client/src/lib/input.ts:474-486` |
| crossDesk | Slint 窗口事件 | `WH_KEYBOARD_LL`，钩子线程只入队 | `stream_window.slint:822`、`keyboard/keyboard_capturer.cpp:169`；`session_device_manager.cpp:589-592` |

**对我们的意思**：我们原来用 `WH_MOUSE_LL` 采鼠标是少数派做法，而它拿的是屏幕坐标，必须再减一次"窗口在屏幕上的原点"，窗口一动就整体偏移——这正是我们"点了没反应"的根源。已改成 gpui 窗口事件（`f60b4d8`），方向与三家一致。

## 2. 坐标：基准是"画面内容矩形"，不是窗口

- airHand：canvas 元素尺寸**就是**缩放后的画面尺寸，黑边在元素外，于是 `(clientX-rect.left)/rect.width` 天然不含 letterbox（`client/src/lib/input.ts:415-423`）；远端 `px = d.x + x*(d.width-1)`（`host/input/windows.rs:99-114`）。
- crossDesk：专门的 `MapVideoPoint` 做等比 fit + 居中偏移，落在黑边里直接 `nullopt` 不发送（`gui/rendering/video_geometry.h:24-46`），输出 0..1。
- RustDesk：Dart 侧算出**虚拟桌面物理像素绝对坐标**（含显示器原点），Rust 侧零换算（`input_model.dart:2252-2377`），贴边用 5 px 容差（`tryGetNearestRange(…,5)`），Windows 上 `maxX = rect.right`。

**对我们的意思**：我们的 `(px-ox)/bw` 方向正确，但只有一层；若将来要多屏拼接或贴边吸附，就该像 RustDesk 那样在客户端直接产出"远端绝对坐标"。另外三个上游都在黑边处**丢弃**，我们目前是夹到边缘——对"感觉不跟手"来说，丢弃更符合直觉（点空白 = 不点）。

## 3. 节流：只有 move 吃节流，点击与按键立刻发

- airHand：`MOVE_INTERVAL_MS = 8`；`enqueue(events, urgent)` 里 `wait = urgent ? 0 : …`，键盘与点击一律 `urgent`（`input.ts:63`、`:267-290`、`:558`）；队列 ≥64 强制 flush。
- crossDesk：客户端**不节流**，move 逐事件发；靠接收端 `IsMove → coalesced` 只留最后一个（`remote_input_dispatcher.cpp:47-50`），上限 `kMaxPendingPerController = 128`。
- RustDesk：绝对 move 不合并；只有相对模式 16 ms 攒批（`relative_mouse_model.dart:167-171`）。

**对我们的意思**：如果我们的客户端对所有事件一视同仁地排队/合并，点击就会被 move 拖住。应按 airHand 的三段式：move 8 ms 前沿节流 + 末位覆盖；点击/滚轮/键盘 `urgent` 直发。

## 4. 输入与视频必须分家（这是"响应差"的结构性原因）

- airHand：每条 lane 一条 `open_uni()`，**Control 优先级 10、Video 1**（`airhand-proto/src/stream.rs:61-68`、`link/src/lanes.rs:146-166`），并明说"画面堵住不影响控制消息（拥塞窗口仍共用）"（`link/src/transport.rs:5-8`）。
- crossDesk：move 走**不可靠** label，点击/滚轮走可靠 mouse label，键盘走 keyboard label（`gui_runtime.cpp:133-139`）。
- RustDesk：输入与视频两条 channel、输入交给独立 OS 线程（`server/connection.rs:555-557`、`:713`）。

**对我们的意思**：我们的 `flush_queues` 顺序是 Control→Input→Cursor→Video（`crates/opsdesk-net/src/plane_io.rs:240-252`），**队列层面有优先级**；但真正写字节的 `write_outbound` 是阻塞的 `write_all`（`:497-498`），而写发生在**同一个读循环**里。于是只要一帧视频在写、或者 QUIC 发送窗口被对端读得慢卡住，`Ping`/`Pong` 与输入就一起等——我们观测到的 `RTT 1354 ms`、`15210 ms` 就是这么来的，不是网络真有 15 秒。

## 5. 背压与丢帧：丢视频、永不丢边沿事件

- airHand：只编码最新帧，旧帧丢弃，网络慢时编码器**等待**而非堆缓冲（`host/pipeline.rs:3-6`、`:321-333`），`MAX_WINDOW=32`、`MAX_INFLIGHT_BYTES=4MiB`（`flow.rs:65-67`）；输入过期 2 s 换 `ReleaseAll`（`link/src/host/streams.rs:656-676`、`session.rs:734`）。
- crossDesk：溢出时**释放整控 + 拉黑 + 到点重试**，不静默丢（`remote_input_dispatcher.cpp:55-58`、`:174-182`）。
- RustDesk：发一帧后等所有订阅者"帧已取走"再发下一帧（`server/video_service.rs:1009-1028`），输入 channel 无界永不阻塞。

**对我们的意思**：`crates/opsdesk-net/src/backpressure.rs:11` 的 `INPUT_QUEUE_CAPACITY = 4096` 且 input 队列是 DropOldest——拥塞时会丢掉 `key_up`/`mouse_up`，表现就是粘键、拖拽失控。这条必须改：边沿事件不可丢，只有 move 允许"只留最新"。

## 6. RTT：上游都在服务端测、客户端只回显

- RustDesk：服务端 1 Hz 探测自计时，随下一拍捎带回来（`server/connection.rs:504`、`:1193-1202`、`:3136-3150`），客户端只原样回发（`client.rs:4255`）；这个值直接驱动降帧（`video_qos.rs:463-481`）。
- airHand：应用层 Pong 算 RTT，0.7/0.3 EMA（`controller/session.rs:593-606`）。
- crossDesk：传输层 RTT + 端到端"捕获→上屏"延迟两套指标（`connection_latency.h:25-31`、`video_latency.h:309-424`）。

**对我们的意思**：我们客户端 2 s 发一次 Ping，Pong 排在视频后面，于是 HUD 显示的是"排队深度"而不是 RTT。要么把 Ping 也走一条不被视频堵的路，要么照 RustDesk 在服务端测。

## 7. 安全桌面

- RustDesk：每次注入动作**前一行**才 `try_change_desktop()`，已切就不切（`platform/windows.cc:293-304`、`windows.rs:1034`）；抓屏侧检测到桌面变了就 `bail!` 让服务循环重启（`video_service.rs:796-804`）。
- airHand：注入循环里 `desktop::follow()`，失败只 debug 日志（`host/input/windows.rs:210-219`、`desktop.rs:44-71`）。
- crossDesk：`ERROR_BUSY` 视为"可换 worker 线程重试"，`ACCESS_DENIED` 视为"必须走 helper"，两者分开处理（`windows_input_injector.cpp:22-42`、`interactive_desktop.h:94-146`）。

**对我们的意思**：我们已经做到"注入前切桌面 + 失败分类"（`crates/opsdesk-host/src/win/desktop.rs`、`input.rs`），但**锁屏/UAC 下注入失败只记 marker**，可以照 crossDesk 把 `ERROR_BUSY` 与 `ACCESS_DENIED` 分开，前者重试、后者上报。

## 8. 我们最该先做的四件事（按收益排序）

1. **把视频写出读循环**：给 `PlaneIo` 一个专用写线程（或把视频写改成非阻塞 + 允许丢帧），让 `Ping`/输入永远不被一帧视频挡住。判据：`RTT` 在满帧推流时仍 < 100 ms；按住方向键时画面不掉帧率。
2. **输入队列按事件类型分家**：move 走"容量 1、只留最新"；点击/滚轮/键盘走 Backpressure（永不丢）。判据：连续快速点击 100 次，服务端 `inject.step` 的 `applied` 等于客户端发送数；不出现粘键。
3. **客户端 urgent 通道**：点击/按键 `wait = 0` 立即发，只有 move 吃 8 ms 节流。判据：点按钮到被控端响应 < 1 帧时间（本机回环）。
4. **输入过期即丢并补 `ReleaseAll`**（照 airHand），同时把 RTT 改成服务端 1 Hz 自测。判据：断网 2 s 再恢复，无粘键，HUD RTT 不再报"秒级"。

前两条直接决定"跟手"，第三条决定"点了有反应"，第四条决定"卡过之后能不能自愈"。

## 我们不该做什么（实证否定）

**不要在传输层按平面插队。** 试过给控制与输入开一条 `urgent` 通道，读侧三个入口（`recv_timeout` / `MessageIo::recv` / `recv_channel`）先问它。`quic_clipboard` 立刻挂死：`clipboard_travels_from_host_to_client` 跑过 60 秒不结束。

原因是会话状态机依赖**跨平面的到达顺序**：`ClipOffer` 走控制平面、`ClipData` 走剪贴板平面，状态机看到 offer 才认后面的 data。控制被提到前面之后，`ClipData` 先到，判越界，整条链路停住。回滚后同一测试 0.29 s 通过，`opsdesk-net --lib` 30 passed、`quic_input` 0.84 s、`quic_keyframe` 2.99 s。

`aerlyn-wire` 的八个 QUIC 流是带宽与流控的分家，不是语义的分家——一条会话仍然是一个有序事件流。上游那套"控制优先"全部做在**发送侧**（airHand 每 lane 一个独立写任务、RustDesk 输入独立 OS 线程），我们照做的部分是 `07d670c`（视频独立写线程）；接收侧插队不在可做之列。

## RTT 595 ms 的拆解与下一步

| 假设 | 怎么验 | 结果 |
|---|---|---|
| 视频写满流控窗口，控制面排队 | 视频独立写线程（`07d670c`） | 595 ms 没变；本机吞吐也没变（probe 36.5 → 36.6 fps），说明瓶颈本不在吞吐 |
| 握手与首帧协商占了大头 | `--probe-seconds 1` × 3 + `/usr/bin/time` | 1.03 / 1.03 / 1.11 s，多出 30–110 ms，占不到 595 的零头 |
| 读侧按平面插队 | 见上 | **否**，破坏跨平面顺序 |
| 被控端一拍里先抓屏再服务控制 | 待做 | `on_tick` 一次抓屏 55–197 ms（登录界面 GDI），Ping 落在这一拍里就得等这一拍 |
| 客户端把 Pong 当普通事件排队 | 待做 | `recv_timeout(16ms)` 一次只取一条，帧多时 Pong 等几轮 |

下一步只做后两条：被控端**在同一拍内先服务控制面再抓屏**（顺序调整，不跨平面），客户端**取到 Pong 立刻回填 RTT**（处理顺序，不换通道）。两条都不动协议。

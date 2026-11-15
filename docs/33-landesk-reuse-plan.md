> 📌 **本文是过程记录，权威入口是 [34-final-handoff.md](34-final-handoff.md)。**
> 结论已并入 34；本文保留推理过程与当时的证据。

# LDesk 调研汇总与 opsdesk 改造计划

> 来历：2026-11-15 用户要求「组织点 subagent 去调研 LDesk」。
> 4 份原始报告在 `docs/research/`（全部只读 LDesk，结论逐条带 `文件:行` 证据）：
> [`landesk-input.md`](research/landesk-input.md)（771 行）、
> [`landesk-video.md`](research/landesk-video.md)（610 行）、
> [`landesk-proto.md`](research/landesk-proto.md)（254 行）、
> [`landesk-ui.md`](research/landesk-ui.md)（587 行）。
> 本文只做**取舍**：抄什么、别抄什么、先做哪个。

## 零、最重要的一句话

**LDesk 不是"处处成熟"，它是"画面链路成熟、输入链路是断的、权限链路是空壳"。**
按域抄，不要整体对标。

| 域 | LDesk 状态 | 我们该怎么做 |
|---|---|---|
| 画面采集/编码/渲染 | **成熟**（DXGI + MF H.264 + RenderImage） | 大量借鉴，见 §2 |
| 输入链路 | **断的**：`set_remote_size()` 全仓无调用点 → 鼠标事件全丢 | 只借结构，不借结论，见 §1 |
| 权限/角色 | **空壳**：`SessionRole` 只被 log、`policy` 硬编码 true、无拒绝分支 | **反向抄我们自己的**，见 §3 |
| 协议/传输 | 成熟（QUIC 多流、信封+caps） | 抄设计不抄实现，见 §3 |
| 会话 UI | **比我们弱**：裸窗口、无主题、无 tooltip、无单例、无尺寸记忆 | **别回退**，见 §4 |

## 一、输入链路：只借结构，不借结论

### LDesk 的四个硬事实（`research/landesk-input.md`）

1. `set_remote_size()`（`LDesk/.../input_hook.rs:46`）**全仓无调用点** → `map_point()` 因 `remote_w<=0`
   恒返回 `None` → **鼠标事件全部静默丢弃**。键盘不走 map_point，所以"键盘能用鼠标不能"是它的现状。
2. 它选低层钩子的理由（"gpui 事件不触发"）**被它自己推翻**：
   `LDesk/docs/12-m3-progress.md:1355` 承认「gpui 鼠标其实是通的，之前点不动是**坐标算错**」。
3. 两套坐标口径并存：钩子走 `GetWindowRect`（含边框）整窗等比、不扣 HUD、不看 letterbox；
   真正带 letterbox 的 `to_remote()`（`session_window.rs:71-96`）**是死代码**。
4. 不支持：SAS（`SendSAS` 0 命中）、中文/IME（不填 unicode）、滚轮/中键（未采集）、
   `WM_SYSKEYDOWN`（未处理 → Alt 组合异常）、多显示器（`display_info` 硬编码 1920×1080）。

### 我们照搬后继承的问题（必须修）

| # | 问题 | 后果 |
|---|---|---|
| I1 | `OPSDESK_HOOK_FORCE=1` 只跳过 pid 判定，**仍用 `GetForegroundWindow()` 的矩形** | 自动化时前台是别的程序 → 坐标是用别人窗口算的，**第 51 轮那条 `x=2438 y=1089` 是假绿** |
| I2 | 钩子侧整窗等比 vs `map_to_remote` 带 letterbox | 同一次点击走两条路径会落到不同远端像素 |
| I3 | 注入侧用 `SM_CXSCREEN` 且无 `MOUSEEVENTF_VIRTUALDESK` | 多显示器必然偏（LDesk 用 `SM_CXVIRTUALSCREEN` + `VIRTUALDESK`） |

### 修法（下一轮直接做）

1. 会话窗口打开后，把**自己窗口的屏幕矩形**写进 hook 的 `State`（`AtomicI32`×4），
   回调只用它；`OPSDESK_HOOK_FORCE` 的语义改成"不做前台判定"，**基准永远是我们自己的窗口**。
2. **只保留一套坐标口径**：屏幕点减窗口原点 → 交给 `map_to_remote`（rect + letterbox + HUD）。
3. `infra/input.rs` 补 `MOUSEEVENTF_VIRTUALDESK` + `SM_CXVIRTUALSCREEN/CYVIRTUALSCREEN`。
4. 可借 LDesk 的注入诊断：`sent==0` → `legacy_inject` 兜底 → 仍失败打全维诊断
   （desktop/winsta/IL/前台窗口/光标前后，`inject/win.rs:162-181`）；
   桌面切换访问掩码必须 `0x1|0x80|0x100`，否则 `ACCESS_DENIED(5)`。

## 二、画面链路：这是 LDesk 最值得抄的部分

`research/landesk-video.md` 的关键结论：

| 主题 | LDesk 做法 | 对 opsdesk |
|---|---|---|
| 通道语义 | `img(Arc<RenderImage>)`，**RenderImage 是 BGRA 语义，绝不能 swap**（实测把红桌面显示成蓝的） | ⚠️ 我们用 JPEG，解码出来是 **RGBA** → 换成 RenderImage 时**必须 swizzle 一次**，别照抄"永不 swizzle" |
| 帧调度 | 队列深度 2、**满了 `try_send` 直接丢**；UI 每 16ms `try_recv` **排空只留最新** | 抄。我们现在是"250ms 同步取一帧"，阻塞 UI |
| 静屏 | 500ms 用缓存帧保活 | 抄 |
| 首帧 | **必须 IDR**，SPS/PPS 前置到每个关键帧，否则黑屏 2 秒 | 走 H.264 时必抄 |
| HUD 指标 | 采集后端/编解码器/帧率/码率/RTT **全部由被控端上报，走视频流**（"帧一定到得了客户端"） | 抄思路：我们的 HUD 现在是客户端本地算的，被控端信息到不了 |
| 多显示器 | **未实现**（`display_info` 硬编码 1920×1080） | **我们反而领先**（`region_for` + `--frame-probe`），别丢 |

P0（不换编码器就能拿）：
1. `img(path)` → `img(Arc<RenderImage>)`，去掉磁盘中转 ——
   顺带修掉"两帧同大小不刷新"（我们现在拿 `jpg.len()` 当文件名版本号）。
2. 250ms 同步取帧 → 16ms UI 轮询 + 只取最新。
3. HUD 补"采集后端/编解码器"，帧率改窗口计数、码率改 Mbps。

## 三、协议与权限：抄设计、不抄实现、权限反过来抄我们

`research/landesk-proto.md` 的关键结论：

- 序列化：protobuf(prost) + `u32 BE` 长度前缀 + **`oneof` 信封 + `caps` 位演进**。
  **不建议我们迁 protobuf**：JSON 抓包可读，在运维工具里是特性。但**信封+caps 的思路可以借**。
- 多流：一条 QUIC 多路复用；**文件传输每任务单独开流**（同流 + `biased` 会让控制流饿死，
  `transport/lib.rs:708-712` 是踩坑后改的）→ 我们至少该把文件从控制流拆出去。
- 身份：TLS1.3 双向 ed25519 自签 + 服务端 SPKI 白名单 + 客户端 TOFU pin + 禁用会话恢复
  （不禁用会 48/50 次走 PSK 跳过证书校验）。**但 `HelloAck.host_fingerprint` 写死 32 个零**，
  消息层指纹校验是空的；**没有应用层挑战应答**。
- ❗ 权限：`SessionRole` 只被 log（`:570`）、`HelloAck.policy` 硬编码 true（`:554-558`）、
  全链路无 role/caps 拒绝分支；`ldesk-host::Session::accepts_input` 有单测但**未接线**。
  → **这块反向抄 opsdesk**：`agent.rs:161-195` 逐请求强制 + 单测覆盖，是两边里唯一真正生效的。
- 续传：`.part` + `.meta`(size+sha) + 128 KiB 分片 + 按 offset 写 + 收完比 size/sha 才 rename。
  我们只做了 `.part`，**缺 `.meta`** → 同名不同文件会续出永久 sha 不符的坏文件（P0）。
- 心跳：Ping 1s + 10s 无 Pong 判死；我们**没有定时 Ping**（P0）。

## 四、会话 UI：我们比 LDesk 强，别回退

`research/landesk-ui.md` 的结论：LDesk 会话窗口是**裸窗口**——
`WindowOptions::default()`、无 TitleBar、颜色全硬编码、工具条用 `div + on_mouse_down` 手搓、
HUD 是一条拼好的字符串、多窗口=多进程且**单例/上限代码里未找到**、
主题跟随/尺寸记忆/实际大小三项**全部未找到**。

对照 opsdesk 已经更好的地方（**回归时不要退化**）：
- 工具条用官方 `Button` + `.tooltip()`
- 单例 + ≤4 会话窗口
- 主题三态跟随系统
- 坐标映射只有一套函数
- 设置窗口用官方 `Settings`

值得抄的三条：
1. 去掉 `TitleBar::new().bg(...)`（`.bg()` 会盖掉 TitleBar 自带渐变，`book_chrome.rs:14`）。
2. HUD 改**固定宽度列** + 每秒节流刷新（我们现在是拼字符串、每帧刷新）。
3. `#session-frame` 补 `overflow_hidden()`（现在没有，"实际大小"会溢出）。

关于用户的「按钮承载不了就用 action 触发 tooltip」：
0.9.1 里有 `Button::tooltip_with_action(text, &dyn Action, ctx)`（`button.rs:429-444`），
但 `ManagedTooltipExt` 是 `pub(crate)`，外部 crate 只能走"把内容包进 `Button`"。

## 五、按性价比排序的总计划

| 优先级 | 项 | 依据 | 工作量 |
|---|---|---|---|
| **P0-1** | 输入基准改为"自己窗口矩形" + 单一坐标口径 + `MOUSEEVENTF_VIRTUALDESK` | §1 的 I1/I2/I3 | 小 |
| **P0-2** | 画面改 `Arc<RenderImage>`（去掉磁盘中转，顺带修同尺寸不刷新） | §2 | 中 |
| **P0-3** | 续传补 `.meta`（同名不同文件不误续） | §3 | 小 |
| **P0-4** | 周期 Ping + 10s 判死 | §3 | 小 |
| **P1-1** | 文件传输从控制流拆出（不必上 QUIC） | §3 | 中 |
| **P1-2** | 16ms 只取最新帧 + 队列 2 满即丢 | §2 | 中 |
| **P1-3** | HUD 固定列 + 每秒节流 + 补"采集后端/编解码器" | §2/§4 | 小 |
| **P2** | H.264（含首帧 IDR/SPS-PPS 前置/静屏兑现关键帧三条一起） | §2 | 大 |
| **P2** | 消息信封 + caps 位（不迁 protobuf） | §3 | 中 |
| **不做** | 迁 protobuf、抄 LDesk 的"角色只做形状"、抄它的多显示器（它没有） | §0/§3 | — |

## 六、调研顺带抓到的我们自己的问题

- `wire.rs` 注释写"单帧上限 4 MiB"，常量实为 32 MiB → **已修**。
- 第 51 轮记录为"精度已通"的 `inject pointer x=2438 y=1089` 是**假绿**（见 §1 I1），
  已在 `31-handoff.md` 与本文标注。

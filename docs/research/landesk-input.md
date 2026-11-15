# LDesk 键鼠输入链路考古报告（只读）

- 目标仓库：`D:\dev_ai\LDesk`（Rust + gpui-kit 0.9.1 的远程桌面实现）
- 对照仓库：`D:\dev_ai\opsdesk`（本报告写作时 opsdesk 侧正在被并行修改，见 §四 快照时间）
- 方法：只读取，未编译、未修改 LDesk 任何文件；行号均按 `read` 工具（1-based）核对
- 快照时间：2026-11-15 12:53–12:56（+08:00）
  - LDesk 侧文件：`crates/ldesk-ui/src/input_hook.rs`(166 行)、`session_window.rs`(580 行)、
    `crates/ldesk-host/src/inject/win.rs`(445 行)、`crates/ldesk-transport/src/lib.rs`(1912 行)、
    `crates/ldesk-proto/src/lib.rs`(792 行)、`apps/ldesk-service/src/main.rs`(405 行)
  - opsdesk 侧文件：`crates/opsdesk-ui/src/infra/input_hook.rs`（mtime 12:52:49）、
    `crates/opsdesk-ui/src/window/session/mod.rs`（mtime 12:54:28，**写作期间仍在变**）

---

## 一、结论摘要

1. **采集方式 = 全局低层钩子，不是 gpui 事件**。`WH_MOUSE_LL` / `WH_KEYBOARD_LL` 装在一条专有消息循环线程上，
   `hMod = NULL`、线程 id 传 0（全局），回调里只做「读静态状态 → 换算坐标 → `send`」，然后**永远** `CallNextHookEx`。
   原因写在模块注释里：这套 gpui 窗口上连根元素的鼠标事件都不触发（`input_hook.rs:3-5`、`hotkey.rs:3-5`、`mouse_probe.rs:3-5`、`docs/12-m3-progress.md:293-297,304-306`）。
2. **客户端坐标换算很粗糙，而且是"文档说修好、代码没修"的状态**：实际代码用 `GetWindowRect`（含边框/标题栏）整窗等比，
   `rx=(x-left)/w*remote_w`，HUD 28px 只在注释里提到、**没有扣**，letterbox 明确不看（`input_hook.rs:7-8,70-78`）。
   真正正确的 letterbox+HUD 换算是 `session_window.rs:71-96` 的 `to_remote()`，**但它是死代码**（全仓无调用点）。
3. **LDesk 当前版本这条链路是断的（回归）**：`set_remote_size()`（`input_hook.rs:46`）**全仓没有调用点**，
   于是 `remote_w/remote_h` 恒为 0，`map_point()` 第 57 行直接返回 `None` → 指针事件一个都不会发出去。
   只有键盘不受影响（键盘分支不做坐标换算）。照搬时必须补回这条调用。
4. **键盘只传 vkCode，scancode/unicode/modifiers 全为 0**（`input_hook.rs:119`、`session_window.rs:272`、`transport/lib.rs:1770`）；
   `WM_SYSKEYDOWN/UP` 没处理（`input_hook.rs:118` 只比 `WM_KEYDOWN`）→ Alt 组合键会变成"两次抬起"；
   滚轮/中键/侧键**完全没有采集**（`HookEvent` 三个变体、`mouse_proc` 四类消息）。中文/IME 路线在客户端就没起点。
5. **被控端注入用 `SendInput`（不是 `SendSAS`，全仓 0 命中），绝对坐标归一化用 `SM_CXVIRTUALSCREEN` + `MOUSEEVENTF_VIRTUALDESK`**，
   队列是**有界 `sync_channel(64)` + `try_send` 满即丢**；`SendInput` 返回 0 时先 `legacy_inject`（`mouse_event/keybd_event`）兜底，
   再不行才报错；桌面切换是"先直连、失败才 `OpenInputDesktop + SetThreadDesktop`"，访问掩码必须是 `READ|WRITE|SWITCH`（否则 `ACCESS_DENIED(5)`）。

---

## 二、源码证据表（问题 → 结论 → 文件:行）

### Q1 客户端怎么采集？为什么？踩过什么坑？

| # | 问题 | 结论 | 证据 |
|---|---|---|---|
| 1.1 | 采集手段 | `WH_MOUSE_LL` + `WH_KEYBOARD_LL` 低层钩子，装在独立线程，`hMod=None`、`dwThreadId=0`（全局） | `crates/ldesk-ui/src/input_hook.rs:134-135` |
| 1.2 | 为什么不用 gpui | 实测「这套窗口上连根元素的鼠标事件都不触发」；父 div、img、根元素都试过，一条日志都没有 | `input_hook.rs:3-5`；`docs/12-m3-progress.md:293-297,304-306` |
| 1.3 | 为什么不用 gpui（第二处独立佐证） | 本地按钮入口也放弃 gpui 点击，改 `RegisterHotKey`：「这套 gpui 窗口上鼠标事件根本不触发」 | `crates/ldesk-ui/src/hotkey.rs:1-6` |
| 1.4 | 有争议的后续发现 | 后来 M5 的通讯录界面证明「gpui 鼠标事件其实是通的，之前点不动是坐标算错」——说明钩子方案定案得早，理由并非定论 | `docs/12-m3-progress.md:1355`（原文） |
| 1.5 | 钩子必须绑消息循环 | 「低层钩子必须由有消息循环的线程持有」，于是 `GetMessageW/TranslateMessage/DispatchMessageW` 循环 | `input_hook.rs:126,148-153` |
| 1.6 | 装完才 unhook | 循环退出后才 `UnhookWindowsHookEx`（进程生命周期内常驻，句柄存在线程局部变量里） | `input_hook.rs:154-159` |
| 1.7 | 该模块被 feature 门控 | `cargo build` 默认**不编译**它，需要 `--features ui` → 输入链路不在常规 CI 覆盖里 | `crates/ldesk-ui/src/lib.rs:3-4,22-25` |
| 1.8 | 遗留物 | 模块末尾 `_type_anchors` 仅为压 unused 警告；线程末尾还有一句无意义的 `GetAsyncKeyState(VK_LBUTTON)` | `input_hook.rs:160,165-166` |
| 1.9 | 无关但同类踩坑（帧渲染） | 每帧新建 `RenderImage`，不缓存 `ImageSource` 句柄（否则 atlas 泄漏 1.5GB/s） | `session_window.rs:9-11` |

### Q2 坐标怎么换算？GetWindowRect 还是 GetClientRect？HUD/letterbox/多屏/DPI？

| # | 问题 | 结论 | 证据 |
|---|---|---|---|
| 2.1 | 用的是哪个 API | **`GetWindowRect`**（不是 `GetClientRect`），拿的是含边框/标题栏的整窗矩形 | `input_hook.rs:70` |
| 2.2 | 宽高来源 | `w = rect.right-rect.left`，`h = rect.bottom-rect.top`，各 `.max(1)` 防 0 | `input_hook.rs:73-74` |
| 2.3 | 公式 | `rx = ((x-rect.left)/w * remote_w) as i32`；`ry = ((y-rect.top)/h * remote_h) as i32`；然后 `clamp(0, rw-1/rh-1)` | `input_hook.rs:76-78` |
| 2.4 | 远端尺寸来源 | `remote_w/remote_h` 两个 `AtomicI32`，`0` 表示"还不知道"，`0` 时直接返回 `None`（事件丢弃） | `input_hook.rs:33-36,46-51,56-59` |
| 2.5 | HUD 高度 | 注释写「顶部 HUD 约 28px，先按整窗等比（v1 精度够用）」——**只提没扣** | `input_hook.rs:75`；HUD 高度在渲染侧硬编码 `px(28.0)`：`session_window.rs:76` |
| 2.6 | letterbox | 明确不处理：「v1 不看 letterbox 留白」，且画面用 `ObjectFit::Contain`（必有留白） | `input_hook.rs:7-8`；`session_window.rs:224` |
| 2.7 | 正确的换算是死代码 | `to_remote()` 实现了 `Contain` 的等比+居中+HUD 扣除（`avail_h = h-28`，`off_y = 28+(avail_h-disp_h)/2`），**全仓无调用点** | `session_window.rs:70-96`（定义），无调用（grep `to_remote` 仅命中定义行 71） |
| 2.8 | 曾经的错误与修正记录 | 第八轮: x 一直顶到 `2559`（被 clamp），因为用 `GetWindowRect`；第九轮说改成「客户区 `GetClientRect` + `ClientToScreen`，扣 28px HUD，按 `Contain` 换算」，实测 1913,1201 vs 理论 1920,1211 | `docs/12-m3-progress.md:326-327`（错误）、`333-342`（修正与实测） |
| 2.9 | 代码与 2.8 的冲突 | 第九轮的修正在**当前代码里不存在**（仍是 `GetWindowRect`、仍不扣 HUD）。判定：以代码为准，文档描述的是当时的手工测算，提交时未落地 | `input_hook.rs:70,76-77` vs `docs/12-m3-progress.md:333-334` |
| 2.10 | 多屏 | 客户端无多屏概念：只取 `GetForegroundWindow()` 一个窗口；被控端多屏感只在注入侧（虚拟桌面） | `input_hook.rs:60-70`；`inject/win.rs:84-86,237-247` |
| 2.11 | 客户端 DPI | **未找到**任何客户端 DPI 处理（`windows` 侧只有被控端采集用 PMv2） | grep `Dpi/DPI`：仅 `crates/ldesk-host/src/capture/gdi.rs:17-20`、`pipeline.rs:133-136`；`ldesk-ui` 0 命中 |
| 2.12 | 键盘不用坐标 | 键盘分支自己再做一次前台判定，不走 `map_point` | `input_hook.rs:107-119` |

> **最关键的一条（回归）**：`set_remote_size(w,h)` 定义在 `input_hook.rs:46`，**全仓无调用点**。
> 后果：`map_point()` 在 `input_hook.rs:57-59` 因 `rw<=0||rh<=0` 恒返回 `None` → 鼠标移动/按键全部丢弃。
> 这与 `docs/12-m3-progress.md:314-322`（当时 agent 侧确实收到 `inject pointer 1913,1201`）矛盾，
> 判定为后续把 `session_window` 重构成"每 16ms 取最新帧"（`session_window.rs:437-461`）时**丢掉了这次调用**。

### Q3 前台判定怎么做？有没有 `OPSDESK_HOOK_FORCE` 等价物？

| # | 问题 | 结论 | 证据 |
|---|---|---|---|
| 3.1 | 判定方式 | 取 `GetForegroundWindow()` → `GetWindowThreadProcessId` → 与自身 `std::process::id()` 比 | `input_hook.rs:60-68`（鼠标）、`111-116`（键盘）、pid 存入点 `128` |
| 3.2 | pid 何时取 | `install()` 里取一次，存进 `State.pid`，之后不再刷新 | `input_hook.rs:128-130` |
| 3.3 | 前台为空时 | `hwnd.0.is_null()` → 丢弃（`mouse`）；键盘侧 `fg.0.is_null()` 时 pid 保持 0，自然不等于本进程 → 丢弃 | `input_hook.rs:61-63`、`111-116` |
| 3.4 | 是否吞掉本机输入 | 不吞：无论是否命中都 `CallNextHookEx`，返回值不拦截 → 本机照常操作 | `input_hook.rs:104,123` |
| 3.5 | `OPSDESK_HOOK_FORCE` 等价物 | **未找到**。LDesk 全仓环境变量仅 6 个：`CE_FORCE_SOFTWARE / COMPUTERNAME / LDESK_COLLAPSE_DEMO / LDESK_EDIT_DEMO / LDESK_MENU_DEMO / LDESK_NO_DESKTOP_SWITCH / PROBE_MODE`，无钩子强制开关 | grep `env::var("...")` 全量枚举；`LDESK_NO_DESKTOP_SWITCH` 见 `inject/win.rs:262`（用途完全不同：关掉"切桌面重试"） |
| 3.6 | 最接近的验收开关（另一侧） | 客户端验收靠 CLI 旁路：`--click x,y` / `--pointer` / `--run` 直接写 `PointerEvent/KeyEvent`，绕开 UI | `apps/ldesk-client/src/main.rs:333`（`send_click`）；`transport/lib.rs:1593-1654`（发送实现） |

### Q4 低层钩子回调里允许做什么？超时注释？通道有界吗？

| # | 问题 | 结论 | 证据 |
|---|---|---|---|
| 4.1 | 超时相关注释 | **未找到**。LDesk 的 `input_hook.rs` 没有 LowLevelHooksTimeout/300ms 之类的说明（这是 opsdesk 自己模块注释里的断言） | grep `timeout/超时/300ms` 于 `crates/ldesk-ui/src/input_hook.rs`：0 命中 |
| 4.2 | 回调实际做了什么 | 只做：`STATE.get()`、`lparam` 强制转型读结构体、`GetForegroundWindow`、`GetWindowThreadProcessId`、`GetWindowRect`、`tx.send`。**无日志、无 `env::var`、无文件/网络 IO、无锁** | `input_hook.rs:82-103`、`108-122` |
| 4.3 | 通道类型 | `std::sync::mpsc::channel()` → **无界**（`Sender`，`send` 不阻塞） | `session_window.rs:255`；`input_hook.rs:10`（`use std::sync::mpsc::Sender`） |
| 4.4 | 下游通道 | 无界 tokio 通道：`tokio::sync::mpsc::unbounded_channel::<UiInput>()` | `session_window.rs:252` |
| 4.5 | 消费模型 | 独立线程 `while let Ok(ev) = hook_rx.recv()`，逐条转成 `UiInput` 后 `send` 进网络侧 | `session_window.rs:260-277` |
| 4.6 | 阻塞风险的知情选择 | 网络侧 `select!` 里逐条 `write_msg(...).await`：输入与心跳/ForceIdr 抢同一个 `send_c`（注释另一处说明控制消息必须独立任务读，否则半读帧被丢） | `transport/lib.rs:1757-1774`、`1667-1669` |
| 4.7 | 可以对照的真实约束（非 LDesk 证据） | Windows 低层钩子有 `LowLevelHooksTimeout`（默认 300ms 级），超时会被静默摘钩——这是平台语义，LDesk 代码没用注释固定它 | 外部平台知识，LDesk 无源码证据 |

### Q5 注入侧 SendInput 还是 SendSAS？绝对坐标怎么归一化？高分屏？

| # | 问题 | 结论 | 证据 |
|---|---|---|---|
| 5.1 | API | `SendInput(&[input], size_of::<INPUT>())`（不是 `SendSAS`，全仓 `SendSAS` **0 命中** → 不支持 Ctrl+Alt+Del/SAS） | `inject/win.rs:71,163`；`SendSAS` grep 计数 0 |
| 5.2 | 模块注释的三条硬约束 | ①`SendInput` 只对"调用线程所在桌面"有效；②服务在 Session 0，必须能切到 `winsta0\default`；③**`SendInput` 返回 0 必须报错**（上游丢返回值 → "某些窗口没反应且无日志"） | `inject/win.rs:1-8` |
| 5.3 | 归一化公式 | `nx = (x.max(0) as i64 * 65535) / vw`，`ny` 同理（注意除数是 `vw` 不是 `vw-1`） | `inject/win.rs:84-86` |
| 5.4 | 分母来自哪 | `GetSystemMetrics(SM_CXVIRTUALSCREEN/SM_CYVIRTUALSCREEN)`（虚拟桌面总尺寸，不是主屏） | `inject/win.rs:237-247` |
| 5.5 | 标志位 | `MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK`（三件套缺一不可） | `inject/win.rs:93` |
| 5.6 | 按键/滚轮 | 按键不带坐标（`dx=dy=0`，靠先发的 Move 定位）；滚轮 `mouseData=delta`、`MOUSEEVENTF_WHEEL` | `inject/win.rs:99-119`、`120-132` |
| 5.7 | 高分屏 | 注入侧**不做 DPI 换算**，依赖"被控端进程已 PMv2 感知"：采集线程先 `SetProcessDpiAwarenessContext(PMv2)` 再取 `GetDpiForSystem`，因此 `SM_C*VIRTUALSCREEN` 是物理像素，与远端帧像素同口径 | `crates/ldesk-host/src/capture/gdi.rs:17-20,23-30`；`pipeline.rs:133-136` |
| 5.8 | 桌面/会话处理顺序 | **先直接注入**（线程本就继承交互桌面），只有失败才 `switch_to_input_desktop()` 重试一次；注释明说"提前 `SetThreadDesktop` 反而会被拒" | `inject/win.rs:251-272`、`62-63` |
| 5.9 | 切桌面的访问掩码坑 | 只给 `SWITCHDESKTOP` 会"切过去反而没写权限"→ `SendInput` 返回 `ACCESS_DENIED(5)`；必须同时 `WRITEOBJECTS|READOBJECTS`，实现里硬编码 `0x0001|0x0080|0x0100` | `inject/win.rs:260-261`、`279-281` |
| 5.10 | 逃生开关 | `LDESK_NO_DESKTOP_SWITCH` 设置后不切桌面（排障用） | `inject/win.rs:262-264` |
| 5.11 | 线程消息队列坑 | `SendInput` 隐式依赖线程消息队列，没队列的线程在部分环境直接 `ACCESS_DENIED` → 先 `PeekMessageW(PM_NOREMOVE)` 建队列 | `inject/win.rs:52-58` |
| 5.12 | 退化路径 | `sent == 0` → `legacy_inject`（`mouse_event`/`keybd_event`，标志位用魔数 `0x0001|0x8000|0x4000`），仍失败才返回 `SendInput returned 0 (err=..); legacy: ..` | `inject/win.rs:173-181`、`186-234` |
| 5.13 | 失败诊断日志（值得整体照搬） | 每次注入都打：`sent`、`GetLastError`、光标前→后、`desktop=`、`winsta=`、`il=`(令牌完整性)、`fg=`(前台窗口 pid+标题) | `inject/win.rs:162-171`；诊断函数 `327-372`(token_integrity)、`375-390`(foreground_info)、`392-426`(desktop_names)、`428-437`(cursor_pos) |
| 5.14 | 显式绑桌面 API | `OpenWindowStationW("WinSta0")` + `OpenDesktopW("Default")` + `SetThreadDesktop`（不依赖父进程 lpDesktop） | `inject/win.rs:295-326` |
| 5.15 | 队列形态 | 注入线程独占，`Injector::start(queue)` 用 `sync_channel(queue.max(1))`；`send()` 用 **`try_send`**（满即报错丢弃），实际服务端给 64 | `inject/win.rs:28-48`；`apps/ldesk-service/src/main.rs:300` |
| 5.16 | 服务端接线 | `WinInputSink` 持 `Injector`，`pointer()` 先发 `MouseMove` 再发 `MouseButton`；`button==0` 只移动；`action==3` 才发 Wheel | `apps/ldesk-service/src/main.rs:293-336`（`319` move、`320-333` button、`330-332` wheel） |
| 5.17 | 开关 | 服务端 `--inject` 才装 sink，否则只 log debug | `apps/ldesk-service/src/main.rs:172,195-199`；回落日志 `transport/lib.rs:799,805` |
| 5.18 | 权限闸门 | `Session::accepts_input()` = `!view_only && !force_view_only`（"丢弃输入而不是拒绝连接"）；但**当前注入路径没调用它**（协议分发处直接喂 sink） | 定义 `crates/ldesk-host/src/lib.rs:100-103`；分发处 `transport/lib.rs:796-807` 未见调用 |

### Q6 键盘用什么编码？修饰键怎么处理？

| # | 问题 | 结论 | 证据 |
|---|---|---|---|
| 6.1 | 采集端字段 | 只取 `KBDLLHOOKSTRUCT.vkCode`（虚拟键码），`down = (wparam == WM_KEYDOWN)` | `input_hook.rs:117-119` |
| 6.2 | 传输端字段 | `UiInput::Key { vk, scancode: 0, pressed, unicode: 0 }` — **scancode/unicode 硬编码 0** | `session_window.rs:271-273` |
| 6.3 | 协议字段 | `KeyEvent { vk, scancode, pressed, unicode, modifiers }`（5 个字段都留了） | `crates/ldesk-proto/src/lib.rs:387-399` |
| 6.4 | 修饰键 | `modifiers` 在发送处**硬编码 0**；客户端也从不 `GetKeyState` 采样 → 修饰键完全靠"vk 序列顺序"隐式表达 | `transport/lib.rs:1770`；`input_hook.rs` 无 `GetKeyState` 调用（唯一的 `GetAsyncKeyState` 是 160 行遗留物） |
| 6.5 | 注入端编码选择 | `unicode != 0` → `KEYEVENTF_UNICODE` 且 `wVk=0, wScan=unicode`；否则走 `(wVk=vk, wScan=scancode)` | `inject/win.rs:143-148` |
| 6.6 | unicode 路径的真实使用者 | 只有 CLI 测试（Win+R 后逐字符 unicode down/up）+ 说明文字；UI 钩子路径永远给 0 → 中文/IME 从客户端就没入口 | `transport/lib.rs:1606-1637`（`vitk=0, unicode=ch`） |
| 6.7 | Alt/SysKey 漏洞 | 只比较 `WM_KEYDOWN`（0x100）：`WM_SYSKEYDOWN(0x104)`/`WM_SYSKEYUP(0x105)` 落到 `down=false` → Alt+键 会发成"两次抬起" | `input_hook.rs:118`（对比可用的 `WM_KEYUP` 常量在 `input_hook.rs:19` 导入但未用来判 down） |
| 6.8 | 键码映射风险 | 纯 vk 方案依赖被控端键盘布局一致；LDesk 没做 `MapVirtualKey` 转换（`windows` 里该 API 全仓未用） | 全仓 grep `MapVirtualKey`：0 命中 |
| 6.9 | 滚轮 | 客户端**完全不采集**：`HookEvent` 只有 `Move/Button/Key`，`mouse_proc` 只 match `WM_MOUSEMOVE` 与四个左右键消息 → 无 `WM_MOUSEWHEEL/WM_MBUTTON*` | `input_hook.rs:24-29`、`87-101`；grep `WHEEL|MBUTTON` 于该文件 = 0 命中 |
| 6.10 | 滚轮的"影子通道" | 注入侧有 Wheel 命令、协议里有 `wheel_delta` 字段，但 UI 侧恒发 0；服务端只在 `action==3 && button!=0` 时才转 Wheel（客户端从不产生 action=3） | `inject/win.rs:120-132`；`proto/lib.rs:401-413`；`apps/ldesk-service/src/main.rs:316-333`；`session_window.rs:264,268`（`wheel: 0`） |

### Q7 输入延迟/丢事件的处理（节流/合并/批量）？

| # | 问题 | 结论 | 证据 |
|---|---|---|---|
| 7.1 | 客户端节流 | **无**。每个钩子事件立刻转成一条 `ControlMsg` 并 `write_msg` 一帧，无合并、无节流、无批量 | `session_window.rs:260-277` → `transport/lib.rs:1757-1774` |
| 7.2 | 鼠标移动合并 | **无**（视频有"只取最新帧"策略，输入没有对照实现） | 视频侧：`session_window.rs:437-461`（16ms 轮询 `try_recv` 取最后一条）；输入侧无等价逻辑 |
| 7.3 | 服务端队列 | 有界 64 + `try_send` → 满即丢（丢弃会返回 `Err("inject queue: ..")`，但调用方 `let _ =` 忽略） | `inject/win.rs:33-48`；`main.rs:309,319,329,331`（全部 `let _ =`） |
| 7.4 | 采集侧队列 | 有界 `CapturePipeline::start(fps, 2)`（帧队列深 2，丢旧帧）——输入没有同类设计 | `apps/ldesk-service/src/main.rs:174` |
| 7.5 | 单事件往返成本 | 每条输入一个 protobuf 帧 + 一次 QUIC `write`（心跳/ForceIdr 共用同一 `send_c`），移动洪泛时会与心跳抢同一个写端 | `transport/lib.rs:1757-1788` |
| 7.6 | 客户端"输入感知延迟"的其它来源 | 客户端画面是 4fps 级（LDesk 会话 16ms 取帧但被控端 20fps 编码），输入链路本身无排队统计/时间戳，无法定位延迟归属 | `session_window.rs:437-441`；注入日志无时间戳字段 `inject/win.rs:162-171` |

---

## 三、可直接照搬的代码片段（原文摘录 + 来源行号）

### 3.1 事件类型与全局状态（`input_hook.rs:24-51`）

```rust
/// 一次要发给被控端的输入。
#[derive(Clone, Copy, Debug)]
pub enum HookEvent {
    Move { x: i32, y: i32 },
    Button { x: i32, y: i32, button: u32, down: bool },
    Key { vk: u32, down: bool },
}

struct State {
    tx: Sender<HookEvent>,
    /// 被控端画面尺寸（来自解码），0 表示还不知道
    remote_w: AtomicI32,
    remote_h: AtomicI32,
    pid: u32,
}

static STATE: OnceLock<State> = OnceLock::new();
```

### 3.2 坐标换算 + 前台判定（`input_hook.rs:53-79`）——照搬结构，**别照搬口径**（见 §五 P0-2）

```rust
/// 屏幕坐标 → 远端坐标（按窗口客户区等比映射）。
unsafe fn map_point(x: i32, y: i32) -> Option<(i32, i32)> {
    let s = state()?;
    let (rw, rh) = (s.remote_w.load(Ordering::Relaxed), s.remote_h.load(Ordering::Relaxed));
    if rw <= 0 || rh <= 0 {
        return None;
    }
    let hwnd = GetForegroundWindow();
    if hwnd.0.is_null() {
        return None;
    }
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid != s.pid {
        return None;
    }
    let mut rect = windows::Win32::Foundation::RECT::default();
    if windows::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &mut rect).is_err() {
        return None;
    }
    let w = (rect.right - rect.left).max(1);
    let h = (rect.bottom - rect.top).max(1);
    // 顶部 HUD 约 28px，先按整窗等比（v1 精度够用）
    let rx = ((x - rect.left) as f32 / w as f32 * rw as f32) as i32;
    let ry = ((y - rect.top) as f32 / h as f32 * rh as f32) as i32;
    Some((rx.clamp(0, rw - 1), ry.clamp(0, rh - 1)))
}
```

### 3.3 两个回调（`input_hook.rs:81-124`）——**回调内零日志/零 IO，永远 CallNextHookEx**

```rust
unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        if let Some(s) = state() {
            let info = &*(lparam.0 as *const MSLLHOOKSTRUCT);
            let (x, y) = (info.pt.x, info.pt.y);
            let msg = wparam.0 as u32;
            match msg {
                WM_MOUSEMOVE => {
                    if let Some((rx, ry)) = map_point(x, y) {
                        let _ = s.tx.send(HookEvent::Move { x: rx, y: ry });
                    }
                }
                WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP => {
                    if let Some((rx, ry)) = map_point(x, y) {
                        let button = if msg == WM_LBUTTONDOWN || msg == WM_LBUTTONUP { 1 } else { 2 };
                        let down = msg == WM_LBUTTONDOWN || msg == WM_RBUTTONDOWN;
                        let _ = s.tx.send(HookEvent::Button { x: rx, y: ry, button, down });
                    }
                }
                _ => {}
            }
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        if let Some(s) = state() {
            // 只在"前台是我们窗口"时转发；判断复用 map_point 的前台检查
            let fg = GetForegroundWindow();
            let mut pid = 0u32;
            if !fg.0.is_null() {
                GetWindowThreadProcessId(fg, Some(&mut pid));
            }
            if pid == s.pid {
                let info = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
                let down = (wparam.0 as u32) == WM_KEYDOWN;
                let _ = s.tx.send(HookEvent::Key { vk: info.vkCode, down });
            }
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}
```

### 3.4 安装 + 消息循环（`input_hook.rs:126-163`）——**模板级正确，可直接照搬**

```rust
/// 在独立线程里装钩子并跑消息循环（钩子要求装它的线程有消息循环）。
pub fn install(tx: Sender<HookEvent>) -> anyhow::Result<()> {
    let pid = std::process::id();
    STATE
        .set(State { tx, remote_w: AtomicI32::new(0), remote_h: AtomicI32::new(0), pid })
        .map_err(|_| anyhow::anyhow!("input hook 已经装过了"))?;

    std::thread::spawn(|| unsafe {
        let mouse = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), None, 0);
        let key = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), None, 0);
        if let Err(e) = &mouse {
            log::warn!("WH_MOUSE_LL 安装失败: {e}");
        }
        if let Err(e) = &key {
            log::warn!("WH_KEYBOARD_LL 安装失败: {e}");
        }
        log::info!(
            "input hooks installed: mouse={} keyboard={}",
            mouse.is_ok(),
            key.is_ok()
        );

        // 消息循环：低层钩子必须由有消息循环的线程持有
        let mut msg = windows::Win32::UI::WindowsAndMessaging::MSG::default();
        while windows::Win32::UI::WindowsAndMessaging::GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = windows::Win32::UI::WindowsAndMessaging::TranslateMessage(&msg);
            let _ = windows::Win32::UI::WindowsAndMessaging::DispatchMessageW(&msg);
        }
        if let Ok(h) = mouse {
            let _ = UnhookWindowsHookEx(h);
        }
        if let Ok(h) = key {
            let _ = UnhookWindowsHookEx(h);
        }
        let _ = GetAsyncKeyState(VK_LBUTTON.0 as i32);
    });
    Ok(())
}
```

### 3.5 钩子事件 → 传输结构（`session_window.rs:251-277`）

```rust
    let (info_tx, info_rx) = tokio::sync::mpsc::unbounded_channel::<ldesk_transport::SessionInfo>();
    let (input_tx, input_rx) = tokio::sync::mpsc::unbounded_channel::<ldesk_transport::UiInput>();

    // 键鼠捕获走低层钩子（gpui 的窗口事件在这套窗口上收不到，见 input_hook 模块注释）
    let (hook_tx, hook_rx) = std::sync::mpsc::channel::<crate::input_hook::HookEvent>();
    if let Err(e) = crate::input_hook::install(hook_tx) {
        log::warn!("input hook install failed: {e}");
    }
    let input_tx_hook = input_tx.clone();
    std::thread::spawn(move || {
        while let Ok(ev) = hook_rx.recv() {
            let ui = match ev {
                crate::input_hook::HookEvent::Move { x, y } => {
                    ldesk_transport::UiInput::Pointer { x, y, button: 0, action: 0, wheel: 0 }
                }
                crate::input_hook::HookEvent::Button { x, y, button, down } => {
                    ldesk_transport::UiInput::Pointer {
                        x, y, button, action: if down { 1 } else { 2 }, wheel: 0,
                    }
                }
                crate::input_hook::HookEvent::Key { vk, down } => {
                    ldesk_transport::UiInput::Key { vk, scancode: 0, pressed: down, unicode: 0 }
                }
            };
            if input_tx_hook.send(ui).is_err() { break; }
        }
    });
```

### 3.6 传输枚举 + 落点 trait（`transport/lib.rs:371-396`）

```rust
/// UI 侧产生的输入事件（会话窗口把键鼠交给它转发给被控端）。
#[derive(Clone, Copy, Debug)]
pub enum UiInput {
    Pointer { x: i32, y: i32, button: u32, action: u32, wheel: i32 },
    Key { vk: u32, scancode: u32, pressed: bool, unicode: u32 },
}
...
/// 输入注入的落点：被控端把收到的键鼠事件交给它。
pub trait InputSink: Send {
    fn key(&mut self, vk: u32, scancode: u32, pressed: bool, unicode: u32);
    fn pointer(&mut self, x: i32, y: i32, button: u32, action: u32, wheel: i32);
}
```

### 3.7 客户端发送循环（`transport/lib.rs:1757-1774`）——**逐事件一帧，无批量**

```rust
        tokio::select! {
            inp = async {
                match opts.input_channel.as_ref() {
                    Some(rx) => rx.lock().await.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                if let Some(i) = inp {
                    let msg = match i {
                        UiInput::Pointer { x, y, button, action, wheel } => ControlMsg {
                            body: Some(Ctl::PointerEvent(PointerEvent { x, y, button, action, wheel_delta: wheel })),
                        },
                        UiInput::Key { vk, scancode, pressed, unicode } => ControlMsg {
                            body: Some(Ctl::KeyEvent(KeyEvent { vk, scancode, pressed, unicode, modifiers: 0 })),
                        },
                    };
                    if write_msg(&mut send_c, &msg).await.is_err() { lost = true; break; }
                }
            }
```

### 3.8 被控端分发到 sink（`transport/lib.rs:796-807`）

```rust
                    Some(Ctl::KeyEvent(k)) => {
                        match opts.input.as_ref().and_then(|i| i.lock().ok()) {
                            Some(mut sink) => sink.key(k.vk, k.scancode, k.pressed, k.unicode),
                            None => log::debug!("key {}/{} down={}", k.vk, k.scancode, k.pressed),
                        }
                    }
                    Some(Ctl::PointerEvent(p)) => {
                        match opts.input.as_ref().and_then(|i| i.lock().ok()) {
                            Some(mut sink) => sink.pointer(p.x, p.y, p.button, p.action, p.wheel_delta),
                            None => log::debug!("pointer {},{} btn={} act={}", p.x, p.y, p.button, p.action),
                        }
                    }
```

### 3.9 注入线程骨架：消息队列预热 + 有界队列 + 先直连后切桌面（`inject/win.rs:33-68`）

```rust
    /// 起一条注入线程。`queue` 建议 64：输入不允许无限排队，但也不能太浅。
    pub fn start(queue: usize) -> Result<Self, String> {
        let (tx, rx) = sync_channel(queue.max(1));
        std::thread::Builder::new()
            .name("ldesk-inject".into())
            .spawn(move || inject_loop(rx))
            .map_err(|e| format!("spawn inject thread: {e}"))?;
        Ok(Self { tx })
    }

    pub fn send(&self, cmd: Command) -> Result<(), String> {
        self.tx
            .try_send(cmd)
            .map_err(|e| format!("inject queue: {e}"))
    }
}
...
fn inject_loop(rx: Receiver<Command>) {
    // SendInput 会隐式依赖线程消息队列；没有队列的线程在部分环境下直接 ACCESS_DENIED。
    // 先 PeekMessage 一次把队列建出来（PM_NOREMOVE，不消费任何消息）。
    unsafe { ... PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE) ... }

    while let Ok(cmd) = rx.recv() {
        // 顺序很重要：**先直接注入**（线程本来就继承了交互桌面），
        // 只有失败时才切桌面重试——提前 SetThreadDesktop 反而会让 SendInput 被拒。
        if let Err(e) = inject_once(cmd) {
            log::warn!("inject failed: {e}");
        }
    }
}
```

### 3.10 绝对坐标归一化 + VIRTUALDESK（`inject/win.rs:82-98`、`237-247`）

```rust
        Command::MouseMove { x, y } => {
            // 远端像素坐标 → 虚拟桌面归一化坐标
            let (vw, vh) = virtual_screen_size();
            let nx = ((x.max(0) as i64 * 65535) / (vw.max(1) as i64)) as i32;
            let ny = ((y.max(0) as i64 * 65535) / (vh.max(1) as i64)) as i32;
            input.r#type = INPUT_MOUSE;
            input.Anonymous = INPUT_0 {
                mi: MOUSEINPUT {
                    dx: nx,
                    dy: ny,
                    mouseData: 0,
                    dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                    time: 0,
                    dwExtraInfo: 0,
                },
            };
        }
```

```rust
fn virtual_screen_size() -> (i32, i32) {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
    };
    unsafe {
        (
            GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1),
            GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1),
        )
    }
}
```

### 3.11 键盘 unicode / vk 双通道（`inject/win.rs:133-159`）

```rust
        Command::Key { vk, scancode, down, unicode } => {
            let mut flags = KEYBD_EVENT_FLAGS(0);
            if !down {
                flags |= KEYEVENTF_KEYUP;
            }
            let (w_vk, w_scan) = if unicode != 0 {
                flags |= KEYEVENTF_UNICODE;
                (0u16, unicode)
            } else {
                (vk, scancode)
            };
            input.r#type = INPUT_KEYBOARD;
            input.Anonymous = INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(w_vk),
                    wScan: w_scan,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            };
        }
```

### 3.12 失败检测 + 全维诊断日志（`inject/win.rs:162-181`）——**强烈建议整段照搬**

```rust
    let before = cursor_pos();
    let sent = unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) };
    let (desk, winsta) = desktop_names();
    log::info!(
        "SendInput -> {sent} last_err={} cursor {before:?} -> {:?} desktop={desk} winsta={winsta} il={} fg={}",
        unsafe { windows::Win32::Foundation::GetLastError().0 },
        cursor_pos(),
        token_integrity(),
        foreground_info()
    );

    if sent == 0 {
        // 退化路径：SendInput 被拒（常见于 UIPI/跨会话）时试旧接口。
        // 旧接口同样受 UIPI 约束，但在"进程由服务创建但身份是本人"的场景下有时能过。
        let err = unsafe { windows::Win32::Foundation::GetLastError().0 };
        if let Err(e) = legacy_inject(cmd) {
            return Err(format!("SendInput returned 0 (err={err}); legacy: {e}"));
        }
    }
```

### 3.13 切桌面访问掩码（`inject/win.rs:251-293`）

```rust
    // 先按"不动桌面"试一次：交互会话里本来就在输入桌面上，这是最快路径。
    match do_inject(cmd) {
        Ok(()) => return Ok(()),
        Err(first) => {
            // 失败再切桌面重试一次（锁屏/UAC 之后输入桌面可能变了）。
            // 注意访问掩码：只要 SWITCHDESKTOP 的话，切过去之后反而没有写权限，
            // SendInput 会返回 ACCESS_DENIED(5)。必须同时要 WRITEOBJECTS/READOBJECTS。
            if std::env::var("LDESK_NO_DESKTOP_SWITCH").is_ok() {
                return Err(first);
            }
            switch_to_input_desktop()?;
            match do_inject(cmd) {
                Ok(()) => Ok(()),
                Err(second) => Err(format!("{first}; retry after switch: {second}")),
            }
        }
    }
...
    const DESKTOP_ACCESS: u32 = 0x0001 | 0x0080 | 0x0100; // READ | WRITE | SWITCH
```

### 3.14 服务端 sink（`apps/ldesk-service/src/main.rs:293-336`）

```rust
/// 输入注入：把协议层的键鼠事件交给专用注入线程。
struct WinInputSink {
    inj: ldesk_host::inject::win::Injector,
}

impl WinInputSink {
    fn new() -> anyhow::Result<Self> {
        let inj = ldesk_host::inject::win::Injector::start(64)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        Ok(Self { inj })
    }
}

impl ldesk_transport::InputSink for WinInputSink {
    fn key(&mut self, vk: u32, scancode: u32, pressed: bool, unicode: u32) {
        log::info!("inject key vk={vk} scan={scancode} down={pressed} uni={unicode}");
        let _ = self.inj.send(ldesk_host::inject::win::Command::Key {
            vk: vk as u16,
            scancode: scancode as u16,
            down: pressed,
            unicode: unicode as u16,
        });
    }
    fn pointer(&mut self, x: i32, y: i32, button: u32, action: u32, wheel: i32) {
        use ldesk_host::inject::win::{Command, MouseButton};
        log::info!("inject pointer {x},{y} button={button} action={action}");
        let _ = self.inj.send(Command::MouseMove { x, y });
        match (button, action) {
            (0, _) => {}
            (b, a) => {
                let btn = match b {
                    1 => MouseButton::Left,
                    2 => MouseButton::Right,
                    _ => MouseButton::Middle,
                };
                // action: 1=down 2=up
                let _ = self.inj.send(Command::MouseButton { button: btn, down: a == 1 });
                if a == 3 {
                    let _ = self.inj.send(Command::Wheel { delta: wheel });
                }
            }
        }
    }
}
```

### 3.15 真正"正确"的 letterbox 换算（`session_window.rs:70-96`，LDesk 里未被调用）

```rust
    /// 窗口坐标 → 远端屏幕坐标（按 ObjectFit::Contain 的缩放与居中换算）
    fn to_remote(&self, pos: gpui_kit::Point<gpui_kit::Pixels>, window: &mut gpui_kit::Window) -> Option<(i32, i32)> {
        if self.w == 0 || self.h == 0 {
            return None;
        }
        let size = window.bounds().size;
        let hud = gpui_kit::px(28.0);
        let avail_w: f32 = size.width.into();
        let avail_h: f32 = f32::from(size.height) - f32::from(hud);
        if avail_w <= 1.0 || avail_h <= 1.0 {
            return None;
        }
        let (iw, ih) = (self.w as f32, self.h as f32);
        let scale = (avail_w / iw).min(avail_h / ih);
        let disp_w = iw * scale;
        let disp_h = ih * scale;
        let off_x = (avail_w - disp_w) / 2.0;
        let off_y = (f32::from(hud) + (avail_h - disp_h) / 2.0) as f32;
        let px: f32 = pos.x.into();
        let py: f32 = pos.y.into();
        let rx = (px - off_x) / scale;
        let ry = (py - off_y) / scale;
        if rx < 0.0 || ry < 0.0 || rx >= iw || ry >= ih {
            return None;
        }
        Some((rx as i32, ry as i32))
    }
```

---

## 四、与 opsdesk 现状的差异表

> **快照声明**：opsdesk 侧 `window/session/mod.rs` 在我写作期间被并行修改了两次
> （12:54:28 → 12:55:15，`hook_layout/FrameLayout` 那版被改掉，换成直接的 `set_remote_size` 调用）。
> 下表 opsdesk 行号取自 **12:56 快照**，并且每行都附**符号锚点**（`fn` 名 / 标识符），
> 行号漂移时请用锚点搜索，不要盲信数字。LDesk 侧行号不受影响（我未改动、也无人并行改）。

| 维度 | LDesk（证据） | opsdesk 现状（证据） | 差异判定 |
|---|---|---|---|
| 采集方式 | `WH_MOUSE_LL`/`WH_KEYBOARD_LL`，专线程消息循环，`hMod=NULL, thread=0`（`input_hook.rs:134-135,148-153`） | 同结构（锚点 `pub fn install`，`infra/input_hook.rs:171-197`） | ✅ 已对齐 |
| 模块门控 | `#[cfg(feature="ui")]` 才编译（`ldesk-ui/src/lib.rs:22-25`） | 无 feature 门控，常态编译 | ➖ 无需对齐（opsdesk 是单一 UI 应用） |
| 前台判定 | pid 比对（`input_hook.rs:60-68,111-116`） | pid 比对 **+ `OPSDESK_HOOK_FORCE` 跳过**（锚点 `static FORCE`，`infra/input_hook.rs:52-53,83,138,154-157`） | ⭐ opsdesk 超出 LDesk（LDesk 无等价开关，见 Q3.5） |
| FORCE 下的坐标 | — | FORCE 只是跳过 pid 检查，后面仍用 **`GetForegroundWindow()` 的 rect**（`infra/input_hook.rs:77-94`） | ⚠️ **缺陷**（12:56 快照仍成立）：前台不是本窗口时取的是别人的矩形 → FORCE 验收数据不可信 |
| 坐标口径（钩子路径） | `GetWindowRect` 整窗等比，不扣 HUD、不看 letterbox（`input_hook.rs:70,76-77`） | 同口径（锚点 `unsafe fn map_point`，`infra/input_hook.rs:86-94`），注释自认"想更准换 GetClientRect+扣 HUD"（`input_hook.rs:15-17`） | ⚠️ 同源同缺陷 |
| 坐标口径（gpui 路径） | `to_remote()` 有 letterbox+HUD，但**死代码**（`session_window.rs:71-96`，无调用） | `map_to_remote()` **在用**：等比+居中+扣 letterbox，且带画面区 rect 原点（锚点 `fn map_to_remote`，`session/mod.rs:360-396`） | ❗ **同一窗口两套口径**：hook 走整窗等比 vs gpui 走 rect+letterbox，同一像素会得到两个远端坐标 |
| 远端尺寸注入 | `set_remote_size()`（`input_hook.rs:46`）**全仓无调用点** → `map_point` 恒 `None`（`input_hook.rs:57-59`） | **已接线**：`refresh_frame()` 里 `crate::infra::input_hook::set_remote_size(w, h)`（锚点 `set_remote_size(`，`session/mod.rs:453`），紧跟 `frame_size` 赋值（`451`） | ⭐ opsdesk 优于 LDesk（12:54 那版曾同样断链，已修） |
| 通道 | 无界 `std::sync::mpsc::channel` + 无界 tokio 通道（`session_window.rs:252,255`） | 同：无界 `std::sync::mpsc::channel`（锚点 `let (tx, rx) = std::sync::mpsc::channel()`，`session/mod.rs:324`） | ✅ 一致（但见 §五 P1：需要合并策略） |
| 发送路径 | 复用会话连接：`input_channel` 进 `connect()` 的 `select!`（`session_window.rs:252,364`；`transport/lib.rs:1757-1774`） | **独立第二条 socket**：`WireClient::connect` 新连接 + `Arc<Mutex<Option<WireClient>>>`（锚点 `fn ensure_input_conn`，`session/mod.rs:296-320` 建连、`329-358` drain），注释称共用 socket 会串帧 | 🔀 架构不同（opsdesk 更解耦，但多一条连接/多一份鉴权开销） |
| 键盘字段 | vk + `scancode:0` + `unicode:0` + `modifiers:0`（`session_window.rs:272`；`transport/lib.rs:1770`） | 协议更窄：`InputEvent::Key { vk: u16, down }`（`infra/wire.rs:59`），连 scancode/unicode/modifiers 字段都没有 | ⚠️ opsdesk 更弱，中文/IME 无路径 |
| 键盘 down 判定 | `down = (wparam == WM_KEYDOWN)`（`input_hook.rs:118`） | `let down = w == WM_KEYDOWN || w == WM_KEYUP;` 然后 send 用 `down: w == WM_KEYDOWN`（`infra/input_hook.rs:141,144`）—— 多一个恒真/误导的死变量 | ⚠️ opsdesk 有小瑕疵（不影响行为，但易被误改） |
| 滚轮/中键 | 两者都未采集（`input_hook.rs:24-29,87-101`） | opsdesk 协议**已有** `Wheel { delta, x, y }`（`infra/wire.rs:57`），但 hook 不产生 → 未接线 | ⚠️ opsdesk 有协议位、无采集 |
| 按键编号 | `1=左 2=右`（`input_hook.rs:95`） | hook 侧 `button-1` 转成 `0=左 1=右`（锚点 `button.saturating_sub(1)`，`session/mod.rs:340-341`） | ✅ 适配正确，但两套编号并存易错，建议在协议注释里钉死 |
| 注入侧归一化 | `SM_CXVIRTUALSCREEN` + `MOUSEEVENTF_VIRTUALDESK`（`inject/win.rs:84-93,237-247`） | `SM_CXSCREEN`（主屏）且**没有 `MOUSEEVENTF_VIRTUALDESK`**，除数用 `w-1`（`infra/input.rs:20-33`） | ❗ **多屏必偏**：第二屏起坐标会被压回主屏范围 |
| 注入失败处理 | `sent==0` → `legacy_inject`（`mouse_event`/`keybd_event`）→ 仍失败才报错；每次注入打全维诊断日志（`inject/win.rs:162-181`） | **有** `sent==0` 判断并返回 `Err("SendInput 返回 0（桌面会话不可用？）")`（锚点 `pub fn inject`，`infra/input.rs:99-102`）；但**无 legacy 兜底、无桌面切换、无诊断日志**（`infra/input.rs:70-104` 全文） | ⚠️ 半覆盖：错误能上去，排障信息与兜底缺失（按 3.12/3.13 补） |
| 队列 | 有界 `sync_channel(64)` + `try_send`（`inject/win.rs:33-48`；`main.rs:300`） | **无排队层**：`inject(ev)` 是同步函数，直接在调用线程 `SendInput`（`infra/input.rs:70-104`，全文 174 行无 channel/线程） | ⚠️ 建议照搬有界队列 + 专用注入线程（否则调用方被 `SendInput` 阻塞） |
| Ctrl+Alt+Del(SAS) | **未找到**任何 SAS 支持（`SendSAS` 全仓 0 命中），只能靠 vk 序列近似 | 有 `pub fn send_cad()`：用 `inject` 发 Ctrl+Alt+Delete 的 vk 序列，注释明确写"普通桌面进程无法直接注入 SAS，真实实现要 `SendSAS`，需 winsta0\\\\Winlogon 上下文"（`infra/input.rs:115-132`） | ⭐ opsdesk 已有近似实现 + 正确 TODO；LDesk 连近似都没有 |
| 权限闸门 | `accepts_input()` 定义但注入分发处未调用（`ldesk-host/src/lib.rs:100-103`；`transport/lib.rs:796-807`） | opsdesk 客户端侧 `can_control()` 先拦（锚点 `fn can_control`，`session/mod.rs:469` 调用、`511-514` 定义），服务端另有权限层（不在本次范围） | ⭐ opsdesk 前端拦截更早 |
| 验收开关 | 无钩子强制开关；靠 CLI `--click/--pointer/--run` 旁路（`transport/lib.rs:1593-1654`；`apps/ldesk-client/src/main.rs:333`） | `OPSDESK_HOOK_FORCE=1`（`infra/input_hook.rs:52-53,154-157`） | ⭐ opsdesk 有该能力，但需按上表的 FORCE 缺陷修 rect 来源 |

---

## 五、给 opsdesk 的改造建议（按优先级）

### P0-1 先把链路接通：远端尺寸必须真的写进去（opsdesk 已补，LDesk 仍缺）

- **LDesk 是断的**：`set_remote_size`（`input_hook.rs:46`）**全仓无调用点** → `map_point` 在 `input_hook.rs:57-59` 恒返回 `None`，
  鼠标事件一个都发不出去，且没有任何报错（症状："钩子装好了、键盘有反应、鼠标完全没反应"）。
- **opsdesk 已接线**（12:56 快照）：`refresh_frame()` 里 `crate::infra::input_hook::set_remote_size(w, h)`
  （锚点 `set_remote_size(`，`session/mod.rs:453`，紧跟 `self.frame_size = Some((w, h))`）。
  → 这一条对 opsdesk 只需**加守护**，不需要再实现：
  1. 启动日志/自检断言：装钩子后 N 秒内若 `remote_w==0`，打 warning（"钩子已装但远端尺寸未知，鼠标事件会被静默丢弃"）；
  2. 给 `set_remote_size` 写单测：`(0,0)` 时 `map_point` 必须返回 `None`，`(1920,1080)` 时能算出坐标（把 §一.3 那个坑钉死在测试里）；
  3. 若将来实现多显示器/缩放切换，注意 `refresh_frame` 只在取帧成功分支里调用（`session/mod.rs:445-456`），
     取帧失败时会保留旧尺寸 → 需在切换显示器时主动清零并 warning。
- 判据：前台为本窗口时移动鼠标，被控端 `inject pointer` 日志出现非零坐标；人为把 `set_remote_size` 注释掉，测试必须变红。

### P0-2 统一坐标口径：一个换算函数，两处调用者

- LDesk 的教训是**两套口径并存**（`input_hook.rs:76-77` 整窗等比 vs `session_window.rs:71-96` letterbox 换算，后者死代码），
  opsdesk 现在把同样的分裂继承了下来（`infra/input_hook.rs:86-94` 整窗 `GetWindowRect` vs `session/mod.rs:360-396` rect+letterbox）。
- 动作：
  1. 保留 opsdesk 已有的 `map_to_remote(pos, rect, remote)`（锚点 `fn map_to_remote`，`session/mod.rs:360-396`，已正确扣 letterbox 与 rect 原点）；
  2. 钩子回调需要的输入不是"窗口坐标 + 窗口矩形"，而是"窗口坐标 + **画面区矩形**"：让 gpui 侧把
     `Bounds<Pixels>`（画面区，canvas 绘制时记录）通过新增 setter 写进 `infra/input_hook.rs` 的静态槽
     （`AtomicI32 x0/y0/w/h` 或 `Mutex<Option<Bounds>>`，回调里只读原子量，见 P0-4）；
  3. 回调里只做 `screen → window`（`ScreenToClient`，因为 `MSLLHOOKSTRUCT.pt` 是屏幕坐标）+ 与 `map_to_remote` 同一套算术，禁止 `GetWindowRect`；
  4. 删掉 `GetWindowRect` 那条路径，避免两套口径再度分叉（否则同一次点击在"gpui 直发"与"钩子转发"下落到不同远端像素）。
- 判据：同一像素点击，两条路径（gpui 直发 / 钩子转发）算出的远端坐标差 ≤1px。

### P0-3 补全事件面：SysKey / 滚轮 / 中键 / 修饰键 / scancode / unicode

- LDesk 的洞（照搬会一起继承）：`WM_SYSKEYDOWN/UP` 未处理 → Alt 组合变"两次抬起"（`input_hook.rs:118`）；
  无 `WM_MOUSEWHEEL/WM_MBUTTON*`（`input_hook.rs:87-101`）；`modifiers` 恒 0（`transport/lib.rs:1770`）；
  `scancode/unicode` 恒 0（`session_window.rs:272`）。
- 动作：
  1. `keyboard_proc` 里按 `wparam` 分四类：`WM_KEYDOWN/WM_KEYUP/WM_SYSKEYDOWN/WM_SYSKEYUP`，
     `down = matches!(w, WM_KEYDOWN|WM_SYSKEYDOWN)`；`extended` 取 `KBDLLHOOKSTRUCT.flags & LLKHF_EXTENDED`（区分左右 Ctrl/Alt、方向键与小键盘）；
  2. 修饰键**不要采样**，用「按序下发 + 被控端状态机」即可，但协议字段要填：protobuf 侧 opsdesk 需扩 `InputEvent::Key`
     到 `{ vk, scancode, unicode, modifiers, down }`（LDesk `proto/lib.rs:387-399` 已有 5 字段可抄）；
  3. 中文输入走 unicode：钩子只能给 vk，需在 **drain 线程**（非回调）里用 `ToUnicodeEx`/`MapVirtualKey` 补齐 scancode+unicode，
     注入端照抄 `inject/win.rs:143-148` 的 `KEYEVENTF_UNICODE` 分支；
  4. 滚轮/中键：`WM_MOUSEWHEEL`（`MSLLHOOKSTRUCT.mouseData` 取高 16 位有符号 delta）、`WM_MBUTTONDOWN/UP`、`WM_XBUTTON*`，
     `HookEvent` 增 `Wheel { x, y, delta }`，接到 opsdesk 已有但未使用的 `InputEvent::Wheel`（`infra/wire.rs:57`）。
- 判据：Alt+Tab/Alt+F4 在被控端行为正确；滚轮能滚动被控端窗口；中文在记事本里能落字。

### P0-4 回调硬约束：写进代码结构，而不是写进注释

- LDesk 的做法是"未言明但遵守"（回调内无日志/env/IO，`input_hook.rs:82-123`），opsdesk 只是把约束写在注释里（`infra/input_hook.rs:9-13`）。
- 动作：
  1. 回调函数保持 `#[inline(never)]` 的"三件事"结构（读静原子 → 算 → `send`），并给注释钉住
     Windows `LowLevelHooksTimeout` 语义（LDesk 无此注释，属**新增知识**，不是照搬）；
  2. 把 `log!`/`tracing!`/`env::var` 从回调里物理移除（现在已满足，加 `#[deny]` 式评审规则）；
  3. 安装阶段（非回调）打印 `installed + force + layout` 状态，便于验收；
  4. `hMod` 必须 `NULL`（进程内回调）——opsdesk 已照抄（`infra/input_hook.rs:170-172`）。

### P1-1 输入队列要有界 + 移动合并（LDesk 完全没有）

- LDesk：客户端无界、逐事件一帧（`session_window.rs:255`、`transport/lib.rs:1757-1774`）；服务端有界 64 且 `try_send` 满即丢（`inject/win.rs:43-47`）。
  → 移动洪泛时会挤掉点击事件（都进同一个 64 深队列）。
- 动作：
  1. 客户端 drain 线程做 **Move 合并**：连续 `Move` 只保留最后一条（与视频"只取最新帧"同策略，LDesk 视频侧 `session_window.rs:437-451` 就是这个思路）；
  2. 服务端把队列拆两条：`move`（可丢弃/合并）与 `button/key`（有界但优先、不丢）；
  3. `Injector::send` 的 `Err` 不要 `let _ =` 吞掉（opsdesk 与 LDesk 都是 `let _ =`，`main.rs:309/319/329/331`），至少计数并在 HUD 显示丢弃数。
- 判据：移动鼠标画圈 10s，点击命中率 100%，HUD 丢弃计数为 0。

### P1-2 修复 `OPSDESK_HOOK_FORCE` 的矩形来源

- 现在 FORCE 只跳过 pid 检查（`infra/input_hook.rs:83,138`），rect 仍取 `GetForegroundWindow()`（第 77、87 行），
  前台是别的进程时算出来的坐标属于别人窗口 → 验收数据假绿。
- 动作：把本窗口 HWND（或画面区 rect，见 P0-2）在安装时存进 `State`，FORCE 分支一律用它；非 FORCE 分支也要用**本窗口**的 rect（pid 已校验前台=我们，两者等价，但显式存更不容易被改坏）。

### P1-3 注入侧对齐 LDesk（多屏 + 兜底 + 诊断）

- opsdesk 现在用 `SM_CXSCREEN` 且无 `MOUSEEVENTF_VIRTUALDESK`（`infra/input.rs:20-33`）→ 多屏偏移。
- 动作：照抄 `virtual_screen_size()`（`inject/win.rs:237-247`）+ 三标志位（第 93 行）；
  照抄 `sent==0 → legacy_inject` 与全维日志（第 162-181 行，诊断函数 327-437）；
  有界队列 `sync_channel(64)` + `try_send`（第 33-48 行）；
  桌面切换保留"先直连、失败才切"，访问掩码 `0x1|0x80|0x100`（第 279-281 行）。
- 注：opsdesk 已有 `sent==0` 检查并返回错误（`infra/input.rs:99-102`），所以这一条是**加厚**而不是从零补。

### P1-4 Ctrl+Alt+Del：把近似方案标清楚，别让它冒充 SAS

- LDesk **完全没有** SAS（`SendSAS` 全仓 0 命中）；opsdesk 有 `send_cad()` 用 vk 序列近似，注释已经写明
  "普通桌面进程无法直接注入 SAS，真实实现要 `SendSAS`，需 `winsta0\Winlogon` 上下文"（`infra/input.rs:115-132`）。
- 动作：
  1. 保留近似实现，但**在 UI 上明确标注**"近似注入"（现在 `session/mod.rs` 的按钮文案是"待协议接入"，与实现对不上——要么接上 `send_cad`，要么把实现标为实验性）；
  2. 真 SAS 路线：被控端服务（LocalSystem）打开 `Winlogon` 桌面 → `SendSAS(false)`；这要求
     `Software\Microsoft\Windows\CurrentVersion\Policies\System\SoftwareSASGeneration` 允许，
     属于被控端部署期配置，客户端侧永远只需要发一个"SAS 请求"标记；
  3. 协议侧建议单独定义 `InputEvent::Sas`，而不是用 vk 序列冒充（否则被控端无法区分"用户按了 Ctrl+Alt+Del"与"SAS 请求"）。

### P2-1 降低端到端延迟的可观测性

- 现在输入链路**没有任何时间戳**（LDesk 注入日志只有值无 ms，`inject/win.rs:162-171`）。
- 动作：`HookEvent` 带 `captured_at: Instant`（客户端），`InputEvent` 带 `ts_ms`，服务端注入完打 `captured→injected` 耗时；
  HUD 加一列"输入延迟 p50"。这样才能证明/推翻"输入延迟"投诉。

### P2-2 服务端权限闸门要真接线

- LDesk 定义了 `accepts_input()` 却在分发处未调用（`ldesk-host/src/lib.rs:100-103` vs `transport/lib.rs:796-807`），
  一旦客户端被攻破或协议被重放，`force_view_only` 形同虚设。
- 动作：opsdesk 在 `agent`/会话分发处显式判 `intent == Control && policy 允许`，拒绝时回错误码而不只是丢事件。

### P2-3 测试与 CI

- `input_hook` 位于 LDesk 的 `feature = "ui"` 之后（`ldesk-ui/src/lib.rs:22-25`），常规 `cargo build` 不编译 → 输入链路长期无 CI 覆盖，
  这正是 `set_remote_size` 丢调用能活下来的原因。
- 动作：opsdesk 给输入链路加三类测试：
  1. 纯逻辑单测：`screen→window→remote` 换算（含 letterbox、负坐标、clamp 边界）；
  2. 事件映射单测：`WM_* → HookEvent → InputEvent`（含 SysKey、滚轮 delta 符号、button 编号 1/2 vs 0/1）；
  3. 端到端脚本：`--inject-selftest` 式自检（照抄 `apps/ldesk-service/src/main.rs:99-121`：主线程注入 vs 注入线程注入，比对 `cursor_pos`，
     期望值写在输出里"期望 899,499"）。

---

## 附：明确"未找到"的项

| 查询 | 结果 |
|---|---|
| 低层钩子超时（`LowLevelHooksTimeout`/300ms）相关注释 | LDesk 全仓无（opsdesk 注释里的断言无 LDesk 出处） |
| `SendSAS` / Ctrl+Alt+Del 注入 | LDesk 全仓 0 命中；`force_view_only` 之外的 SAS 支持也不存在 |
| 客户端 DPI 处理（`SetProcessDpiAwareness*`/`GetDpiFor*`） | `ldesk-ui` 0 命中；只有被控端采集 `capture/gdi.rs:17-20`、`pipeline.rs:133-136` |
| 输入节流/批量/合并 | 无（视频有"只取最新帧" `session_window.rs:437-451`，输入无对应实现） |
| 客户端滚轮采集中键采集 | 无（`input_hook.rs` 内 `WHEEL/MBUTTON` 0 命中） |
| 修饰键采样（`GetKeyState`） | 无；`modifiers` 恒 0（`transport/lib.rs:1770`） |
| `MapVirtualKey`/扫描码转换 | 全仓 0 命中 |
| `set_remote_size` 调用点（**仅 LDesk**） | LDesk 全仓 0 次（定义于 `input_hook.rs:46`）→ 见 §一.3；opsdesk 已有 1 次（`session/mod.rs:453`） |
| `to_remote` 调用点 | 全仓 0（定义于 `session_window.rs:71`）→ 见 §二 2.7 |

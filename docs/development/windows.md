# Windows 平台

[← 返回产品文档](README.md)

opsDesk 只做 Windows，因为要抓桌面、要注入 `SendInput`、要用 Media Foundation 编码。这一篇讲三件事：**以什么身份跑、画面从哪来、键鼠怎么进去**，以及它们各自的边界。

## 运行身份决定你能看到什么

| 身份 | 能看到 | 做不到 |
|---|---|---|
| 登录用户（现在的默认） | 当前桌面、当前会话的应用 | UAC 提权框、锁屏、登录界面、无人登录时的桌面 |
| `LocalSystem` 服务 + 会话代理（现在的做法） | 代理落在活动控制台会话里：已登录时是用户桌面，没人登录时是登录界面（`Winlogon`）；挂到当前输入桌面后能拓锁屏与 UAC | 代理投递失败时（无活动控制台会话）没有画面 |

被控端装成服务：`LocalSystem` 的服务跑在 `Session 0`，它自己不抓屏也不监听端口，只用 `WTSQueryUserToken` + `CreateProcessAsUserW` 把会话代理拉进活动控制台会话，然后每 5 秒巡检、掉了重拉。已登录时拿的是会话用户令牌；没人登录（停在登录界面）时复制服务自身的 SYSTEM 令牌、把 `TokenSessionId` 改成活动控制台会话再投递，所以登录界面同样有代理。

结果就是：**锁屏、登录界面、UAC 确认框都能看、能点**——代理在每次抓屏/注入前 `OpenInputDesktop` + `SetThreadDesktop` 挂到当前输入桌面（`Default` / `Winlogon`）。代价是安全桌面只能走 GDI（一帧 21–43 ms，约 9–10 fps），而且输入必须**先点一下目标输入框拿焦点**，否则后续文本与按键会被静默丢弃（`SendInput` 仍然返回成功）。`Ctrl+Alt+Del` 走服务端的 `send_sas`，不靠模拟键盘。

**没人登录时也能起来，但看到的只是登录界面。** 服务在没人登录时用 SYSTEM 令牌投递代理，工控机仍建议配自动登录——这样锁屏/登录到桌面切换时只多一次重协商。

## 画面从哪来

产品路径是 **DXGI Desktop Duplication 优先、GDI 回退**：`crates/opsdesk-host/src/win/host.rs::capture` 先 `DuplicateOutput` + `AcquireNextFrame`（普通桌面一帧 2–4 ms），拿不到就回退 `GetDC(NULL)` + `BitBlt(..., SRCCOPY | CAPTUREBLT)`（锁屏、UAC 等安全桌面，一帧 21–43 ms）。选择理由与分割点见[性能](performance.md)。

`CAPTUREBLT` 这个标志值得说明：它让 BitBlt 把分层窗口（layered window）也合成进来。不加的话，某些带 GPU 合成的界面抓出来是黑的。代价是抓屏略慢。

DXGI 这条路目前只做全帧拷贝，脏矩形已经算出来但还没用上，所以：

- 没有独占全屏游戏的采集能力（DXGI 能拓到，但安全桌面只能 GDI）；工控机通常不跑游戏，接受。
- 没有硬件零拷贝路径，CPU 上有一份 BGRA 拷贝的开销。

### 多显示器

抓屏的选屏逻辑是纯计算、可单测的：`region_for(rects, selector)`，`0` = 所有屏取包围盒，`n>=1` = 第 n 个显示器（1 起）；负坐标（副屏在主屏左边/上边）也按包围盒算对。会话窗默认是“所有屏拼接”（决策 S4）：单屏主机上就是那块屏；多屏主机上这个包围盒对不上任何 DXGI 输出，只能走 GDI（实测 88–101 ms 一帧，整条链 1–10 fps），要多屏流畅就在工具条切“单屏”（DXGI 2–4 ms）。

### 高 DPI

按系统缩放后的物理像素采集；`BitBlt` 拿到的是设备像素（DXGI 也是）。混合 DPI 的多屏配置在切换显示器时会重算尺寸，触发一次重新协商（画面会短暂重连）。

## 键鼠怎么进去

注入走 `SendInput`（`crates/opsdesk-ui/src/infra/input.rs`）：

- 鼠标移动先**归一化到虚拟屏**：`norm_virtual(x, y, left, top, w, h)` 把坐标映射到 `0..=65535` 的绝对坐标，越界钳制。副屏在主屏左侧（原点 `-1280`）的用例有单测。
- 按键用虚拟键码 `vk` + 按下/抬起两个事件。
- `SendInput` 返回 0 时返回 `Err("SendInput 返回 0（桌面会话不可用？）")`——**不 panic**。`panic = abort` 的 release 构建里，一次 panic 就是进程消失，所以“失败要返回错误”是硬要求，`injection_does_not_panic_for_any_event` 这条单测守的就是它。

### 干跑（dry-run）

本机回环标定精度时必须打开：注入会移动本机光标，钩子又把新位置捕获再注入，形成反馈环，光标自己漂走，量不出误差。干跑只记录不注入，日志里的坐标就是换算结果；**生产与被测端正常运行时不要开**。

## 锁屏、登录界面与无人登录（1.2.0 起）

### 真机验收（Windows 11 虚拟机，3 显示器，2026-11-27）

| 场景 | 结果 | 证据 |
|---|---|---|
| 绿色安装 | 通过 | `sc.exe query` → `STATE: 4 RUNNING`；服务 `SessionId 0` + 代理 `SessionId 1`；`UDP 0.0.0.0:21118` 由代理持有；`keys\` 里 6 个文件 + 主机身份；`control_authorized_keys` 两行、`monitor_authorized_keys` 一行；防火墙 `opsDesk host in/out` 两条 Enabled=True；**卸载注册项不存在** |
| 注销后仍可用（无人登录） | 通过 | `logoff 1` 后服务仍 `RUNNING`；新代理落在 `SessionId 2` 的 console 会话上；`qwinsta` 显示 `console 2 Conn` 且**没有 USERNAME**；`UDP 0.0.0.0:21118` 由该代理持有 —— `WTSQueryUserToken` 失败后走 SYSTEM 令牌 + `TokenSessionId` 改绑这条路径生效 |
| 登录界面能被抓到 | 通过（帧率低） | `--probe 192.168.78.134:21118 --probe-monitor 0` → `ready 1024x768`、`frames=2`；安全桌面下抓屏 37–43 ms、编码 21–47 ms，**有效 0.3–1 fps**（登录界面几乎静止，仍帧抑制又按 2 秒一次重发） |
| 锁屏画面可见 | 被控端已能抓，控制端窗口还没显示 | `rundll32 user32.dll,LockWorkStation` / `tsdiscon 1` 之后 `--probe` 报 `ready 1024x768`、有帧；但控制端会话窗仍显示「已连接，但抓屏不可用」，即**帧到达了却没解出来**（待查） |
| UAC 弹窗可见可操作 | 未验 | 与锁屏同一条路径，锁屏那段通了再验 |
| 卸载 | 通过 | 跑 `1-uninstall-host.bat` 后：服务 `1060`（不存在）、`UDP 21118` 消失、进程退出、目录/`keys\`/`state\`/`audit\` 全部保留。第一次跑完（2026-11-27）还残留 `opsDesk 被控端`、`opsDesk 被控端 出站` 两条旧规则（更早的 `install.bat` 留下的名字）；2026-12-01 脚本改成按原名删这两条，在同一台 VM 上先造同名规则再卸载：服务 `1060`、四条规则 `show` 全部返回 1、`keys\`/`state\`/exe 都在，重装后 `STATE: 4 RUNNING`、`--probe` 27 帧。早期演示留下的 `opsdesk-lan-9443…9451`、`opsdesk-realtime-9472` 不在脚本范围，仍要手工清 |

**代理必须以 SYSTEM 身份跑在会话里**：用登录用户令牌时 `OpenInputDesktop` 打不开 `Winlogon`，锁屏后拿到的是被遮住的 `Default` 桌面（实测 1920×480 的三屏拼接），等于把锁屏后的桌面内容泄露给控制端。`spawn_session_agent` 现在优先复制服务自身的 SYSTEM 令牌并改 `TokenSessionId`，只有在拿不到 SYSTEM 令牌时才退回 `WTSQueryUserToken`。

**安全桌面只能抓主屏**：`Winlogon` 桌面只有一块屏的尺寸（本 VM 是 1024×768），而多屏机器的 `All` 包围盒是 1920×480 或 3072×768。按包围盒 `BitBlt` 会越界，实测一次 124–139 ms、掉 5–6 帧，控制端表现为"连上了但抓屏不可用"。现在 `capture` 在 `is_secure()` 为真时把选择器强制成 `Primary`。

**安全桌面的抓屏比普通桌面慢一个数量级**：GDI `BitBlt` 21–43 ms（`Default` 桌面走 DXGI 时是 2–4 ms）。这是后续要优化的点——登录界面静止，靠扩大 `STILL_RESEND` 与降低目标帧率可以接受，但操作登录界面（输密码、切用户）时会明显卡。



被控端的代理进程由服务投递进活动控制台会话。**有没有人登录**决定走哪条路：

| 情况 | 令牌 | 结果 |
|---|---|---|
| 有用户登录 | `WTSQueryUserToken` 拿到该用户令牌 | 代理以用户身份跑，看到该用户桌面 |
| 无人登录（停在登录界面） | `WTSQueryUserToken` 失败 → 复制服务自身的 **SYSTEM** 令牌，`SetTokenInformation(TokenSessionId = 活动控制台会话)` 后 `CreateProcessAsUserW` | 代理以 SYSTEM 身份跑，能看到登录界面 |

代理在每次抓屏与注入之前调 `crates/opsdesk-host/src/win/desktop.rs` 的 `attach()`：用 `OpenInputDesktop` 取当前**输入桌面**、`GetUserObjectInformationW(UOI_NAME)` 读名字，变了就 `SetThreadDesktop` 挂上去。

* 名字是 `Default` → 正常路径，DXGI 可用；
* 名字是 `Winlogon`（登录界面、锁屏、UAC 安全桌面）→ **强制 GDI `BitBlt`**，因为 `IDXGIOutputDuplication` 在安全桌面上拿不到帧；`SendInput` 也必须先挂到这个桌面，否则键盘事件进不了登录框。

上游 RustDesk、TightVNC、UltraVNC 的服务模式都是这三步。

### 验收步骤（真机）

| 步骤 | 期望 |
|---|---|
| `sc.exe start opsdesk-host` 后注销当前用户 | 服务 RUNNING，`netstat -ano | findstr 21118` 有 UDP 监听 |
| 控制端连接 | 画面是登录界面（不是黑屏、不是"等待被控端画面"） |
| 控制端输入密码 | 被控端完成登录，画面切到桌面 |
| 被控端 `Win+L` | 控制端看到锁屏界面，输入密码能解锁 |
| 被控端触发 UAC（运行 `secpol.msc`） | 控制端看到 UAC 弹窗并能操作 |

`Ctrl+Alt+Del` 走 `send_sas`，登录界面里同样可用。

## 服务化之后要补的东西

1. 服务在 `Session 0` 以 `LocalSystem` 启动，取活动控制台会话的令牌，`CreateProcessAsUser` 拉起会话内代理。
2. 抓屏/注入在代理里跑，服务只做协议与生命周期；代理死掉要重启（Job Object 回收）。
3. `Ctrl+Alt+Del` 改用 `SendSAS`，从 `winsta0\Winlogon` 上下文调用。
4. 每进程日志（`agent-<pid>.log`），否则多会话时日志互相覆盖。

这些都是“难点在权限与会话边界，不在代码量”的部分，属于服务封装阶段的工作。

## 常见问题

| 现象 | 原因 | 处理 |
|---|---|---|
| 画面全黑 | 锁屏 / UAC 框 / 独占全屏 | 解锁或用登录用户会话；独占全屏不适合 GDI 抓屏 |
| 画面是旧帧 | 被控端采集停了或编码卡住 | 看 `--frame-probe`；HUD 上帧率会归零 |
| 鼠标点在错的位置 | 多屏坐标或 DPI 缩放不一致 | 用干跑模式看换算结果；确认选屏与分辨率 |
| 键鼠完全没反应 | `SendInput` 返回 0（无交互桌面）或目标以更高完整性级别运行 | 用 `--input-probe` 复现；UAC 提权框必须服务化才能进 |
| `Ctrl+Alt+Del` 无效 | 普通进程不能注入 SAS | 当前只是近似；服务化后走 `SendSAS` |
| 被控端在没登录时不存在 | 进程随用户会话启动 | 服务化或任务计划 `/ru SYSTEM` |

下一篇：[已知限制](../known-issues.md)。

## 安全桌面（锁屏 / 登录界面 / UAC）实测结论（2026-11-28）

Win11 虚拟机（3 显示器；服务以 `LocalSystem` 跑，代理用 SYSTEM 令牌投进控制台会话）逐项实测：

| 能力 | 结果 | 证据 |
|---|---|---|
| 锁屏 / 登录界面抓屏 | ✅ | 会话内 `grab.png` 与请求时刻一致（图里时钟对上） |
| 几何与真实帧一致 | ✅ | 日志 `画面就绪 w=1024 h=768`、`H.264 解码 ok … out=1024x768`，不再出占位文案 |
| 登录界面输密码登录 | ✅ | `--click 512,440 --text dev --enter` → `qwinsta` 由无 USERNAME 变 `console  Admin  3  Active` |
| UAC 同意框可见 | ✅ | `grab.png` 是整幅 `User Account Control … Yes / No` |
| UAC 可操作 | ✅ | 点 `(408,533)`（Yes）后抓图里对话框消失、提权进程起来 |

两个必须知道的前提：

1. **先点焦点，再输入。** 第一次点击可能只解除锁屏；目标框没有焦点时，后续 `Text`/`Key` 事件会被静默丢弃——`SendInput` 仍返回成功、`inject-failed` 一条不报。判据要用 OS 状态（`qwinsta` 的 USERNAME）与会话内抓图，不要看返回值，也不要依赖外部截图工具（它可能长时间返回同一张旧帧）。
2. **UAC 同意框不会由被控端自己弹出。** 代理是 SYSTEM，`ShellExecuteW("runas")` 不经 UAC 过滤、直接提权；要复现弹框得从普通用户会话发起，且 `HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System\ConsentPromptBehaviorAdmin` 非 0（测试机默认是 0 = 直接提权，验完已改回 0）。

取图方式（仅 debug 构建）：把 `grab.request` 放进收件目录，代理在自己的会话里抓一张主屏 PNG 到 `grab.png`。release 包里没有这条路径（`grab.request` / `uac.request` 只在 `#[cfg(debug_assertions)]` 下编译）。安全桌面只有**会话内的进程**抓得到，从 SSH 或服务里抓必然 `NoDesktop`。

### 结论补丁（同日第二轮实测）

- **带时钟的整屏不等于安全桌面**。Win11 的空闲锁屏画在用户自己的 `Default` 上（`desktop=Default`、`SessionFlags=0`、`WTSUserName` 非空），一点输入就消失。只有 `desktop=Winlogon` 才是真安全桌面。
- **抓屏与注入必须跑在没有窗口的线程上**。会话进程为剪贴板监听在 `Default` 建过消息窗口（`win/clipwatch.rs`），`SetThreadDesktop` 之后必然失败；`capture.rs` 与 `input.rs` 现在都在 `needs_switch()` 为真时把工作丢进 `desktop::on_input_desktop()` 起的临时线程。改完实测 `ready : 1024x768`、`frames=58`、`9.7 fps`。
- **桌面句柄要带写权限**。`OpenInputDesktop` 掩码加 `0x0002`(CREATEWINDOW) 与 `0x4000_0000`(GENERIC_WRITE) 之后 `SendInput` 才被接受：之前 `applied=0 failed=1 err=5`（`ERROR_ACCESS_DENIED`），之后 `applied=2 failed=0`。
- **代理要跟随控制台会话**。`tsdiscon`/注销会让控制台换会话号；服务守护循环每轮比对 `WTSGetActiveConsoleSessionId()`，变了就停旧代理、往新会话重投。否则输入会打给没人看的幽灵会话（表现为"发出去了但屏幕没反应"）。
- 排查 marker：`<exe>\inject.step` 每次注入追加 `needs_switch=… desktop=… applied=… failed=… err=…`。

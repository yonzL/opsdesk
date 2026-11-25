# Windows 平台

[← 返回产品文档](README.md)

opsDesk 只做 Windows，因为要抓桌面、要注入 `SendInput`、要用 Media Foundation 编码。这一篇讲三件事：**以什么身份跑、画面从哪来、键鼠怎么进去**，以及它们各自的边界。

## 运行身份决定你能看到什么

| 身份 | 能看到 | 做不到 |
|---|---|---|
| 登录用户（现在的默认） | 当前桌面、当前会话的应用 | UAC 提权框、锁屏、登录界面、无人登录时的桌面 |
| `LocalSystem` 服务（设计目标，未实现） | `winsta0\Winlogon` 与 `Default` 桌面、锁屏、登录界面 | 需要服务化 + 会话隔离处理 |

现在被控端暂由 `--agent-serve` 以启动它的用户身份运行（产品形态是 `opsdesk-host.exe` 装成 `LocalSystem` 服务，尚未实现）。结果是：**工控机锁屏或停在 UAC 确认框时，控制端看到的是黑屏或旧画面，键鼠也点不进去**。这不是界面 bug，是 Windows 会话隔离的必然结果。`opsdesk-ui/src/infra/input.rs` 里对 `Ctrl+Alt+Del` 的注释写得很直接：普通桌面进程无法注入 SAS，真实实现要 `SendSAS`，并需要服务在 `winsta0\Winlogon` 上下文以 `LocalSystem` 调用；现在用 `SendInput` 近似，在交互式桌面下多数场景可用。

要真正“无人值守”，必须先做服务化：服务在 `Session 0` 拉起，再用 `CreateProcessAsUser` 在活动会话里跑抓屏/注入代理。这条在[已知限制](../known-issues.md)里列为缺口 4。

## 画面从哪来

产品路径是 **GDI 抓屏**：`GetDC(NULL)` + `BitBlt(mem_dc, ..., SRCCOPY | CAPTUREBLT)`，取回 BGRA8 连续像素，交给 H.264 编码。选择 GDI 的理由写在 `crates/opsdesk-ui/src/infra/screen.rs` 的头注释里：不引额外依赖、代码量小、行为可预测；先验证“抓屏 → 协议 → 客户端显示”整条链路，压缩与差分后续再加。

`CAPTUREBLT` 这个标志值得说明：它让 BitBlt 把分层窗口（layered window）也合成进来。不加的话，某些带 GPU 合成的界面抓出来是黑的。代价是抓屏略慢。

**DXGI Desktop Duplication 在仓库里，但不在产品路径上**：`crates/opsdesk-media/src/bin/capture_dxgi.rs` 与 `capture_encode.rs` 是验证/基准用的二进制，用来量“桌面复制 + 硬件编码”能到多少帧。产品抓屏没有走这条路，所以：

- 没有独占全屏游戏的采集能力（GDI 抓独占全屏会得到黑帧）；工控机通常不跑游戏，接受。
- 没有硬件零拷贝路径，CPU 有一份 BGRA 拷贝的开销。

### 多显示器

抓屏的选屏逻辑是纯计算、可单测的：`region_for(rects, selector)`，`0` = 所有屏取包围盒，`n>=1` = 第 n 个显示器（1 起）；负坐标（副屏在主屏左边/上边）也按包围盒算对。当前实现的主路径仍只抓主屏（`GetDC(NULL)`），“所有屏/指定屏”的切换在 UI 里有选择器，落地程度见[已知限制](../known-issues.md)。

### 高 DPI

按系统缩放后的物理像素采集；`BitBlt` 拿到的是设备像素。混合 DPI 的多屏配置在切换显示器时会重算尺寸，触发一次重新协商（画面会短暂重连）。

## 键鼠怎么进去

注入走 `SendInput`（`crates/opsdesk-ui/src/infra/input.rs`）：

- 鼠标移动先**归一化到虚拟屏**：`norm_virtual(x, y, left, top, w, h)` 把坐标映射到 `0..=65535` 的绝对坐标，越界钳制。副屏在主屏左侧（原点 `-1280`）的用例有单测。
- 按键用虚拟键码 `vk` + 按下/抬起两个事件。
- `SendInput` 返回 0 时返回 `Err("SendInput 返回 0（桌面会话不可用？）")`——**不 panic**。`panic = abort` 的 release 构建里，一次 panic 就是进程消失，所以“失败要返回错误”是硬要求，`injection_does_not_panic_for_any_event` 这条单测守的就是它。

### 干跑（dry-run）

本机回环标定精度时必须打开：注入会移动本机光标，钩子又把新位置捕获再注入，形成反馈环，光标自己漂走，量不出误差。干跑只记录不注入，日志里的坐标就是换算结果；**生产与被测端正常运行时不要开**。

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
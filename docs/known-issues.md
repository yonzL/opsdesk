# 已知限制

[← 文档索引](README.md)

这一篇故意写得比别的篇长。**没写进来的限制，等于假装不存在。**

## 一、当前缺口（按影响排序）

| # | 缺口 | 影响 | 现状 |
|---|---|---|---|
| 1 | 多屏不能同时看 | 会话窗一次只能看一块屏或所有屏的拼接条 | 切屏已可用（热切换 `VideoConfig`）；同时看要多路流，不在 V1 |
| 2 | 音频回传未接 | 会话是无声的 | `opsdesk-realtime` 里有 Opus/RED 的验证链路，产品会话未接 |
| 3 | 断线重连不做会话恢复 | 重连要重新握手与协商 | 协议层有恢复票设计，产品层未接 |
| 5 | 安全桌面上的操作要点 | 锁屏/登录界面/UAC 都能抓、能点、能输密码（已在 Windows 11 虚拟机实测登录成功、UAC 点「是」通过）；但**必须先点一下目标输入框/按钮拿焦点**，否则后续文本与按键会被静默丢弃（`SendInput` 仍返回成功） | 安全桌面对合成输入不做显式拒绝，只按焦点路由；另外 UAC 同意框只在 `ConsentPromptBehaviorAdmin != 0` 时出现，被控端以 SYSTEM 运行时用 `ShellExecuteW("runas")` 拉起提权进程**不会**弹框 |
| 6 | 会话中途切桌面不重协商 | 登录成功后 `Winlogon` → `Default` 时几何留在 1024×768、画面停住，要重连才恢复 | 建立会话时就按当前桌面定死了尺寸；补法是 `on_tick` 里比对 `input_desktop_secure()` 与建立时的记录，变了就重发 `VideoReady` + `CodecConfig` 并重建编码器，见 `docs/design/decisions.md` §7.11 |
| 7 | 服务模式日志只看到服务那一半 | `C:\opsDesk\logs\opsdesk-host.<日期>.log` 里只有服务启动/投递代理这几行，**会话代理自己的行一行都没有**（`session`、`video tick` 都缺），于是现场排查拿不到会话侧证据 | 已给日志文件加共享位（`share_mode(0x7)`，服务与代理同时持有），但实测代理仍然不写；下一步查代理侧 `logfile::init` 是否真的被调用、`rotate_on_start` 是否失败 |
| 8 | ~~锁屏时 `is_secure()` 仍报 false~~（那是空闲锁屏，本来就不是安全桌面） | 锁屏状态下探针给出 `ready : 1920x480`（All 的包围盒）而 `capture=120–127 ms`（说明抓的确实是安全桌面），两者矛盾：`desktop::attach()` 返回的是 `Default`。会话因此按 All 建几何，1b 的"切桌面就重协商"也永远不触发 | `grab.step` 已改成追加写并记录 `desktop <名字>` / `secure=<bool>`，实测锁屏时是 `secure=false` / `desktop Default`。下一步要在失败分支里落 `OpenInputDesktop` 的错误码（日志不可用，见第 7 条），再决定是改掩码、改线程桌面还是换调用方式 |
| 4 | 客户端私钥要手工绑到被控端 | 装控制端时打印的指纹得填进被控端的 `--control` | 装机的最后一步人工动作；指纹打印在 `install-client.bat` 的结尾 |
| 5 | 设置窗口内容在 150% DPI 下渲染偏移 | 「常规 / 密钥 / 审计」三个子页已接入 `Settings` 侧栏，但本机实测窗口内容整体左移出边界，只看到文字尾巴 | 待定位：`Settings` 多页 + `SettingItem::render` 里嵌 `Entity` 视图的尺寸约束；与 1.2.0 之前单页窗口是否同样偏移需对照 `61b26bf` |

服务模式的日志落在 `<exe>\logs\opsdesk-host.<日期>.log`，跨天换文件、超过 8 MiB 滚成 `.1`，所以「服务在跑但没有任何记录」本身就该被当成故障信号。

审计落在 `<exe>\audit\audit-<日期>.log`，一行一条 JSON，由**被控端**写：谁（公钥指纹 + 对端地址 + 角色）在什么时候做了什么、结果如何。控制端那份（`<exe>\audit` 同构）只当参考，两份冲突时以被控端为准。

## 二、Windows

- **运行身份**：被控端服务以 `LocalSystem` 常驻（Session 0），把会话代理投进活动控制台会话——已登录时用 `WTSQueryUserToken` + `CreateProcessAsUserW`，**没人登录时复制服务自身的 SYSTEM 令牌 + `SetTokenInformation(TokenSessionId)` 再 `CreateProcessAsUserW`**。代理运行时用 `OpenInputDesktop` 挂到当前输入桌面（`Default` / `Winlogon`），所以锁屏与登录界面能抓、能点；安全桌面（`Winlogon`、UAC）下只能走 GDI 且明显慢；输入要先点焦点，见第 5 条。
- **重启之后**：服务自启，端口要等代理起来才听。`WTSQueryUserToken` 需要已登录的会话，没人登录时代理不会启动，服务每 5 秒重试。工控机通常配自动登录，这一条要写进装机规范。
- **多显示器**：会话窗支持切换显示器，但“多屏同时看”不做；采集按单屏 + 切换。
- **高 DPI**：按系统缩放采集；混合 DPI 的多屏配置（一块 100%、一块 150%）在切换时可能重算分辨率，会有一次重新协商。
- **抓屏后端**：走 Media Foundation / Win32 采集；没有 GPU 的虚拟机里编码会退到软件，帧率下降，HUD 上能看到。
- **输入注入**：`SendInput` 在部分受保护进程（反作弊、某些安全软件）上会被拒，`--input-probe` 能复现；这不是 bug，是权限层级问题。
- **只支持 Windows**：被控端依赖抓屏、注入、Media Foundation；控制端界面用 gpui，本仓库没有 Linux/macOS 后端。

## 三、协议与功能边界

| 不做/未做 | 说明 |
|---|---|
| 公网中继、打洞、6 位控制码 | 200 台静态 IP 直连；中继会引入信任点与运维成本 |
| 账号与权限管理界面 | 权限在被控端按公钥绑定，客户端无授权矩阵 |
| 手机端、Web 控制台 | 不在本期范围 |
| 音频回传 | `opsdesk-realtime` 有 Opus/RED 的验证链路，产品会话未接 |
| 录屏留证 | 存储与隐私成本，明确不做 |
| 定时/周期分发 | 明确不做，用任务计划程序或人工触发 |
| 静默自动升级 | 升级由人或分发工具触发安装包，不做后台自动更新 |
| 文件夹分发 | 只发文件；多文件用多次任务或用打包后的单文件 |
| 断线自动重连后的会话恢复 | 协议层有恢复票设计，产品层未接 |

## 四、性能口径（别把基准当承诺）

| 指标 | 数字 | 出处与条件 |
|---|---|---|
| H.264 1080p60 编码 | 338 fps | Media Foundation 硬件，[`docs/49`](archive/49-m3-codec-baseline.md) |
| AV1 1080p60 编码 | 206.5 fps | 同上 |
| 五编码编码帧率 | H.264 87.1 / H.265 66.9 / VP8 85.9 / VP9 77.5 / AV1 73.2 fps | 1080p60，[`docs/54`](development/perf-five-codec.md) |
| 端到端 1080p60 | H.264 63.3 fps / AV1 65.1 fps（传输+解码，67 fps 头寸） | [`docs/50`](development/perf-e2e-1080p60.md) |
| 含 capture 的完整串行 | 36.9 fps | 同上 |
| VPS 真机握手 | 151 ms，视频 23.55 Mbps | [`docs/48`](archive/48-m2-transport-verification.md) |
| 现场链路 | 0.5–0.8 MB/s（满速约 4 MB/s） | 需求侧实测，docs/22 |

这些数字都是**实验室/VPS 条件**，不是 200 台工控机现场的成绩。现场的实际瓶颈是链路与磁盘，不是编码器。

## 五、规模与运维

- **200 台通讯录**：主窗是单表 + 搜索，没有虚拟滚动优化的实测数据；上千台会很慢。
- **并发分发**：1–4 台。链路是共享的，并发 4 时单台速度约为 1/4；“4 台并发约 2.3 小时”是按 500 MB / 0.5–0.8 MB/s 算的期望值。
- **审计汇总**：没有集中收集，跨机器要自己收 `logs/`。
- **无人值守**：服务自启、端口等代理；代理需要**已登录的桌面会话**才会起来（`WTSQueryUserToken` 的前提），装机规范里要配自动登录。

## 六、这份文档本身的限制

这一篇是**产品视角**的限制清单，依据是仓库代码与[设计决策](design/decisions.md)。它与下列文档冲突时，以代码与协议规格为准：

- 协议细节：协议库自己的 `docs/protocol.md`（权威）、本仓库的[wire 需求清单](archive/65-aerlyn-wire-requirements-from-code.md)（设计档案）；
- 分层契约：[分层与消费边界](architecture/protocol-layering.md)；
- 决策原件：[设计决策](design/decisions.md)；
- 验收矩阵：[T1–T22 验收矩阵](archive/53-t1-t22-acceptance-matrix.md)。

文档一定会滞后于代码。遇到不一致，**读代码**：`cargo metadata` 看真实版本、`grep` 看真实分支，不要以这里的说法为准。
| 5 | 安全桌面上只能看、不能操作 | 锁屏/登录界面能抓到画面（`grab.png` 时钟与请求一致），但注入的键盘事件被 `LogonUI` 丢弃：`SendInput` 返回成功、`inject-failed` 一条不报、密码框不动；VK 与 `KEYEVENTF_SCANCODE` 两条路都试过 | 安全桌面对合成键盘输入有额外过滤；鼠标是否被同等过滤尚未定论（解除锁屏可能来自桌面挂载而非点击）。上游对此普遍靠 UIAccess/签名或屏幕键盘 |

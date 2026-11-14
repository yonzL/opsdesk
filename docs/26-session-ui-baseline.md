# 远程会话 UI 基线（候选功能清单，供删减）

> 依据：`landesk/docs/window-features.md`（RustDesk / SubnetDesk / lanDesk 完整功能对照）
> 与 `landesk/docs/subnetdesk-notes.md`（SubnetDesk = RustDesk 2.0 分支）。
> **RustDesk 是现用产品，SubnetDesk 是同类**——这两家的功能集合就是"用户已经习惯的样子"。
> 用法：你在下面的表里划掉不要的，剩下的我按 P0/P1 排期。

## 0. 两条硬约束（来自你的决策）

- **监视模式**：标题栏显示"监视模式"，**不显示工具条**；
- **每台单例**：同一台主机只允许一个会话窗口，重复打开则聚焦已有窗口；最多 4 个窗口；
- **多显示器**：保留「单屏 / 所有屏」切换。

## 1. 工具条候选（RustDesk 有的，逐项给你删）

### 1.1 画面

| # | 控件 | RustDesk 行为 | 建议 |
|---|---|---|---|
| 1 | 画质预设（低/均衡/最佳） | 三档预设 | **保留**（弱网常用） |
| 2 | 自定义画质（10–100% 滑块） | 覆盖预设 | 砍（用预设够） |
| 3 | 帧率上限（15/30/60） | 影响带宽 | **保留**（4 MB/s 链路上有用） |
| 4 | 编码器选择（auto/vp8/vp9/av1） | 排障用 | 砍（对我们现场是负担） |
| 5 | 缩放：适应窗口 / 实际大小 | 你要的 | **保留**（你已定，默认适应窗口） |
| 6 | 全屏 | 常用 | **保留** |
| 7 | 多显示器切换（单屏/所有屏） | 上游有 | **保留**（默认"所有屏"，可切单屏） |
| 8 | 每块屏一个窗口 | 上游多窗口 | 砍 |
| 9 | 多标签页 / 拖标签成新窗口 | 上游有 | 砍（你定：一台一窗口） |
| 10 | 画面旋转 | 2.0 有 | 砍（会改远端现场显示） |

### 1.2 输入

| # | 控件 | RustDesk 行为 | 建议 |
|---|---|---|---|
| 11 | 鼠标/键盘透传 | 基础 | **必有**（不占工具条） |
| 12 | 键盘模式（Map/Legacy/Translate） | 兼容各种布局 | 砍（现场统一键盘） |
| 13 | 本地键盘类型（PC/Mac） | 跨平台 | 砍 |
| 14 | 触控板模式（相对鼠标） | 笔记本友好 | 砍 |
| 15 | 滚轮模式（自动/边缘/滚动条） | 小屏浏览 | 砍 |
| 16 | Insert 锁（长按 Insert） | 工控机 BIOS 场景偶用 | 砍 |
| 17 | 显示本机光标 | 双光标问题 | **保留**（便宜） |
| 18 | 阻止远端输入（block input） | 远程操作时锁住本地键鼠 | **保留**（现场有人乱动时有用，和"不能顶账户"互补） |
| 19 | 交换控制方向（switch sides） | 罕见 | 砍 |
| 20 | 会话内快捷键（工具条热键） | 全屏/断开 | **保留**（F11 全屏、Ctrl+Alt+Del 转发） |

### 1.3 剪贴板 / 声音

| # | 控件 | RustDesk 行为 | 建议 |
|---|---|---|---|
| 21 | 文本剪贴板双向 | 你要求"文本即可" | **保留** |
| 22 | 文件剪贴板（复制文件→远端粘贴） | 依赖额外进程 | 砍（我们用两栏传输代替） |
| 23 | 剪贴板开关 | 安全考虑 | 砍（保持常开，少一个开关） |
| 24 | 声音转发（听远端） | 工控机通常无声卡/无意义 | 砍 |
| 25 | 语音通话 | 无需求 | 砍 |

### 1.4 记录 / 诊断 / 生命周期

| # | 控件 | RustDesk 行为 | 建议 |
|---|---|---|---|
| 26 | 截图 | 存本机 | **保留**（报障时贴图最有用） |
| 27 | 会话录制（画面） | 落本机 | 砍（你说录屏另有项目） |
| 28 | 文本聊天 | 会话内聊天 | 砍（旁边有电话/微信） |
| 29 | 画质监视器（fps/码率/延迟） | HUD | **保留**（判断"是网络卡还是机器卡"） |
| 30 | 断线自动重连 | 自动 | **保留**（现场网络抖） |
| 31 | 远端重启 / 关机 / 锁屏 | 需服务端权限 | **保留但收进菜单**（caps 里已有 POWER 位） |
| 32 | 发送 Ctrl+Alt+Del | 需 SYSTEM 侧实现 | **保留**（登录界面卡住时唯一出路） |
| 33 | 连接类型指示（直连/中继） | — | 砍（我们恒为直连） |
| 34 | 主机指纹显示 | 核对身份 | **保留**（放状态栏/标题栏，不占工具条） |

## 2. 我建议的工具条（在 RustDesk 全集里做减法后的样子）

```
┌ 标题栏：A线-1号  192.168.99.191:21118   [监视模式·只读时显示在这里] ─────────┐
│ 断开 | 全屏 | 适应窗口⇄实际大小 | 画质低/均衡/最佳 | 帧率 15/30 | 截图 | HUD │
│ [文件传输] [发送 Ctrl+Alt+Del] [锁定远端键鼠] [电源▾]                        │
└──────────────────────────────────────────────────────────────────────────────┘
   画面
┌ 状态栏：已连接 3:20 · 21 fps · 1.8 MB/s · RTT 12ms · 被控端指纹 A3:F1:… ────┘
```

共 **9 个常驻控件 + 1 个菜单**（电源▾）。你可以在上表里继续划。

## 3. 两栏文件传输（照 RustDesk 的文件传输窗口）

RustDesk 的形态是**独立窗口**（会话窗口里原本没有入口，需要显式打开），两个面板 + 传输列表：

```
┌ 本机 ────────────────────────┐┌ A线-1号 (192.168.99.191) ─────┐
│ ← ↑ ⟳ 新建目录 │ C:\Users\… ││ ← ↑ ⟳ 新建目录 │ C:\Users\…   │
│ ┌──────────────────────────┐ ││ ┌──────────────────────────┐ │
│ │ 名称        大小   修改  │ ││ │ 名称        大小   修改  │ │
│ │ setup.exe   500MB  11-01 │ ││ │ logs\         —    11-14 │ │
│ └──────────────────────────┘ ││ └──────────────────────────┘ │
│ [上传 →]                     ││                     [← 下载] │
└──────────────────────────────┘└─────────────────────────────┘
┌ 传输队列：setup.exe → 62% 12.3/19.8 MB/s  剩余 3:10   [暂停][取消] ┐
└──────────────────────────────────────────────────────────────────┘
```

按钮集（你已确认）：**刷新 / 上级 / 新建目录 / 上传 / 下载 / 删除 / 重命名**；
外加：**断点续传**、**串行队列 1**、**冲突三档（覆盖/跳过/改名）**。
被控端可浏览**全盘**（你已确认）。

## 4. 需要你划掉的（一句话回复即可）

1. 第 4/9/10/12/13/14/15/16/19/22/23/24/25/27/28/33 项——**我建议砍**，你只要说"按建议"我就全砍；
2. 第 1/3/17/18/26/30/31/32 项——**我建议留**，有没有你不想要的？
3. 还想加的（比如"一键打开被控端任务管理器"）？

## 5. 证据：RustDesk 源码里的真实按钮（子代理核到行号）

**工具条装配顺序**（`flutter/lib/desktop/widgets/remote_toolbar.dart:806-854`）：
Pin 固定 → 主屏切换 → 显示器菜单 → Control(actions.svg) → Display(display.svg) → Keyboard → Chat → Voice call → Record → Close。

**Control Actions 子菜单**（`flutter/lib/common/widgets/toolbar.dart:447-801`）：
Request Elevation(473) · OS Password(483) · Send clipboard keystrokes(506) · **Transfer file(595)** ·
View camera(600) · Terminal(605) · TCP tunneling(610) · Note(618) · **Insert Ctrl+Alt+Del(648)** ·
**Restart remote device(661)** · Insert Lock(671) · **(Un)block user input(684)** · Switch Sides(702) ·
Refresh(710) · Start/Stop recording(722) · **Take screenshot(749，30s 冷却)**。

**Display 设置**（`remote_toolbar.dart:1760-1782`）：Adjust window · viewStyle（Scale original / adaptive / custom，`toolbar.dart:815-832`）·
imageQuality（Good / Balanced / Optimize reaction time / Custom，`:846-872`）· codec（Auto/VP8/VP9/AV1/H264/H265，`:926-933`）·
分辨率/Virtual display · 光标开关。

**toggles**（`toolbar.dart:1055-1223`）：**Show quality monitor(1074)** · Mute(1087) · Enable file copy&paste(1115) ·
Disable clipboard(1133) · Lock after session end(1150) · Show displays as individual windows(1169) ·
Use all my displays(1184) · True color 4:4:4(1202) · View Mode(1219)。

**Keyboard 设置**（`remote_toolbar.dart:2576-2595`）：keyboardMode(Legacy/Map/Translate) · Local keyboard type ·
input source · View Mode(2736) · Show my cursor(2758) · Swap cmd(1352) · Relative mouse(1380) · Reverse wheel(1400) · Swap L/R(1418)。
全屏按钮在拖动条上：`remote_toolbar.dart:3594-3602`。

**文件传输窗口**（`flutter/lib/desktop/pages/file_manager_page.dart`）：
两栏（176/180），标题 "Local Computer" / "Remote Computer"（587-589）；
每栏按钮：Back(601) · Parent directory(621) · Search(686) · Clear(713) · Refresh(729) · Home(755) ·
Create Folder(771) · Delete(857) · **Send(957) / Receive·Download(997)** · More(1052) ·
Upload files/folder(910/914) · **Resume 断点续传(333)** · 拖拽入列(405-419) · 重命名(1165) · 排序(1578) · 面包屑(1612)。

对照我们 doc §3 的方案：**按钮集与 RustDesk 基本一致**，多出的是「搜索/清空/主页/排序/面包屑」这些文件管理器惯用件；
我建议 LDesk 先只做你确认的 7 个（刷新/上级/新建目录/上传/下载/删除/重命名）+ 续传 + 队列。

## 6. 证据：SubnetDesk 的真相（子代理核到）

- SubnetDesk **不是国产商业软件**，是 **RustDesk 2.0 的独立分支**（AGPL-3.0，作者 zibo-chen，ArcRelay 项目），
  定位 LAN-only：移除公网设备 ID / 信令 / 中继 / **云账号** / 代理，改 IP 直连 + mDNS 发现
  （<https://github.com/zibo-chen/SubnetDesk>、<https://arcrelay.app/zh/products/subnetdesk/docs>）；
- **它没有批量分发**：文件传输只是 RustDesk 的双栏单会话传输，公开文档里查不到"批量下发 / 每台一行进度 / 校验"；
- 它的"要账号"= **每台被控端各自的 LAN 用户名+密码（Argon2id）**，没有集中账号；配 TOFU 指纹 + CIDR 白名单 + 默认 21118。

→ 这正好解释了你的痛点，也说明 **LDesk 的差异化就是「无账号 + 批量分发 + 校验续传」**，而 lanDesk 那套
「加密钥 + 公钥集合 + 逐台撤销」比它的"每台设口令"更省事。
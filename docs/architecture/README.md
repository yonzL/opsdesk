# 工作原理

[← 文档索引](../README.md)

opsDesk 只有两个角色在说话：你面前的**控制端**和工控机上的**被控端**。中间没有服务器，没有账号系统，也没有中继。本文按“从双击到看见画面”的顺序讲清楚发生了什么。

## 本部分

- [总览](README.md)：本页
- [host 执行器契约](host-backend-contract.md)：消息责任划分、17 个 backend 方法、路径安全、验收判据
- [分层与消费边界](protocol-layering.md)：谁能依赖谁
- [协议调用方式](protocol-usage.md)：连接、通道、消息收发

## 拓扑

```mermaid
graph LR
  subgraph 运维电脑
    UI[控制端界面 opsdesk-ui]
    CC[客户端会话 opsdesk-client-core]
    NET1[传输 opsdesk-net]
  end
  subgraph 工控机
    NET2[传输 opsdesk-net]
    SVC[被控端会话 opsdesk-service]
    CAP[抓屏 + H.264 编码]
    IN[键鼠注入]
    INBOX[inbox 目录]
  end
  UI --> CC --> NET1
  NET1 <-->|QUIC / TLS 1.3 / ALPN aerlyn/4| NET2
  NET2 <--> SVC
  SVC --> CAP
  SVC --> IN
  SVC --> INBOX
```

两端跑的是**两个不同的可执行文件**：控制端 `opsdesk-client.exe`（有界面），被控端 `opsdesk-host.exe`（常驻服务）。两者封装在**同一个发布包**里，被控端是绿色安装：解包后跑 `1-install-host.bat` 注册服务，控制/监视公钥、inbox、端口写在 `keys\` 与 `state\` 里。为什么必须成对发布：两端 `proto_version 400` 与 ALPN `aerlyn/4` 必须一致，分开发就会出现一端新一端旧、直接拒连。两条链路（分发和会话）共用同一个 QUIC 连接。

## 一次连接里的六步

1. **找路**：控制端从通讯录读出 `IP:端口`（缺省 `21118`），发起 QUIC 握手。静态 IP 是前提——没有发现协议，也不需要。
2. **认证**：客户端用它选中的私钥（ed25519）与自己的公钥指纹声明身份；服务端在握手阶段收到指纹，**按自己配置的角色表裁决**：指纹绑的是 `control` 就给画面 + 键鼠 + 文件，绑的是 `monitor` 就给画面，没绑就拒。裁决发生在服务端，客户端无法声明“我要管理员”。
3. **校验服务端**（SSH 风格）：第一次连某台机器，弹窗显示它的主机密钥指纹（`SHA256:...`）与 `IP:端口`，三个选择——接受并记住 / 连接一次 / 取消（形态参照 `ref/WinShun_20261116_014150.png` 的 SSH 客户端确认框）；记住的写进 `known_hosts`，之后每次静默比对。**指纹变了就红色告警并拒绝连接**，不给“继续”，必须人工删掉那条记录才能重连。
4. **定协商参数**：`proto_version 400` 与 ALPN `aerlyn/4` 必须一致，否则直接拒绝，避免新旧版本说出互不兼容的帧。随后 `VideoConfig` 一次性交换分辨率、编码参数、码率上限。
5. **开平面**：八条平面——控制面（`control`，双向）、输入面（`input`）、视频面（`video`）、文件面（`file`）、光标（`cursor`）、音频（`audio`）、反馈（`feedback`）、剪贴板（`clipboard`），按用途各占一条 QUIC 流。每条流外层套 `u32` 长度前缀。
6. **进入稳态**：视频帧持续下行，键鼠事件上行。产品路径的存活判定是控制端每拍发 `Ping`、HUD 显示 RTT；`ClientSession` 提供的 `Heartbeat`/`Watchdog`/`Resume` 目前只有库实现与测试，产品会话未接。[已知问题](../known-issues.md) 里的“断线重连不做会话恢复”指的就是这一块。

## 五层分工

| 层 | 在哪 | 管什么 | 不管什么 |
|---|---|---|---|
| L0 线格式 | `aerlyn-wire` | 帧的字节布局、长度前缀、魔数、字段编码 | 任何 IO |
| L1 协议引擎 | `aerlyn-wire` | 握手状态机、编解码参数、会话对象、分片重组、超时 | 网络、线程、Windows API |
| L2 传输 | `opsdesk-net` | QUIC 连接（quinn）、TLS 1.3、ALPN、八平面复用、写队列 | 业务语义 |
| L3 参考宿主 | `opsdesk-service` / `opsdesk-client-core` | 被控端 `HostSession`（握手、`VideoConfig`、抓屏调度、注入、文件落盘）、客户端 `ClientSession` + 心跳/watchdog | 画界面 |
| L4 界面 | `opsdesk-ui` | 窗口、通讯录、推送、两栏传输、会话窗、审计展示 | 协议细节 |

分层的实际意义：`aerlyn-wire` 是纯逻辑、可单测、不依赖操作系统，将来换传输（比如从 QUIC 换到别的）只动 L2；抓屏与编码在 `opsdesk-media` / `opsdesk-codec`，与协议解耦。这也是[分层与消费边界](protocol-layering.md)定下的契约：`aerlyn-wire` ≠ 完整协议。

## 视频怎么走

这里和“全屏指纹 + 视频流”的做法不同：**opsDesk 用真正的 H.264 编码帧**，不做屏幕差分。

```mermaid
graph LR
  A[桌面采集 BGRA8] --> B[H.264 编码 Media Foundation]
  B --> C[分片 + 视频平面]
  C --> D[QUIC]
  D --> E[客户端 H.264 解码]
  E --> F[渲染到会话窗]
```

- 采集与编码在 `opsdesk-media`（Windows Media Foundation 的 `encode_h264_samples` / `decode_h264_mp4`）。
- 编解码适配层在 `opsdesk-codec`：V4 线格式，BGRA8 输入，backend 目前是 ffmpeg 进程。
- 为什么不用差分：工控机上常见浏览器刷新、曲线动画、滚动文本，差分在这些场景下补丁面积接近全屏，带宽反而更差；H.264 在硬件上还有免费加速。
- 首帧必须是 IDR，否则客户端从头花屏——这条已经写进实现（第一帧强制关键帧）。码率上限由 `VideoConfig` 协商，避免把 0.5–0.8 MB/s 的链路打满。

## 分发怎么走

分发**不走视频平面**，它有自己的 `file` 平面和独立的文件流程：

1. 控制端对源文件算 SHA-256（只算一次）。
2. 对每台目标并行建会话（并发 1–4，可配），先发文件元信息，被控端比对本地已有副本。
3. 相同就跳过；不同就按块续传（断点位置由已收字节决定），最后整体校验 SHA-256。
4. 哈希不符的台重发；重发只针对失败的台，已成功的台不再碰。
5. 结果写进推送日志与审计，界面显示每台的完成/失败/跳过。

这套流程的依据是现场带宽：50 台 × 500 MB 在 0.5–0.8 MB/s 下，任何“全部重来”的设计都不可接受，所以续传和“只重发失败”是底线而不是优化项（决策 D1–D13）。

## 代码目录

| 路径 | 内容 |
|---|---|
| （外部）`aerlyn-wire` | 协议基座 L0/L1：帧格式、握手、会话、分片、超时、音视频数据结构。**不在本仓库**，按 `git = "ssh://git@github.com/yonzL/Aerlyn.git", tag = "v1.2.2"` 消费 |
| `crates/opsdesk-net/` | L2 传输：quinn + TLS 1.3 + ALPN `aerlyn/4`，平面复用 |
| `crates/opsdesk-service/` | 被控端协议侧：握手、`VideoConfig`、八平面、文件流、审计。ABR、在途窗口、准入只在 `HostSession` 参考路径；生产入口 `HostRuntime` 尚未接入 |
| `crates/opsdesk-client-core/` | 客户端会话；`Heartbeat`/`Watchdog`/`Resume` 是库实现，产品路径（`opsdesk-client` 的 `link.rs`）暂未接入 |
| `crates/opsdesk-media/` | Windows Media Foundation H.264 编解码 |
| `crates/opsdesk-codec/` | V4 编解码适配（ffmpeg 进程后端） |
| `crates/opsdesk-ui/` | gpui 界面：主窗、推送窗、两栏、会话窗、密钥、设置 |
| `crates/opsdesk-lan/` | 局域网探针 `lan_probe`（联调工具，不是产品路径） |
| `apps/opsdesk-client/` | 控制端可执行入口：界面 + CLI 调试子命令 |
| `apps/opsdesk-host/` | 被控端可执行入口：服务宿主 + 抓屏/注入代理 + `--apply-upgrade` 自替换；`--agent-serve` 是 `opsdesk-client` 侧的联调简化入口 |
| `apps/opsdesk-realtime/` | 实时链路验证程序 |
| `apps/opsdesk-bench/` | 编码/传输基准测试 |

## 和成熟商用产品的差别

| 维度 | 成熟商用产品 | opsDesk |
|---|---|---|
| 寻址 | 6 位控制码 + 中转服务器 | 静态 IP 直连，缺省 UDP `21118` |
| 身份 | 配对码 + 服务器账号 | ed25519 公钥指纹，无账号 |
| 传输 | QUIC（自研中继协议） | QUIC + TLS 1.3 + ALPN `aerlyn/4`（`quinn`） |
| 主用途 | 通用远程桌面 | 局域网批量分发 + 远程会话 |
| 分发 | 复制粘贴文件 | 独立 `file` 平面：SHA-256、续传、只重发失败 |

## 为什么要有这份文档

因为“能用”与“知道为什么这样设计”是两件事。后面四篇（[使用](../guide/README.md)、[部署](../development/deploy.md)、[安全](../development/security.md)、[限制](../known-issues.md)）都建立在这一篇的分层与流程上。
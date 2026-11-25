# opsDesk 产品文档

[← 返回仓库 README](../README.md)

opsDesk 是局域网工控机的运维台：**批量文件分发为主，远程会话为辅**。没有账号、没有公网中转、没有中转服务器——控制端直连被控端的 `IP:端口`，密钥做身份，能力位做权限。底层协议基座是 **Aerlyn Wire**（crate `aerlyn-wire`）。

这套文档写给三类人：现场运维、负责铺开和交接的部署者、改代码的开发者。体例参考成熟同类产品的文档结构（每篇一个主题、讲清“为什么”），事实全部来自本仓库的代码与 [`docs/22`](../docs/22-user-stories.md)–[`docs/67`](../docs/67-product-description.md)。

## 文档地图

| 文档 | 你会在这里找到 |
|---|---|
| 协议规范（**外仓**） | Aerlyn Wire 1.1.0 正式规范，在独立协议库 `git@github.com:yonzL/Aerlyn.git` 的 `docs/protocol.md`。传输契约、八平面线格式、握手与恢复、编码协商、文件/剪贴板/音频/反馈、control 注册表、错误码、超时预算、不变量。本仓库以 git 依赖（tag `v1.1.0`）引用，不保存副本 |
| [工作原理](architecture.md) | 一次连接里发生了什么、协议分层、视频与分发链路、代码目录 |
| [使用指南](usage.md) | 主窗口、右键菜单、推送、两栏传输、远程会话、密钥设置 |
| [部署](deploy.md) | 被控端装在哪、端口与防火墙、数据目录、批量铺开 50 台 |
| [构建](building.md) | 依赖、离线 registry、构建与 release 命令、常见报错 |
| [开发与测试](development.md) | crate 职责、测试怎么跑、隐藏的 CLI 调试入口、三条 UI 铁律 |
| [安全](security.md) | 威胁模型、ed25519 密钥、两把密钥与角色、SSH 式主机密钥确认、审计边界 |
| [已知限制](limitations.md) | 现在能用到哪一步、明确不做的事、性能数字的口径 |
| [Windows 平台](windows.md) | 运行身份、抓屏、UAC 与锁屏、多屏、输入注入、常见问题 |

## 三个名字别搞混

| 名字 | 指什么 |
|---|---|
| **opsDesk** | 产品与仓库。界面、分发、通讯录、审计都在这一层 |
| **Aerlyn Wire** | 协议基座（crate `aerlyn-wire`）：线格式、握手、编解码、会话引擎。只做纯逻辑，不含 IO 与 Windows API |
| **opsdesk-\*** | 支撑 crate 与可执行文件（`opsdesk-net`、`opsdesk-ui`、`opsdesk-client` 等）。协议库改名时它们保持不变 |

两个可执行文件：控制端 `opsdesk-client.exe`（有界面），被控端 `opsdesk-host.exe`（常驻服务）。它们封装在**同一个安装包**里，安装时选角色；被控端的角色与公钥指纹在安装时配好。

> **命名口径**：本文档集按“产品是 opsDesk、Aerlyn 是协议基座”写。仓库里的 [`docs/61`](../docs/61-naming.md) 仍记着“仓库/产品 `Aerlyn`”，那是上一轮的口径，尚未回写；读代码时以 crate 名（`aerlyn-wire` 是协议库，`opsdesk-*` 是产品）为准。

## 建议的阅读顺序

- **现场运维**：[使用指南](usage.md) → [已知限制](limitations.md)。先知道哪些按钮今天能按、哪些还不能。
- **负责铺开的人**：[部署](deploy.md) → [安全](security.md) → [Windows 平台](windows.md)。
- **改代码的人**：[工作原理](architecture.md) → [构建](building.md) → [开发与测试](development.md) → 协议规范（线格式权威，在协议库 `github.com/yonzL/Aerlyn` 的 `docs/protocol.md`）→ [`docs/65`](../docs/65-aerlyn-wire-requirements-from-code.md)（需求条款与代码追溯）。

## 先把五个词说清楚

| 词 | 意思 |
|---|---|
| 控制端 | 运维人员面前的电脑，跑 `opsdesk-client` 的界面。发起分发、会话、传输。 |
| 被控端 | 工控机上的常驻服务（`opsdesk-host.exe`）。监听 UDP `21118`，按安装时绑定的密钥角色裁决每个请求。 |
| 通讯录 | 控制端的主窗口：分组 + 主机（名字、`IP:端口`、密钥、备注）。存在 `book.json`。 |
| 角色 | 被控端在安装时把两把公钥分别绑成 `control`（可操作）和 `monitor`（只看画面）。客户端只保管密钥名与私钥路径，**改不了权限**。 |
| 审计 | 控制端本地按天写的 JSON 行日志，记“谁在什么时候用哪把密钥连了哪台、结果如何”，保留 90 天。 |

## 当前状态（请先读这里）

这份文档描述的是**产品设计与可验证的实现**，两者之间还有缺口，缺口都写在[已知限制](limitations.md)里。截至 2026-11-21：

- 协议基座 **Aerlyn Wire 1.0.0**（tag `v1.0.0`）已冻结；工作树 1.1.0 在其上增加双向文件流，`proto_version 400`、ALPN `aerlyn/4` 不变。
- 产品层按 [`docs/64`](../docs/64-client-host-product-plan.md) 重建，**M3 结束才有第一个可用品**（画面 + 键鼠）；安装包（一个包同时装两端）尚未发布。
- 主窗口、通讯录、密钥、复制分发、审计已有实现与 **173 个 UI 层单测**；会话窗 / 推送窗 / 两栏传输窗只能靠 `AERLYN_*_DEMO` 环境变量打开，右键菜单已实现但**还没挂到入口**。
- 两端还没拆成两个可执行文件：被控端暂由 `opsdesk-client.exe --agent-serve` 提供，且只监听 `127.0.0.1`，**局域网里还连不上**——这是接通 M3 前必须先改的一条。

## 现场数字（文档里反复用到）

| 项 | 值 |
|---|---|
| 被控机数量 | 200 台，静态 IP，一级分组 |
| 一次批量分发 | 约 50 台 × 500 MB = 25 GB/月 |
| 实测链路 | 0.5–0.8 MB/s（满速约 4 MB/s） |
| 单台 500 MB | 约 11–17 分钟 |
| 4 台并发 | 约 2.3 小时 |
| 远程会话 | 单次约 20 分钟，最多 4 个窗口 |
| 审计保留 | ≥ 90 天，单文件 100 MB 分片 |
| 默认端口 | `21118`（可逐台改） |

## 和其他文档的关系

- 产品视角的一页纸：[`docs/67`](../docs/67-product-description.md)。
- 需求与决策的原始依据：[`docs/22`](../docs/22-user-stories.md)（22 条用户故事）、[`docs/23`](../docs/23-requirement-analysis.md)（真需求/伪需求）、[`docs/25`](../docs/25-decisions.md)（全部已定决策）。
- 协议规范：**在协议库** `git@github.com:yonzL/Aerlyn.git`（`docs/protocol.md`）——Aerlyn Wire 1.1.0 正式规范，线格式与状态机的唯一权威。本仓库以 git 依赖引用：`aerlyn-wire = { git = "ssh://git@github.com/yonzL/Aerlyn.git", tag = "v1.1.0" }`，不自带副本。
- 分层与命名：[`docs/63`](../docs/63-aerlyn-wire-layering.md)（分层契约）、[`docs/61`](../docs/61-naming.md)（命名）、[`docs/65`](../docs/65-aerlyn-wire-requirements-from-code.md)（需求条款与代码追溯）。
- 历史档案（设计过程、同类产品对比、审计记录；**不作为规范**）：[`docs/41`](../docs/41-protocol-spec-v3.md)、[`docs/45`](../docs/45-protocol-spec-v4.md)、[`docs/55`](../docs/55-aerlyn-wire-vs-upstream-direct-connect.md)、[`docs/62`](../docs/62-aerlyn-wire-doc55-implementation-audit.md)。

本文档集不含英文版。
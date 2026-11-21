# opsDesk 文档索引

本仓库是 **opsDesk 产品**（控制端 + 被控端参考实现）。协议基座 **Aerlyn Wire** 是**外部依赖**，不在本仓库：

```toml
aerlyn-wire = { git = "ssh://git@github.com/yonzL/Aerlyn.git", tag = "v1.1.0" }
```

两件事因此分开：

- **线格式、消息字段、状态机、常量、错误码、超时** → 协议库的 `docs/protocol.md`，本仓库只消费。
- **产品行为、UI、部署、Windows 边界、host 执行器** → 本仓库的 `newdocs/` 与 `docs/`。

> 一句话判断归属：**改它需要改线格式吗？** 需要 → 那是协议库的事；不需要 → 是本仓库的事。

---

## 1. 先读这里（产品权威文档）

日常开发只看 `newdocs/`，它是产品的真值：

| 文档 | 内容 |
|---|---|
| [`newdocs/README.md`](../newdocs/README.md) | 产品是什么、当前能跑到哪一步、现场数字 |
| [`newdocs/architecture.md`](../newdocs/architecture.md) | 六步连接、平面划分、五层 crate 分工、分发流程 |
| [`newdocs/usage.md`](../newdocs/usage.md) | 界面操作、入口矩阵、窗口尺寸、数据文件 |
| [`newdocs/deploy.md`](../newdocs/deploy.md) | 安装包、静默参数、服务化、50 台铺开 |
| [`newdocs/building.md`](../newdocs/building.md) | 构建、依赖锁定、profile |
| [`newdocs/development.md`](../newdocs/development.md) | crate 职责、测试命令、隐藏 CLI、三条 UI 铁律 |
| [`newdocs/security.md`](../newdocs/security.md) | 威胁模型、ed25519、known_hosts、审计边界 |
| [`newdocs/windows.md`](../newdocs/windows.md) | 抓屏、注入、SAS、DPI、服务化要补的四件 |
| [`newdocs/limitations.md`](../newdocs/limitations.md) | 七条实现缺口 + 不做清单 + 性能口径 |

## 2. 产品设计与契约（本仓库维护）

| 文档 | 内容 |
|---|---|
| [`63-aerlyn-wire-layering.md`](63-aerlyn-wire-layering.md) | 五层分层与**消费边界**：谁能依赖谁、传输运行时只在 L2 |
| [`64-client-host-product-plan.md`](64-client-host-product-plan.md) | 产品实施规划：可推倒边界、`HostBackend`/`LinkEvent` 形状、M0–M7 |
| [`68-host-backend-contract.md`](68-host-backend-contract.md) | host 执行器契约：53 条消息责任划分、17 个 backend 方法、路径安全、8 条验收判据 |
| [`67-product-description.md`](67-product-description.md) | 产品说明（面向使用方） |
| [`36-ui-requirements-spec.md`](36-ui-requirements-spec.md) | UI 需求规范：20 条冻结决策 D-UI-1…20、37 条判据 UI-01…37 |
| [`37-ui-spec-feasibility-review.md`](37-ui-spec-feasibility-review.md) | 上面那份规范逐条按 gpui-kit 源码分级（A/B/C/D） |
| [`35-aerlyn-vs-landesk-gap.md`](35-aerlyn-vs-landesk-gap.md) | 与旧项目 LDesk 的功能/UI/交付差距基线 |

## 3. 参考实现的实测记录（本仓库维护）

| 文档 | 内容 |
|---|---|
| [`48-m2-transport-verification.md`](48-m2-transport-verification.md) | 传输层 loopback + VPS 真机验证 |
| [`49-m3-codec-baseline.md`](49-m3-codec-baseline.md) | H.264/AV1 编码基线（338 / 206.5 fps） |
| [`50-e2e-1080p60.md`](50-e2e-1080p60.md) | 端到端 1080p60（clip 级 205.8 fps） |
| [`54-five-codec-baseline.md`](54-five-codec-baseline.md) | 五编码 fps 对照 |

---

## 4. 协议设计档案（**归属 Aerlyn Wire，只读**）

`docs/38`–`docs/62` 是协议库的**设计与决策档案**：版本演进（v2→v3→v4）、与上游的逐项对照、P0 优化、冻结审计、T1–T22 判据。

**它们不是线格式权威。** 线格式一律以协议库的 `docs/protocol.md` 为准；这些文件只记录"当时为什么这么定、验到了什么程度"。协议库仓库里已各自存有对应副本（45/51/52/53/65）。

| 区间 | 内容 |
|---|---|
| `38`–`39` | 与旧项目协议对照、v2 规格 |
| `40`–`47` | v3 评审、v4 规格与实施计划、workstream |
| `51`–`53` | 实现状态、规格漂移审计、T1–T22 判据矩阵 |
| `55`–`60` | 上游直连对照、P0 优化与冻结审计、候选冻结、降级回滚 |
| `61`–`62` | 命名口径、doc55 实现审计 |
| `65`–`66` | 从代码反推的需求清单、接入指引 |

改这些文件之前先问：这次改动会进协议库吗？会 → 改协议库；不会 → 只在这里加时间戳旁注，不要覆盖历史结论。

## 5. 重构期历史（只作背景）

`docs/20`–`docs/34` 是 M0–M3 期间的架构、计划、需求、进度与两次交接：

| 文档 | 内容 |
|---|---|
| [`20-current-architecture.md`](20-current-architecture.md) | 重构前架构盘点 |
| [`21-refactor-plan.md`](21-refactor-plan.md) / [`27-refactor-execution.md`](27-refactor-execution.md) | 重构计划与执行记录 |
| [`22-user-stories.md`](22-user-stories.md) / [`23-requirement-analysis.md`](23-requirement-analysis.md) / [`25-decisions.md`](25-decisions.md) | 用户故事、需求分析、决策定稿 |
| [`24-key-permission-model.md`](24-key-permission-model.md) | 密钥与权限模型 |
| [`26-session-ui-baseline.md`](26-session-ui-baseline.md) | 会话 UI 候选清单 |
| [`28-lab-environment.md`](28-lab-environment.md) | 实验环境 |
| [`29-status.md`](29-status.md) / [`30-final-status.md`](30-final-status.md) | 状态快照 |
| [`31-handoff.md`](31-handoff.md) / [`34-final-handoff.md`](34-final-handoff.md) | 两次交接 |
| [`32-remote-input-vs-landesk.md`](32-remote-input-vs-landesk.md) / [`33-landesk-reuse-plan.md`](33-landesk-reuse-plan.md) | 与旧项目的输入对比与复用计划 |

## 6. 参考与考古

| 位置 | 内容 |
|---|---|
| [`research/`](research/) | 旧项目的输入、协议、UI、视频四处源码考古 |
| [`lessons/`](lessons/) | 四篇「上游踩过的坑」：传输与会话、输入/剪贴板/文件、媒体与 QoS、通用演进 |
| [`gpui/findings.md`](gpui/findings.md) | gpui-kit 0.10.0 踩坑实测（布局、主题、组件、浮层坐标、`Tree::context_menu`、TitleBar 限制） |
| [`img/`](img/) | 界面截图与缺陷复现证据 |

---

## 7. 维护规则

1. **产品行为变了** → 改 `newdocs/` 对应那篇，并在 `newdocs/limitations.md` 增删相应缺口。
2. **线格式变了** → 去协议库改，升 tag，本仓库只改 `Cargo.toml` 的 tag 并跑 `tools/check_layering.sh`。
3. **新决策** → 进 `docs/64`（产品）或协议库的决策登记（协议），不要散落在进度日志里。
4. **过时结论** → 加时间戳旁注后保留；直接覆盖会让后来的读者失去推翻的依据。
5. 文档与代码冲突时，**以代码和协议规格为准**，然后回来修文档。

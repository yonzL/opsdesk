# LDesk 文档索引

> 从哪读起取决于你要干什么。**重构先看 A 组**。
>
> 文中的「上游 A」–「上游 E」是脱敏后的参考实现代号，与代码和路径里的 `upA`–`upE` 一一对应；映射关系属内部信息，不在文档内展开。

## A. 重构必读（当前基线）

| 文档 | 内容 |
|---|---|
| [`20-current-architecture.md`](20-current-architecture.md) | 现状架构：crate 划分、入口、UI 模块清单与行数、数据格式、技术栈约束、8 条已知问题 |
| [`21-refactor-plan.md`](21-refactor-plan.md) | 重构计划：目标目录结构、A/B/C/D 四阶段、验收判据、风险对策、明确不做的事 |
| [`gpui/findings.md`](gpui/findings.md) | gpui-kit 0.9.1 踩坑实测（布局、主题、组件行为、浮层坐标） |

## A2. 需求（重构前必读，决定做什么）

| 文档 | 内容 |
|---|---|
| [`22-user-stories.md`](22-user-stories.md) | 角色、场景、22 条用户故事（P0/P1）与验收判据 |
| [`23-requirement-analysis.md`](23-requirement-analysis.md) | 真需求 vs 伪需求、与现有代码的 gap、调整后的实施顺序、3 条待确认 |
| [`24-key-permission-model.md`](24-key-permission-model.md) | 密钥与权限模型：Veyon 调研结论（带源码行号）+ 我们的 caps 模型 |
| [`25-decisions.md`](25-decisions.md) | **需求定稿**：U/S/T/K/L/D/G 各组决策 + 明确不做清单 + 待定项 |
| [`26-session-ui-baseline.md`](26-session-ui-baseline.md) | 会话 UI 候选清单（上游 B 源码行号 + 上游 D 真相）+ 两栏传输方案，供删减 |

## B. 需求与协议（不重构也要读）

| 文档 | 内容 |
|---|---|
| [`02-requirements.md`](02-requirements.md) | 产品需求 + 25 条决策（D1–D27） |
| [`06-protocol-spec-v1.md`](06-protocol-spec-v1.md) | 四条通道、消息表、状态机、错误码、TCP 兜底 |
| [`17-address-book-scope.md`](17-address-book-scope.md) | 通讯录范围：收藏/标签/最近连接**明确不做** |

## C. 进度日志（时间顺序，越往下越新）

| 文档 | 内容 |
|---|---|
| [`03-m0-report.md`](03-m0-report.md) → [`07-m1-verification.md`](07-m1-verification.md) → [`09-m2-pipeline-report.md`](09-m2-pipeline-report.md) → [`10-m2-real-frame-report.md`](10-m2-real-frame-report.md) | M0–M2：骨架、握手、管线、真机帧 |
| [`12-m3-progress.md`](12-m3-progress.md) | **M3 全量日志**：界面重写 Round 1–19，含每次实测数据与踩坑结论 |
| [`13-m3-status.md`](13-m3-status.md) | M3 状态汇总 |
| [`14-roadmap.md`](14-roadmap.md) / [`15-roadmap.md`](15-roadmap.md) | 路线图（两版，后者更新） |
| [`16-backlog.md`](16-backlog.md) | 待办池（含布局 saga B1/B5/B6） |

## D. 参考与考古

| 文档 | 内容 |
|---|---|
| [`04-upstream-lessons.md`](04-upstream-lessons.md) | 上游（上游 B 等）源码考古结论 |
| [`address-book.md`](address-book.md) | 通讯录设计考古（5/5 证据抽查） |
| [`08-m2-upstream-notes.md`](08-m2-upstream-notes.md) | M2 上游笔记 |
| [`11-next-milestone-plan.md`](11-next-milestone-plan.md) | 里程碑计划（历史版本） |
| [`session-2026-11-12-gpui-feasibility.md`](session-2026-11-12-gpui-feasibility.md) | GPUI 可行性调研原始记录 |

## E. 环境与运维

| 文档 | 内容 |
|---|---|
| [`00-lab-environment.md`](00-lab-environment.md) | 实验环境：本机 + D1/D2 |
| [`00-ssh-setup-d1-d2.md`](00-ssh-setup-d1-d2.md) | D1/D2 的 ssh 与部署步骤 |
| [`05-build-readiness.md`](05-build-readiness.md) | 开工就绪度、技术栈定项 |

## F. 截图（`docs/img/`）

界面截图按用途命名，重构时对照"改前长什么样"要看这几张：

| 文件 | 说明 |
|---|---|
| `final-release.png` | 最终发布形态（单行主机行 + 绿点 + 只有推送按钮） |
| `row-height-30.png` | 行高 30 + 官方 tooltip 两行悬浮 |
| `dialog-final.png` | 编辑弹窗（独立窗口 + TitleBar + 无卡片标题/框线） |
| `group-menu-io.png` | 右键菜单四项（含导入/导出） |
| `probe-dialog-child.png` | 浮层坐标 bug 的最小复现证据 |

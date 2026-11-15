# opsdesk

局域网工控机运维台：**批量文件分发为主，远程会话为辅**。
无账号、无公网中转、无中转服务器 —— 控制端直连被控端 `IP:端口`，密钥做身份，能力位做权限。

> 本仓库是从 `LDesk` 重构出来的新项目。旧仓库保留为参考实现与可用发布基线。
> **先读文档再写代码**，尤其是"绝对不要重犯的三件事"。

## 目标场景

- 200 台**静态 IP** Windows 工控机，半无人值守，常年不重启；
- 运维人员 + 现场班组长使用；单次远程操作约 20 分钟，最多 4 个会话窗口；
- 每月一次批量分发：约 50 台 × 500 MB 安装包；
- 审计日志保留 90 天以上。

## 文档（按阅读顺序）

> **接手请先读 [`docs/34-final-handoff.md`](docs/34-final-handoff.md)** —— 它是最新权威交接文档：
> 当前能力表（每条带复验命令）、明确未完成的 4 项、8 个必须知道的坑、CLI 速查、文档新鲜度。
> 下表是历史设计文档，结论冲突以 31 为准。

| # | 文档 | 内容 |
|---|---|---|
| 0 | [`docs/34-final-handoff.md`](docs/34-final-handoff.md) | **最终交接（唯一权威入口）** |
| 1 | [`docs/25-decisions.md`](docs/25-decisions.md) | **需求定稿**：所有已确认决策（U/S/T/K/L/D/G 各组）+ 明确不做清单 |
| 2 | [`docs/23-requirement-analysis.md`](docs/23-requirement-analysis.md) | 真需求 vs 伪需求、13 条 gap、实施顺序 |
| 3 | [`docs/24-key-permission-model.md`](docs/24-key-permission-model.md) | 密钥与权限：Veyon 源码调研结论 + 我们的 caps 模型 |
| 4 | [`docs/22-user-stories.md`](docs/22-user-stories.md) | 22 条用户故事与验收判据 |
| 5 | [`docs/26-session-ui-baseline.md`](docs/26-session-ui-baseline.md) | 会话 UI 候选清单（RustDesk 源码行号）+ 两栏传输方案 |
| 6 | [`docs/27-refactor-execution.md`](docs/27-refactor-execution.md) | **重构执行手册**：目标结构、S0–S6 阶段、每 PR 检查表、关键数字 |
| 7 | [`docs/gpui/findings.md`](docs/gpui/findings.md) | gpui-kit 0.9.1 踩坑实测（布局/主题/浮层/异步） |
| 8 | [`docs/20-current-architecture.md`](docs/20-current-architecture.md) | 旧项目 LDesk 的现状（对照用） |
| 9 | [`docs/21-refactor-plan.md`](docs/21-refactor-plan.md) | 早期重构计划（已被 27 取代，保留推理过程） |

## 绝对不要重犯（有实测日志）

1. **不要在 `render` 里开对话框或派发动作** —— `App` 二次可变借用，窗口直接黑屏。
2. **不要在 UI 线程同步弹原生模态框** —— 用 `cx.background_spawn(...)`。
3. **不要用浮层做表单** —— gpui-component 0.9.1 的 `open_dialog`/`open_sheet` 贴右被裁、
   `deferred+anchored` 有 +50/+300 偏移；**编辑表单用独立窗口**。

## 技术栈（锁定）

`gpui-kit =0.9.1`（`gpui-pre 0.3.12` / `gpui-base 0.9.1` / `gpui-component 0.9.1`），
GUI 依赖只此一个。离线 registry 走 ustc 镜像。

技能包已随仓库带在 `.dsh/skills/`（`gpui-kit`、`gpui-kit-design-guides` 等）。

## 构建与验证

```bash
cargo build -p opsdesk-client --features ui
cargo test  -p opsdesk-ui --lib
RUSTFLAGS='-C target-feature=+crt-static' cargo build -p opsdesk-client --features ui --release
```

每个 PR 的检查表见 [`docs/27-refactor-execution.md`](docs/27-refactor-execution.md) §6。

## 状态

骨架未开始。下一步：`S0 骨架`（workspace + 日志 + 能开窗口），见 27 号文档 §5。

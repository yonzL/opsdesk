---
type: decision-record
status: proposed
date: 2026-11-16
related:
  - docs/45-protocol-spec-v4.md
  - docs/46-v4-implementation-plan.md
  - crates/opsdesk-proto/
---

# 协议立项方式：库化优先，拆仓有门槛

> 问题：要不要学 RustDesk，把协议单独立项？
> 结论：**"单独立项"应该做，"单独仓库"现在不做。** 协议要成为独立工作流（规格 + 注册表 + crate + 测试 + 负责人），
> 但 V4 还是 draft、只有一个消费者，拆仓会把草稿冻死。

## 1. RustDesk 到底怎么做的

| 事实 | 证据 |
|---|---|
| 协议类型在 `libs/base/protos/message.proto`，由 `libs/base` 生成 | `libs/base/protos/message.proto` |
| 共享网络/协议层是 `hbb_common`，**独立仓库、以 submodule 形式钉 rev** | `git submodule status` → `-fae47e0… libs/hbb_common`；`Cargo.toml:55` |
| `hbb_common` 是 workspace 成员，用 path 依赖 | `Cargo.toml:217` |
| `libs/base` 只放 RustDesk 自己用的代码，`hbb_common` 留给服务端共用 | `libs/base/Cargo.toml` 注释 |
| 采集/编码、输入、剪贴板各自是 workspace 库 | `libs/scrap`、`libs/enigo`、`libs/clipboard` 等 |
| 应用（`src/`、`flutter/`）依赖这些库，不反向依赖 | `Cargo.toml` workspace + 依赖表 |

**关键点**：RustDesk 的"协议单独"是**库边界 + submodule 仓库**，不是把协议做成一个独立产品/独立应用。
`hbb_common` 独立成仓，是因为它同时被 RustDesk 客户端、服务端和其他端共用，且需要按 rev 钉版本；
不是"协议必须单独一个 repo"。

## 2. opsdesk 现状对照

| 层 | RustDesk | opsdesk 现状 | 差距 |
|---|---|---|---|
| 协议类型 | `libs/base/protos` + `hbb_common` | `crates/opsdesk-proto`（新） | ✅ 已有库边界；缺版本策略 |
| 传输/握手 | `hbb_common` Stream | `opsdesk-ui/src/infra/{wire,agent,client}.rs` | ❌ 还在 UI crate 里 |
| 媒体/编码 | `libs/scrap` | `opsdesk-ui/src/infra/{screen,input}.rs` | ❌ 还在 UI crate 里 |
| 应用 | `src/` + `flutter/` | `apps/opsdesk-client` + `crates/opsdesk-ui` | ✅ 已分层 |
| 协议规格 | 代码为主 | `docs/39/41/45` + 注册表 | ✅ 比 RustDesk 更文档化 |
| 独立仓库 | `hbb_common` 子模块 | 无 | 现在不需要 |

## 3. 决策

### 3.1 现在做（协议单独立项）

1. **协议工作流**：规格（V4）、注册表、`opsdesk-proto`、conformance fixtures、T18–T22 验收，作为一个独立 workstream，有明确 owner。
2. **crate 边界**：
   - `opsdesk-proto`：纯 wire 类型/协商/帧头/握手/通道（已完成，68 tests）。
- `opsdesk-service` / `opsdesk-client-core`：opsdesk-proto 的两个消费者，已用内存回环跑通握手与视频协商（协议地基验证）。
   - `opsdesk-net`（M2）：QUIC/TCP、握手、流/通道、token/恢复。
   - `opsdesk-media`（M3/M4）：抓屏、5 编码适配、ABR、音频。
   - `opsdesk-session`（可选）：会话状态机、多 viewer、权限。
   - `apps/opsdesk-client` / `opsdesk-ui`：只做 UI 与编排，**不写协议**。
3. **单向依赖**：app → session → media → net → proto；禁止反向依赖。
4. **版本策略**：现在随 workspace `0.1.0`；V4 转 active 后 `opsdesk-proto` 单独 semver，协议变更必须先改规格/注册表。

### 3.2 现在不做（单独仓库）

- V4 是 draft，拆仓会把草稿冻结在独立 CI/版本里；
- 只有一个消费者（opsdesk-client），拆仓只增加跨仓 PR 成本；
- RustDesk 的教训：`hbb_common` 子模块空目录、fork 按 rev 钉、`SubnetDesk` 分支漂移——独立仓库不是免费收益。

### 3.3 拆仓门槛（满足任意 2 条再做）

1. **第二个独立消费者**：Android / Web / 第三方 / 服务端要复用协议，而不是复制。
2. **独立发布节奏**：协议 API 稳定（V4 active + 至少 2 个 minor），需要单独版本号/发布。
3. **独立 owner/CI**：协议有专属维护者与流水线，跨仓协调成本可控。
4. **依赖/编译隔离**：协议库被 UI 依赖拖慢或污染，workspace 内无法用 feature 隔离。

## 4. 行动顺序

| 阶段 | 动作 | 验收 |
|---|---|---|
| P0 | 保持 `opsdesk-proto` 为唯一协议库；规格/注册表与代码同 PR | `cargo test -p opsdesk-proto` 全绿 |
| P1 | M2 把 `wire/agent/client` 的协议部分抽到 `opsdesk-net` | app/UI 不再直接 `use infra::wire` |
| P2 | M3 把 `screen/input` 抽到 `opsdesk-media` | 媒体 crate 不依赖 gpui |
| P3 | 建 `tests/fixtures/proto4/` 与兼容矩阵 | v2/v3/v4 样本可解/可忽略 |
| P4 | 按 §3.3 评估是否拆仓 | 决策记录 + 迁移清单 |

## 5. 结论

**学 RustDesk 的是"协议库化 + 版本钉住 + 多端共用"，不是"协议必须单独一个仓库"。**
opsdesk 现在应该继续把协议从 UI 里剥出来（`opsdesk-proto` 已开始），等第二个消费者或独立发布需求出现，再按门槛拆仓。

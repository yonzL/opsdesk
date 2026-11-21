# Aerlyn

> 项目：**Aerlyn** · 协议库：**Aerlyn Wire**（crate `aerlyn-wire`）· 仓库：`aerlyn`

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

> **写代码前先读 [`docs/36-ui-requirements-spec.md`](docs/36-ui-requirements-spec.md)** —— UI 规范（定稿候选）：
> 入口矩阵、9 个窗口的控件表与状态机、空态/失败文案、28 条验收判据 UI-01…UI-28、依赖的 9 项协议变更。
> **接手调研**读 [`docs/35-aerlyn-vs-landesk-gap.md`](docs/35-aerlyn-vs-landesk-gap.md)：以代码为准复核了 34 号文档的能力表，
> 列出「文档说做了、代码没做」的 10 条差异、与 LDesk 的 6 条硬差距、aerlyn 领先的 8 条、以及 P0 修复顺序。
> **凡是 35 与 34 冲突，以 35 为准**（35 的每条都有 `文件:行`）。
> 然后读 [`docs/34-final-handoff.md`](docs/34-final-handoff.md)：能力表、8 个必须知道的坑、CLI 速查。

> **协议是一切的地基**：目标设计读 [`docs/41-protocol-spec-v3.md`](docs/41-protocol-spec-v3.md)（V3，`draft`），
> 当前权威读 [`docs/39-protocol-spec-v2.md`](docs/39-protocol-spec-v2.md)（v2，含附录 C.1 勘误）。
> v2 的定位、差距与评审依据见 [`docs/40-protocol-review-v2.md`](docs/40-protocol-review-v2.md)：
> 六维评分 3.3/10，14 条勘误随 v2 生效、21 条提案已并入 V3 设计。
> **任何协议改动先改对应规格（v2 附录 B / V3 附录 A–C 登记），再改代码。**
> 然后读 [`docs/36-ui-requirements-spec.md`](docs/36-ui-requirements-spec.md)（UI 规范，它依赖协议）。

| # | 文档 | 内容 |
|---|---|---|
| 0 | [`docs/41-protocol-spec-v3.md`](docs/41-protocol-spec-v3.md) | **协议 V3（draft，目标设计）**：JSON 控制面 + 二进制媒体面、8 通道、帧头/ack、DATAGRAM 输入、文件块级续传、会话恢复、SLO |
| 0a | [`docs/39-protocol-spec-v2.md`](docs/39-protocol-spec-v2.md) | **协议规格 v2（当前权威）**：通道/能力位/状态机/消息表/演进规则/迁移顺序；附录 C 勘误与提案 |
| 0b | [`docs/36-ui-requirements-spec.md`](docs/36-ui-requirements-spec.md) | **UI 规范（写代码前的唯一依据）**：入口矩阵、控件表、验收判据 |
| 0c | [`docs/37-ui-spec-feasibility-review.md`](docs/37-ui-spec-feasibility-review.md) | **可实现性复核**：判据按 0.9.1 源码逐条分级（A/B/C/D） |
| 0d | [`docs/38-protocol-vs-landesk.md`](docs/38-protocol-vs-landesk.md) | **协议对照**：与 LDesk 的逐层/逐消息映射与取舍依据 |
| 0e | [`docs/40-protocol-review-v2.md`](docs/40-protocol-review-v2.md) | **第 63 轮协议评审**：六维评分、P0 14 条、性能预算 B1–B10、v2.1→v3 路线图 |
| 0f | [`docs/lessons/`](docs/lessons/) | **上游考古明细**四份：传输/媒体/输入文件/通用性（94 条 + 24 需真机，带 `文件:行`） |
| 0g | [`docs/35-aerlyn-vs-landesk-gap.md`](docs/35-aerlyn-vs-landesk-gap.md) | **接手基线（第 60 轮）**：功能/UI 差距、真假实现对照、P0 顺序 |
| 0h | [`docs/34-final-handoff.md`](docs/34-final-handoff.md) | 上一轮交接（能力表按 35 号文档第 7 节读） |
| 0i | [`docs/42-v3-vs-rustdesk.md`](docs/42-v3-vs-rustdesk.md) | **V3 vs RustDesk 1.5.1**：帧率控制链路、多观看者公平性、14 项协议分层对比（带 `文件:行`） |
| 0j | [`docs/43-rtc-webrtc-assessment.md`](docs/43-rtc-webrtc-assessment.md) | **`rtc` 0.8.2 评估**：能承载 V3 消息层，但 SCTP RTO 1s 下限撑不起低延迟；0.8.2 不建议，0.21.x 可做 webrtc carrier |
| 0k | [`docs/44-v3-vs-rustdesk-vnc-rdp.md`](docs/44-v3-vs-rustdesk-vnc-rdp.md) | **五方对比**：V3 / RustDesk / VNC / RDP / Airhand；16 项分层对比 + 取各家所长（10 项已并入 V3） |
| 0l | [`docs/45-protocol-spec-v4.md`](docs/45-protocol-spec-v4.md) | **协议 1.0.0（2026-11-21 已冻结）**：五编码 VP8/VP9/H264/H265/AV1 + RAW 兜底；目标直连场景胜出或持平 Airhand；线格式已于 2026-11-21 冻结， R1–R4 之后的改动走 2.0.0 |
| 0m | [`docs/46-v4-implementation-plan.md`](docs/46-v4-implementation-plan.md) | **V4 实施计划**：M0–M6 里程碑、T18–T22 验收、`aerlyn-wire` 协议地基 + service/client 回环 + M2 传输（69 tests） |
| 0n | [`docs/47-protocol-workstream.md`](docs/47-protocol-workstream.md) | **协议立项方式**：库化优先（proto/net/media/session），拆仓有 4 条门槛；RustDesk 的真实做法对照 |
| 0o | [`docs/48-m2-transport-verification.md`](docs/48-m2-transport-verification.md) | **M2 传输验证**：quinn+TLS1.3+四平面；loopback T1–T5 + **VPS 真机**（握手 151 ms、视频 23.55 Mbps、16 MB 上行 1.7 Mbps） |
| 0p | [`docs/49-m3-codec-baseline.md`](docs/49-m3-codec-baseline.md) | **M3 编码基线**：H.264 1080p60 **338 fps**、AV1 **206.5 fps**（MF 硬件，MP4 `avc1`/`av01`）；解码腿 863/1154 fps |
| 0q | [`docs/50-e2e-1080p60.md`](docs/50-e2e-1080p60.md) | **端到端 1080p60**：H.264/AV1 per-sample **63.3/65.1 fps**（传输+解码，67fps 头寸）；含 capture 的完整串行 **36.9 fps**；`e2e_live` 1 MiB 块 + 600 帧 full-wall **69.1 fps**、steady **95.9 fps**（10s 会话；2s clip 仍 29.1；decode 非逐 sample） |
| 0r | [`docs/51-aerlyn-wire-implementation-status.md`](docs/51-aerlyn-wire-implementation-status.md) | **Aerlyn Wire 实现状态（1.0.0 已冻结）**：**316 tests**（含 opsdesk-net 12），另有 4 个 ignored 回归（95s 空闲、P0 内存、P0 QUIC、15s 心跳黑洞）；已实现 codec/媒体头/control/六平面 typed 解码/文件流/稀疏位图调度/恢复票/常驻会话/默认 8 流按平面路由 + 动态优先级 + 双向额外流/重连退避、看门狗、R3 心跳、七段签名转录与 90s keep-alive；P0 R1–R4 结构完成，1.0.0 已冻结（2026-11-21 用户批准） |
| 0s | [`docs/52-protocol-drift-audit.md`](docs/52-protocol-drift-audit.md) | **0.5.0 漂移审计**：已锁定 error/control/data-plane/FrameAck/typed 解码；T1–T22 全绿，P0 结构/回归完成；D1 七段签名、D3 视频切片、D4 在途窗口、D5 ABR、D6 SliceRecovery、D7 RTT/时钟、D8 超时/token TTL、D9 TCP 强制降级、128 KiB 读限与文件浏览三消息已关闭；docs/58 的 P0/P1 按协议库层面关闭（D1–D23 全部关闭；D21 为异步泵默认路径），P2 按 OP-6 降级关闭；1.0.0 已冻结（2026-11-21 用户批准） |
| 0t | [`docs/53-t1-t22-acceptance-matrix.md`](docs/53-t1-t22-acceptance-matrix.md) | **T1–T22 验收矩阵**：逐项判据/证据/状态；当前 **22 绿 / 0 黄 / 0 红**（T1/T2/T3/T4/T5/T6/T7/T8/T9/T10/T11/T12/T13/T14/T15/T16/T17/T18/T19/T20/T21/T22 绿），是验收输入而非冻结结论；条款缺口见 docs/58/59 |
| 0u | [`docs/54-five-codec-baseline.md`](docs/54-five-codec-baseline.md) | **五编码 1080p60 基线（T18）**：H.264 87.1 / H.265 66.9 / VP8 85.9 / VP9 77.5 / AV1 73.2 编码 fps，解码 582–1188 fps，120/120 帧；含 H.264 软件/AMF 实时与 `max_fps=30` 证据 |
| 0v | [`apps/opsdesk-realtime`](apps/opsdesk-realtime) | **实时 H.264 链路（T18 绿）**：10s 1080p60 软件 capture/encode 59.4、decode/present 59.2 fps；硬件 `h264_amf` capture/encode 60.4、decode 59.3、present 59.1 fps，复跑 59.1–59.3、预热 201–214 ms；`h264_mf` 不稳定仅作对照；`--present window` 已接 Win32 DIB 窗口；`--audio on` 已接 Opus/RED 抖动缓冲，本地 10 s p95 71 ms、A/V 漂移 -9.5 ms；T20 已用应用层 200 ms 抖动 + 10% 丢帧 + RED 恢复 + `--av-sync` 验证（p95 69 ms、A/V -10.5 ms、视频 60.6 fps） |
| 0w | [`docs/56-p0-optimization-status.md`](docs/56-p0-optimization-status.md) | **P0 优化状态（0.5.0 → 1.0.0）**：版本三元组/冻结边界、P0-0～P0-5；R1 配置与本地出口完成，R3 心跳 15s 黑洞已验，R4 2 RTT 结构完成，R2 默认多流完成；WAN 数据仅参考 |
| 0x | [`docs/57-p0-freeze-audit.md`](docs/57-p0-freeze-audit.md) | **P0-5 冻结审计**：1.0.0 已冻结（2026-11-21 用户批准，tag `v1.0.0`）；D1–D23 与文件浏览三消息按协议库层面关闭（D21 异步泵默认路径；D12 协议层、D13 `BroadcastHost`），P2 按 OP-6 降级关闭；T1–T22 22/0/0 只证明验收闭环；WAN 仅适用性参考 |
| 0y | [`docs/59-freeze-candidate-plan.md`](docs/59-freeze-candidate-plan.md) | **1.0.0 冻结准备路线**：P0 正确性（D1–D9 与文件浏览三消息已关闭；FileGet/FileList/FileCancel）→ P1 接线 → P2 质量 → OP 修复/复审；用户未批准前不冻结 |
| 0z | [`docs/61-naming.md`](docs/61-naming.md) | **命名与迁移**：仓库/产品 `Aerlyn`、协议库 `Aerlyn Wire`（`aerlyn-wire`）；只有协议库改名，`opsdesk-net`/`service`/`client-core` 等支撑 crate 与 `apps/opsdesk-*` 保持原名 |
| 0za | [`docs/63-aerlyn-wire-layering.md`](docs/63-aerlyn-wire-layering.md) | **分层契约**：L0/L1 wire/engine、L2 transport、L3 reference host、L4 product；依赖方向、wire 保证 vs reference host 要求、`MessageIo`/`Transport` 分层边界（已迁移） |
| 0zb | [`docs/65-aerlyn-wire-requirements-from-code.md`](docs/65-aerlyn-wire-requirements-from-code.md) | **代码反推需求规格（0.5.0 工作树）**：边界、不变量、AW-REQ 需求组、代码证据与验收命令；不从旧规格的计划项推断 |
| 0zc | [`docs/66-aerlyn-wire-usage.md`](docs/66-aerlyn-wire-usage.md) | **Aerlyn Wire 使用说明**：MessageIo 适配、握手/恢复、控制面、可靠/DATAGRAM 视频、文件/剪贴板/音频、错误与限制 |
| 0zd | [`docs/67-product-description.md`](docs/67-product-description.md) | **产品说明**：定位、角色与场景、五大能力与验收口径、9 个窗口的入口矩阵、工作方式、技术底座、明确不做、当前状态；体例参考 Airhand README |
| 0ze | [`newdocs/README.md`](newdocs/README.md) | **产品文档集（opsDesk）**：工作原理 / 使用 / 部署 / 构建 / 开发与测试 / 安全 / 限制 / Windows 共八篇，中文；产品是 opsDesk，Aerlyn Wire 是协议基座 |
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

第 60 轮：`infra/` + `state/` 已可用且 **173 个单测全绿**（协议、密钥裁决、抓屏、注入、续传、
分发调度、传输队列、审计轮转都有测试）；`window/` 有 6 个窗口的代码但与主界面**断了入口**：

- 会话窗 / 推送窗 / 两栏传输窗目前只能靠 `AERLYN_*_DEMO` 环境变量打开；
- 右键菜单（新增/删除/改名/导入导出/选择密钥/推送/远程控制）已实现但**挂不上去**；
- 被控端 `--agent-serve` 只监听 `127.0.0.1`，**局域网连不上**。

下一步见 [`docs/35-aerlyn-vs-landesk-gap.md`](docs/35-aerlyn-vs-landesk-gap.md) §9 的 P0 列表。

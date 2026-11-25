# 归档

按轮次编号的过程记录：当时的判断、被推翻的结论、逐轮验证数据都在里面。内容不再维护，代码路径、命令行参数与文件位置可能已经过时；查当前行为请看正文页。

这里保留它们的原因是：某个设计为什么被否决、某次实测的原始数字、以及当时踩过的坑，往往只能在这里找到。

## 被取代的快照

当时的阶段性状态，结论已被后续工作覆盖。

- [29 状态](29-status.md) · [30 最终状态](30-final-status.md) · [31 交接](31-handoff.md)
- [32 远程输入对照](32-remote-input-vs-landesk.md) · [33 复用 LDesk 的计划](33-landesk-reuse-plan.md) · [34 最终交接](34-final-handoff.md)
- [37 UI 规范可行性复核](37-ui-spec-feasibility-review.md)
- [51 Aerlyn Wire 实现状态](51-aerlyn-wire-implementation-status.md) · [53 T1–T22 验收矩阵](53-t1-t22-acceptance-matrix.md)
- [57 P0 冻结审计](57-p0-freeze-audit.md) · [59 冻结候选计划](59-freeze-candidate-plan.md) · [60 版本回退](60-version-downgrade-and-rollback.md)

## 协议设计与审计

协议已经外部化到 Aerlyn Wire 仓库，这里是从 v2 到 v4 的设计与对照记录。

- 规格：[39 v2](39-protocol-spec-v2.md) · [41 v3](41-protocol-spec-v3.md) · [45 v4](45-protocol-spec-v4.md)
- 评审：[38 与 LDesk 对照](38-protocol-vs-landesk.md) · [40 v2 评审](40-protocol-review-v2.md) · [42 与上游 B 对照](42-v3-vs-upstream-b.md) · [44 与 VNC/RDP 对照](44-v3-vs-upstream-b-vnc-rdp.md)
- 实施：[46 v4 实施计划](46-v4-implementation-plan.md) · [47 协议工作流](47-protocol-workstream.md)
- 审计：[52 漂移审计](52-protocol-drift-audit.md) · [55 与上游直连对照](55-aerlyn-wire-vs-upstream-direct-connect.md) · [62 实现审计](62-aerlyn-wire-doc55-implementation-audit.md) · [65 从代码反推需求](65-aerlyn-wire-requirements-from-code.md)
- 其他：[43 RTC/WebRTC 评估](43-rtc-webrtc-assessment.md) · [48 M2 传输验证](48-m2-transport-verification.md) · [49 M3 编解码基线](49-m3-codec-baseline.md) · [56 P0 优化状态](56-p0-optimization-status.md)
- 路线图快照：[58 一致性与路线图](58-aerlyn-wire-conformance-and-roadmap.md) · [58 优化简报](58-proto-agent-optimization-brief.md)

## 重构与交接

- [20 当时的架构](20-current-architecture.md) · [21 重构计划](21-refactor-plan.md)
- [22 用户故事](22-user-stories.md) · [23 需求分析](23-requirement-analysis.md)
- [26 会话窗基线](26-session-ui-baseline.md) · [27 重构执行](27-refactor-execution.md)
- [28 实验环境](28-lab-environment.md) · [35 与 LDesk 的能力差距](35-aerlyn-vs-landesk-gap.md)

## LDesk 研究

- [输入](research/landesk-input.md) · [协议](research/landesk-proto.md) · [界面](research/landesk-ui.md) · [视频](research/landesk-video.md)

## 旧的产品文档入口

- [newdocs 索引](newdocs-readme.md)：`newdocs/` 已拆进 `guide/`、`development/`、`architecture/` 和 `known-issues.md`。

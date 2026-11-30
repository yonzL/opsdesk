# opsDesk 文档

从[使用指南](guide/README.md)了解界面操作，从[开发指南](development/README.md)配置构建与部署。[架构](architecture/README.md)介绍各模块的职责与契约，[设计](design/README.md)说明界面与实现上的取舍。

本仓库是 opsDesk 产品本身：控制端、被控端、以及两者之间的会话实现。协议基座 Aerlyn Wire 是外部依赖，线格式、消息字段、状态机、常量与错误码在协议库自己的文档里。

判断一处改动属于哪边，看它是否需要改线格式：需要改线格式的属于协议库，其余属于本仓库。

## 使用指南

- [界面与操作](guide/README.md)：首次连接、主窗、会话窗、推送、两栏传输、设置
- [产品边界](guide/product.md)：面向什么场景、不做什么、部署形态

## 开发指南

- [环境与命令](development/README.md)：工具链、常用命令、测试范围
- [构建](development/build.md)：依赖锁定、profile、静态 CRT、`--features ui`
- [部署](development/deploy.md)：便携目录、安装与卸载脚本、防火墙、重启后的行为
- [性能测量](development/performance.md)：分段预算、本机回环基线、优化记录
- [Windows 平台](development/windows.md)：DPI、Session 0/1、UIPI、抓屏与注入的边界
- [安全](development/security.md)：密钥、信任建立、权限裁决、审计
- [GPUI 界面](development/gpui.md)：gpui-kit 的用法与踩过的坑
- 历史基线：[E2E 1080p60](development/perf-e2e-1080p60.md)、[五编码对照](development/perf-five-codec.md)

## 架构

- [总览](architecture/README.md)：分层、连接六步、平面划分、crate 职责
- [host 执行器契约](architecture/host-backend-contract.md)：消息责任划分、17 个 backend 方法、路径安全、验收判据
- [分层与消费边界](architecture/protocol-layering.md)：谁能依赖谁、传输运行时只在 L2
- [协议调用方式](architecture/protocol-usage.md)：连接、通道、消息收发

## 设计

- [设计原则](design/README.md)
- [界面规范](design/ui.md)：窗口结构、冻结决策、判据
- [决策清单](design/decisions.md)：每条的结论与被推翻的写法
- [命名](design/naming.md)
- [密钥与权限模型](design/permission-model.md)
- 经验沉淀：[通用性与演化](design/lessons-generality.md)、[输入剪贴板与文件](design/lessons-input-clipboard-file.md)、[媒体与 QoS](design/lessons-media-qos.md)、[传输与会话](design/lessons-transport-session.md)、[串流服务器 Sunshine](design/lessons-sunshine.md)

## 其他

- [路线图](roadmap.md)：M0–M7 判据、进度快照、剩余缺口
- [路线图 2](roadmap-2.md)：V1 收尾四条 + M10/M11 逐项判据（当前排期）
- [已知问题](known-issues.md)
- [归档](archive/README.md)：按轮次编号的过程记录，不再维护

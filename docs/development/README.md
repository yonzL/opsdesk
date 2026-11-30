# 开发与测试

[← 文档索引](../README.md)

这篇写给改代码的人：仓库怎么分、测试怎么跑、调试入口藏在哪、哪些坑不能再踩。

## 本部分

- [环境与命令](README.md)：本页
- [构建](build.md)：依赖锁定、profile、静态 CRT、`--features ui`
- [部署](deploy.md)：便携目录、安装与卸载脚本、防火墙、重启后的行为
- [性能](performance.md)：分段预算、优化记录、测量方法
- [Windows 平台](windows.md)：DPI、Session 0/1、UIPI、抓屏与注入的边界
- [安全](security.md)：密钥、信任建立、权限裁决、审计
- [GPUI 界面](gpui.md)：gpui-kit 的用法与踩过的坑
- 历史基线：[E2E 1080p60](perf-e2e-1080p60.md)、[五编码对照](perf-five-codec.md)

## 代码怎么分

| crate | 职责 | 关键入口 |
|---|---|---|
| `aerlyn-wire` | 协议基座 L0/L1，纯逻辑、零 IO | 帧格式、握手、会话、分片、超时、`MessageIo` 适配 |
| `opsdesk-net` | L2 传输 | `quinn` + TLS 1.3 + ALPN `aerlyn/4`，平面路由 |
| `opsdesk-service` | 被控端协议侧 | `HostSession`：握手、`VideoConfig`、八平面、ABR、准入 |
| `opsdesk-client-core` | 控制端会话 | `ClientSession`；`Heartbeat`/`Watchdog`/`Resume` 未接产品路径 |
| `opsdesk-media` | 采集/编码/解码 | `encode_h264_samples`、`decode_h264_mp4`、`encode_h264_mp4` |
| `opsdesk-codec` | V4 编解码适配 | ffmpeg 进程后端，BGRA8 输入 |
| `opsdesk-ui` | 界面 | 主窗、编辑窗、推送、两栏、会话、密钥、设置 |
| `opsdesk-lan` | 联调探针 | 只有 `src/bin/lan_probe.rs`，**没有 lib** |
| `apps/opsdesk-client` | 控制端可执行入口 | `run()` 的参数匹配在 `apps/opsdesk-client/src/main.rs:57` |
| `apps/opsdesk-host` | 被控端可执行入口 | 可独立运行，也可注册成 Windows 服务 |
| `apps/opsdesk-realtime` | 实时链路验证 | H.264 端到端 + 可选音频 |
| `apps/opsdesk-bench` | 基准 | 编码/传输压测 |

改动的归口：协议细节只改 `aerlyn-wire`（若必须动 L2，同时改 `opsdesk-net`）；抓屏与注入只在 `opsdesk-service` / `opsdesk-media`；界面只在 `opsdesk-ui`。这条来自 [`docs/63`](../architecture/protocol-layering.md) 的分层契约——`aerlyn-wire` 不是完整协议，也不是产品。

## 测试

cargo test -p opsdesk-ui --features ui --lib   # 188 个单测，UI 行为的真值
cargo test -p opsdesk-net           # 传输
cargo test --workspace              # 注意：`opsdesk-ui` 不开 `ui` 时编不过，见下
```

2026-11-30 实测：除 `opsdesk-ui` 外的 8 个 crate 共 **262 passed / 6 ignored**；`opsdesk-ui --features ui --lib` 是 **187 passed / 1 failed**（`defaults_are_all_monitors_and_fit`，默认屏数改成单屏后未同步）。`cargo test --workspace` 需要显式带 `--features opsdesk-ui/ui`，否则 `state/prefs.rs` 的 `use gpui_kit` 在没有 `ui` 特性时编不过。另有 4 个 `ignored` 回归（95 s 空闲、P0 内存、P0 QUIC、15 s 心跳黑洞）在 `opsdesk-net` / `opsdesk-service` 里，用 `tools/p0.sh` 单独跑；来龙去脉见 [`docs/51`](../archive/51-aerlyn-wire-implementation-status.md)。`opsdesk-lan` 的测试会碰真机端口，别在没网口的环境里跑全量。

UI 测试覆盖的是**能脱离窗口验证的逻辑**：协议解析、密钥裁决、抓屏参数、`SendInput` 调用序列、续传、分发调度、传输队列、审计轮转。它不能证明“窗口画得对”，只能证明“算得对”。

## 隐藏的 CLI 入口

`--help` 只列界面参数。下面这些是调试入口，代码里有、帮助里没有：

| 参数 | 用途 |
|---|---|
| `--push` | 走真实链路做一次分发：`--push --file X --base DIR --to a,b,c [--concurrency N]`。stdout 打一行 JSON：`{file,bytes,sha256,concurrency,done,failed,skipped,cancelled}` |
| `--perm-check` | 打印密钥表与被控端指纹的匹配情况：`--perm-check --keys keys.json --target ip:port --host-fp FP [--key-name N] [--intent control/monitor]`。它会明确告诉你“权限由服务端按公钥绑定角色决定” |
| `--agent-serve` | 起被控端（临时入口；产品形态里由 `opsdesk-host.exe` 提供）：`--agent-serve --control SHA256:... --monitor SHA256:... --inbox DIR [--port 0]`。**当前只绑 `127.0.0.1`** |
| `--agent-put` | 联调：把文件推到 `--agent-serve` 的 inbox |
| `--frame-probe` | 抓一帧看编码是否正常 |
| `--put-probe` | 文件平面单次传输探针 |
| `--input-probe` | 注入探针：验证 `SendInput` 在目标会话里是否生效 |
| `--keygen` | 生成密钥对并打印指纹 |

`--push` 与推送窗共用 `state::push_run` + `infra::local_copy`，所以它是验证分发逻辑最快的路径：不用开窗口，一行命令出 JSON。

## 日志

- 路径：`<exe 所在目录>\logs\opsdesk-client.<日期>.log`。
- 级别：`RUST_LOG`（`error`/`warn`/`info`/`debug`/`trace`），未设置时按默认级别写。
- 轮转：启动时 `sweep_old_logs` 清掉超过 **90 天**的审计与分发日志。
- 审计与推送日志是 JSON 行，一行一条，方便用 `findstr`/`jq` 过；不要改成多行格式，否则审计页和脚本一起坏。

## 三条 UI 铁律

不是风格偏好，是踩过并有日志的崩溃：

1. **不要在 `render` 里开对话框或派发动作** —— `App` 二次可变借用，窗口直接黑屏。
2. **不要在 UI 线程同步弹原生模态框** —— 用 `cx.background_spawn(...)`。
3. **不要用浮层做表单** —— `gpui-component` 的 `open_dialog` / `open_sheet` 会贴右被裁，`deferred + anchored` 有固定偏移；**编辑表单用独立窗口**（编辑窗 460×320）。

## 约定

- **协议改动先改规格**：任何协议改动都要去协议库（`git@github.com:yonzL/Aerlyn.git`）改它的 `docs/protocol.md` 再改代码，本仓库只消费 tag。线格式权威是协议库的 `docs/protocol.md`；[`docs/45`](../archive/45-protocol-spec-v4.md) 与 [`docs/65`](../archive/65-aerlyn-wire-requirements-from-code.md) 是设计档案，分层与消费契约是本仓库的 [`docs/63`](../architecture/protocol-layering.md)。
- **每个 PR 的检查表**在 [`docs/27`](../archive/27-refactor-execution.md) §6。
- **依赖只加必要的**：GUI 只有 `gpui-kit` 一栈，版本硬钉；`serde`/`anyhow`/`log` 是基础件。
- **`scripts/` 只有截图与标定脚本**：`_shot.ps1`、`_shot-all.ps1`、`_shot-screen.ps1`、`_shot-title.ps1`、`_calib-input.ps1`。没有构建脚本，构建就是 cargo 命令。
- **被控端的服务封装在 `apps/opsdesk-host/`**：`service.rs`（SCM 入口、令牌投递、巡检）、`apply_upgrade.rs`（新版本自己停服务/换文件/起服务）、`logfile.rs`（服务模式落文件）。服务不自己调 `CreateServiceW`——装卸走 `tools/1-install-host.bat` / `tools/1-uninstall-host.bat`。

## 调试远程会话

1. 本机起被控端：`--agent-serve --control <指纹> --monitor <指纹> --inbox C:\temp\inbox`。
2. 本机起控制端：换一份程序目录（避免 `book.json` 抢锁），通讯录取 `127.0.0.1:21118`。
3. 打不开画面时先看 `--frame-probe` 能否出帧，再看 `--input-probe` 能否注入——把“编码坏了”和“网络坏了”分开。
4. 局域网连不上时，先确认被控端是否还只绑 `127.0.0.1`（这一条是当前最常见的“不是 bug 的 bug”）。

下一篇：[安全](security.md)。
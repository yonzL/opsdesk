# opsDesk

局域网工控机运维台：**批量文件分发为主，远程会话为辅**。
无账号、无公网中转、无中转服务器 —— 控制端直连被控端 `IP:端口`，密钥做身份，能力位做权限。

- 目标现场：200 台**静态 IP** Windows 工控机，半无人值守、常年不重启；
- 用量：单次远程操作约 20 分钟、最多 4 个会话窗口；每月一次约 50 台 × 500 MB 的分发；
- 审计日志保留 90 天以上。

## 仓库边界

本仓库是**产品与参考实现**。协议基座 **Aerlyn Wire** 是外部依赖，不在本仓库：

```toml
# Cargo.toml [workspace.dependencies]
aerlyn-wire = { git = "ssh://git@github.com/yonzL/Aerlyn.git", tag = "v1.2.1" }
```

| 归属 | 内容 | 在哪 |
|---|---|---|
| 协议库 | 线格式、53 条消息、状态机、常量、错误码、超时、纯算法引擎 | 协议库仓库 `docs/protocol.md` |
| 本仓库 | 传输绑定、服务端编排、控制端会话、媒体、界面、部署 | 本仓库 `crates/` `apps/` |

判断归属只需一句：**改它要动线格式吗？** 要 → 去协议库；不要 → 在这里改。
`tools/check_layering.sh` 把这条规则做成了可执行检查（协议副本禁止、依赖必须是 git+tag、传输运行时只许在 `opsdesk-net`、UI 不许直接 `use aerlyn_wire`）。

## 代码结构

| 路径 | 内容 |
|---|---|
| `crates/opsdesk-net/` | L2 传输：quinn + TLS 1.3 + ALPN `aerlyn/4`，八平面绑定与优先级 |
| `crates/opsdesk-service/` | 被控端 `HostSession`：握手、视频、六平面、ABR、文件流 |
| `crates/opsdesk-client-core/` | 控制端会话、心跳、watchdog、重连恢复（心跳/watchdog/恢复目前只有库实现，产品路径未接） |
| `crates/opsdesk-media/` | Windows Media Foundation 采集与编码 |
| `crates/opsdesk-codec/` | 编解码适配（ffmpeg 进程后端） |
| `crates/opsdesk-ui/` | gpui 界面：主窗、推送、两栏传输、会话、密钥、设置 |
| `crates/opsdesk-lan/` | 局域网探针 `lan_probe`（联调工具，不是产品路径） |
| `apps/opsdesk-client/` | 控制端入口：界面 + CLI 调试子命令 |
| `apps/opsdesk-realtime/` | 实时链路验证程序 |
| `apps/opsdesk-bench/` | 编码/传输基准 |
| `apps/opsdesk-host/` | 被控端独立入口：服务宿主、会话代理、`--apply-upgrade` 替换（`--agent-serve` 是联调用的简化入口） |

## 快速开始

```bash
cargo build -p opsdesk-client-app --features ui
cargo test  -p opsdesk-ui --features ui --lib     # UI 行为
cargo test  -p opsdesk-net -p opsdesk-service     # 传输与服务
bash tools/check_layering.sh                      # 消费边界
cargo build -p opsdesk-client-app --features ui --release   # 加 RUSTFLAGS='-C target-feature=+crt-static'
```

协议库的测试在协议库自己的仓库里跑（`cargo test`，在 clone 出来的协议库目录内）。

## 文档

索引在 [`docs/README.md`](docs/README.md)：使用指南、开发指南、架构、设计四组，外加路线图与已知问题。协议基座 Aerlyn Wire 的线格式在协议库自己的文档里。

| 想干什么 | 读什么 |
|---|---|
| 装上并跑起来 | [部署](docs/development/deploy.md) |
| 了解怎么用 | [使用指南](docs/guide/README.md) |
| 知道还差什么 | [已知问题](docs/known-issues.md) |
| 改界面 | [界面规范](docs/design/ui.md) + [GPUI](docs/development/gpui.md) |
| 改被控端能力 | [host 执行器契约](docs/architecture/host-backend-contract.md) |
| 排实施顺序 | [路线图](docs/roadmap.md) |
| 看当前排期 | [路线图 2](docs/roadmap-2.md) |
| 搞清谁能依赖谁 | [分层与消费边界](docs/architecture/protocol-layering.md) |
| 查某次判断的来龙去脉 | [`docs/archive/`](docs/archive/README.md)（过程记录，不是现状权威） |

## 技术栈

`gpui-kit = "=0.10.0"` / `gpui-component = "=0.10.0"`（底层 `gpui-pre` 锁 `=0.3.12`），GUI 依赖只此一栈。
`=` 是硬钉，不要放开成 `^0.10`。离线 registry 走 ustc 镜像；`Cargo.lock` 已提交。

## 三条铁律（都有实测日志）

1. **不要在 `render` 里开对话框或派发动作** —— `App` 二次可变借用，窗口直接黑屏。
2. **不要在 UI 线程同步弹原生模态框** —— 用 `cx.background_spawn(...)`。
3. **不要用浮层做表单** —— `open_dialog`/`open_sheet` 贴右被裁，`deferred+anchored` 有固定偏移；编辑表单用独立窗口。

## 当前状态

控制端与被控端是两个独立程序。被控端可以装成 Windows 服务：服务在 Session 0 常驻，把会话代理拉进已登录的桌面会话，抓屏、注入、剪贴板、文件都在那里完成。

已交付：通讯录与分组、搜索、CSV 导入、密钥与角色、设置、审计列表、会话窗（画面、键鼠、剪贴板下行、截图、Ctrl+Alt+Del）、推送窗、两栏传输窗、`--push` 命令行分发、被控端绿色安装（`0-gen-default-keys.bat` / `1-install-host.bat` / `1-uninstall-host.bat`）与控制端装卸（`install-client.bat` / `uninstall-client.bat`）。

回归现状（2026-11-30，本机）：`cargo test -p opsdesk-ui --features ui --lib` 187 passed / 1 failed；其余 crate 266 passed / 6 ignored；`tools/check_layering.sh` → `LAYERING_OK`。`cargo test --workspace` 目前编不过——`opsdesk-ui` 不开 `ui` 特性时 `state/prefs.rs` 仍 `use gpui_kit`。本机回环 `video rate` 48–50 帧/秒，分段耗时与优化顺序见[性能](docs/development/performance.md)。

还开着的能力见[已知问题](docs/known-issues.md)。

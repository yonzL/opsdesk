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
aerlyn-wire = { git = "ssh://git@github.com/yonzL/Aerlyn.git", tag = "v1.1.0" }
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
| `crates/opsdesk-client-core/` | 控制端会话、心跳、watchdog、重连恢复 |
| `crates/opsdesk-media/` | Windows Media Foundation 采集与编码 |
| `crates/opsdesk-codec/` | 编解码适配（ffmpeg 进程后端） |
| `crates/opsdesk-ui/` | gpui 界面：主窗、推送、两栏传输、会话、密钥、设置 |
| `crates/opsdesk-lan/` | 局域网探针 `lan_probe`（联调工具，不是产品路径） |
| `apps/opsdesk-client/` | 控制端入口：界面 + CLI 调试子命令 |
| `apps/opsdesk-realtime/` | 实时链路验证程序 |
| `apps/opsdesk-bench/` | 编码/传输基准 |
| （规划）`apps/opsdesk-host/` | 被控端独立入口；当前由 `--agent-serve` 子命令代替 |

## 快速开始

```bash
cargo build -p opsdesk-client --features ui
cargo test  -p opsdesk-ui --features ui --lib     # UI 行为
cargo test  -p opsdesk-net -p opsdesk-service     # 传输与服务
bash tools/check_layering.sh                      # 消费边界
cargo build -p opsdesk-client --features ui --release   # 加 RUSTFLAGS='-C target-feature=+crt-static'
```

协议库的测试在协议库自己的仓库里跑（`cargo test`，在 clone 出来的协议库目录内）。

## 文档

产品文档以 `newdocs/` 为准，索引在 [`docs/README.md`](docs/README.md)。

| 想干什么 | 读什么 |
|---|---|
| 了解产品现在能跑到哪一步 | [`newdocs/limitations.md`](newdocs/limitations.md) |
| 改界面 | [`docs/36-ui-requirements-spec.md`](docs/36-ui-requirements-spec.md) + [`docs/gpui/findings.md`](docs/gpui/findings.md) |
| 改被控端能力 | [`docs/68-host-backend-contract.md`](docs/68-host-backend-contract.md) |
| 排产品实施顺序 | [`docs/64-client-host-product-plan.md`](docs/64-client-host-product-plan.md) |
| 搞清谁能依赖谁 | [`docs/63-aerlyn-wire-layering.md`](docs/63-aerlyn-wire-layering.md) |
| 查协议历史的来龙去脉 | `docs/38`–`docs/62`（设计档案，**不是线格式权威**） |

## 技术栈

`gpui-kit = "=0.10.0"` / `gpui-component = "=0.10.0"`（底层 `gpui-pre` 锁 `=0.3.12`），GUI 依赖只此一栈。
`=` 是硬钉，不要放开成 `^0.10`。离线 registry 走 ustc 镜像；`Cargo.lock` 已提交。

## 三条铁律（都有实测日志）

1. **不要在 `render` 里开对话框或派发动作** —— `App` 二次可变借用，窗口直接黑屏。
2. **不要在 UI 线程同步弹原生模态框** —— 用 `cx.background_spawn(...)`。
3. **不要用浮层做表单** —— `open_dialog`/`open_sheet` 贴右被裁，`deferred+anchored` 有固定偏移；编辑表单用独立窗口。

## 当前状态

主窗、通讯录、分组、搜索、CSV 导入、密钥、设置、审计列表、`--push` 复制分发可用，**173 个 UI 单测全绿**。仍然差三步才能"打开软件、双击一台机器、看到画面"：

- 会话窗 / 推送窗 / 两栏传输窗只能靠 `AERLYN_*_DEMO` 环境变量打开；
- 主机右键菜单已实现，但没有挂到主机行上；
- 被控端 `--agent-serve` 只监听 `127.0.0.1`，局域网连不上；两端也还没拆成两个 exe。

三条的修法与顺序见 [`docs/64-client-host-product-plan.md`](docs/64-client-host-product-plan.md) 的 M0–M3。

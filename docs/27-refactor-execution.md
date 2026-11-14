# 重构执行手册（交接给新项目）

> 这是**给新仓库用的第一份文档**：把 LDesk 里验证过的东西（结论、踩坑、实测数字）带过去，
> 让新项目从"知道什么不能碰"开始，而不是从空白开始。
> 配套：需求定稿 [`25-decisions.md`](25-decisions.md) · 需求分析 [`23-requirement-analysis.md`](23-requirement-analysis.md) ·
> 密钥模型 [`24-key-permission-model.md`](24-key-permission-model.md) · 会话 UI [`26-session-ui-baseline.md`](26-session-ui-baseline.md) ·
> UI 踩坑 [`gpui/findings.md`](gpui/findings.md)。

## 1. 新项目要做什么（一句话）

局域网（无账号、无中转）的**工控机运维台**：**批量文件分发为主**，远程会话为辅；
200 台静态 IP，Windows 被控端以服务方式常驻。

## 2. 从 LDesk 继承什么

| 类别 | 继承 | 说明 |
|---|---|---|
| 协议 | `ldesk-proto` 的帧定义与四条通道思路 | 已验证，别重造 |
| 传输 | `ldesk-transport` 的 QUIC/TCP + 文件收发骨架 | 有实测带宽数据支撑 |
| 被控端 | `ldesk-service` 的 SCM + `CreateProcessAsUser` + JobObject 回收 | 真机验证过 |
| 探活/可达性 | 5s TCP 探测 + 绿/灰圆点 | 简单有效 |
| 通讯录 | JSON（serde）+ CSV（csv crate），六列 | 已定稿 |
| UI 结论 | 主题 token、`h_flex/v_flex`、`ElementId` 用业务 id、行高统一 | 见 findings |
| 明确不继承 | `book_window.rs` 的 1444 行结构、`ctx_menu.rs`、`session_window.rs` 的老样式 | 重写 |

## 3. 绝对不要重犯的三件事（有实测日志）

1. **在 `render` 里开对话框 / 派发动作** → `App` 二次可变借用 → 窗口黑屏、日志刷 `RefCell already borrowed`。
   动作只在事件回调里；需要推迟用 `cx.defer_in`。
2. **在 UI 线程里同步弹原生模态框**（`GetSaveFileNameW` 等）→ 卡死。
   一律 `cx.background_spawn(async move { ... }).await`。
3. **浮层坐标**：`open_dialog` / `open_sheet` 在 gpui-component 0.9.1 里**贴右被裁**，`deferred + anchored`
   有 +50/+300 偏移。**编辑表单用独立窗口**（`open_window`），坐标才可靠。

另外两条 ctypes 味道的坑：`PCWSTR(临时Vec.as_ptr())` 是悬垂指针（导出必崩）；
`Task` 被 drop 就取消（ticker 必须存字段）。

## 4. 目标结构

```
apps/
  opsdesk-client/        控制台（GUI + CLI 子命令）
  opsdesk-agent/         被控端（SCM 服务 + 会话 agent）
crates/
  opsdesk-proto/         帧与消息
  opsdesk-transport/     连接、收发、断点续传
  opsdesk-crypto/        密钥、签名、指纹
  opsdesk-agent-core/    采集、输入注入、文件落盘
  opsdesk-ui/            界面
    app.rs               入口：init + 主题 + 打开窗口
    state/               book.rs / reach.rs / push.rs / session.rs（纯状态，可单测）
    window/book/         mod.rs / actions.rs / dialogs.rs
    window/session/      会话窗口（标题栏 + 工具条 + 画面 + 状态栏）
    window/transfer/     两栏文件传输
    component/           tree / menu / chrome（沿用 LDesk 版）
    infra/               json_io / csv_io / file_dialog / log / dev_hooks
```

**铁律**：`state/*` 不依赖 `Window`；`window/*` 不碰 `std::fs`；`infra/*` 只有 I/O。

## 5. 实施顺序（按价值，不按模块）

| 阶段 | 内容 | 验收 |
|---|---|---|
| **S0 骨架**（1 天） | 新仓库 + `cargo` workspace + 日志落文件 + 窗口能开 | `cargo build` 过；双击出窗口、写日志 |
| **S1 通讯录**（2–3 天） | JSON/CSV 读写 + Tree 渲染 + 搜索 + 右键菜单 + 编辑器（独立窗口）+ 记住窗口尺寸 + 主题三选项 | 22 条单测级别覆盖状态层；截图对照 |
| **S2 分发**（核心，5–7 天） | 并发 1–4、断点续传、SHA256、失败只重发、路径回显、离线跳过、磁盘/占用检查、`push-*.log` | 真机：50 台 × 500 MB 或等价缩小规模，记录耗时/成功失败 |
| **S3 密钥与权限**（3–4 天） | 两把公钥（控制/监视）+ `grant(caps)` + 逐消息校验 + TOFU known_hosts + LocalSystem | 监视会话收不到输入帧；密钥不匹配连前拒绝 |
| **S4 远程会话**（4–5 天） | 工具条（按 `26` 定稿）、单屏/所有屏、适应窗口/实际大小、文本剪贴板、Ctrl+Alt+Del、截图、HUD、多窗口 ≤4 单例 | 连 D1 20 分钟稳定；班组长可用 |
| **S5 两栏传输**（3 天） | 本地/远端双栏、上传下载、续传、队列、冲突三档 | 传 500 MB 中断后能续 |
| **S6 审计与轮转**（1–2 天） | `audit-*` / `push-*` 按天切（`tracing-appender` 的 rolling）、90 天清理、100 MB 切分 | 日志按天生成，过期自动删 |

> 与 LDesk 的差异：**先把分发做深（S2），再做会话（S4）**——这是需求访谈定的优先级。

## 6. 每个 PR 的固定检查表

```
[ ] cargo build -p opsdesk-client --features ui
[ ] cargo test  -p opsdesk-ui --lib
[ ] rg 'rgb\(0x' crates/opsdesk-ui/src          → 0
[ ] rg 'std::fs' crates/opsdesk-ui/src/window   → 0
[ ] 新窗口/新交互有一张截图（docs/img/）
[ ] 不改协议、不加 UI 依赖（除非 ADR）
```

## 7. 关键数字（写进验收，别拍脑袋）

- 分发：50 台 × 500 MB = **25 GB**；单台 0.8 MB/s ≈ 11 分钟；**4 并发 ≈ 2.3 小时**；
- 会话：单次 20 分钟、最多 **4** 窗口、每台单例；
- 通讯录：**200 台**、一级分组、搜索驱动；
- 日志：**90 天**、按天切、单文件 100 MB 再切；
- 审计主体：**控制端计算机名(IP) + Windows 登录名**。

## 8. 命名与迁移

- 新仓库名建议见对话结论（`opsdesk` 系列 crate 前缀随之替换）；
- 迁移方式：**新仓库从干净骨架起步**，按 §2 的表**逐模块搬**（先 proto/transport/crypto，再 agent，再 UI），
  每搬一块补一次构建+测试；**不要整体复制旧仓库**，否则 1444 行的 `book_window.rs` 会跟着过来。
- 旧仓库 `LDesk` 保留为"参考实现"，重构期间它仍是可用的发布基线。

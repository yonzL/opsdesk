# LDesk 重构计划

> 基线见 [`20-current-architecture.md`](20-current-architecture.md)。
> 目标：**不再靠"改一点试一点"推进界面**，把 UI 层整理成"一个窗口一个模块 + 一个状态来源 + 一条事件通道"。

## 0. 重构原则（先定规矩，再动手）

1. **行为不变优先**：先搬代码不改行为，重构与功能分开提交；
2. **每次只动一个窗口**：`book_window` → `push_window` → `session_window`，不并行；
3. **有产出的验收**：每一步都要 `cargo build` + `cargo test -p ldesk-ui` + 一张截图；
4. **不碰已验证的雷区**：浮层坐标、`render` 里开对话框、UI 线程阻塞 I/O（见基线第 6 节）；
5. **删掉比留着好**：废弃代码（`ctx_menu.rs`）直接删，不留"以后可能用"。

## 1. 目标结构

```
crates/ldesk-ui/src/
  app.rs                  // 入口：application().run() + init + 主题 + 打开主窗口
  state/
    book.rs               // BookState：groups + selected + filter；唯一可写入口
    reach.rs              // ReachState：探活结果 + 定时器 tick（与 UI 解耦，可单测）
    push.rs               // PushState：文件分发任务与每台主机进度
  window/
    book/
      mod.rs              // BookWindow：组装（TitleBar + 搜索 + 树 + 弹窗），不写业务
      actions.rs          // 菜单/快捷键动作 → 调用 state 的方法
      dialogs.rs          // 新增/编辑/重命名 → 独立窗口（DialogHost）
    session/mod.rs        // 远程会话窗口
    push/mod.rs           // 文件分发窗口（表格行 = 每台主机）
  component/
    book_tree.rs          // BookTree（沿用，接口不变）
    book_menu.rs          // 三个菜单构造器（沿用）
    book_chrome.rs        // TitleBar + 搜索行（沿用）
  infra/
    file_dialog.rs        // 原生文件对话框（background_spawn 包装）
    json_io.rs            // book.json 读写（serde）
    csv_io.rs             // CSV 读写（csv crate）
    log.rs                // 文件日志初始化
```

关键约束：

- **状态可单测**：`state/*` 不依赖 `Window`，只吃 `&mut self` + 纯数据；UI 只读状态、只发意图；
- **窗口不碰 I/O**：窗口只调 `state` 和 `infra`，不直接 `std::fs`；
- **动作可枚举**：`actions.rs` 里所有用户动作都是 enum 值（便于以后加键盘/命令面板）。

## 2. 分阶段（每阶段独立可交付）

### 阶段 A：拆 `book_window.rs`（最大收益）

1. 把 `book_json.rs` 拆成 `infra/json_io.rs` + `infra/csv_io.rs`，保留现有单测；
2. 抽出 `state/book.rs`（`groups` / `selected` / `filter` / `persist_expansion` / `apply_menu`），
   `book_window.rs` 只留渲染与事件绑定；
3. 抽出 `state/reach.rs`：探活从 `std::thread` + `Arc<Mutex>` 改成 `cx.background_spawn` 循环 +
   状态机（含"最近一次成功时间"），UI 只读快照；
4. 弹出表单统一走 `window/book/dialogs.rs`（独立窗口，已有实现，只搬位置）。

**验收**：`book_window.rs` ≤ 400 行；`cargo test -p ldesk-ui` 覆盖 `state/book` 与 `state/reach`；
主窗口截图与现在一致（允许像素级差异，不允许布局变化）。

### 阶段 B：`push_window` 收尾

1. 状态搬进 `state/push.rs`（任务、每台主机进度、优先/暂停/取消）；
2. 真机跑一次：`--push-ui` 向 D1 推 10 MB 文件与 100 个小文件，记录进度表行为；
3. 补测：冲突策略三档、暂停后恢复、取消未开始的主机。

**验收**：docs 里新增一节实测记录（文件数、耗时、失败重试情况）。

### 阶段 C：`session_window` 现代化

1. 颜色/尺寸改用 `cx.theme()` token（当前是早期硬编码风格）；
2. HUD（后端/codec/fps/码率/RTT）用 `h_flex` 排一行，超窄窗口下能截断；
3. 键鼠回传走 `input_hook`，与窗口焦点解耦。

**验收**：连 D1 拉流 60 秒，HUD 数值合理，键鼠可用；截图存档。

### 阶段 D：删除与收敛

1. 删 `ctx_menu.rs`；
2. `book_json.rs` 的 `default_book_path()` 与 `book_json_path()` 合并成一个 `default_book()`，
   语义：exe 目录优先 → ProgramData 迁移；
3. 清理 `book_window.rs` 里的 `LDESK_*_DEMO` 钩子，收进 `infra/dev_hooks.rs`（默认不编译进 release？先保留）。

**验收**：`cargo build --features ui` 与 `--release` 都无新增 warning；
`rg 'rgb\(0x' crates/ldesk-ui/src` 为 0；`rg 'ctx_menu' crates/` 为 0。

## 3. 不做的事（明确排除）

- 不改协议（`ldesk-proto` / `ldesk-transport`）——这块有实测数据支撑，动它风险大于收益；
- 不引入 async 运行时以外的依赖（保持 `gpui-kit` 单一 UI 依赖）；
- 不做"通用组件库"抽象，只做本产品需要的那几个窗口；
- 不恢复 `open_dialog` / `open_sheet`（浮层坐标是上游问题，等修）。

## 4. 风险与对策

| 风险 | 对策 |
|---|---|
| 拆状态时把"折叠态/选中态"弄丢 | 先写单测固定行为（`persist_expansion`、`sync` 保选中），再搬代码 |
| 探活改 async 后圆点不刷新 | 保留现有 ticker（`Task` 必须存字段，drop 即取消） |
| 搬文件导致 git 历史难追 | 纯移动的提交不带逻辑改动，一次提交只搬一个文件 |
| 重构期间用户要继续用 | 保持 `main` 分支可构建、可出 release；重构在分支上做 |

## 5. 立即可做的三件小事（半天内）

1. 删 `crates/ldesk-ui/src/ctx_menu.rs`（未注册，确认无引用后删）；
2. `book_json.rs` 合并路径函数，补一条单测：exe 目录有 `book.json` 时优先用它；
3. 把 `docs/` 里的进度日志按轮次归档成 `docs/log/`，根目录只留索引。

## 6. 验收总表

| 阶段 | 判据 | 证据形式 |
|---|---|---|
| A | `book_window.rs` ≤ 400 行；新增 state 单测 ≥ 6 条 | `cargo test` 输出 + 截图 |
| B | 真机推送 10 MB + 100 小文件成功；暂停/取消有效 | 实测记录 + 截图 |
| C | 连 D1 拉流 60s，HUD 正常 | 截图 + 日志 |
| D | 无 `rgb(0x`、无 `ctx_menu`、无新增 warning | `rg` 输出 + `cargo build` 输出 |

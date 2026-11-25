# LDesk 现状架构（重构前的基线）

> 本文是**重构基线**：只描述"现在是什么样"，不描述"应该是什么样"。
> 目标形态见 [`21-refactor-plan.md`](21-refactor-plan.md)。最后核对时间：2026-11-14。

## 1. 一句话定位

局域网远程桌面 / 文件分发，**无设备 ID、无账号、无中转服务器**：控制端直接连被控端的
`地址:端口`，首次连接用 SSH 风格的指纹确认（`known_hosts`），之后全靠证书身份。

## 2. 工作区结构

```
apps/
  ldesk-client    控制端（Master/Client）；GUI 与控制台子命令都在这一个二进制里
  ldesk-service   被控端（Host）；以 Windows 服务方式拉起桌面会话里的 agent
crates/
  ldesk-proto     协议帧定义、编解码（711 行）
  ldesk-transport QUIC/TCP 传输、文件收发、会话状态机（lib 1785 + tcp 356 + file_rx 548）
  ldesk-crypto   证书/身份（Identity::load_or_create、idgen、指纹）
  ldesk-host      被控端逻辑：屏幕采集编码（含 Media Foundation）、输入注入（SendInput）
  ldesk-master    控制端的非 UI 逻辑（连接、拉流、渲染数据准备）
  ldesk-ui        GPUI 界面层：通讯录、会话窗口、推送窗口、输入钩子、文件对话框
  ldesk-master / ldesk-ui 之间通过结构体数据交互，不共享全局状态
```

代码规模 top（行数）：`ldesk-transport/lib.rs 1785`、`ldesk-ui/book_window.rs 1444`、
`ldesk-ui/book_tree.rs 713`、`ldesk-proto/lib.rs 711`、`ldesk-service/service.rs 610`、
`ldesk-ui/push_window.rs 577`、`ldesk-host/encode/mf.rs 574`、`ldesk-client/main.rs 570`。

## 3. 二进制与入口

### `ldesk-client`（控制端，单二进制 + 子命令）

| 子命令 | 作用 |
|---|---|
| `--ui` / `--ui-push` / `--push-ui` | 打开界面（通讯录 / 推送窗口）；**无参数双击 = `--ui`** |
| `--book` / `--book-batch` / `--book-add` / `--book-import` / `--book-export` | 通讯录命令行操作（JSON/CSV） |
| `--connect` | 控制台握手 + 拉流 + 测 RTT |
| `--idgen` | 生成身份 + 打印指纹 |
| `--parse` / `--decode` | 帧解析 / 抓包解码（排障用） |

- release 用 `#![cfg_attr(windows, windows_subsystem = "windows")]`，双击不弹控制台；
- 日志写 `<exe>/logs/ldesk-client.log`；
- 默认通讯录：**优先 `<exe>/book.json`**，没有再回落 `%ProgramData%\LDesk\book.csv`（旧数据迁移）。

### `ldesk-service`（被控端，Windows 服务）

SCM 服务在 Session 0 起来，用活动控制台会话的用户令牌 `CreateProcessAsUser` 拉起桌面 agent，
agent 再用 JobObject 回收；日志 `agent-<pid>.log`。

## 4. UI 层模块（`crates/ldesk-ui`）

| 文件 | 行数 | 职责 | 状态 |
|---|---|---|---|
| `book_window.rs` | 1444 | 通讯录主窗口：TitleBar、搜索行、Tree、菜单动作分发、导入导出、可达性探活、编辑弹窗入口 | **最大、最需要拆** |
| `book_tree.rs` | 713 | `BookTree`：`TreeState` 封装、行渲染（分组 / 主机）、右键菜单挂载、可达性圆点 | 新写，结构清晰 |
| `book_json.rs` | 542 | 通讯录读写：JSON（serde）+ CSV（`csv` crate）、迁移、单测 | 清晰 |
| `book_edit.rs` | 496 | `EditSpec` + `EditPanel`：表单规格、校验（空值 / IPv4 / 端口）、事件 | 清晰 |
| `book_menu.rs` | 406 | 组件版右键菜单：`PopupMenu` + 自定义 `Action`（分组 / 主机 / 空白） | 清晰 |
| `book_chrome.rs` | ~160 | 标题栏 + 搜索行（官方 `TitleBar` / `Input` / `Button`） | 清晰 |
| `session_window.rs` | 553 | 远程会话窗口：拉流渲染、HUD、键鼠回传 | 待重构（老代码） |
| `push_window.rs` | 577 | 文件分发：选文件/目录、冲突策略、客户端多选、每台主机一行的进度表 | 重写过，待真机验证 |
| `ctx_menu.rs` | 343 | **自绘菜单（已废弃，未注册进 `lib.rs`）** | 可删 |
| `input_hook.rs` / `hotkey.rs` / `file_dialog.rs` | — | 全局键鼠钩子、热键、`comdlg32` 原生文件对话框 | 保留 |

## 5. 数据与存储

- 通讯录：`book.json`（`version: 1`，`groups[].hosts[]`，字段 `name / addr / identity / note`，分组 `open` 记折叠态）；
- CSV 六列：`分组名,主机名,IPv4地址,端口号,备注,身份`（导入按列名匹配，顺序可变）；
- 信任：`known_hosts.csv`（地址 + 指纹），首次连接确认；
- 身份：`*.bin` 私钥文件（`Identity::load_or_create`）。

## 6. UI 技术栈约束（**重构必须遵守**）

依赖锁定：`gpui-kit =0.9.1`（含 `gpui-pre 0.3.12` / `gpui-base 0.9.1` / `gpui-component 0.9.1`），
离线 registry 走 ustc 镜像。踩坑结论都记在 [`gpui/findings.md`](gpui/findings.md)，关键几条：

1. **不许臆造 API**，签名一律翻 `%USERPROFILE%\.cargo\registry\...\gpui-component-0.9.1\src`；
2. 颜色一律 `cx.theme()` token，应用层不写 `rgb(0x…)`；布局用 `h_flex()/v_flex()`，
   可收缩项补 `min_w_0()`，固定项 `flex_shrink_0()`；
3. 列表/树的 `ElementId` 用业务 id，不用下标；
4. **浮层坐标在这个版本里是坏的**：`open_dialog` / `open_sheet` 会贴右被裁，
   `deferred + anchored` 会有 +50/+300 的偏移（实测数据见 `12-m3-progress.md` Round 13/14/16）。
   因此编辑/新增表单改用**独立窗口**（`open_window`），这条在重构里不要退回去；
5. 阻塞 I/O（原生文件对话框）必须 `background_spawn`，不能占 UI 线程；
6. 不要在 `render` 里开对话框/派发动作 —— 会二次可变借用 `App` 导致窗口黑屏。

## 7. 已知问题（重构要处理的）

| # | 问题 | 位置 | 影响 |
|---|---|---|---|
| P1 | `book_window.rs` 1444 行，职责过多（窗口 + 探活 + 导入导出 + 菜单分发 + 弹窗） | `book_window.rs` | 难改、易踩坑 |
| P2 | `ctx_menu.rs` 已废弃但文件还在 | `ldesk-ui/src/ctx_menu.rs` | 误导 |
| P3 | `book_json.rs` 里 `default_book_path()` 仍指 ProgramData 的 CSV，与「exe 同目录 book.json」并存 | `book_json.rs` | 路径语义两套 |
| P4 | 推送窗口重写后未做真机推送验证 | `push_window.rs` | 功能未证实 |
| P5 | 新增主机的「分组名」是文本框不是下拉，IPv4 无输入掩码 | `book_edit.rs` | 输入体验 |
| P6 | 菜单贴窗口底部会被裁（浮层坐标问题） | `book_menu.rs` | 交互瑕疵 |
| P7 | 可达性探活 5s 一轮、结果只存在内存 | `book_window.rs` | 重启后重新探 |
| P8 | `session_window.rs` 是早期代码，未跟进新主题/token | `session_window.rs` | 风格不一致 |

## 8. 构建与验证

```bash
cargo build -p ldesk-client --features ui            # 开发构建（带控制台，便于看日志）
cargo test  -p ldesk-ui --features ui --lib          # 22 个单测
RUSTFLAGS='-C target-feature=+crt-static' \
  cargo build -p ldesk-client --features ui --release   # 发布包（当前 18.9 MB）
powershell -File scripts\_shot-win.ps1               # 截当前窗口到 %TEMP%\toolbar.png
```

界面自动化钩子（排障/截图用）：`LDESK_MENU_DEMO="host:0:0:edit"`、`LDESK_COLLAPSE_DEMO="组名"`、
`LDESK_EDIT_DEMO="gi,hi"`。

## 9. 测试与实验环境

- 单机：`127.0.0.1:21118`（agent）；
- 局域网：D1 `192.168.99.191:32180`、D2 `192.168.99.230`（ssh `dev`/`dev`，见 `00-lab-environment.md`）；
- 实测数字：回环 200 MB `--rate 4` = 3.62 MB/s，`--rate 0` = 196 MB/s；D1 链路 0.5–0.8 MB/s。

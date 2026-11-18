# opsdesk × LDesk：功能与 UI 差距调研（第 60 轮 · 接手基线）

> 调研方式：**只读**两仓源码（`D:\dev_ai\opsdesk` 14,186 行 / `D:\dev_ai\LDesk` 13,999 行 crates+apps），
> 每条结论带 `文件:行`；`docs/` 自述与代码冲突时**以代码为准**，冲突点单列在第 7 节。
> 唯一一次写操作：跑了一遍 `cargo test -p opsdesk-ui --features ui --lib`（173 passed）。
> LDesk 侧未编译验证（只读静态分析），标〔静态〕的结论请按第 10 节命令自证。

---

## 0. 三句话结论

1. **定位已经分叉，不是同一产品的新旧版本**：LDesk = 远程桌面为主（QUIC + TLS + DXGI/H.264 + 服务化）；
   opsdesk = 批量分发为主、会话为辅（TCP + 密钥 + GDI/JPEG + 单进程）。
2. **opsdesk 是"底座强、门面空"**：`infra/` + `state/` 有 173 个测试全绿且真的跑过；
   但 `window/` 里**会话窗 / 推送窗 / 传输窗 / 全部右键菜单都没有用户可达入口**，
   只能靠 `OPSDESK_*_DEMO` 环境变量打开（第 6.2 节）。今天打开 exe 能做的只有：
   看列表、双击改主机、开审计/密钥/设置。
3. **对 LDesk 的差距是"三条硬工程差"，不是全面落后**：被控端服务化（含局域网可达）、
   画面编解码管线、传输可靠性与交付物这三块 LDesk 领先且是真实现；
   而权限裁决、多屏采集、审计、设置、会话单例这几块 **opsdesk 已经领先，回归时不能丢**（第 5 节）。

---

## 1. 两个项目是什么

| 维度 | LDesk（参考基线） | opsdesk（本项目） |
|---|---|---|
| 一句话 | 局域网直连远程桌面，"拿地址就连、拿密钥就进" | 200 台静态 IP 工控机的运维台，**分发为主、会话为辅** |
| 二进制 | `ldesk-client`（含 UI）+ `ldesk-service`（SCM 服务） | 只有 `opsdesk-client`，被控端是同一 exe 的 `--agent-serve` 模式 |
| 传输 | QUIC（quinn+BBR）双流，TCP `LDSK1` 兜底；TLS 1.3 双向 ed25519 自签 | 明文 TCP，JSON 长度前缀帧 + 图像裸帧通道 |
| 画面 | DXGI 桌面复制 → Media Foundation H.264（硬编优先），实测 19.5fps/4.2Mbps | GDI `BitBlt` → JPEG q70，250ms 取一帧，实测约 5.7fps |
| 身份 | TLS 证书白名单 + 客户端 TOFU pin | ed25519 挑战应答 + 服务端按公钥绑定角色（控制/监视） |
| 权限 | `SessionRole` 只被 log，`policy` 硬编码 true —— **纸面协议** | `agent.rs` 逐请求强制，监视密钥写操作一律 `Denied` 且单测钉死 |
| 交付物 | `dist/` 两个 exe（14.4 MiB + 3.5 MiB）+ `install-service.cmd` / `install-host.ps1` / `install-client.ps1` / `build.ps1` | 无 dist、无安装脚本、无发布 profile 约定 |

---

## 2. 规模与健康度

| 指标 | opsdesk | LDesk | 说明 |
|---|---|---|---|
| Rust 行数（crates+apps，排除 spike/example） | **14,186 / 43 文件** | **13,999 / 45 文件** | 体量相当 |
| crate 划分 | 1 个 `opsdesk-ui` + 1 个 bin | 8 个 crate + 2 个 bin | opsdesk 把 proto/transport/crypto/agent 全压进 `infra/`，**与 `docs/27` 的目标结构不一致** |
| 最大单文件 | `book/mod.rs` 1098、`session/mod.rs` 1025 | `book_window.rs` 1444、`book_tree.rs` 713 | LDesk 的老毛病在 opsdesk 里已缓解 |
| 单测 | **173 个 `#[test]`，实测 `173 passed`** | 45 个，其中 **2 处编译不过**〔静态〕：`apps/ldesk-service/src/service.rs:657` 的 `ServiceConfig` 少 `allow_any`/`inbox` 字段（E0063）、`crates/ldesk-transport/src/file_rx.rs:589` 调 `sanitize` 实名 `sanitize_rel`；`transport/lib.rs` 0 测试 | opsdesk 的测试是真的资产，LDesk 的测试网已烂 |
| UI 层测试覆盖 | 15 个（book/edit 7、book/tree 4、session 4）；**9 个窗口的 mod.rs 全无测试** | 21 个（book_* 全有） | opsdesk 的 `window/*/mod.rs` 是盲区 |
| 交付物 | 无 | `dist/` 两 exe + 4 个安装/构建脚本 | 见 G6 |

---

## 3. 功能对照矩阵

判定口径：**强 / 相当 / 弱 / 各有**。带 ⚠ 的是"代码里有、但用户摸不到"。

| # | 域 | LDesk | opsdesk | 判定 |
|---|---|---|---|---|
| 1 | 协议加密 | TLS 1.3 双向 + 白名单 + 禁会话恢复（`transport/lib.rs:184-208,291`） | **明文**，全仓无 TLS 依赖 | LDesk 强 |
| 2 | 心跳/重连 | Ping 1s、10s 判死、退避重连至 30s（`transport/lib.rs:1660-1663,1879-1885`） | 无心跳；会话窗一次探测失败只写 status（`session/mod.rs:224-300`） | LDesk 强 |
| 3 | 权限裁决 | role 只 log、policy 硬编码、`accepts_input` 未接线 | 服务端逐请求强制 + 拒绝累计 + 单测（`agent.rs:161-195`） | **opsdesk 强** |
| 4 | 局域网可达 | 监听 `0.0.0.0`（QUIC UDP + TCP） | **`TcpListener::bind(("127.0.0.1", port))` 硬编码 ×2**（`agent.rs:562,603`） | **opsdesk 致命弱**（G1） |
| 5 | 采集/编码 | DXGI 优先 → GDI 回退；MF H.264 硬编；GOP 20、4Mbps、静屏判定 | GDI + JPEG q70 写死；无后端切换、无画质档 | LDesk 强（G3） |
| 6 | 多显示器 | **未实现**，`display_info` 硬编码 1920×1080 | 枚举显示器 + 包围盒 + 负坐标 + `--monitor n` 探针（`screen.rs:14-41,172-198`） | **opsdesk 强**（但 UI 只能选 0/1） |
| 7 | 键鼠回传 | **鼠标断链**：`set_remote_size` 全仓仅定义（`input_hook.rs:46`）→ 鼠标事件恒丢；键盘可通 | 钩子 + 独立输入连接 + `InputFire` 只发不等；精度脚本自动断言通过（`docs/34` 第五节） | **opsdesk 强** |
| 8 | 滚轮/中键/IME/SAS | 全无 | 滚轮 `Wheel` 变体存在但钩子不采；无 IME；SAS 是三键近似 | 一起欠账（第 8 节） |
| 9 | 剪贴板 | **0 实现**（`ClipText`/`caps::CLIPBOARD_SEQ` 无收发方） | 协议 + 服务端 + 测试都有；**UI 按钮只写状态文案**（`session/mod.rs:678-693` vs 死代码 `303-324`） | opsdesk 强（差最后一步接线） |
| 10 | 通讯录写操作 | 右键菜单三套全接线；导入/导出可用；**新增主机解析错**（2 行 spec 按 6 列解析） | 菜单构造完整但**不可达**（第 6.2 节）；新增/重命名/导入导出/选择密钥实现存在但零调用 [] | ⚠ 各有硬伤 |
| 11 | 备注持久化 | `groups_to_json` 写空串（`book_json.rs:136-141`）→ 保存丢备注 | **同一个 bug 被继承**（`book_io.rs:119,135`） | 共同债 |
| 12 | 可达性探活 | 300ms TCP 探活、5s 一轮（`book_window.rs:261-281`） | `set_reachability` 零调用 → **圆点恒灰**（`tree.rs:381-407`） | LDesk 强 |
| 13 | 批量分发 | 多主机串行循环；单机文件级并发 1–16；服务端 sha 校验 + `.part/.meta` 续传；**客户端 `resume_from` 恒 0**、无重试、目标目录不生效 | 状态机 11 测试（并发/暂停/优先/离线/只重试失败）；**窗口里选主机不可达、并发只改显示、冲突策略取出即弃、离线判定=源文件存在、磁盘检查=8GiB 常量** | LDesk 强（真链路）／opsdesk 强（调度模型） |
| 14 | 会话内两栏传输 | **无此功能**（只有会话窗"发送文件/目录"两个按钮） | 两栏 UI + 队列 + 冲突三档 + 协议改名/删除；**上传/下载走 `LocalCopyTransfer` 本地复制**（`transfer/mod.rs:415-428`）；列目录只允许 inbox 内相对路径（`agent.rs:399-414`） | opsdesk 有形态、无真管道 |
| 15 | 会话窗口 | 裸窗口、3 个自绘按钮、无标题/无主题/无单例 | TitleBar + 6 个官方 Button + HUD 8 段 + 单例 ≤4 + 缩放双档 | **opsdesk 强**（3 个按钮是假的） |
| 16 | 设置 | **无设置窗**（顶栏"设置"= `notepad.exe` 打开通讯录） | 官方 `Settings` 壳 + 交互/外观/默认密钥三组 | **opsdesk 强**（2 项空壳） |
| 17 | 审计/日志 | **无审计**；只有 `ldesk-client.log` / `agent-<pid>.log` / `service.log` | `audit-*.log` 九字段含"用的哪把密钥" + 按天切 + 90 天 + 100MB + 审计窗口 6 列表格 | **opsdesk 强** |
| 18 | 被控端服务化 | SCM 服务 + `CreateProcessAsUser` 借交互会话令牌 + JobObject 回收（`service.rs:505-523`、`host/src/session.rs:214-413`） | **无**：只有前台 `--agent-serve`，无 SCM/安装/自更新 | LDesk 强（G2） |

---

## 4. opsdesk 落后 LDesk：6 条硬差距（按影响排序）

### G1 被控端只监听回环 → **局域网根本连不上**（P0，两行代码，但是产品级）

- 证据：`crates/opsdesk-ui/src/infra/agent.rs:562` 与 `:603` 都是 `TcpListener::bind(("127.0.0.1", port))`，
  无绑定地址参数、无 `0.0.0.0`。
- 后果：README「控制端直连被控端 `IP:端口`」与 `docs/34` 的定位在代码层不成立；
  所有"局域网实测"其实都是回环。`docs/34` 也没把它列进"明确未完成"。
- 修法：`--bind ADDR`（默认 `0.0.0.0`，验收脚本显式传 `127.0.0.1`），启动日志打印实际监听地址与防火墙提示。
- 验收：`netstat -ano | findstr 21118` 显示 `0.0.0.0:21118`；从第二台机 `--frame-probe --addr 192.168.x.y:21118` 成功。

### G2 没有服务化 / 安装 / 自更新（P0，工作量最大）

- LDesk 有什么：`apps/ldesk-service`（984 行）——SCM 分发器、STOP/INTERROGATE、panic 过 FFI、
  `WTSGetActiveConsoleSessionId` + explorer 令牌 + `SetTokenInformation` + `CreateProcessAsUserW`、
  JobObject `KILL_ON_JOB_CLOSE`、`install-service.cmd` / `install-host.ps1`（含 UDP+TCP 防火墙规则）。
- opsdesk 有什么：grep `CreateService/OpenSCManager/sc.exe` **零命中**；被控端是一个前台控制台进程。
- 后果：工控机重启后没人登录就没人起 agent；`docs/25` 的 K5（LocalSystem）、G1/G2（推 agent 到
  `C:\LDesk\update\`、现场手工装并绑定公钥）全部无实现；**SAS（Ctrl+Alt+Del）也因此永远做不了**
  ——它需要 LocalSystem + `winsta0\Winlogon`。
- 修法：照 `apps/ldesk-service` 的骨架搬（已验证过），但把 `--allow` 白名单换成 opsdesk 的
  `--control-key/--monitor-key` 公钥模型；新增 `apps/opsdesk-service`。

### G3 画面链路：GDI+JPEG 落后一代，且 HUD 指标算错（P0）

- LDesk：DXGI 桌面复制（`capture/dxgi.rs`，`ACCESS_LOST` 重建、静屏判定、RowPitch 逐行拷）+
  MF H.264（`encode/mf.rs` 574 行，硬编优先、SPS/PPS 前置每个关键帧、1进1出探针选配置）；
  实测 2560×1600 **19.5fps / 4.24Mbps / 102ms**。
- opsdesk：GDI `BitBlt` + JPEG q70 写死，250ms 同步取一帧 → 约 5.7fps，且每帧落临时文件
  （`session/mod.rs:509-516`，文件名用 `len` 当版本号，字节数相同的两帧不刷新）。
- 额外缺陷：HUD 的"帧率"是 `1/单帧抓取耗时`（`session/mod.rs:564-565`），"码率"同理——
  **不是推流速率**，`docs/34` 称"HUD 真值"不成立。
- 修法（分两步，第二步才换编码）：①`Arc<RenderImage>` 直喂 + 16ms 只取最新帧（LDesk
  `session_window.rs:437-462` 已验证写法）；②DXGI + MF H.264，HUD 指标改由被控端每秒上报。

### G4 协议无加密、无心跳、无重连（P1）

- LDesk：TLS 1.3 双向认证 + SPKI 白名单 + 客户端 TOFU + 禁用会话恢复（防 48/50 次走 PSK 跳过校验）；
  Ping 1s / 10s 判死；退避重连 1,2,4,8,16→30s。
- opsdesk：明文 TCP（口令式挑战应答只防冒名，不防窃听/篡改）；无心跳；会话窗探测是一次性协程。
- 修法：先上 rustls + 自签证书（身份可复用现有 ed25519 密钥），再补 `Ping` 帧与重连状态机。
  注意：`docs/33` 已判定"不迁 protobuf"，只借信封+caps 思路——这条仍然有效。

### G5 续传缺 `.meta` → 同名不同文件会续出永久 sha 不符的坏文件（P1，小改动）

- LDesk：`.part` + `.meta(size+sha)` 才能续（`file_rx.rs:135-149`），收完比 size/sha 才 rename，
  另有启动+每小时侧车清理（`:384-414`）。
- opsdesk：只有 `.part` + 偏移（`local_copy.rs:106-118`、`agent.rs` 的 `PutStart.Accepted{received}`）。
- 修法：`PutStart` 里带 `size+sha256`，服务端落 `.meta`，不一致就删 `.part` 重传。

### G6 没有交付物（P2，但与 G2 一起做）

`docs/27` 写了 release 用 `+crt-static`，但仓库里没有 `scripts/build.ps1`、没有 dist、没有版本资源。
LDesk 侧对应物是 `scripts/build.ps1`（静态 CRT、`panic=abort`、`strip=symbols`）+ `dist/` 两个 exe。
（LDesk 踩过的坑：动态 CRT 在干净 VM 上 `0xC0000135`。）

---

## 5. opsdesk 已领先 LDesk：8 条（回归时**不要**退回去）

1. **权限服务端裁决真生效**：`agent.rs:161-195` 逐请求判角色，监视密钥所有写操作 `Denied`，
   `client.rs` 三条单测覆盖。LDesk 的 role/policy 全是纸面（`transport/lib.rs:570,554-558`）。
2. **多显示器采集/注入**：`region_for` + `EnumDisplayMonitors` + `MOUSEEVENTF_VIRTUALDESK` 归一化。
   LDesk 硬编码 1920×1080。
3. **键鼠回传真的通了**：钩子 + 独立输入连接 + `InputFire` 只发不等；`scripts/_calib-input.ps1` 自动断言
   连续三次 dx≤3px。LDesk 的鼠标是断的（G1 那条之外的另一个"参考实现其实不能跑"）。
4. **审计**：九字段含"用的哪把密钥"，按天/100MB/90 天，带 6 列审计窗。LDesk 完全没有。
5. **设置窗口**：官方 `Settings` + `SettingPage/SettingGroup/SettingItem::render`。
6. **会话单例 + ≤4 上限**：`SESSIONS` 表 + `activate_window` 聚焦 + 中文错误。
   LDesk 是"双击就起一个新进程"，无单例无上限。
7. **主题三态 + 尺寸记忆 + 单一坐标口径**：`prefs.theme` / `config.window_w/h` / `geom::map_frame_point`。
   LDesk 全硬编码 `rgb(0x…)`、四个窗口固定居中、两套坐标公式。
8. **173 个测试全绿**：LDesk 的测试网已烂到编译不过。这是接手时最该保住的资产。

---

## 6. UI 差距（逐窗口）

### 6.1 总体：opsdesk 的"壳"比 LDesk 新，但"入口"比 LDesk 少

| | LDesk 主窗口 | opsdesk 主窗口 |
|---|---|---|
| TitleBar | 官方 `TitleBar`，左本机名、右"设置"图标 | 官方 `TitleBar`，标题写死 `opsdesk`（`book/mod.rs:949-953`） |
| 工具行 | 搜索框(256px) + "推送"图标按钮 | 搜索框(256px) + "N 台" + **审计 / 密钥 / 设置** 三个按钮（`:955-1039`） |
| 列表 | `Tree` + `Button` 承载行（换取 tooltip）+ 可达性圆点 | `Tree` + `ListItem`，圆点**恒灰**（`tree.rs:336`） |
| 右键菜单 | 分组 6 项 / 主机 6 项 / 空白 4 项，**全接线** | 三套构造完整（`menu.rs:311-403`），**一个都挂不上去**（见 6.2） |
| 状态栏 | `status` 写 20 处但从不渲染 | 无状态栏（会话窗有） |

### 6.2 ⚠ 最严重的 UI 差距：四个核心窗口 + 全部写操作**没有用户入口**

`render` 只用了 `self.tree.render(...)`（`book/mod.rs:919-938`），而带右键菜单的
`tree::render_with_menu`（`tree.rs:520`）、自带 `.context_menu` 的分组行 `group_row`（`book/mod.rs:829-890`）
**都零调用**。于是：

| 功能 | 实现状态 | 用户可达入口 |
|---|---|---|
| 打开会话窗 | 实现完整（单例/上限/缩放/输入） | **仅 `OPSDESK_MENU_DEMO=host:0:0:open`**（`book/mod.rs:1079-1081`） |
| 推送窗 | 实现完整（表格/进度/日志区） | **仅 `OPSDESK_PUSH_DEMO`**（`:1091`） |
| 两栏传输窗 | 实现完整 | **仅 `OPSDESK_TRANSFER_DEMO`**（`:1088`） |
| 新增主机 / 重命名分组 | 实现完整（`open_new_host:315`、`open_rename_group:263`） | 菜单分支只打日志（`:615,632`）→ 无 |
| 导入/导出通讯录 | 实现完整（`import_book/export_book:698-771`） | 无 |
| 选择主机密钥 | 实现完整（`key_pick` + `set_host_key`） | 无 |
| 删除/上移/下移分组与主机 | Action 处理器已挂 `.on_action`（`:945-947`） | 无派发点 → 无 |
| 推送窗"选择主机" | `HostPicker` 完整（`push/mod.rs:701-818`） | `show_picker` 只写不读、`open_picker` 零调用 → **推送表格永远空/只有预选一台** |
| 双击主机 | 接的是"编辑主机"（`book/mod.rs:930-937`） | 设置里的"双击默认动作（远程控制/监视）"写了不读（`prefs.rs:78-80`） |

> 判断：这不是"少一个按钮"，而是**主界面与三个功能窗之间断了一条边**。
> `docs/34` 能力表里的"通讯录：分组/搜索/**右键菜单**/…"与"推送/传输可用"都与此冲突。
> 修这一条的性价比最高：把 `render` 换成 `render_with_menu` + 给分组行挂 `group_row` +
> 工具行补一个"推送"按钮，约 1–2 天的量，能一次性点亮 8 个功能。

### 6.3 编辑窗（opsdesk 强）

`EditPanel` 语义与 LDesk 同构（独立窗口 460×300、Enter 提交、空值拦截），但：
- 按钮是自绘 `div`（`edit.rs:441-471`），不是官方 `Button` → 无 hover/tooltip/focus 环；
- `FieldCheck::Ipv4/Port` 已实现但**没有任何 spec 用它**（`edit.rs:93-101`），地址行不做格式校验；
- 行数 bug 与 LDesk 同源：LDesk 是"2 行 spec 按 6 列解析"（`book_window.rs:643`），
  opsdesk 是新增主机的行集与编辑共用但**密钥名称可空判定靠"标签含密钥名称"字符串匹配**（`edit.rs:200-244`）。

### 6.4 推送窗（opsdesk 形态比 LDesk 好，管道是假的）

LDesk：文件行 + 分发路径（**只读不生效**）+ 冲突切换 + 客户端选择面板 + 表格（主机/进度条/%/状态/优先·暂停·取消/备注）。
opsdesk：文件行 + `选择主机（已选 N）` + `并发 N` + `冲突：覆盖/跳过/改名` + 全暂停/全取消/开始 +
三列表格（主机 110px / 进度 / 优先·暂停·重试·取消）+ 推送日志区。

差在**语义**：
- 并发按钮只改显示值，实际串行（`push/mod.rs:257-279` vs `362-375`）；
- 冲突选择取出即弃（`:188-191` 的 `_conflict`）；
- 推送日志区 `logs` 从不写入 → 恒空（`:83` vs `:560-563`）；
- 离线判定 `LocalCopyTransfer::online()` = 源文件存在（`local_copy.rs:50-53`）→ 离线清单永远空；
- 磁盘预检用 `free_bytes: 8GiB` 常量（`:40`）。
> LDesk 的对应缺陷是"分发路径不生效 + 失败不重试 + `static SKIPPED` 并发串台"。
> **两边都没做过真机 50 台/500MB 验收** —— 这是 `docs/27 §7` 里写死的关键数字，至今没兑现。

### 6.5 传输窗

opsdesk 有 LDesk 完全没有的两栏形态（`本机` / `被控端（本地模拟）`、勾选框、230px 列表、队列区、
冲突三档、重试失败）。但：
- 上传/下载是 `LocalCopyTransfer` 本地复制，落盘 `<dst>/local/<file>`（`transfer/mod.rs:415-428`）；
- `mkdir_remote` 不看 `connected`，连上也只建本地目录（`:324-341`）；
- 多选集合 `Pane::targets()` 零调用，实际一次一个文件（`:240`）；
- 工具栏没有"刷新"（`docs/26 §3` 的 7 个按钮里缺）；协议无 mkdir、无目录树、无全盘浏览（`agent.rs:399-414` 只允许 inbox 内相对路径）。

### 6.6 会话窗（opsdesk 强，但一半按钮是假的）

| 控件 | opsdesk | 真假 |
|---|---|---|
| 单屏/所有屏 | `Button "所有屏"` 切换，真改协议值 | 真（但只能选 0/1，看不了第 2 台显示器） |
| 适应窗口/实际大小 | 真双档（Contain / Fill+原始 px） | 真（`#session-frame` 缺 `overflow_hidden()`） |
| 文本剪贴板 | 只置 status `"剪贴板同步待协议接入"` | **假**（真实现 `set_clipboard_remote:303` 零调用） |
| Ctrl+Alt+Del | 同样只置 status | **假** |
| 截图 | 同样只置 status | **假**（`screenshot_remote:346` 零调用） |
| 断开 | `w.remove_window()` | 真（比 LDesk 的 `cx.quit()` 好） |
| HUD 8 段 | 目标/密钥/意图/分辨率/帧率/码率/RTT/服务端判定 | 前 5 段真，帧率与码率是"1/单帧耗时"（错） |
| 监视模式 | 标题恒"远程会话 · {target}"，工具条恒显示 | **未实现**（`docs/25` S2 要求标题标注 + 不显示工具条） |

对照 LDesk 的会话窗：裸窗口 + HUD 字符串 + 文件行 + 3 个自绘按钮（发送文件/发送目录/断开）+ 黑底画面。
→ **opsdesk 在"壳与控件规范"上明显更好，但"功能真假度"上和 LDesk 同级**（LDesk 的会话窗也没有剪贴板/缩放/全屏）。

### 6.7 密钥窗 / 审计窗 / 设置窗（LDesk 无对应物）

三窗都是 opsdesk 独有，形态可用；空壳项：
- 设置：`双击默认动作` 与 `默认密钥` 都写进 `opsdesk.json` 但**无人读取**（`settings/mod.rs:98-122,152-183`）；
  启动时 `opsdesk.json` 的 `theme` 也不读（只有 `--theme` 参数生效）。
- 密钥窗："信任目标/解绑"写的是本地内存表，连接路径不读 `known_hosts`（`state/perm.rs:151-182` 只在测试里被调）。
- 审计窗：`ts` 被拼成 `"YYYY-MM-DDT00:00:00Z"`（`book/mod.rs:557`）→ 时间永远是当天零点；
  `actor_ip` 恒 `"unknown"`（`audit_log.rs:44-48`）；`result` 由客户端本地推断而非服务端真实握手结果。

### 6.8 视觉规范

| 项 | opsdesk | LDesk | 结论 |
|---|---|---|---|
| 硬编码颜色 | `rgb(0x…)` 仅 1 处 | 多文件几十处（`book_edit.rs:36-44`、`push_window.rs:90,409`、`session_window.rs` 全窗） | opsdesk 合规 |
| TitleBar `.bg()` | 3 处用了容器 `.bg`（`book/mod.rs:950`、`session/mod.rs`、`settings/mod.rs`） | LDesk 实测结论：**`.bg()` 一加就盖掉 TitleBar 自带的渐变**（`book_chrome.rs:12-17`） | **opsdesk 踩了 LDesk 已记录的坑** |
| 自绘控件 | 编辑窗按钮 | 编辑窗按钮、会话工具条、整个 `ctx_menu.rs`（死文件，未注册） | opsdesk 更干净 |
| 空态文案 | 都有（"还没有主机"/"等待被控端画面"） | 少 | opsdesk 好 |

---

## 7. 「文档说做了、代码没做」对照表（接手第一风险）

| `docs/34` / `docs/25` 的说法 | 代码真相 | 证据 |
|---|---|---|
| 局域网控制端直连被控端 IP:端口 | 被控端只 bind `127.0.0.1` | `agent.rs:562,603` |
| 通讯录：右键菜单 可用 | 菜单构造完整但不可达 | `book/mod.rs:919` vs `tree.rs:520` |
| 批量分发：并发 1–4 | 仅 CLI (`--push`) 真并发；窗口串行 | `main.rs:128` vs `push/mod.rs:257-279` |
| 两栏传输：上传/下载/多选 | 本地复制；多选集合零调用 | `transfer/mod.rs:415-428,240` |
| 键鼠：HUD 真值（帧率/码率） | 帧率=1/单帧抓取耗时；实际 250ms/帧 | `session/mod.rs:564-565` |
| 监视模式（标题标注 + 无工具条） | 未实现 | `session/mod.rs:804-806` |
| `audit-*.jsonl` | 实际 `audit-YYYY-MM-DD.log` | `audit_log.rs:52-60` |
| 坑#10「先 SetProcessDPIAware()」 | 全仓无 DPI 调用；`scale_factor` 只写日志 | grep 无命中；`session/mod.rs:629,638` |
| 测试 172 passed | 173 个（实测 173 passed） | 本节实测 |
| README「状态：骨架未开始」 | 14k 行 / 6 个窗口 / 协议+抓屏+注入+分发 | `README.md:61` |

> 建议：**以本文为第 7 节的对照表修正 `docs/34` 的能力表**，否则下一个会话会继续按"已可用"的假设排期。

---

## 8. 两边共同继承的债（不是差距，是欠账）

1. **备注保存丢失**：`note` 序列化写空串（opsdesk `book_io.rs:119,135`；LDesk `book_json.rs:136-141`）；
   两边单测都用全空 note 的样本，所以抓不到。
2. **中文/IME 不能输入**：都用虚拟键码、不填 `KEYEVENTF_UNICODE`（opsdesk `input.rs:78-95`）。
3. **滚轮/中键**：协议有 `Wheel`，钩子不采（`input_hook.rs:216-235`）；LDesk 同样未采集。
4. **`WM_SYSKEY*` 未处理** → Alt 组合行为异常。
5. **真 SAS**：两边都是三键 `SendInput` 近似。
6. **新增主机的表单行数与解析列数不一致**（LDesk `book_edit.rs:143` vs `book_window.rs:643`；
   opsdesk 用字符串匹配"密钥名称"绕开，但没做 IPv4/端口校验）。
7. **没做过真机规模验收**：50 台 × 500 MB / 4 并发 ≈ 2.3 小时，两边都没跑过。

---

## 9. 接手后的 P0 顺序（每项带验收判据）

| 序 | 事项 | 为什么先做 | 验收判据 |
|---|---|---|---|
| **P0-1** | 点亮 UI 入口：`render_with_menu` + 分组行 `context_menu` + 工具行补"推送"按钮 | 今天 4 个功能窗用户摸不到，产品等于不可用 | 不带任何 `OPSDESK_*` 环境变量，纯鼠标能打开 会话/推送/传输 + 完成 新增主机/删除/导入导出/选择密钥 |
| **P0-2** | `--bind 0.0.0.0` + 防火墙提示 | 局域网不可连，其他验收都无意义 | 二机实测 `--frame-probe` 通；`netstat` 显示 `0.0.0.0` |
| **P0-3** | 把 `docs/34` 能力表按本文第 7 节改正 + 补"明确未完成" | 防止下一个会话按假结论排期 | 文档里不再出现"右键菜单可用/多选可用/帧率真值"这类表述 |
| **P0-4** | 推送窗语义接真：选主机可达、并发真生效、冲突策略落到 `SendSpec`、离线用 TCP 探活、磁盘用 `GetDiskFreeSpaceEx` | 分发是本项目的主功能 | 5 台虚拟机（含 1 台关机）分发：关机台标"离线未尝试"且不占并发；冲突三档行为可复现 |
| **P0-5** | 会话窗三个假按钮接线（剪贴板/CAD/截图） | 实现与协议都在，只差一行 `on_click` | 点剪贴板后被控端剪贴板内容变化；`--input-probe` 侧日志出现 `SendCad` |
| **P0-6** | 画面管线第一步：`Arc<RenderImage>` 直喂 + 16ms 只取最新 + 删临时文件 | 帧率从 5.7 → 15+ 且去掉磁盘 IO，是 G3 的低成本前置 | 会话 10 分钟无临时文件堆积；日志打印 fps ≥ 15 |
| **P0-7** | 续传补 `.meta(size+sha)` | 同名不同文件会续出坏文件（静默数据损坏） | 预置不同内容的同名 `.part` → 服务端丢弃重传，最终 sha 一致 |
| **P1** | 服务化（`apps/opsdesk-service`，抄 LDesk 骨架）→ 才能做真 SAS / 重启自恢复 | 工控机无人值守的前提 | 重启后未登录状态下 agent 在 Session 1 起来；`sc stop` 5s 内回收 |
| **P1** | TLS（rustls + 复用 ed25519 身份）+ Ping 心跳 + 断线重连 | 明文是长期风险 | 抓包无非明文；拔网线 10s 内 UI 显示断开、恢复后自动重连 |
| **P1** | 传输窗接真协议（`PutStart` 带目录、mkdir、列目录放开全盘） | 现在的"上传"是本地复制 | 会话内上传 500MB 到被控端 `C:\` 并在对端看到文件 |
| **P2** | DXGI + MF H.264；HUD 指标改被控端上报 | 画质/带宽的终局 | 2560×1600 下 fps ≥ 18、带宽 ≤ 5Mbps |

---

## 10. 复验命令（可直接粘贴）

```powershell
# 0. 构建与测试（必须先杀进程，坑#11）
cd D:\dev_ai\opsdesk
Get-Process opsdesk-client -ErrorAction SilentlyContinue | Stop-Process -Force
cargo test -p opsdesk-ui --features ui --lib      # 期望 173 passed

# 1. G1 局域网不可达（当前会证明只监听回环）
Select-String -Path crates\opsdesk-ui\src\infra\agent.rs -Pattern 'TcpListener::bind'

# 2. 6.2 的入口断链（期望：render 用的是 tree.render，不是 render_with_menu）
Select-String -Path crates\opsdesk-ui\src\window\book\mod.rs -Pattern 'tree\.render|render_with_menu|context_menu'

# 3. 会话窗三个假按钮（期望：按钮里是"待协议接入"，真实现函数零调用）
Select-String -Path crates\opsdesk-ui\src\window\session\mod.rs -Pattern '待协议接入|fn set_clipboard_remote|fn send_cad_remote|fn screenshot_remote'

# 4. 备注丢失（期望：note: String::new()）
Select-String -Path crates\opsdesk-ui\src\infra\book_io.rs -Pattern 'note: String::new\(\)'

# 5. 传输窗"上传"是本地复制（期望：LocalCopyTransfer::new + t.send("local", ...)）
Select-String -Path crates\opsdesk-ui\src\window\transfer\mod.rs -Pattern 'LocalCopyTransfer|"local"'

# 6. LDesk 的鼠标断链（参考实现其实不能跑）
Select-String -Path (Get-ChildItem -Recurse -Filter *.rs D:\dev_ai\LDesk\crates,D:\dev_ai\LDesk\apps).FullName -Pattern 'set_remote_size'
```

---

## 附：本次调研子报告（若需要更细的逐条证据）

- opsdesk 侧：CLI 全表 / 13 域功能矩阵 / 10 个窗口控件清单 / 173 测试分布 / 37 个"定义但无调用点"清单
- LDesk 侧：两个二进制 CLI 全表 / 18 域功能矩阵 / 5 个窗口清单 / 45 测试分布（含 4 处失效） / 打包发布

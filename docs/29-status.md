> ⚠️ **本文是第 29 轮快照，已被 docs/31-handoff.md 取代。**
> 保留作为阶段记录；任何结论冲突以 31 为准。

# opsdesk 进度快照（S0–S3 完成，S4–S6 待做）

> 快照时间：2026-11-15。目的：交接/续做时不用翻提交历史。

## 一、已完成并验证

### S0 骨架 ✅
- cargo workspace：`crates/opsdesk-ui`、`apps/opsdesk-client`
- 日志：`tracing` + `tracing-subscriber` + `tracing-appender`（按天切，落 `<exe>/logs/`）
- 双击启动无控制台（`windows_subsystem = "windows"`）
- 主题三档：跟随系统 / 深色 / 浅色（读 `AppsUseLightTheme`，注意值是 `0x0` 十六进制）

### S1 通讯录 ✅
- `book.json` 读写（`serde`）、CSV 导入导出（`csv` crate，兼容旧版 LDesk CSV）
- 官方 `Tree` 组件（分组=父节点、主机=子节点、行高统一、展开态复用）
- 搜索（主机名/IP/分组名，不含备注）
- 右键菜单：主机 6 项 / 分组 5 项 / 空白 4 项（组件版 `PopupMenu`）
- 独立窗口编辑器（编辑主机 / 重命名分组 / 新增主机六项表单）
- 记住窗口尺寸（`<exe>/opsdesk.json`，2 秒 ticker 比对后写盘）
- 导入导出走系统对话框，**在 `background_spawn` 里弹**（UI 线程同步弹会卡死）

### S2 分发核心 ✅
- 调度状态机 `state/push.rs`（纯状态，12 条单测）：并发 1–4、优先级、暂停/取消、只重发失败、断点续传偏移
- 执行器 `state/push_run.rs`：`trait HostTransfer`（online/facts/send）+ 假实现 5 条集成测试
- SHA256 分块流式（`infra/hash.rs`，NIST 向量测试）
- 预检 `infra/preflight.rs`：磁盘不足先拒、文件被占用拒、`%USERPROFILE%` 无交互用户兜底 `C:\LDesk\inbox`
- 分发日志 `infra/push_log.rs`：`push-YYYY-MM-DD.log` 一行一条 JSON、90 天过期判定
- 推送窗口：文件/主机/并发/冲突三档、每台一行进度 + 优先/暂停/重试/取消、推送日志面板
- 主机选择对话框：分组三态勾选 `☑▣☐` + 取消/确认；表格与选择树都显示**主机名**，悬浮看备注/IP/分组
- **真机验证**：50 MB × 3 目标、并发 2、0.86 秒、三份目标文件 SHA256 与源一致
- CLI：`--push --file X --base DIR --to a,b --concurrency N`（与界面同一套代码）

### S3 密钥与权限 🟡（模型完成，界面刚起）
- 能力位图：查看/控制/剪贴板/上传/下载/电源/截图
- `grant(目标, 钥匙) -> caps`：**权限挂在授权上而不是钥匙上**（与 Veyon 的关键差别）
- **逐消息校验**（`MsgKind.required_cap`）+ **会话缓存**：
  - 连接时算一次（`Authorizer::session`）
  - 逐消息只做一次 `u32` 位与；授权表变化（`generation`）才重算 → **中途收权立即生效**
  - 实测：200 台规模下 10 万次校验 < 50 ms（< 500 ns/次，含缓存命中）
- TOFU：首次必须手工绑定；指纹不一致直接拒绝
- `keys.json` 持久化（keys/grants/known_hosts，中文可读）
- 权限窗口：公钥列表 + 目标 × 能力矩阵 + known_hosts 列表 + 保存
- CLI：`--perm-check --keys keys.json --target ip:port --host-fp FP`（打印权限矩阵）
- **未做**：真实 ed25519 密钥对生成 / OpenSSH 格式指纹；权限窗口的 known_hosts 手工绑定交互

## 二、未开始

### S4 远程会话 ⬜
工具条、单屏/所有屏切换（默认所有屏）、适应窗口/实际大小、文本剪贴板、Ctrl+Alt+Del、截图、HUD、多窗口 ≤4 且单例。

### S5 两栏文件传输 ⬜
上传/下载、续传、队列、父目录/新建目录、删除/重命名、冲突三档、允许浏览全盘。

### S6 审计与日志轮转 ⬜
`audit-*` / `push-*` 分文件、按天切、90 天、单文件 100 MB 再切；审计主体 = 控制台机器名/IP + Windows 登录名。

## 三、开工前必读的坑（都在 `docs/gpui/findings.md`）

1. **`context_menu` 会改变链类型**，必须挂在链末尾；重复挂两次报 trait bounds 错。
2. **不在 `render` 里开窗口**：`open_window` 要在真实 UI 回调（菜单/Action/按钮）里调用。
3. **`PrintWindow` 对 gpui（D3D 合成）窗口不可信**：会返回残缺表面，据此判断布局会误判。
   验证布局以用户实拍为准；`_shot-all.ps1` 按进程枚举全部窗口、按尺寸区分。
4. **`cargo build` 必须在杀进程之后**，否则 exe 替换失败、跑到旧二进制。
5. **绝对不要用整段字符串替换改 Rust 源码**：PowerShell `Replace` 匹配不上时静默不生效，
   本轮因此白改三版布局。用 `read` / `edit` 工具或按行号改，改完立刻 `Select-String` 复核。
6. **`flex_1()` 之后的兄弟 child 在部分情况下不渲染**（分组行数量就栽在这），必要时内联或给显式宽度。
7. gpui 尺寸是**逻辑像素**，`GetWindowRect` 是**物理像素**；本机 `AppliedDPI=144`（150%）。

## 四、实验环境

`docs/28-lab-environment.md`（已 .gitignore，含凭据）：D1 `192.168.99.191`、D2 `192.168.99.230`，`dev/dev`。
- D2：用 landesk 时期的密钥可免密（`~/.ssh/landesk_vm`）
- D1：`:22` 端口通但卡在 banner exchange，待查

## 五、下一步建议顺序

1. S3 收尾：真实 ed25519 密钥 + 指纹格式对齐 OpenSSH；权限窗口补 known_hosts 绑定/解绑交互
2. S6（小、独立、能立刻交付）：审计日志 + 轮转策略，S2 的 push 日志已有基础
3. S5（复用 S2 的传输与进度模型）：两栏文件浏览 + 队列 + 冲突三档
4. S4（工作量最大）：先做最简可用画面直传（单屏、无编解码优化），再接工具条/多屏/剪贴板

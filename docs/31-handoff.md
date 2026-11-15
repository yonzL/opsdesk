> 📌 **本文是过程记录，权威入口是 [34-final-handoff.md](34-final-handoff.md)。**
> 结论已并入 34；本文保留推理过程与当时的证据。

# opsdesk 交接总览（第 52 轮，最后更新）

> **这份是唯一权威入口。** 其他文档若与本文冲突，以本文为准。
> 目标读者：接手这个项目的工程师，或下一个 agent 会话。

## 一、这是什么

`opsdesk` 是给约 200 台静态 IP 的 Windows 工控机做局域网运维的控制台：
**批量分发文件**为主，**远程会话**为辅。
无账号体系、无中继、无注册中心；**权限完全由服务端按公钥绑定的角色裁决**。

## 二、当前状态（每条都有复验命令，全在本机验证过）

| 能力 | 复验方式 | 结果 |
|---|---|---|
| 密钥模型：客户端只保管密钥 | 看 `keys.json` | 只有名称/私钥路径/备注/默认项，**无 role、无 grant 矩阵** |
| 权限由服务端裁决 | `--agent-serve --control-key A --monitor-key B`，用 B 连 | 写操作 `Denied`，`denied_ops` 累加 |
| 控制/监视公钥不得相同 | `--agent-serve --control-key X --monitor-key X` | **拒绝启动**，日志给出指纹与后果说明 |
| 真断点续传 | 先放 `<name>.part` 再 `--put-probe --file` | `{"resume_from":81920,"final":204800}`，SHA 一致，`.part` 不残留 |
| 远端改名/删除走协议 | 传输窗口「已连接」状态操作 | 被控端文件真实变化；目标已存在则拒绝覆盖 |
| 单屏/所有屏 | `--frame-probe --monitor 0` / `1` / `3` | 各自区域；3 返回可读错误 |
| 画面压缩 | `--frame-probe` 的 `jpeg_bytes` | 2560×1600 约 270–350 KB（原始 BGRA 16.4 MB） |
| 键盘/鼠标注入 | `--input-probe --x 640 --y 400 --click` | 被控端日志 `inject pointer`；DPI 感知后光标正是 640,400 |
| **物理鼠标回传（钩子）** | 见下方"验收模式" | ⚠️ **不可信**：坐标基准取的是前台窗口矩形；自动化时前台不是我们的窗口，第 51 轮坐标属假绿（见 `32` §更正二） |
| 设置窗口 | 主窗口工具栏「设置」 | 交互（控制/监视）·外观（三主题）·默认密钥（列出 keys.json 名称） |
| 审计与轮转 | 会话后看 `audit-*.jsonl` | 时间/目标/**用的哪把密钥**/意图/结果；按天切、90 天、100MB |
| 通讯录 | 主窗口 | 分组/搜索/右键菜单/编辑窗/记住尺寸/主题跟随 |

## 三、明确**未完成**的部分（不要当成已完成）

1. **键鼠注入：坐标基准必须改成"自己的会话窗口矩形"**（现在是前台窗口 → 数据假绿），
   顺带补 `MOUSEEVENTF_VIRTUALDESK`（多屏）。详见 `32` §更正二 与 `33` §1。
   ⚠️ 2026-11-15 用户指出「LDesk 的远程桌面是成熟的」，源码核对见
   [`docs/32-remote-input-vs-landesk.md`](32-remote-input-vs-landesk.md)：
   LDesk（gpui 版 `crates/ldesk-ui/src/input_hook.rs`）**同样用低层钩子**，
   其模块注释明确写着"gpui 在这套窗口上连根元素的鼠标事件都不触发"——
   我们方向没错，但有更简洁的写法可照搬（见 32 的更正节）。
   本文档原先的"继续用钩子"路线**已被该对比推翻**，见 32 的第五节建议。
   链路本身通了（物理鼠标 → 钩子 → worker → 独立连接 → 被控端注入，连续事件都有），
   但坐标基准在验收模式下用的是"屏幕矩形"而不是"画面区真实矩形"，
   所以注入口径与理论值尚未做点对点误差核算。
   **做法**（下一步）：用 `canvas` 在绘制时记录画面区 bounds（屏幕坐标），
   写进 `HookContext.layout`，然后放一个已知点比对误差。
   ⚠️ 历史教训：直接用 gpui 的 `on_mouse_move` 拿坐标不可靠（触发不稳定），必须用 bounds。
2. **多屏真机**：`region_for` 的包围盒/纵向堆叠/越界有单测，但没在双屏机器上跑过。
   有第二台屏时执行 `--frame-probe --monitor 0` 与 `--monitor 2` 对照。
3. **Ctrl+Alt+Del 的 SAS**：现在用 `SendInput` 三键近似；真 SAS 需要 `SendSAS` +
   LocalSystem + `winsta0\Winlogon` 桌面，属于被控端服务化之后的事。
4. **帧率**：取帧是同步阻塞，实测约 5.7 fps；拆成读写双任务才能更高。

## 四、必须知道的 8 个坑（都踩过，别再踩）

| # | 坑 | 结论 |
|---|---|---|
| 1 | `PrintWindow` 抓 gpui 的 D3D 窗口返回旧帧 | **不要用截图 hash 判断改动是否生效**，先用日志自证 |
| 2 | 低层钩子回调里做**任何阻塞**（读环境变量、写日志、socket） | Windows 300ms 后**静默摘钩子**；回调只能 `try_send` |
| 3 | 低层钩子 `SetWindowsHookExW` 的 `hMod` | 必须 `NULL`（回调在本进程） |
| 4 | 服务端串行 `accept` | 会话的第二条连接（输入）永远连不上；必须每条连接一个线程 |
| 5 | 输入与取帧共用 socket | 请求/响应串帧；输入必须独立连接且**只发不等**（`InputFire`） |
| 6 | 官方 `SettingItem::new(…, SettingField::…)` | 本机 125% 缩放下**不画控件**；改用 `SettingItem::render` + 官方 `Button` |
| 7 | `GetCursorPos` 在非 DPI 感知进程返回**虚拟化坐标** | 640 会读成 427（×1707/2560）；先 `SetProcessDPIAware()` |
| 8 | `cargo build` 前没杀进程 | 报 `failed to remove file (os error 5)` 后**跑的是旧二进制**，会误判"改动没生效" |

## 五、构建与测试

```powershell
Get-Process opsdesk-client -ErrorAction SilentlyContinue | Stop-Process -Force   # 必须先杀
cargo build -p opsdesk-client --features ui
cargo test  -p opsdesk-ui --features ui --lib      # 171 passed
```

## 六、验收模式（键鼠链路专用，默认关闭）

```powershell
$env:OPSDESK_HOOK_FORCE = "1"     # 跳过"前台窗口属于本进程"的判定
$env:OPSDESK_MENU_DEMO  = "host:0:0:open"   # 直接开会话窗口
```

原因：自动化拿不到会话窗口句柄（`MainWindowHandle` 为 0、`EnumWindows` 也查不到本进程可见窗口），
无法把窗口切前台，钩子会按设计跳过。**这个开关只用于验收，不要在生产开着。**

## 七、代码地图

```
crates/opsdesk-ui/src/
  infra/    wire.rs(协议/裸帧/错误帧) agent.rs(服务端,按连接并发) client.rs
            screen.rs(抓屏/JPEG/多屏) input.rs(SendInput) input_hook.rs(低层钩子)
            clipboard.rs theme.rs keys.rs book_io.rs config.rs audit_log.rs logfile.rs
  state/    book.rs perm.rs push.rs push_run.rs transfer.rs prefs.rs
  window/   book/ session/ transfer/ perm/ push/ audit/ settings/
apps/opsdesk-client/src/main.rs   CLI：--ui --push --agent-serve --perm-check
                                  --keygen --frame-probe --put-probe --input-probe
```

## 八、CLI 验收命令速查

```powershell
# 被控端
.\opsdesk-client.exe --agent-serve --control-key ctrl.key --monitor-key mon.key --port 21118
# 取帧（0=所有屏，n=第 n 台）
.\opsdesk-client.exe --frame-probe --addr 127.0.0.1:21118 --key ctrl.key --monitor 0
# 续传
.\opsdesk-client.exe --put-probe --addr 127.0.0.1:21118 --key ctrl.key --file big.bin
# 注入（agent 侧会打印 inject pointer）
.\opsdesk-client.exe --input-probe --addr 127.0.0.1:21118 --key ctrl.key --x 640 --y 400 --click
```

## 九、文档索引与新鲜度

| 文档 | 状态 |
|---|---|
| `31-handoff.md`（本文） | **权威**，持续更新 |
| 32-remote-input-vs-landesk.md | **决策依据**：远程输入两条路线的源码级对比 |
| `33-landesk-reuse-plan.md` | **LDesk 调研汇总**：抄什么/别抄什么/P0-P2 计划（原始报告在 docs/research/） |
| 30-final-status.md | 第 46 轮快照，**部分过时**（键鼠一节的结论已被本文第三节取代） |
| `29-status.md` | 第 29 轮快照，**过时**（S0–S3 阶段） |
| `20`–`27` | 设计/决策/重构记录，**历史价值**，结论以本文为准 |
| `28-lab-environment.md` | 实验室环境（已 gitignore），仍有效 |
| `gpui/findings.md` | gpui/组件坑清单，**持续有效**，新增条目见其第三节 |

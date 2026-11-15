> ⚠️ **本文是第 46 轮快照，已被 docs/31-handoff.md 取代。**
> 其中「键鼠回传」一节的结论（钩子未打通）已过时——第 51 轮已完成连续转发验证。

# opsdesk 收尾状态（第 46 轮）

> 目的：交接用。只写**已验证的事实**与**怎么复验**，不写计划口号。
> 前 40 轮的 S0–S3 骨架/通讯录/分发/密钥模型见 `docs/29-status.md`；本文覆盖收尾阶段新增能力。

## 一、现在能做什么（每条都有复验命令）

| 能力 | 复验方式 | 结果 |
|---|---|---|
| 服务端按公钥判角色 | `--agent-serve --control-key A --monitor-key B`，用 B 连 | 写操作一律 `Denied`，`denied_ops` 累加 |
| 控制/监视绑同一把公钥 | `--agent-serve --control-key X --monitor-key X` | **拒绝启动**，日志给出指纹与后果说明 |
| 断点续传 | 先放 `<name>.part`，再 `--put-probe --file` | `{"resume_from":81920,"final":204800}`，SHA256 一致，`.part` 不残留 |
| 远端改名/删除走协议 | 传输窗口「已连接」状态下操作 | 被控端文件真实变化；目标已存在则拒绝覆盖 |
| 单屏/所有屏 | `--frame-probe --monitor 0` / `1` / `3` | 0 与 1 是各自区域；3 返回可读错误「没有第 3 台显示器（共 N 台）」 |
| 画面压缩 | `--frame-probe` 的 `jpeg_bytes` | 2560×1600 约 270–350 KB（原始 BGRA 是 16.4 MB） |
| 键鼠注入 | `--input-probe --x 640 --y 400 --click` | 被控端日志 `inject pointer kind="move" x=640 y=400` 等三条；DPI 感知后读光标正是 640,400 |
| 设置窗口 | 主窗口工具栏「设置」 | 交互（控制/监视）·外观（三主题）·默认密钥（列 keys.json 名称） |
| 审计与轮转 | 会话后看 `audit-*.jsonl` | 记录时间/目标/**用的哪把密钥**/意图/结果；按天切、90 天、100MB |

## 二、明确未覆盖（不要当成已完成）

1. **低层钩子的"人手"端到端**：钩子装载、回调触发、坐标映射三层都各自验证过
   （日志 `input hooks installed` / `钩子回调被调用（mouse）` / 映射 5 条单测），
   但"人在会话窗口里动鼠标 → 被控端光标跟着动"这一步**没有被自动化验证**。
   原因是自动化取不到会话窗口句柄（`MainWindowHandle` 为 0；`EnumWindows` 也查不到本进程可见窗口）。
   人工复验：开一个控制会话，把鼠标移进画面区，看被控端日志有没有 `inject pointer`。
2. **多屏真机**：`region_for` 的包围盒/纵向堆叠/越界都有单测，但**没在双屏机器上跑过**。
   有第二台显示器时执行 `--frame-probe --monitor 0` 与 `--monitor 2` 对照即可。
3. **Ctrl+Alt+Del**：现在用 `SendInput` 三键近似；真正的 SAS 需要 `SendSAS` +
   LocalSystem + `winsta0\Winlogon` 桌面，属于被控端服务化之后的事。
4. **实时性**：取帧是同步阻塞，实测约 5.7 fps；拆成读写双任务才能更高。

## 三、踩过的坑（详见 `docs/gpui/findings.md` 第三节）

- `PrintWindow` 对 D3D 窗口会返回旧帧 → **不要用截图 hash 判断改动是否生效**
- gpui 的鼠标事件在画面元素上不触发 → 键鼠回传必须走低层钩子
- 官方 `SettingItem::new(…, SettingField::…)` 在本机 125% 缩放下不画控件 → 用 `SettingItem::render`
- `GetCursorPos` 在非 DPI 感知进程里返回虚拟化坐标（640 → 427），验证前先 `SetProcessDPIAware()`
- `GetProcess(...).MainWindowHandle` 对 gpui 窗口常为 0，`SetForegroundWindow(0)` 静默失败

## 四、构建与测试

```powershell
cargo build -p opsdesk-client --features ui      # 必须通过
cargo test  -p opsdesk-ui --features ui --lib    # 171 passed
```

**构建前先杀进程**（`Get-Process opsdesk-client | Stop-Process -Force`），
否则 `cargo build` 会报 `failed to remove file ... (os error 5)`，然后你跑的是旧二进制——
这个坑在收尾阶段误判过两次"改动没生效"。

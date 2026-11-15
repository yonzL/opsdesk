> 📌 **本文是过程记录，权威入口是 [34-final-handoff.md](34-final-handoff.md)。**
> 结论已并入 34；本文保留推理过程与当时的证据。

# 远程输入：LDesk 的成熟做法 vs 我们在 opsdesk 里的自研路线

> 来历：2026-11-15 用户指出「远程桌面 landesk/LDesk 都是成熟的」。
> 本文是**源码核对结果**，用来决定 opsdesk 的远程会话到底该怎么接。
> 结论在最后一节，前面的证据都可回溯到 `D:\dev_ai\landesk` 的具体文件。

## 一、LDesk 怎么做（源码证据）

| 环节 | LDesk 做法 | 证据 |
|---|---|---|
| 协议 | protobuf `MouseEvent { mask, x, y, modifiers }`，x/y 是**远端绝对像素** | `libs/base/protos/message.proto` |
| 键盘 | `KeyEvent { down, press, oneof control_key / chr / ... }`，chr 是**扫描码**（win） | 同上 |
| 客户端采集 | **UI 层事件**（Flutter 的 `mousemove/mousedown/mouseup`, `PointerScrollEvent`） | `flutter/lib/models/input_model.dart` |
| 坐标换算 | `CanvasCoords { x, y, scale, scrollX, scrollY, size }`：远端点 = (本地点 − 偏移) / scale | `flutter/lib/models/input_model.dart` |
| 被控端注入 | `src/server/input_service.rs` + `portable_service.rs`（SendInput） | 同目录 |
| 画面采集 | DXGI/桌面复制（非 GDI BitBlt） | `src/server/` 采集相关 |

**要点：LDesk 客户端完全没有低层钩子**。它靠 UI 事件 + 一个显式的画布坐标系对象做换算。

## 二、我们（opsdesk）怎么做的

| 环节 | opsdesk 现状 |
|---|---|
| 协议 | JSON 帧：`Request::InputFire { ev: InputEvent }`，坐标=远端绝对像素（与 LDesk 同口径） |
| 客户端采集 | **`WH_MOUSE_LL` / `WH_KEYBOARD_LL` 低层钩子**（独立线程 + try_send + worker 线程） |
| 坐标换算 | `map_client_to_remote(layout, cx, cy, cw, ch)`：等比缩放 Contain + 居中扣 letterbox |
| 被控端注入 | `infra/input.rs`：`SendInput` + 0..65535 归一化 |
| 画面采集 | GDI `BitBlt` + JPEG q70 |

## 三、两条路线的实际代价对比

| 维度 | LDesk 路线（UI 事件） | 我们的路线（低层钩子） |
|---|---|---|
| 代码量 | 一个坐标系对象 + 事件转发 | 钩子线程 + 通道 + worker + 前台判定 + DPI 处理 |
| 稳定性风险 | 低（事件由 UI 框架投递） | **高**：回调里任何阻塞都会被系统 300ms 摘钩子（已实测 3 次） |
| 坐标精度 | 由 `scale`/偏移决定，天然与画面一致 | 需要额外拿窗口/画面区矩形，否则整屏基准会偏 |
| 调试成本 | 打一条日志即可 | 需要区分"钩子没触发 / 投递失败 / worker 卡住 / 映射 None"四层 |

**结论：我们的路线更绕，且已经被证明脆弱。**

## 四、opsdesk 自研路线的现状（截至第 53 轮）

已验证可用：
- 协议与注入：`--input-probe --x 640 --y 400 --click` → 被控端日志坐标精确、光标落点准确；
- 钩子链路：物理鼠标 → 回调 → worker → 独立连接 → 被控端注入，**连续事件已多次观测到**（每轮 5–7 条）；
- 坐标映射公式：5 条单测（中心对齐、HUD 拒绝、letterbox 拒绝、零尺寸、窗口过小）。

仍未达成：
- **±10px 精度校准**：需要"画面区真实矩形"，我们现在只有屏幕矩形或网格估算；
- **稳定性**：偶发"这一轮只转发第一条/一条都没转发"，说明钩子生命周期还没完全可控。

## 五、建议（需要一次拍板）

**推荐 A：按 LDesk 路线重做客户端采集。**

- 保留我们已有的协议（`InputFire` 坐标口径与 LDesk 一致）和注入侧（已验证准确）；
- 只把"采集 + 换算"换成 UI 事件 + 一个 `FrameLayout{remote, draw_rect, scale, offset}`；
- 关键点：**必须用绘制时记录的画面区矩形**（`canvas` 的 bounds 或 `on_prepaint`），
  不能用窗口尺寸估算——这正是我们前几轮精度卡住的原因；
- 收益：删掉整条钩子链（钩子线程、通道、前台判定、DPI 处理），代码量减半，稳定性提升。

**备选 B：opsdesk 不做远程会话，直接对接 LDesk。**

- opsdesk 只保留"批量分发 + 通讯录 + 审计"，远程会话调用 LDesk 客户端打开指定主机；
- 需要 LDesk 提供"按 IP/ID 打开会话"的接口，否则要在中间加一层转发。

**不推荐：继续磨低层钩子。** 三轮实测已经把它的脆弱性暴露得很清楚，
而 LDesk 证明 UI 事件足以支撑生产级远程桌面。

---

## ⚠️ 更正（2026-11-15 晚，用户指出后重新核对）

**本文第一节"LDesk 用 Flutter UI 事件"是错的。** 用户指出：「LDesk 是 LanDesk 的 Flutter 换 gpui 实现」。
重新核对 `D:\dev_ai\LDesk`（真正的 gpui 版，`crates/ldesk-ui`）：

### LDesk（gpui 版）的真实做法：**也是低层钩子**

`crates/ldesk-ui/src/input_hook.rs` 模块注释原话：

> 为什么不用 gpui 的 `on_mouse_down`：实测（M3 第 8、9 轮）在这套窗口上**连根元素的
> 鼠标事件都不触发**，与其和窗口库的命中测试纠缠，不如走全局低层钩子，
> 只在"前台窗口属于本进程"时转发。

所以：
- 我们选低层钩子**不是绕远路**，与 LDesk 一致；
- "gpui 元素事件不触发"是**两边独立复现过的结论**，不是我们用法问题；
- 本文第一、三节基于 Flutter 的对比**作废**（`landesk/` 里 `flutter/`、`src/ui/*.tis` 是上游遗留，
  不是 LDesk 的实现）。

### LDesk 的具体写法（可直接照搬，`crates/ldesk-ui/src/input_hook.rs`）

```rust
struct State { tx: Sender<HookEvent>, remote_w: AtomicI32, remote_h: AtomicI32, pid: u32 }
static STATE: OnceLock<State> = OnceLock::new();        // 回调里只读 OnceLock

unsafe extern "system" fn mouse_proc(code, wparam, lparam) -> LRESULT {
    if code >= 0 {
        if let Some(s) = state() {                       // 只读静态
            let info = &*(lparam.0 as *const MSLLHOOKSTRUCT);
            match msg {
                WM_MOUSEMOVE => if let Some((rx, ry)) = map_point(x, y) {
                    let _ = s.tx.send(HookEvent::Move { x: rx, y: ry });   // unbounded，不阻塞
                },
                ... 左右键 ...
            }
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}
```

关键差异（我们 vs LDesk）：

| 点 | LDesk | 我们 | 影响 |
|---|---|---|---|
| 通道 | `std::sync::mpsc::channel()`（**无界**） | `sync_channel(4096)` + `try_send` | 无界 send 永不失败，我们满队列会丢 |
| 换算位置 | **回调内**直接 `GetWindowRect` + 等比缩放 | worker 线程里查共享 layout | 少一次跨线程依赖 |
| 远端尺寸 | `AtomicI32`（`set_remote_size` 解码后写入） | `Mutex<Option<FrameLayout>>` | 原子量不会锁 |
| 消费 | session 里 `thread::spawn` + `hook_rx.recv()` | 独立 worker 线程 | 等价 |
| 坐标口径 | `(x-rect.left)/w * rw`（**整窗等比，v1 不看 letterbox**） | Contain + letterbox | LDesk 承认 v1 精度够用 |

### 结论（修正后）

**照搬 LDesk 的 `input_hook.rs` 结构**，而不是另起一套：
`OnceLock<State>` + 无界 `mpsc` + 回调内 `GetWindowRect` 等比换算 + session 侧一个 drain 线程。
我们多出来的 `sync_channel`/`try_send`/worker/`FrameLayout` 互斥锁都可以去掉。

精度上先按 LDesk 的做法（整窗等比，注释里写明"v1 精度够用"），
要更准再把 `GetWindowRect` 换成 `GetClientRect` + 扣 HUD 高度。

---

## ⚠️ 更正二（深入调研后，推翻"照搬即可"的结论）

`docs/research/landesk-input.md`（771 行、逐条带行号）给出四条硬结论：

### 1. **LDesk 的鼠标链路当前是断的，不能当"可用参考"**

`set_remote_size()`（`LDesk/crates/ldesk-ui/src/input_hook.rs:46`）**全仓无调用点**
→ `map_point()` 因 `remote_w<=0` 恒返回 `None` → **鼠标事件全部被静默丢弃**。
键盘不受影响（不走 map_point），所以"键盘能用、鼠标不能用"是它的现状。

### 2. **它的选择理由本身就不成立（它自己事后承认了）**

模块注释写"gpui 鼠标事件不触发"，但 `docs/12-m3-progress.md:1355` 事后承认：
> 「gpui 鼠标其实是通的，之前点不动是**坐标算错**」

所以"gpui 事件不可靠"这个前提**站不住**。我们照抄这条理由是不严谨的。

### 3. **两套坐标口径并存，同一点击会落到不同像素**

| 路径 | 口径 | 位置 |
|---|---|---|
| 钩子 | `GetWindowRect`（**含边框标题栏**）整窗等比，不扣 HUD、不看 letterbox | `input_hook.rs:70-78` |
| gpui 元素事件 | `rect + letterbox + HUD` 完整换算，但**全仓无调用点（死代码）** | `session_window.rs:71-96` |

我们照搬后继承了同样的分裂：`infra/input_hook.rs` 整窗等比 vs `session/mod.rs::map_to_remote` 带 letterbox。

### 4. **我们的"验收数据"是假绿（这条最要紧）**

`OPSDESK_HOOK_FORCE=1` 只跳过 pid 判定，但**仍然拿 `GetForegroundWindow()` 的矩形**做基准。
自动化时前台是别的程序（DSH），于是：
- 坐标是用**别人窗口的矩形**算出来的，数字看着合理，实际毫无意义；
- 第 51 轮记录的 `inject pointer x=2438 y=1089` 就是这么来的，**不能作为"精度已通"的证据**。

### 5. 注入侧的独立缺陷（与钩子无关）

`infra/input.rs` 用 `SM_CXSCREEN` 归一化且**没有 `MOUSEEVENTF_VIRTUALDESK`**
→ 多显示器下注入口径必然偏（LDesk 用 `SM_CXVIRTUALSCREEN` + `VIRTUALDESK`）。

## 修正后的正确做法（下一轮按此做）

1. **不要依赖 `GetForegroundWindow`**：会话窗口打开后，把**自己窗口的屏幕矩形**写进 hook 的
   `State`（`AtomicI32` × 4），回调只用它。这样前台是谁都不影响，验收数据才可信。
2. **只保留一套坐标口径**：以 `map_to_remote`（rect + letterbox + HUD）为准，
   钩子侧把屏幕坐标减掉窗口原点后，交给同一个函数换算。
3. **注入侧补 `MOUSEEVENTF_VIRTUALDESK` + 虚拟屏尺寸**，多屏才不会偏。
4. `OPSDESK_HOOK_FORCE` 的语义改成"不做前台判定"，而不是"换基准"——基准永远是我们自己的窗口。

## 附：LDesk 其他可借鉴/不可借鉴的点（详见 research 报告）

- ❌ 不支持的：SAS（`SendSAS` 全仓 0 命中）、中文/IME（不填 unicode）、滚轮/中键（未采集）、
  `WM_SYSKEYDOWN`（未处理 → Alt 组合异常）、多显示器（`display_info` 硬编码 1920x1080）
- ✅ 值得抄的：`SendInput` 失败后的 `legacy_inject` 兜底 + 全维诊断日志
  （desktop/winsta/IL/fg/光标前后，`inject/win.rs:162-181`）、
  桌面切换访问掩码必须 `0x1|0x80|0x100` 否则 `ACCESS_DENIED(5)`
- ⚠️ 它的服务端有界 `sync_channel(64)` + 满即丢 → 移动洪泛会挤掉点击；
  客户端无节流/合并/批量

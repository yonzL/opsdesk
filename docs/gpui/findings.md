# gpui / gpui-kit 关键结论（团队调研汇总）

> 来源：官方技能包 `.dsh/skills/gpui-kit`（含 `references/gpui/layout-style.md`、`conventions.md`、`recipes.md`、`coding-guides.md`）
> + 源码核实（gpui-pre 0.3.12 / gpui-component 0.9.1 / gpui-base 0.7.3 / gpui-pre-windows）
> + 探针实测（`crates/ldesk-ui/examples/layout_probe.rs`，10 个 case，日志 `%TEMP%\ldesk-layout-probe.log`）。
> 每条都可回溯，**不是推测**。

## 一、布局：五个真结论（把我们之前的猜测全推翻了）

| # | 我们以为的 | 实测真相 | 正确写法 |
|---|---|---|---|
| 1 | 「`flex_1()` 之后的兄弟不渲染」 | `flex_1` 本身不会吃掉兄弟；但它的**自动最小尺寸 = min-content 拒绝收缩**，负空间全摊到定宽兄弟上，把兄弟压到 0 宽；末尾元素因此落到容器外（实测 B：容器 360，flex_1 撑到 368） | 占位用 `.flex_1()` **并补 `.min_w_0()`**（必要时 `overflow_hidden()`） |
| 2 | 「定宽 + 自动宽度并排时后者塌成 0」 | 定宽元素在空间不足时被压，导致 `flex_1` 兄弟（basis 0）恒 0（实测 E） | 定宽侧 `.flex_shrink_0()`，可收缩侧 `.min_w_0()` |
| 3 | 「100% 宽 + 左右 padding 会溢出」 | **不成立**：taffy 默认 `BoxSizing::BorderBox`（taffy style/mod.rs:446-455），实测 F：400 容器 `w_full+px(12)` 盒子仍 400，内容 376，不溢出 | 放心写 `w_full() + px_*()` |
| 4 | — | `.flex_grow_1()` 只设 grow、basis 仍是内容宽（styled.rs:238），**不能当占位** | 吃剩余空间一律 `.flex_1()` |
| 5 | — | `h_flex = flex_row + items_center`，`v_flex = flex_col`；`div().flex()` 默认 row + 交叉轴 stretch | 一律用 `h_flex()/v_flex()`；行内子列要等高就显式 `h_full()` |

## 二、尺寸来源

- `window.viewport_size()` 与 `window.bounds().size` **是同一个值**（客户区逻辑像素，实测 1200×900，scale 1.5）；
- `bounds().origin` 是**屏幕坐标**，绝不能当布局偏移；
- 我们那个「差 100~140px、右端元素落在视区外」= 上面第 1/2 条的 flex 溢出，不是两套尺寸打架。

## 三、组件事实

| 组件 | 关键事实 |
|---|---|
| `open_window` | **内部已经包好 `Root`**（gpui-kit lib.rs:181-196）→ 不要再手动 `Root::new`，否则双包 |
| `gpui_kit::init(cx)` | 就是 `gpui_component::init(cx)`（lib.rs:207-212）；必须先调 |
| `TitleBar` | Windows 上**无条件绘制**右侧三个窗口控制按钮，固定 3×34px（title_bar.rs:16/213），**不要再自绘一套**；控件图标取 `cx.theme().foreground`，在深色标题栏上若主题是 Light 就**隐形** → 要让控制键可见，得把主题切 Dark |
| `TitleBar` children | 落进内部 `flex_1` 区（title_bar.rs:379-407），`WindowControls` 是它的兄弟（408-410） |
| `zoom_window()` | Windows 上只做 `SW_MAXIMIZE`，**不 toggle**（gpui-pre-windows window.rs:949-960）→ 最大化/还原应交给 `window_control_area(WindowControlArea::Max)` |
| `Button` | 默认 medium = 32px；icon-only `xsmall`=20、`small`=24；`compact()` 只砍水平 padding 和 min_w，不改高度 |
| `Input` | 内部 `.flex().size_full()`（input.rs:786-787），外部样式经 `refine_style` 在后（:808）可以覆盖；官方规则是应用层不写 px，限宽用外层 `div().w_64()` / `max_w_64()` |
| `Toolbar` | `.content(div().flex_1())` 就是官方尾部对齐写法；之前「后面项不渲染」真因是容器没有确定宽度 + 缺 `min_w_0()` |
| `Tree` | `TreeState` 留在 view 每帧 clone（共享展开态）；`render_item` 返回 `ListItem`，ElementId 用 `entry.item().id`；**选中不发事件**，只有 `TreeEvent::{Expanded,Collapsed}` |
| `Tooltip` | 没有 `Root` 时不报错但**永不显示**（root.rs:605-611） |

## 四、主题

- `gpui_component::init` 默认 **Light**（theme/mod.rs:36-42）；
- 深色：`Theme::change(ThemeMode::Dark, None, cx)`（:398-408）；
- Render 内用 `cx.theme()`（需 `use gpui_component::ActiveTheme as _`），Render 外用 `Theme::global(&cx)`；
- 常用 token：`background / foreground / border / title_bar / title_bar_border / overlay / window_border`；
- **教训**：硬编码 `rgb(0x…)` 会在切主题后立刻露馅（我们现在的列表就是这个状态：浅底白字）。

## 五、重写界面必须遵守

1. 一律 `h_flex()/v_flex()`，行内等高子列显式 `h_full()`；
2. 可收缩子项 `.min_w_0()`，不可收缩 `.flex_shrink_0()`；
3. 占位吃剩余空间用 `.flex_1()`（不是 `flex_grow_1`），且配 `min_w_0()`；
4. 布局只用 `viewport_size`/百分比，不用 `bounds().origin`、不混物理像素；
5. 每层只让一个容器负责 padding + `overflow_hidden`，子层 `w_full()` 直接铺满；
6. 颜色/字号/圆角全部走 `cx.theme()` 与 Tailwind 简写，不写字面色值；
7. 不自绘组件已提供的东西（窗口控制键、tooltip、右键菜单优先用组件版）。

## 抓图：PrintWindow 对 gpui 窗口不可信（2026-11-15）

现象：用 `PrintWindow(hwnd, hdc, 2)` 抓 opsdesk 的推送窗口，得到 835x567 的图，
右侧「操作」列和底部「推送日志」面板都不见了。据此改了三版布局都"没修好"。
实际上**用户屏幕上一直完整显示**——是抓图 API 返回了残缺/陈旧表面。

证据链：
1. 把窗口拉到 1600x900 再抓，缺的部分依旧缺 → 不是宽度溢出；
2. 改用 `Graphics.CopyFromScreen`（屏幕区域拷贝）后，被别的窗口遮挡，
   抓到的画面里窗口左侧是别的内容；
3. 用户自己截图（1708x961）显示三列 + 日志面板齐全。

结论：
- **gpui/GPUI Kit 的窗口是 Direct3D 合成的，PrintWindow 不可靠**，
  不要用它判断布局是否渲染出来；
- 判断布局问题一律以"用户实拍 / 屏幕可见"为准，或者让程序自己导出渲染结果；
- 涉及窗口尺寸的两个坑：`GetWindowRect` 返回**物理像素**，gpui 布局用**逻辑像素**；
  本机 `AppliedDPI=144`（150% 缩放），逻辑宽度 ≈ 1707/1.5 ≈ 1138。
## 三、本轮新增的三条（opsdesk 收尾阶段实测）

| # | 症状 | 根因（已实测） | 结论 / 正确写法 |
|---|---|---|---|
| 6 | 截图里布局像"没生效"，同一张图 hash 反复不变 | `PrintWindow` 对 gpui 的 D3D 表面会返回**上一帧或部分区域**；窗口内容其实已更新 | **不要用截图 hash 判断改动是否生效**。先用日志（`tracing`）或状态字段自证，再截图当"人看的证据" |
| 7 | 画面区挂 `on_mouse_move`/`on_mouse_down` 后，鼠标在窗口里动**一条 handler 日志都没有** | gpui 的命中测试在这类元素上不触发（父 div、`img` 自身、根元素都试过）；用 `SetCursorPos` 或 `mouse_event` 都不行 | 键鼠回传改走 **`WH_MOUSE_LL`/`WH_KEYBOARD_LL` 低层钩子**（独立线程 + 消息循环，且 `hMod = NULL`）。只在前台窗口属于本进程时转发 |
| 8 | 官方 `SettingItem::new(title, SettingField::dropdown/input/switch)` 只显示分组与条目文案，**右侧控件一个都不画**（三种 `SettingField` 都一样） | 在本机 125% 缩放环境下该路径不产出可见控件；与控件类型无关 | 改用 **`SettingItem::render(...)` 自己组合官方 `Button`/`Switch`**。仍是官方 Settings 三段式外壳，选中态用 `primary`/`ghost` 表达 |

### 附：两个测量陷阱（不是 gpui 问题，但会被误判成 bug）

- **`GetCursorPos` 在未声明 DPI 感知的进程里返回虚拟化坐标**：注入到物理 (640,400) 后，PowerShell 读到 (427,267)。
  差值是 `640 × 1707/2560`。验证前先 `SetProcessDPIAware()`，或直接看被控端自己的日志。
- **`SetForegroundWindow(IntPtr.Zero)` 静默失败**：`Get-Process ... MainWindowHandle` 对 gpui 窗口常为 0，
  于是钩子判定"前台不是本进程"而不转发——这是**正确行为**，不是钩子没装上。判断钩子是否工作要看
  `input hooks installed: mouse=true keyboard=true` 与 `钩子回调被调用（mouse）` 这两条日志。

## 四、低层钩子的四条硬约束（第 45–51 轮实测）

| # | 约束 | 违反后的症状 |
|---|---|---|
| 1 | 回调里不能读环境变量（`std::env::var` 拿 ENV 锁） | 只有第一次回调有日志，之后彻底安静（钩子被系统摘掉） |
| 2 | 回调里不能写日志（tracing 拿锁） | 同上 |
| 3 | 回调里不能做 socket 写/任何可能阻塞的调用 | 同上 |
| 4 | `SetWindowsHookExW` 的 `hMod` 对进程内回调必须是 `NULL` | 钩子装上但不触发 |

正确形态：**回调只 `try_send` 到一个有界通道**，映射/注入/日志全部放到工作线程。

另：钩子线程里要 `SetThreadDpiAwarenessContext(PER_MONITOR_AWARE_V2)`，
否则 `GetSystemMetrics` 返回逻辑像素（本机 125% 下 1707×1067 而非 2560×1600），
映射出的注入坐标整体偏小。

服务端侧对应约束：**每条连接一个线程**。串行 `accept` 会让会话的第二条连接（输入）
永远连不上，表现为"钩子转发静默失效"，与钩子本身无关。

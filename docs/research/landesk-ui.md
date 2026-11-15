# LDesk 会话窗口 UI 结构调研（只读考古）

- 调研对象：`D:\dev_ai\LDesk`（Rust + gpui-kit 0.9.1 / gpui-component 0.9.1 / gpui-pre 0.3.12）
- 参照产品：`D:\dev_ai\opsdesk`（`crates/opsdesk-ui`）
- 方式：只读源码 + 只读官方 crate 源码（`%USERPROFILE%\.cargo\registry\src\mirrors.ustc.edu.cn-*\gpui-component-0.9.1`）+ LDesk 自带截图
- 规则：本轮**未改动 LDesk 任何文件**，只新增本报告
- 所有结论均带 `文件:行`；检索不到的一律写「未找到」

---

## 一、结论摘要（5 条）

1. **LDesk 的会话窗口是"裸窗口"**：`WindowOptions::default()` 起窗、界面里没有任何 `TitleBar`，从上到下只有 `HUD → 文件行 → 工具条 → 画面` 四层，全部是 `div`/`img` 自绘、颜色硬编码 `rgb(0x…)`（`session_window.rs:183-228`、`:424`）。它**没有**主题跟随、没有窗口壳、没有 tooltip —— 这一块是 LDesk 的欠账，不是可抄的优点。
2. **工具条按钮不是 `Button` 也不是 gpui `Action`**：是 `div().px_2().py_1().on_mouse_down(Left, …)` 手搓的，共 3 个（发送文件 / 发送目录 / 断开），无 hover、无 tooltip、无 id（`session_window.rs:99-138`、`:213-215`）。之所以还额外挂 `Ctrl+Alt+F10/F11` 全局热键，是因为**这套窗口收不到 gpui 鼠标事件**（`session_window.rs:153`、`hotkey.rs:3-5`、`input_hook.rs:3-5`）。
3. **HUD 是一行格式化字符串**，不是 `h_flex` + 固定宽度列：`format!("{} | 采集 {} 编解码 {} 帧率 {:.1}fps 码率 {:.2}Mbps RTT {:.1}ms {}", …)`（`session_window.rs:176-179`），另加第二行文件进度（`:196-203`）。好处是省事，坏处是指标一变整行文字左右抖动，扫读体验差。要抄就该抄 LDesk **推送窗口**的固定列宽写法（`push_window.rs:85-92`、`:367-425`）。
4. **多窗口 = 多进程**：双击主机就 `Command::new(exe).arg("--ui").arg(addr).spawn()` 起一个新进程（`book_window.rs:938-949` + `main.rs:94-104`），关窗直接 `cx.quit()` 退进程（`session_window.rs:130-133`）。因此**单例与窗口上限在 LDesk 的代码里「未找到」**；只在需求文档里写过「每台单例、最多 4 个」（`docs/26-session-ui-baseline.md:11`），从未落地。
5. **真正值得照搬的是三样东西**：①「每帧新建 `Arc<RenderImage>` + 16ms 只取最新帧」的画面管线（`:437-462`，含 atlas 泄漏与 BGRA 红蓝坑）；②`Button` 承载 tooltip 这套"能点才有 tooltip"的写法（`book_chrome.rs:29-31`、`book_tree.rs:668-677`、`book_menu.rs:184-194`）；③一批写死在注释里的 gpui 踩坑（见附录 A）。窗口尺寸/位置记忆、主题跟随、实际大小缩放这三项 LDesk **未找到**，opsdesk 反而已经做得更好。

---

## 二、源码证据表

| # | 问题 | 结论 | 证据（文件:行） |
|---|---|---|---|
| 1 | 会话窗口层次结构 | 根 `div().flex().flex_col().size_full()`，四个直系子：①HUD 主行 ②文件行 ③工具条 ④画面（`flex_1` + `img`）。**无 TitleBar**。间距 token：`px_3`(12px) `py_1`(4px) `gap_2`(8px) `text_sm`(14px) `text_xs`(12px) `rounded_md`；1 单位 = 4px（`w_64` = 256px 的换算见 `book_chrome.rs:16`） | `session_window.rs:183-228`；HUD `:188-195`；文件行 `:196-203`；工具条 `:205-216`；画面 `:217-227`；无 TitleBar 的起窗 `:424` |
| 2 | 工具条按钮机制 | 3 个按钮（发送文件/发送目录/断开），`ToolAction` 是**普通 enum**（不是 gpui `Action`），点击走 `on_mouse_down(MouseButton::Left, cx.listener(...))`；**无 tooltip、无 hover、无 ElementId**；`Close` 直接 `cx.quit()` | `ToolAction` `session_window.rs:25-31`；`tool_button` `:99-138`；装配 `:213-215`；无 tooltip 的旁证：全文件 grep `tooltip` 零命中 |
| 2b | 对照：要 tooltip 必须走组件 | `Button` 才有 `.tooltip()`；`ListItem` 没有 → LDesk 把行内容塞进 `Button` 换取 tooltip；菜单项**必须**是 gpui `Action`；`Button::tooltip_with_action(text, &dyn Action, ctx)` 可让 tooltip 附带该 Action 的快捷键 | `book_chrome.rs:29-31`；`book_tree.rs:667-700`（注释在 `:668`）；`book_menu.rs:27-31`、`:184-194`；官方 `button.rs:429-444` |
| 3 | HUD 指标与排版 | 字段：`transport / backend / codec / frames / fps / mbps / rtt_ms / note / file`；显示为**单条字符串**（`|` 分隔）+ 第二行文件进度；**不是** `h_flex` + 固定宽度；fps 用 1s 窗口重算，每秒 `cx.notify()` | `Stats` `session_window.rs:33-46`；主行格式化 `:176-179`；渲染 `:188-203`；fps 计算 `:163-171`；codec/backend 来自 info 线程 `:397-416`；mbps/rtt 来自网络线程 `:378-390`；文件进度 `:545-566` |
| 4 | 多窗口/单例/上限 | 每个会话 = 独立进程（`--ui addr`）；单例、上限、聚焦已有窗口 **未找到**（全仓 grep `单例`/`上限` 仅命中无关注释） | 起进程 `book_window.rs:938-949`；CLI 分派 `main.rs:94-104`；`run_ex` 起窗 `session_window.rs:237-242`、`:421-424`；需求侧只有文档 `docs/26-session-ui-baseline.md:11` |
| 5 | 主题跟随 | 会话窗口**完全没接主题**：颜色全硬编码；`gpui_component::init`/`Theme::change` 只在通讯录与推送窗口里调；`ThemeMode` 全仓仅 2 处且都是硬编码 `Dark`。「跟随系统 / 浅色深色切换」**未找到** | 硬编码 `session_window.rs:112-113`、`:192-193`、`:200-201`、`:212`、`:221`；`book_window.rs:1342-1344`；`push_window.rs:584-585`；结论依据 `docs/gpui/findings.md:30`、`:41-45` |
| 6 | 缩放（适应窗口/实际大小） | 只有 `ObjectFit::Contain` 一种；「实际大小」**未找到**。坐标换算手写在 `to_remote()`：`scale = min(avail_w/iw, avail_h/ih)` 后居中，且把 HUD 高度**写死 `px(28.0)`**；`input_hook::map_point` 又是另一套（整窗等比、忽略 letterbox 与 HUD） | `object_fit` `session_window.rs:224`；`to_remote` `:70-96`（HUD 28px 在 `:76`、`:87`）；第二套映射 `input_hook.rs:53-79`（注释 `:75`） |
| 7 | 注释里写死的坑 | 见附录 A，共 14 条（frame/atlas、BGRA、鼠标事件收不到、只取最新帧、推送超时、浮层坐标、comdlg32、窄窗溢出、TitleBar 底色、TreeItem/uniform_list、ListItem 没 tooltip、菜单必须是 Action、菜单进内容流、Tooltip 无 Root） | 逐条列在附录 A |
| 8 | 窗口尺寸/位置记忆 | **未找到**：没有任何 bounds 落盘/恢复；四个窗口每次启动都 `Bounds::centered(固定 size)` | 通讯录 520×820 `book_window.rs:1349-1353`；推送 880×560 `push_window.rs:589-593`；编辑/新增对话框 420×280 `book_window.rs:471-475`、`:617-621`；会话窗口 `WindowOptions::default()` `session_window.rs:424`；grep `window_state/save_bounds/last_bounds/restore` 零命中 |

---

## 三、会话窗口结构图（文字树形）

```text
SessionView::render  (session_window.rs:151-229)
│
└─ div .flex .flex_col .size_full                      ← 根（:183-186）
   │   （没有 TitleBar：窗口是 WindowOptions::default() 起的，:424）
   │
   ├─ ① HUD 主行  div .px_3 .py_1 .text_sm              （:188-195）
   │     bg = rgb(0x1f2430)   text = rgb(0xd8dee9)
   │     child = "QUIC  |  采集 MF  编解码 H.264  帧率 21.3fps  码率 1.82Mbps  RTT 12.0ms  <note>"
   │     —— 一条字符串，指标变化会整体位移（要改的点）
   │
   ├─ ② 文件行    div .px_3 .text_xs                    （:196-203）
   │     bg = rgb(0x161a22)   text = rgb(0x8fbcbb)
   │     child = "文件：<file>"  或  "文件：—"
   │
   ├─ ③ 工具条    div .flex .items_center .gap_2 .px_3 .py_1  （:205-216）
   │     bg = rgb(0x0f1319)
   │     ├─ tool_button("发送文件", ToolAction::SendFile)      （:213）
   │     │     └─ div .px_2 .py_1 .text_xs .rounded_md
   │     │            bg rgb(0x2f6fd0) / text rgb(0xffffff)
   │     │            .on_mouse_down(Left) → spawn(run_file_push)   （:115-137）
   │     ├─ tool_button("发送目录", ToolAction::SendFolder)    （:214）
   │     └─ tool_button("断开",     ToolAction::Close)         （:215）
   │            └─ cx.quit()                                   （:130-133）
   │     ※ 全是自绘 div，不是 Button：无 tooltip / 无 hover / 无 id
   │
   └─ ④ 画面区    div .flex_1 .w_full .bg(rgb(0x000000)) （:217-227）
         └─ img(self.image.clone())                        （:223）
              .object_fit(ObjectFit::Contain)              （:224）
              .size_full()                                 （:225）
              ※ image: Arc<RenderImage>，每帧整体替换（:140-148）
```

对照 LDesk 自带截图 `docs/img/session-toolbar.png`（1551×1084）：最上方直接就是 HUD 行，没有标题栏文案、没有窗口控制键，顺序与代码一致（HUD → 文件 → 工具条 → 黑底画面）。

**数据流**（`session_window.rs:1-11` 原文）：

```text
QUIC 帧(H.264) --frame_channel--> 解码线程(MF) --> NV12->BGRA->RGBA --> UI 通道
                                                                       |
                                                      gpui 每 16ms 轮询并 notify
```

---

## 四、可直接照搬的代码片段（原文 + 行号）

### 4.1 会话窗口 render 骨架（`session_window.rs:183-228`）

```rust
        div()
            .flex()
            .flex_col()
            .size_full()
            .child(
                div()
                    .px_3()
                    .py_1()
                    .text_sm()
                    .bg(gpui_kit::rgb(0x1f2430))
                    .text_color(gpui_kit::rgb(0xd8dee9))
                    .child(hud),
            )
            .child(
                div()
                    .px_3()
                    .text_xs()
                    .bg(gpui_kit::rgb(0x161a22))
                    .text_color(gpui_kit::rgb(0x8fbcbb))
                    .child(if file_line.is_empty() { "文件：—".to_string() } else { format!("文件：{file_line}") }),
            )
            // 工具栏（M5.2）：只放已经能用的按钮（没有功能的就不摆出来）
            .child(
                gpui_kit::div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_1()
                    .bg(gpui_kit::rgb(0x0f1319))
                    .child(self.tool_button("发送文件", cx, ToolAction::SendFile))
                    .child(self.tool_button("发送目录", cx, ToolAction::SendFolder))
                    .child(self.tool_button("断开", cx, ToolAction::Close))
            )
            .child(
                div()
                    .flex_1()
                    .w_full()
                    .bg(gpui_kit::rgb(0x000000))
                    .child(
                        img(self.image.clone())
                            .object_fit(ObjectFit::Contain)
                            .size_full(),
                    ),
            )
```

### 4.2 工具条按钮（反面教材，但"只保留能用的"这条原则值得抄）（`session_window.rs:99-138`）

```rust
    fn tool_button(
        &self,
        label: &'static str,
        cx: &mut Context<Self>,
        action: ToolAction,
    ) -> impl IntoElement {
        let (host, port, ident, pin) = self.push_ctx.clone();
        let stats = self.stats.clone();
        gpui_kit::div()
            .px_2()
            .py_1()
            .text_xs()
            .rounded_md()
            .bg(gpui_kit::rgb(0x2f6fd0))
            .text_color(gpui_kit::rgb(0xffffff))
            .child(label)
            .on_mouse_down(
                gpui_kit::MouseButton::Left,
                cx.listener(move |_: &mut Self, _e, _w, cx| {
                    match action {
                        ToolAction::SendFile | ToolAction::SendFolder => {
                            log::info!("toolbar: {label}");
                            let cmd = if matches!(action, ToolAction::SendFile) {
                                crate::hotkey::Command::SendFile
                            } else {
                                crate::hotkey::Command::SendFolder
                            };
                            let (h, p, i, pi) = (host.clone(), port, ident.clone(), pin.clone());
                            let st = stats.clone();
                            std::thread::spawn(move || run_file_push(cmd, h, p, i, pi, st));
                        }
                        ToolAction::Close => {
                            log::info!("toolbar: close");
                            cx.quit();
                        }
                    }
                    cx.notify();
                }),
            )
    }
```

> 抄它的是 `ToolAction` 这个「先把动作枚举出来、再决定哪个按钮摆出来」的形状（`:25-31` 注释：「只保留已经能用的：没有功能的按钮不摆出来」）；**不要**抄 `div + on_mouse_down`。

### 4.3 带 tooltip 的图标按钮（该抄这个）（`book_chrome.rs:142-157`）

```rust
/// 顶栏/工具栏用的图标按钮：`Button::new(id).icon(..).tooltip(..).small()`。
///
/// icon-only + `small()` = 24px（`docs/gpui/findings.md` 第三节 `Button` 行），
/// 宽度由 `Button` 根节点的 `flex_shrink_0` 保证不被压缩（`button.rs:671`）。
fn icon_button(
    id: &'static str,
    icon: IconName,
    tooltip: &'static str,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    Button::new(id)
        .icon(icon)
        .tooltip(tooltip)
        .small()
        .on_click(on_click)
}
```

### 4.4 「按钮承载不了 tooltip」时的官方落点（`gpui-component-0.9.1/src/button/button.rs:429-444`）

```rust
    /// Set the tooltip of the button with action to show keybinding.
    pub fn tooltip_with_action(
        mut self,
        tooltip: impl Into<SharedString>,
        action: &dyn gpui::Action,
        context: Option<&str>,
    ) -> Self {
        self.tooltip = Some((
            tooltip.into(),
            Some((
                Rc::new(action.boxed_clone()),
                context.map(|c| c.to_string().into()),
            )),
        ));
        self
    }
```

配套：tooltip 会去查该 Action 的按键绑定并画在提示里（`tooltip.rs:74-77` → `Kbd::binding_for_action`，`tooltip.rs:98-111`）。这就是 opsdesk 那句「按钮承载不了就用 action 触发 tooltip」在 0.9.1 里的准确实现点。

### 4.5 非按钮元素要 tooltip：把内容塞进 Button（`book_tree.rs:667-700`）

```rust
                            .child({
                                // 行内容用 Button 承载：Button 有官方 `.tooltip()`（ListItem 没有）
                                let tip = if h_note.is_empty() {
                                    h_addr.clone()
                                } else {
                                    format!("{}\n{}", h_note, h_addr)
                                };
                                gpui_component::button::Button::new(format!("row-{h_addr}"))
                                    .h(px(ROW_HEIGHT - 4.0))
                                    .w_full()
                                    .tooltip(tip)
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .min_w_0()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .w_2()
                                                    .h_2()
                                                    .rounded_full()
                                                    .flex_shrink_0()
                                                    .bg(dot),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate()
                                                    .text_sm()
                                                    .child(name.clone()),
                                            ),
                                    )
                            });
```

### 4.6 菜单项必须是 Action（`book_menu.rs:182-194`）

```rust
/// 分组菜单被点中的动作：带上组下标。
///
/// 带字段的动作必须走 `#[derive(Action)]`（`actions!` 宏只生成 unit struct，
/// 见 `gpui-pre-0.3.12/src/action.rs:25-41`）。`no_json` 免掉序列化绑定
/// （`derive_action.rs:121-128`）：这些动作只由菜单直接派发，不从 keymap JSON 建。
#[derive(Clone, Debug, PartialEq, Eq, Action)]
#[action(namespace = ldesk_book, no_json)]
pub struct GroupAction {
    /// 组下标（`BookView::groups` 的 0 基下标）。
    pub group: usize,
    /// 点了哪一项。
    pub item: GroupMenuItem,
}
```

派发与接收（`book_window.rs:1131-1133`、`:681-715`）：

```rust
            .on_action(cx.listener(Self::on_group_action))
            .on_action(cx.listener(Self::on_host_action))
            .on_action(cx.listener(Self::on_blank_action))
```

### 4.7 HUD 固定宽度列的写法（照抄目标：`push_window.rs:85-92` + `:367-425`）

```rust
fn label(text: impl Into<String>) -> impl IntoElement {
    div()
        .w_24()
        .flex_shrink_0()
        .text_sm()
        .text_color(gpui_kit::rgb(0x55607a))
        .child(text.into())
}
```

```rust
            table = table.child(
                gpui_component::h_flex()
                    .gap_2()
                    .w_full()
                    .py_1()
                    .child(
                        div()
                            .w_48()
                            .flex_shrink_0()
                            .truncate()
                            .text_sm()
                            .child(row.addr.clone()),
                    )
                    // 进度条 + 百分比
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_2()
                            .rounded_full()
                            .bg(cx.theme().border)
                            .child(
                                div()
                                    .h_2()
                                    .rounded_full()
                                    .bg(color)
                                    .w(gpui_kit::relative(pct(row.percent))),
                            ),
                    )
                    .child(
                        div()
                            .w_12()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(color)
                            .child(format!("{}%", row.percent)),
                    )
```

### 4.8 画面管线：每帧替换 RenderImage + 16ms 只取最新（`session_window.rs:437-462`）

```rust
                // 每 16ms 取一次最新帧：UI 通道是"只取最新"，避免画面越拖越久
                cx.spawn(async move |this, cx| loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(16))
                        .await;
                    let ok = this
                        .update(cx, |view: &mut SessionView, cx| {
                            let mut latest: Option<(u32, u32, Vec<u8>)> = None;
                            loop {
                                match view.rx.try_recv() {
                                    Ok(f) => latest = Some(f),
                                    Err(TryRecvError::Empty) => break,
                                    Err(TryRecvError::Disconnected) => break,
                                }
                            }
                            if let Some((w, h, rgba)) = latest {
                                view.push_rgba(w, h, rgba);
                                cx.notify();
                            }
                        })
                        .is_ok();
                    if !ok {
                        break;
                    }
                })
                .detach();
```

```rust
    fn push_rgba(&mut self, w: u32, h: u32, rgba: Vec<u8>) {
        let Some(buf) = ImageBuffer::from_raw(w, h, rgba) else {
            return;
        };
        self.image = Arc::new(RenderImage::new([Frame::new(buf)]));
        self.w = w;
        self.h = h;
        self.frames_since += 1;
    }
```

### 4.9 颜色语义坑（`session_window.rs:310-319`）——照抄注释，别照抄过程

```rust
                    for (w, h, nv12) in frames {
                        let mut bgra = vec![0u8; (w * h * 4) as usize];
                        ldesk_host::convert::nv12_to_bgra(&nv12, w as usize, h as usize, &mut bgra);
                        // RenderImage 是 **BGRA** 语义（gpui-kit assets.rs:61），
                        // 这里**绝不能**再 swap(0,2)，否则红蓝互换（D1 红桌面显示成蓝的，实测踩到）。
                        let rgba = bgra;
                        let _ = ui_tx.send((w, h, rgba));
                    }
```

### 4.10 窗口壳的官方起窗法（`book_window.rs:1349-1358`）

```rust
        let bounds = gpui_kit::WindowBounds::Windowed(gpui_kit::Bounds::centered(
            None,
            gpui_kit::size(gpui_kit::px(520.0), gpui_kit::px(820.0)),
            cx,
        ));
        let opts = WindowOptions {
            window_bounds: Some(bounds),
            ..gpui_component::TitleBar::window_options()
        };
        gpui_kit::open_window(opts, cx, move |w, cx| {
```

### 4.11 TitleBar 的正确用法（`book_chrome.rs:73-100`）

```rust
pub fn title_bar(
    local_name: impl Into<SharedString>,
    on_settings: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    let local_name: SharedString = local_name.into();

    TitleBar::new()
        // 左边：主机名。`min_w_0()` 让它可收缩（否则长主机名会把右边的按钮挤出去），
        // `truncate()` = overflow_hidden + nowrap + 省略号（gpui-pre-0.3.12/src/styled.rs:137-141）。
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_sm()
                .text_color(cx.theme().foreground)
                .child(local_name),
        )
        // 右边：「设置」。TitleBar 内部是 justify_between，第二个 child 自然贴右端，
        // 且落在 WindowControls 的左边（title_bar.rs:379-410）。
        .child(
            Button::new(SETTINGS_BUTTON_ID)
                .icon(IconName::Settings)
                .tooltip("设置")
                .small()
                .on_click(on_settings),
        )
}
```

---

## 五、与 opsdesk 现状的差异

opsdesk 参照文件：`crates/opsdesk-ui/src/window/session/mod.rs`（1002 行）、`window/settings/mod.rs`（282 行）。

> ⚠️ 行号时效：`window/session/mod.rs` 在本报告写作期间**正被并行修改**（`2026-11-15 12:55` 仍在校验），其行号会漂移；本节已按该时间点校正一次。若行号对不上，以行内引用的**符号名/字符串**（如 `MAX_SESSIONS`、`#session-frame`、`window_min_size`）为准重搜。`settings/mod.rs`、`book/mod.rs`、`infra/config.rs` 在本轮内未变。

| 维度 | LDesk（参考实现） | opsdesk（现状） | 判定 |
|---|---|---|---|
| 窗口壳 | **无 TitleBar**，`WindowOptions::default()`（`session_window.rs:424`）；连窗口标题文案都没有 | `TitleBar::new().bg(title_bar).child("远程会话 · {target}")` + `TitleBar::window_options()`（`session/mod.rs:674-677`、`:887`） | opsdesk 更完整；但 `.bg()` 的写法撞了 LDesk 的坑（见建议 R1） |
| 工具条控件 | 自绘 `div` + `on_mouse_down`，**无 tooltip / 无 hover / 无 id / 非 Button**（`session_window.rs:99-138`） | 官方 `Button` + `.label()` + `.ghost()` + `.tooltip()` + `.when(can_ctrl, …)`，6 个按钮（`session/mod.rs:527-600`） | **opsdesk 明显更好**，不要回退 |
| 工具条内容 | 3 个：发送文件 / 发送目录 / 断开（`session_window.rs:213-215`） | 6 个：单屏→所有屏、适应窗口→实际大小、文本剪贴板、Ctrl+Alt+Del、截图、断开（`session/mod.rs:535-599`） | opsdesk 已覆盖 LDesk；相对 LDesk `docs/26-session-ui-baseline.md:74-75` 的 9 控件 + 电源菜单，两边都还缺「画质预设 / 帧率上限 / 全屏 / HUD 开关 / 电源▾」 |
| HUD | 一条拼好的字符串 + 第二行文件行，每秒刷新一次（`session_window.rs:176-203`、`:163-171`） | `h_flex().gap_3()` + 8 段 `div().text_xs()`，**无刷新节流**、指标来自探测而非推流（`session/mod.rs:603-666`） | LDesk 的刷新节流值得抄；opsdesk 的分段布局值得保留 → 两者合并 |
| 画面管线 | `Arc<RenderImage>` 每帧整体替换 + 16ms 只取最新（`session_window.rs:140-148`、`:437-462`） | 每 250ms 抓一帧 **落盘 BMP**，再 `img(path)` 渲染（`session/mod.rs:410-437`、`:695-717`） | LDesk 优（无磁盘 IO、无延迟累积）；opsdesk 是临时方案 |
| 缩放 | 只有 `Contain`（`session_window.rs:224`）；「实际大小」**未找到** | `Scale::Fit`（`Contain`）/ `Scale::Actual`（外层钉 `px(rw)×px(rh)` + `Fill`）双档（`session/mod.rs:53-73`、`:695-717`） | opsdesk 功能更全；但画面区容器**没有 `overflow_hidden()`**（`session/mod.rs:683-693`），实际大小超出时会溢出 → 补一个 |
| 坐标映射 | **两套且不一致**：`to_remote` 扣 28px HUD + letterbox（`session_window.rs:70-96`）／`input_hook::map_point` 整窗等比不看 letterbox（`input_hook.rs:53-79`） | **一套**：`map_to_remote(pos, rect, remote)`，`rect` 由 `canvas` 在 paint 时记录，扣 letterbox + clamp（`session/mod.rs:366-396`、`:735-737`） | opsdesk 更正确；**保持单一映射源** |
| 输入采集 | Win32 `WH_MOUSE_LL/WH_KEYBOARD_LL` 全局钩子 + 独立消息循环线程（`input_hook.rs:127-163`） | `window.on_mouse_event(MouseMove/MouseDown/MouseUp)`（窗口级，不依赖命中测试）+ `on_mouse_down/up/move` 兜底（`session/mod.rs:727-839`） | opsdesk 更干净；LDesk 注释里"必须全局钩子"的结论**不适用于 opsdesk** |
| 单例 / 上限 | **未找到**（每次 spawn 新进程，`book_window.rs:938-949`） | 进程内 `static SESSIONS: Mutex<Vec<(String, AnyWindowHandle)>>` + `MAX_SESSIONS = 4`；同目标 `window.activate_window()` 聚焦；满了返回中文错误（`session/mod.rs:24-27`、`:856-908`） | opsdesk 已实现文档要求（LDesk `docs/26-session-ui-baseline.md:11`），LDesk 反而没做 |
| 主题 | 会话窗口硬编码 `rgb(0x…)`；`ThemeMode` 全仓 2 处且都写死 `Dark`（`book_window.rs:1344`、`push_window.rs:585`） | 三态 `system/light/dark`：`prefs.theme` + `settings::apply_theme` + `infra::theme::system_prefers_dark()`（`settings/mod.rs:236-260`、`prefs.rs:19-20`） | opsdesk 更完整。**但存在两套并行实现**：`app.rs:20-21` 的 TODO 注释与 `app.rs:96-98` 的测试仍断言「System → Light」，与 `main.rs::windows_apps_use_light`／`settings::apply_theme` 冲突 |
| 设置窗口 | 无独立设置页（通讯录顶栏「设置」按钮只是 `notepad.exe` 打开 book 文件，`book_window.rs:1157-1161`） | 官方 `Settings` + `SettingPage/SettingGroup/SettingItem::render` + `Button::primary/ghost` 选中态（`settings/mod.rs:107-215`） | opsdesk 自成一套，LDesk 无从参照 |
| 窗口尺寸/位置记忆 | **未找到**，全固定居中尺寸（`book_window.rs:1349-1353`、`push_window.rs:589-593`、`session_window.rs:424`） | 主窗口**尺寸**已记忆（`config.window_w/h` + `start_size_ticker` 每 2s 对比落盘，`book/mod.rs:76-175`；`config.rs:15-18`、`:82`）；**位置不记忆**；会话窗口完全不记忆（`session/mod.rs:880-889` 固定 1100×740） | opsdesk 略优，但两项都缺：位置、会话窗口尺寸 |
| 窗口最小尺寸 | 无（`session_window.rs:424` 默认选项） | 有：`window_min_size` 820×560（`session/mod.rs:887`） | opsdesk 更稳 |

---

## 六、给 opsdesk 的改造建议

> 原则：**抄 LDesk 已验证的坑规避与管线，不抄它欠账的部分**（无 TitleBar、自绘按钮、硬编码色、无单例）。

### R1（P0）TitleBar 不要用容器 `.bg()` 盖底色
opsdesk 现在三处都这么写：`session/mod.rs:674-675`、`settings/mod.rs:196-198`、`app.rs:38-40`。
LDesk 的实测结论（`book_chrome.rs:14`）：`TitleBar` 自己画 `linear_gradient(title_bar ⇄ background)`（`gpui-component-0.9.1/src/title_bar.rs:22-37`，用点 `:345-348`），**一加 `.bg()` 渐变就没了**。
改法：去掉 `.bg(...)`，只给子元素上 `text_color(cx.theme().foreground)`（`book_chrome.rs:83-90`）。

### R2（P0）HUD 从"一条字符串"升级为"固定宽度列 + 节流刷新"
- 抄 LDesk 的刷新节流：`if self.last_tick.elapsed() >= Duration::from_secs(1) { …fps = frames/秒… cx.notify(); }`（`session_window.rs:163-171`）。
- 抄 LDesk 推送窗口的列宽纪律：`label()` 用 `.w_24().flex_shrink_0()`（`push_window.rs:85-92`），数值列 `.w_12()/.w_16().flex_shrink_0()`（`:396-412`）。
- opsdesk 现状 8 段纯 `div().text_xs()`（`session/mod.rs:609-665`），数值一变（`1.8 fps` → `12.3 fps`）整行右侧会平移；给每段固定宽度即可消除抖动。
- 建议 HUD 结构：`目标/密钥/意图`（左，可截断 `.min_w_0().truncate()`）+ `分辨率/帧率/码率/RTT`（固定列 4 段）+ 连接状态（右，`theme().success/danger`）。

### R3（P0）"按钮承载不了就用 action 触发 tooltip"的落地写法
三条路，按元素类型选：
1. **是按钮** → `Button::new(id).label(..).tooltip("…")`（`book_chrome.rs:146-157`）；需要显示快捷键时用 `tooltip_with_action(text, &ACTION, Some("context"))`（`button.rs:429-444`）。opsdesk 现有 `.tooltip(...)` 已合规（`session/mod.rs:554-575`），只需补 Action 版本。
2. **不是按钮但需要 tooltip**（HUD 段、树行、状态点）→ 内容包进 `Button`（`book_tree.rs:668-700` 的已验证写法；`Button` 根节点自带 `flex_shrink_0`，`button.rs:671`，不会压扁布局）。
3. **菜单/命令面板项** → 必须是 gpui `Action`：`#[derive(Clone, Debug, PartialEq, Eq, Action)] #[action(namespace = …, no_json)]`（`book_menu.rs:184-194`），在祖先元素 `.on_action(cx.listener(..))` 接收（`book_window.rs:1131-1133`），派发用 `cx.defer(move |cx| cx.dispatch_action(&action))`（`book_window.rs:1094`）。
   ⚠️ 注意 `ManagedTooltipExt`（`tooltip.rs:246`）是 `pub(crate)`，外部 crate **拿不到** `managed_tooltip`，所以"任意元素挂 tooltip"只有上面第 2 条路可走。

### R4（P1）画面管线换成 RenderImage，删掉 BMP 落盘
按 `session_window.rs:140-148` + `:437-462` 原样实现，并严守 `:315-318` 的 BGRA 语义（不要 swap(0,2)）。收益：去掉每帧磁盘写、去掉"取帧和输入事件抢一个 socket"的问题（opsdesk 现在已用双 socket 绕开，`session/mod.rs:110-111`，换成 RenderImage 后可以进一步简化）。

### R5（P1）「实际大小」补 `overflow_hidden()`，并保持单一坐标映射
- opsdesk 的 `Actual` 分支外层钉死 `px(rw)×px(rh)`（`session/mod.rs:697-709`），语义等价 1:1，没问题；但画面区容器 `#session-frame`（`:683-693`）只写了 `rounded_md/border_1/flex`，**没有 `overflow_hidden()`**，远端分辨率大于窗口时会溢出到边框外。补一行 `overflow_hidden` 即可。
- 缩放切换后必须同步刷新 `image_bounds`／`map_to_remote` 用的 `rect`（opsdesk 由 `canvas` 每帧回写，`:735-737`，已正确）；**不要**像 LDesk 那样再写一套"扣 HUD 28px"的换算（`session_window.rs:76`、`input_hook.rs:75`）。

### R6（P1）主题：合并两套「跟随系统」实现，并让会话窗口只吃 theme token
- 现状冲突：`app.rs:20-21` 仍是 TODO 注释、`app.rs:96-98` 测试断言 `System → Light`；而真实逻辑在 `apps/opsdesk-client/src/main.rs::windows_apps_use_light()` 与 `settings/mod.rs:245-260`。
- 建议：`ThemePreference::mode()` 改为调用 `infra::theme::system_prefers_dark()`（与 `settings::apply_theme` 同一函数），删掉 `app.rs` 里过时的 TODO 与那条断言测试。
- 会话窗口内**只允许**出现 `cx.theme()`；LDesk 的反例是 `session_window.rs:112/192/212/221` 的 `rgb(0x…)`——LDesk 自己的文档已经判定这会让切主题立刻露馅（`docs/gpui/findings.md:45`）。

### R7（P1）单例表补"窗口被用户关掉"的即时清理
opsdesk 的清理时机是**下次 `open()` 时 retain**（`session/mod.rs:866-869`、`:911-918`），即用户手动 × 掉 3 个窗口后，不开新窗口就仍算"满 4 个"→ 第 5 次打开才会报错。建议在窗口关闭时清理，或把判定改成"先 retain 再判上限"（现在是先 retain 再比 `>= MAX_SESSIONS`，逻辑已对，只是计数在 UI 上不可见）。LDesk 这边**无可参照**（多进程模型，没有会话表）。

### R8（P2）窗口尺寸/位置记忆：在 opsdesk 现有 ticker 上扩展
LDesk **完全没有**（见证据表第 8 条），所以照 opsdesk 自己的 `start_size_ticker` 扩（`book/mod.rs:76-175`）：
1. 会话窗口也起一个"2s 对比 `window.bounds()` → 变了就落盘"的 ticker（照 `book/mod.rs:159-167` 的 `differs` 写法，`config.rs:82`）；
2. 落盘内容从"只有 size"扩成"size + origin"，`AppConfig` 加 `window_x/window_y`（带 `#[serde(default)]`，兼容旧文件，`config.rs:112-124` 已有兼容测试范式）；
3. 恢复时用 `WindowBounds::Windowed(Bounds::new(point(px(x), px(y)), size(...)))` 而不是 `Bounds::centered`（LDesk 一律 `centered`，`book_window.rs:1349`）。

### R9（P2）工具条补齐到文档基线，但保持"只摆能用的"
LDesk 的原则值得照抄：`session_window.rs:25`「只保留已经能用的：没有功能的按钮不摆出来」。opsdesk 目前 6 个按钮里有 3 个点了只改 `status` 文案（"待协议接入"，`session/mod.rs:561-562`、`:577-578`、`:588`）——按同一原则，建议要么接上协议，要么加 `.disabled(true)` + tooltip 说明"待接入"，避免"点了没反应"。

### R10（P2）四个"LDesk 未找到"的项，opsdesk 自己定标准
LDesk 无参考价值，但这四项是用户明确要的（LDesk `docs/26-session-ui-baseline.md:11`、`:24`）：
1. **监视模式标题栏文案**：LDesk 会话窗口连标题都没有 → 未找到；opsdesk 可在 `TitleBar`（`session/mod.rs:674-677`）上按 `intent == Monitor` 追加"监视模式 · 只读"；
2. **每台单例 / ≤4**：已实现（`session/mod.rs:24-27`、`:856-908`）；
3. **适应窗口 / 实际大小**：已实现（`session/mod.rs:53-73`），补 R5；
4. **窗口尺寸位置记忆**：见 R8。

---

## 附录 A：被写在注释里的 gpui / gpui-kit 坑（逐条摘录）

> 以下 14 条全是 LDesk 自己踩过并写进注释/文档的，原文引用。

1. **每帧新建 `RenderImage`，绝不缓存 `ImageSource`**（`session_window.rs:9-11`）
   > 「关键取舍：**每帧都新建 RenderImage**（`Arc<RenderImage>` 替换），旧的那个由 Arc 引用计数释放；不要缓存 `ImageSource` 句柄，那份句柄留在 gpui 的 atlas 里会泄漏（spike 里 1.5GB/s 的坑就是这么来的）。」
2. **`RenderImage` 是 BGRA 语义，不能再 swap(0,2)**（`session_window.rs:315-316`）
   > 「RenderImage 是 **BGRA** 语义（gpui-kit assets.rs:61），这里**绝不能**再 swap(0,2)，否则红蓝互换（D1 红桌面显示成蓝的，实测踩到）。」
3. **这套窗口收不到 gpui 鼠标/键盘事件**（`session_window.rs:153`、`hotkey.rs:3-5`、`input_hook.rs:3-5`）
   > `hotkey.rs:3-5`：「为什么不用按钮：这套 gpui 窗口上鼠标事件根本不触发（M3 期间实测过，最后是靠 WH_MOUSE_LL 钩子做远程输入的）。所以本地入口用 RegisterHotKey，它在任意前台/后台都稳定。」
   > `input_hook.rs:3-5`：「实测（M3 第 8、9 轮）在这套窗口上**连根元素的鼠标事件都不触发**」。
   > ⚠️ 这条与 opsdesk 的实测结论冲突：opsdesk 用 `window.on_mouse_event`（窗口级、不依赖命中测试）已经能收到事件（`opsdesk window/session/mod.rs:728-730`、`:746-816`）。→ **不要照搬全局钩子**。
4. **UI 通道只取最新帧，避免延迟累积**（`session_window.rs:437`）
5. **UI 推送的 connect_timeout 要给 20s**（`session_window.rs:531`）
   > 「UI 推送常与画面抢链路，5s 太紧（实测超时）」
6. **输入映射里 HUD 高度被写死 28px**（`input_hook.rs:75`）
   > 「顶部 HUD 约 28px，先按整窗等比（v1 精度够用）」——与 `session_window.rs:76` 的 `px(28.0)` 是同一个常数，但真实 HUD 高度不含第二行与工具条，两套映射都对不齐。
7. **0.9.1 的浮层坐标系不可靠 → 用独立窗口承载表单**（`book_window.rs:468-469`）
   > 「0.9.1 的浮层坐标系不可靠（dialog/sheet 贴右、deferred 偏移），因此用**独立窗口**承载表单：坐标系正确、可拖动、Esc/取消能关。」
8. **系统文件对话框绝不能在 UI 线程同步弹**（`book_window.rs:569`、`:574`、`file_dialog.rs:89-90`）
   > 「导出通讯录：**后台线程**弹系统保存对话框，避免阻塞/破坏 GPUI 事件循环（实测同步弹会闪退）。」
   > 「comdlg32 自己会开模态循环，但绝不能在 UI 线程里等它」
   > 「宽字符串必须绑定到变量再取指针：写成 `PCWSTR(to_wide("csv").as_ptr())` 时那个 Vec 在语句结束就释放，系统拿到悬垂指针（实测导出必闪退）。」
9. **深色主题不是审美选择，是标题栏控件可见性的前提**（`book_window.rs:1343`）
   > 「深色主题：TitleBar 的窗口控制按钮用 theme.foreground 画，浅色主题在深色标题栏上等于隐形」
10. **窗口初始尺寸要按内容最小宽度给足**（`book_window.rs:1347-1348`）
    > 「通讯录给个合适的初始尺寸（窄窗口会把右上角的图标挤出可视区）／初始尺寸按内容最小宽度给足（顶栏三个按钮 + 搜索框），否则窄窗口会裁掉右边缘」
11. **不要用容器 `.bg()` 盖 TitleBar、不要自绘窗口控制键、不要硬编码行背景**（`book_chrome.rs:12-17` 表格）
    > 「`TitleBar::new().bg(rgb(0x1f2430))…` 用容器 `.bg()` 盖掉标题栏底色 → 不碰容器底色，只给子元素上 `cx.theme().foreground`。依据：`TitleBar` 自己画 `linear_gradient(title_bar ⇄ background)`（`title_bar.rs:22-37`，用点 `:345-348`）；**`.bg()` 一加，渐变色就没了**」
    > 「自绘 `— □ ×` 三个窗口控制键 → 一个都不画。Windows 上 `WindowControls` 无条件画 3 个控件（`title_bar.rs:254-297`）；自绘 = 双份、右端被挤爆」
    > 「行背景 `bg(rgb(0x1f2430))` → 不画，交给根容器（主题有一整套 token；硬编码值切主题立刻露馅）」
12. **Tree 的三条引擎事实**（`book_tree.rs:8-22`）
    > ①「`TreeItem` 的展开态在 `Rc<RefCell<TreeItemState>>` 里，克隆即共享（`gpui-base-0.9.1/src/tree.rs:40-46`）…**不要**每帧 `TreeItem::new` —— 那样每次都拿到一个新的 `RefCell`，展开态全丢。」
    > ②「`TreeState::set_items` 会静默清掉选中（`tree.rs:221-226`），而且 `set_items` 不发事件…所以 `sync` 必须**结构没变就不调 `set_items`**。」
    > ③「`Tree` 内部是 `uniform_list`：只量第一行，其余行按第一行的高度排（`uniform_list.rs:1-5`、`:43`）…本模块的解法：**两种行都钉死 `ROW_HEIGHT`**。」（`ROW_HEIGHT = 30.0`，`book_tree.rs:62`）
13. **`ListItem` 没有 tooltip；菜单项必须是 Action 且沿焦点路径冒泡**（`book_tree.rs:668`、`book_menu.rs:27-31`、`:45-46`）
    > 「行内容用 Button 承载：Button 有官方 `.tooltip()`（ListItem 没有）」
    > 「`menu` / `menu_with_icon` / `menu_with_icon_and_disabled` 都吃 `Box<dyn gpui::Action>`——这就是为什么菜单项必须是 `Action` 而不是闭包。」
    > 「官方测试证明「菜单项的 action 会沿 trigger 的祖先链冒泡到祖先元素上的 `.on_action(...)`」——这就是下面接线方式的出处。」
14. **菜单/浮层当子元素塞进内容流会破坏布局**（`ctx_menu.rs:3-4`、`:8-16`）
    > 「通讯录的右键菜单原来是当普通子元素 `root.child(menu)` 塞进 `flex_col` 根容器的，于是它参与内容流布局——占了高度、把 `flex_1` 的列表挤下去，位置也不是鼠标处。」
    > 正解三条：`request_layout` 只要 `Position::Absolute` 的空占位；`anchored().position(..)` 是**窗口坐标**；`deferred(...).with_priority(..)` 保证画在最上层且命中优先。

补充（同仓文档，非注释）：`docs/gpui/findings.md:12-16`（`flex_1` 必须配 `min_w_0()`；定宽侧 `flex_shrink_0()`；taffy 默认 BorderBox 所以 `w_full()+px_*` 不溢出；`flex_grow_1` 不能当占位；`h_flex=flex_row+items_center`）、`:28`（`open_window` 内部已包 `Root`，别双包）、`:30`（TitleBar 的 `theme.foreground` 隐形问题）、`:32`（`zoom_window()` 在 Windows 只做 `SW_MAXIMIZE`，不 toggle）、`:33`（Button 尺寸：medium 32 / small 24 / xsmall 20）、`:37`（**`Tooltip` 没有 `Root` 时不报错但永不显示**，`root.rs:605-611`）。

---

## 附录 B：本轮检索的「未找到」清单

| 项 | 检索方式 | 结论 |
|---|---|---|
| 会话窗口单例（同目标只开一个） | grep `单例`、`FindWindow`、`SetForegroundWindow`、`CreateMutex` 全仓 | 未找到（多进程模型天然"允许重复开"） |
| 会话窗口数量上限（≤4 之类） | grep `上限`、`MAX_` | 未找到（仅 `book_window.rs:94`、`:1456` 两处无关注释命中） |
| 跟随系统主题 / 浅深切换 UI | grep `ThemeMode` | 未找到（仅 2 处硬编码 `Dark`：`book_window.rs:1344`、`push_window.rs:585`） |
| 「实际大小」缩放档 | grep `ObjectFit`、`Scale` | 未找到（只有 `Contain`，`session_window.rs:224`） |
| 会话窗口 tooltip | grep `tooltip` 于 `session_window.rs` | 未找到（零命中） |
| 窗口尺寸/位置记忆 | grep `window_state`、`save_bounds`、`last_bounds`、`restore` | 未找到（四个窗口全 `Bounds::centered` 固定尺寸） |
| 会话窗口内的键盘快捷键绑定（KeyBinding） | grep `KeyBinding`、`bind_keys`、`register_action` | 未找到（只有 `book_window.rs:1134-1151` 的手写 `on_key_down` 过滤串） |

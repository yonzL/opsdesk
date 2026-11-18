# UI 规范可实现性复核（第 61 轮 · 用 gpui-kit 0.9.1 源码逐条对表）

> 对象：[`36-ui-requirements-spec.md`](36-ui-requirements-spec.md) 的 32 条验收判据 + 12 条决策。
> 方法：**只读** `gpui-component-0.9.1` / `gpui-base-0.9.1` / `gpui-pre-0.3.12` 源码 + 本仓 `Cargo.toml`，
> 按 `gpui-kit` 与 `gpui-kit-design-guides` 两个技能的要求核对真实签名（禁止按 CSS/React 类推）。
> 结论分四级：**A 可直接实现** · **B 需改写** · **C 需实测** · **D 需先改协议/依赖**。

---

## 0. 一句话结论

32 条判据里 **24 条 A 类可直接实现**、**5 条 B 类必须改写**（其中 1 条是我上一版规范写错的）、
**3 条 C 类需真机实测**；没有一条是 "0.9.1 做不到"。另有 **1 个设计规范冲突**需要你拍板（§6）。

---

## 1. 分级总表

| 判据 | 级别 | 依据 / 处理 |
|---|---|---|
| UI-01 工具栏四按钮 | A | `Button::primary()/ghost()` 均有 |
| UI-02 主机右键 9 项 | **B** | 生成没问题；但「编辑」开独立窗口必须写成 `编辑…`（设计指南 §文案），且菜单不能是唯一入口（§6） |
| UI-03 分组/空白菜单 | **B** | 同上：`导入通讯录…`/`导出通讯录…` 已带 `…`，但「新增主机」「重命名分组」开窗口，也要 `…` |
| UI-04 双击=控制 | A | 双击回调已有（`book/mod.rs:930-937`），只需按 prefs 选意图 |
| UI-05 纯鼠标走完全流程 | A | 前提是 UI-02/03 接线 |
| UI-06 tooltip 四项 | A | `Button::tooltip()` 已有；`ListItem` 无 tooltip → 内容包进 `Button`（LDesk 已验证写法） |
| UI-07 圆点 5s 探活 | A | `BookTree::set_reachability` 已实现，只缺调用 |
| UI-08 工具栏推送→空表 | A | — |
| UI-09 选择主机弹窗三态 | A | 独立窗口 + `Checkbox`（`checkbox.rs:102` `on_click(&bool)`） |
| UI-10 并发 4 真并行 | A | 状态层 `push_run` 已支持；窗口层改调 `run_to_completion` |
| UI-11 冲突三档落任务 | A | `SendSpec` 已有字段 |
| UI-12 结束汇总 | A | `push.rs` `summary` 已有 |
| UI-13 只重推失败 | A | `push.rs:255-265` 已有；窗口补一次启动 |
| UI-14 离线未尝试 | A | 换成 TCP `probe_once`（`book_window` 已有同款实现可抄） |
| UI-15 路径回显 | **D** | 需协议 `PutStart.dir` + `ResolvePath` |
| UI-16 右键开会话内传输 | A | — |
| UI-17 多选入队 + 串行 | A | `Checkbox` + `TransferQueue` 已有 |
| UI-18 续传 + SHA | **D** | 需协议侧 `.meta(size+sha)` |
| UI-19 会话工具条 8 控件 / 监视态 0 | A | `.when(can_ctrl, ..)` 已有；监视态不渲染整条即可 |
| UI-20 剪贴板双向 | A | 三个客户端方法已在（`client.rs:257-277`），只差 `on_click` |
| UI-21 截图存本机 | **B** | 见 §3.2：`image` 只开了 `jpeg` feature，存 PNG 要加 feature；建议存 JPEG |
| UI-22 HUD 帧率/码率真值 | **B** | 不需要协议：客户端按到达帧计数即可（`P-8` 降级为可选，只用于"采集后端/编解码器"两段） |
| UI-23 单例 ≤4 | A | 已在 |
| UI-24 断线态 + 重连 | **D** | 需 `Ping`（也可先用 read timeout 兜底） |
| UI-25 `rgb(0x` 归零 / TitleBar 无 `.bg()` | A | 1 处 `rgb(0x`，3 处 `.bg()` |
| UI-26 设置三项真生效 | A | `opsdesk.json` 读写已有 |
| UI-27 审计真实时间戳 | A | 本地 `chrono`/`SystemTime` 格式化即可（当前是拼死的当天零点） |
| UI-28 窗口尺寸+位置记忆 | A | `Bounds::new(origin, size)`（`geometry.rs:785`）+ `WindowBounds::Windowed(Bounds)`（`platform.rs:2759`） |
| UI-29 官方 `StatusBar` | A | `status_bar.rs:32,41,51,57` |
| UI-30 200 台可滚 + 滚动条可见 | **B** | 见 §3.1：**我上一版写错了**，Tree 自带滚动，不能再包 `overflow_y_scrollbar` |
| UI-31 监视态快捷键截图 | **C** | `on_key_down` 存在（`div.rs:520`），但全仓**没有任何 FocusHandle/快捷键先例** |
| UI-32 五处列表可滚 | **B** | Tree 走 `Scrollbar`，其余（两栏/队列/审计/密钥表/选主机）走 `overflow_y_scrollbar` |

---

## 2. 已核对通过的 API（可直接照着写）

| 用途 | 真实签名 | 证据 |
|---|---|---|
| 状态栏 | `StatusBar::new().left(child).right(child)`，`impl RenderOnce` | `gpui-component-0.9.1/src/status_bar.rs:32,41,51,57,77` |
| 滚动容器（非 Tree） | `ScrollableElement::overflow_y_scrollbar(self) -> Scrollable<Self>`，带可见竖向滚动条 | `src/scroll/scrollable.rs:16,67`；`src/scroll/mod.rs:9` 再导出 |
| 滚动条（配 Tree） | `Scrollbar::vertical(&H)`，`H: ScrollbarHandle + Clone`；**`UniformListScrollHandle` 已实现该 trait** | `gpui-base/src/scrollbar.rs:69,102,862` |
| Tree 内部滚动 | `uniform_list` + `.track_scroll(&scroll_handle)`；`TreeState::scroll_handle()`、`scroll_to_item(ix, strategy)` | `gpui-base/src/tree.rs:451,488,194,263-268` |
| Tree 右键菜单 | `Tree::context_menu(F)`，`F: Fn(usize, &TreeEntry, PopupMenu, &mut Window, &mut Context<TreeState>) -> PopupMenu`；**每行自动挂 `.context_menu`，并给被右键行 `secondary_selected`** | `src/tree.rs:57`；逐行挂载在 `:96-115`（`entry_state.is_right_clicked()`） |
| 菜单项 | `PopupMenu::menu(label, Box<dyn Action>)` / `separator()` / `label(..)`；`menu_with_icon_and_disabled` 可做置灰 | `src/menu/popup_menu.rs:483,119,125,571` |
| 任意元素挂菜单 | `ContextMenuExt` 对 `E: InteractiveElement + ParentElement + Styled` 自动实现 | `src/menu/context_menu.rs:23,43` |
| 勾选框 | `Checkbox::new(id).checked(bool).on_click(|&bool, w, cx| ..)` | `src/checkbox.rs:39,96,102` |
| 进度条 | `Progress::new(id).value(f32)` | `src/progress.rs:26,56` |
| 下拉选择 | `SelectState::new(items, selected_index, window, cx)` + `Select::new(&state)`；`Vec<SharedString>` 直接可用（无需自定义 delegate） | `src/select.rs:154,679`；本仓 `window/book/key_pick.rs:15,47,83` 已在用 |
| 输入框前缀 | `Input::new(&state).prefix(impl IntoElement)` | `src/input/input.rs:297` |
| 二次确认（官方） | `WindowExt::open_alert_dialog(&mut self, cx, build)` | `src/window_ext.rs:101`（⚠ 坐标待实测，见 §4.1） |
| 窗口位置恢复 | `WindowBounds::Windowed(Bounds<Pixels>)`；`Bounds::new(Point, Size)` | `gpui-pre/platform.rs:2759`；`geometry.rs:785` |
| 键盘事件 | `div().on_key_down(..)`；`KeyBinding::new(..)` | `gpui-pre/div.rs:520`；`keymap/binding.rs:10` |

---

## 3. 必须改写规范的三处

### 3.1 UI-30/32 滚动：Tree 不能再包 `overflow_y_scrollbar`（我上一版写错了）

**事实**：官方 `Tree` 内部就是 `uniform_list` + `.track_scroll(UniformListScrollHandle)`（`gpui-base/tree.rs:451,488`），
**滚轮滚动由它自己处理**；组件层 `Tree` 的 render 只是 `div().size_full().child(gpui_base::Tree…)`（`src/tree.rs:96-120`）。

**所以**：
- 外面再包一层 `.overflow_y_scrollbar()` 会造出**第二个滚动区域**，与 `uniform_list` 的虚拟化、`scroll_to_item`、
  以及被右键行的定位都脱钩——这是设计指南明确反对的"用嵌套 div 重建滚动"。
- 现状 `div().flex_1().overflow_hidden()`（`book/mod.rs:939`）真正的问题是**滚动条不可见**（`uniform_list` 不画滚动条），
  而不是"滚不动"；父层 `overflow_hidden` 只裁绘制，不拦滚轮。
  我上一版规范（36 §2.2.1，以及上一轮回复里的说法）写的"200 台滚不动"**未经实测**，此处撤回，
  改成"滚动条不可见，滚轮待实测"——写进 UI-30 的验收里。

**改写为**：
```rust
// 列表区：Tree 自带 uniform_list 滚动，不要再包 overflow_y_scrollbar
list_area = h_flex()
    .flex_1().min_w_0()
    .child(div().flex_1().min_w_0().child(tree_element))   // Tree 内部滚动
    .child(Scrollbar::vertical(&tree_state.read(cx).scroll_handle()).w(px(6.)));
```
（`Scrollbar::vertical` 接受 `UniformListScrollHandle`，见 `gpui-base/scrollbar.rs:102,862`；
宽度用 `w_1()`/`w(px(6.))` 属"滚动条槽位"这类可审计的物理边界例外。）

**其余五处列表**（两栏传输左右栏、传输队列、审计表、密钥表、选择主机树）不是 `uniform_list`，
按原规范用 `.overflow_y_scrollbar()`，但**被包裹元素必须给确定高度**（`h_full` 或显式 px），否则 bounds 为 0、滚轮无效。

### 3.2 UI-21 截图：`image` 只开了 `jpeg`，PNG 不可用

`crates/opsdesk-ui/Cargo.toml` 里是：
```toml
image = { version = "0.25.10", default-features = false, features = ["jpeg"] }
```
→ `PngEncoder` 不在编译进来的代码里。两条路：
1. **（推荐）截图存 JPEG**：会话窗本来每帧就是 q85 JPEG，截图 = 把当前帧文件复制到 `logs/shots/session-<ts>.jpg`，
   零新依赖、零重编码、零 UI 阻塞；
2. 若一定要 PNG：给同一依赖加 `features = ["jpeg","png"]`（不是新 crate，不违反"UI 依赖只此一个"，但要让 ADR 记一笔）。

规范改为：**截图存 JPEG（`logs/shots/session-YYYYMMDD-HHMMSS.jpg`）**，判定标准改为"文件可打开且尺寸等于当前分辨率"。

### 3.3 UI-22 HUD：帧率/码率不需要协议

客户端每 250ms 取到一帧，UI 侧维护 `frames / elapsed` 与 `bytes*8 / elapsed` 即可得到真实推流速率；
只有"HUD 里的采集后端 / 编解码器"两段需要被控端上报（本规范 HUD 没有这两段）。
→ §9 的 **P-8（Stats 上报）降级为可选**，UI-22 不再是 D 类。

---

## 4. 需要真机实测的三处

### 4.1 二次确认用 `open_alert_dialog` 的坐标（C）

`WindowExt::open_alert_dialog` 存在（`window_ext.rs:101`），但本仓已记录的 0.9.1 浮层缺陷是
`open_dialog` / `open_sheet` **贴右被裁**、`deferred + anchored` **+50/+300 偏移**（`docs/gpui/findings.md`、
`docs/27` §3）。**alert dialog 是否同样受影响，仓库里没有实测记录。**

**做法**：写一个 20 行探针（复用 `crates/opsdesk-ui/examples`？本仓没有 examples，就放一个 `--confirm-probe` CLI 子命令），
在 100%/150% 缩放下各弹一次，量按钮落点。
- 若正常 → 用 `open_alert_dialog` 做删除确认（符合设计指南对不可撤销操作的要求）；
- 若偏移 → 退化为**独立确认窗口**（440×200，`[取消][删除]`），与本项目已有的"表单用独立窗口"结论一致。

### 4.2 键盘快捷键（C，UI-31 与主窗口 F2/Delete/Ctrl+F/Enter）

`on_key_down`（`div.rs:520`）与 `KeyBinding`（`binding.rs:10`）都存在，但**全仓没有任何 `track_focus` / `FocusHandle` 用法**
（只有 `menu.rs` 的注释里提过）。也就是说：主窗口与会话窗目前都没有"谁持有焦点"的概念，按键事件可能压根不投递。

**做法（两步）**：
1. 主窗口 root 加 `.track_focus(&self.focus)`，窗口打开时 `window.focus(&self.focus)`；再用 `.on_key_down` 过滤。
2. 会话窗同理；**监视态**因为没有工具条，`Ctrl+Shift+S` / `Ctrl+Shift+V` 是**唯一入口**，所以这条必须先实测通过，
   否则监视态就只剩"看"（那时把截图降级为控制态专属，规范里已写了这个退路）。

### 4.3 关窗即断开（C，但风险低）

会话窗的连接存在 View 字段里，窗口关闭 → View drop → socket drop。理论成立，但要验证"关窗后被控端日志出现连接关闭"，
不能只看 UI 消失。

---

## 5. 设计规范体检（对 `gpui-kit-design-guides` 的硬项）

| 检查项 | 规范现状 | 判定 |
|---|---|---|
| 语义色 token，禁止裸色 | §2.2 已写死；UI-25 有判据 | ✅ |
| primary 只在决策区一个 | §2.3 已写死"每窗最多一个" | ✅ |
| destructive 用 AlertDialog + 点名对象 | 已写"删除 A线-1号？该操作不可撤销"+`[取消][删除]`；按钮用结果动词 `删除` | ✅（依赖 §4.1 实测） |
| 开窗命令带 `…` | 「推送…」「文件传输…」「选择密钥…」「导入/导出通讯录…」已带；**「编辑」开独立窗口却没带** | **B：改「编辑…」** |
| ContextMenu 不能是 essential command 的唯一路径 | **违反**：`编辑`/`新增主机`/`新增分组`/`删除` 只有右键；主界面无工具栏入口、无菜单栏 | **需拍板（§6）** |
| 选中行要有自身 surface（不许左侧色条） | 规范未写 → 补：选中用 `theme().accent/selected` 填行背景 + 前景加粗，不用左边框 | B：补一条 |
| 数值列右对齐 + tabular numerals | 规范未写 → 补：HUD 各数值段、表格字节/百分比右对齐、等宽数字 | B：补一条 |
| 滚动条归属滚动区域 | §3.1 改写后即满足（滚动条贴在 Tree 右侧） | ✅ |
| 空态给下一步动作 | §6 已写死 | ✅ |
| 图标按钮要有 accessible name | 规范未提 → 补：所有 icon-only 按钮 `.tooltip()` + aria label | B：补一条 |

---

## 6. 需要你拍板的一个冲突

**设计指南要求**：ContextMenu 不能是"必要命令"的唯一路径；主操作要常驻可见。
**你已定的 D-UI-2**：主窗口右键为主，工具栏只加「推送」。

冲突点：`新增主机` / `新增分组` / `编辑` / `删除` 目前只有右键（+ 我打算加的 F2/Delete 键）。
三个可选方案：

| 方案 | 做法 | 代价 |
|---|---|---|
| **A（推荐）** | 工具栏加一个 `+`（新增主机）图标按钮，其余仍走右键 + 键盘 | 与 D-UI-2 的"只加推送"有一点点偏离，但只多一个 icon 按钮，宽度够 |
| B | 工具栏保持三个按钮不动，改为在列表底部加一条常驻"操作行"（+ 新增主机 / 编辑 / 删除，按选中态启用） | 多一条 36px 高的行，200 台列表少了 1 行可视区 |
| C | 严格按 D-UI-2，只有右键 + 键盘 | 违反设计指南硬项；新用户发现不了新增入口 |

---

## 7. 复核后的动作

1. **改 36 号规范**：§2.2.1（滚动，按 §3.1 重写）、§5.6 截图（JPEG）、§9 P-8 降级、
   §5.1 菜单文案（`编辑…`）、新增三条设计硬项（选中态/数值对齐/图标按钮 name）。
2. **撤回**上一版规范（36 §2.2.1）与上一轮回复里"200 台滚不动"这句未经实测的判断，
   改成"滚动条不可见；滚轮是否可用待实测"（已写进 UI-30）。35 号文档不含该判断，无需改动。
3. 探针先做：`--confirm-probe`（AlertDialog 坐标）+ 主窗口 `track_focus` 冒烟（焦点模型），两个都过了再动 UI 代码。
4. 待你回 §6 的方案 A/B/C，我把选择写进 36 号 §0 冻结。

---

## 8. 第二轮复核（对应 36 号 D-UI-14…20 的修订）

### 8.1 TitleBar "只留最小化+关闭" → **做不到**（已写进 36 §5.1 附注）

| 事实 | 证据 |
|---|---|
| `TitleBar::render` **无条件**追加 `WindowControls`，没有开关 | `gpui-component/src/title_bar.rs:408-410` |
| `WindowControls` 按 `window.window_controls()` 画 min/max/close，**不读窗口选项** | `title_bar.rs:254-296`；`WindowControls` 的字段只有 `fullscreen/maximize/minimize/window_menu`（`gpui-pre/platform.rs:842-852`） |
| Windows 上这三键的**点击由系统非客户区命中区处理**，不是我们绑的回调 | `title_bar.rs:107-110` 注释原文 |
| `WindowOptions` 只有 `is_minimizable`，**没有 `is_maximizable`** | `gpui-pre/platform.rs:2660` |

**结论**：保留系统三键。想删"最大化"只能不用 `TitleBar` 自绘，而 LDesk 实测自绘会与系统三键**重复绘制、右端被挤爆**
（`docs/research/landesk-ui.md` 附录 A 第 11 条）。规范据此写成 `左：计算机名·opsDesk / 右：[设置] + 三键`。

### 8.2 两栏传输：**协议里没有下载**（新增 P-10）

`wire.rs` 的 `Request` 只有 `PutStart/PutChunk/PutEnd/List/Ping/Frame/Input/SetClipboard/GetClipboard/SendCad/Screenshot/Delete/Rename`，
**没有任何"取文件"的请求**。所以设计稿里的「← 下载」在当前协议下不可能实现，
必须新增 `Get { name, offset } -> chunk`（或等价的分块回包）。已在 36 §9 记为 **P-10**，并绑定 UI-17。

顺带两条：`List` 只回 `(name, is_dir, size)`，**没有 mtime** → 表头「修改时间」列做不出来，记 **P-11**。

### 8.3 三份上游参考的可用性核对（照抄前先看这条）

| 参考 | 能抄 | 不能抄（会踩坑） | 证据 |
|---|---|---|---|
| **WinSCP**（用户截图） | 骨架：顶部工具行 + 两栏 + **底部队列带计数** + 每栏"已选 N 项 · X / 共 M 项 · Y"汇总行 | 菜单栏、同步目录、书签、传输预设、标签页 —— 都是 FTP 工作流，工控单机传文件用不上 | 截图人工判读（无源码） |
| **RustDesk** | 选择模型（整行底色、`Ctrl`/`Shift`、盘符不可选）、队列行（方向图标 + `NN%` + 速度 + 状态）、冲突框的"应用于其它冲突" | **队列放右侧第三栏**（我们窗口只有 1060 宽，挤）、**失败只显示"错误"不显示原因**、**拖拽上传其实是坏的**（`if (isLocal) return;`） | `flutter/lib/desktop/pages/file_manager_page.dart:186-197,178,267-275`；`file_model.dart:1896-1957` |
| **TightVNC** | "每栏动作在列表下方"、单条总进度 + 取消、键盘 `Enter/Delete/Backspace` | **没有队列**（一次只能一个操作）、路径框只读无跳转、`..` 行可被选中并当真实文件提交（bug）、冲突框 6 键里有 2 个是死按钮 | `tvnviewer/tvnviewer.rc:82,91,96-98`；`ft-client-lib/FileTransferCore.h:136-140` |

→ 36 §5.5 的最终形态：**WinSCP 骨架 + RustDesk 选择/队列细节 + TightVNC 的键盘**，
并补三家都没做的三件：失败原因文本、队列行「重试」、目录空态文案。

### 8.4 本轮仍然 C 类（未验证，别当成已通过）

1. **队列行的进度条**：`Progress::new(id).value(f32)` 有（`progress.rs:26,56`），但它是**固定高度组件**，
   RustDesk 那种"进度条里嵌百分比文字"需要自绘（`div` + 两个宽度层 + 居中文字）。两者都可行，
   实现时先试 `Progress`，高度不符再自绘 —— 属实现选择，不影响规范。
2. **传输窗键盘**：仍卡在焦点模型（§4.2），已把键盘降为 P1 并写明前置条件。
3. **两栏等宽 + 队列可折叠**：纯 flex，无风险。

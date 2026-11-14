//! 通讯录右键菜单 —— 官方组件版（`gpui_component::menu`），**方案 A**。
//!
//! 这个文件只有一个职责：把「分组 / 主机 / 空白处」三种右键菜单**声明**成官方
//! [`PopupMenu`]，并把每一项绑到一个 gpui [`Action`] 上。菜单位置、遮罩、命中测试、
//! 键盘上下/回车/Esc、主题配色、hover、快捷键提示全部由官方组件负责，本文件一行都不自绘。
//!
//! 替换的是 `crate::window::book::menu` 那套自绘浮层（`deferred + anchored + 手搭遮罩 + 手刷颜色`）。
//! 老实现能跑，但代价是：颜色写死 `rgb(0x2b3446)`（切主题立刻露馅，见 `docs/gpui/findings.md:45`），
//! 上下键/回车/Esc 要自己补，贴边翻转要自己算（`ctx_menu.rs:259-273`）。官方组件这几件事
//! 本来就做完了，所以这里选 A。
//!
//! # 为什么构造出来的不是 `PopupMenu::new(...)`
//!
//! `gpui-component-0.9.1` 里 `PopupMenu::new` 是 **crate 私有**
//! （`menu/popup_menu.rs:346 pub(crate) fn new(cx: &mut App)`），外面唯一能拿到实例的入口是
//! `PopupMenu::build(window, cx, f)`（`popup_menu.rs:372-378`），而 `ContextMenuExt::context_menu`
//! 的闭包签名正好是 `Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu`
//! （`menu/context_menu.rs:23-29`）。所以本文件导出的三个构造函数都是**把传进来的
//! `PopupMenu` 折叠成新的 `PopupMenu`**，接线时直接塞进 `.context_menu(|menu, _, _| ...)`。
//!
//! 另外为了「不想要触发元素、只要一个 Entity」的场景，另给了三个
//! [`build_group_menu`] / [`build_host_menu`] / [`build_blank_menu`]，内部就是
//! `PopupMenu::build`。
//!
//! # 关键源码依据（gpui-component 0.9.1 / gpui-pre 0.3.12，非推测）
//!
//! - `menu/popup_menu.rs:483,561,571`：`menu` / `menu_with_icon` / `menu_with_icon_and_disabled`
//!   都吃 `Box<dyn gpui::Action>`——这就是为什么菜单项必须是 `Action` 而不是闭包。
//! - `menu/popup_menu.rs:891-943`：点中一项 → `activate` → 有 `handler` 走 handler，否则
//!   `dispatch_confirm_action`：先把焦点给 `action_context`（`:387-390`），再
//!   `window.dispatch_action(..)`。也就是说动作是**沿焦点路径冒泡**派发的。
//! - `menu/popup_menu.rs:1154-1174`：`dismiss` 之后把焦点还给 `previous_focus_handle`
//!   或 `action_context`，所以自己的焦点不会丢。
//! - `menu/popup_menu.rs:27-36`：`enter / escape / up / down / left / right` 的按键绑定
//!   是组件自带的（key context `"PopupMenu"`），不用再写。
//! - `menu/context_menu.rs:17-41`：`.context_menu(f)` 把元素变成 `relative` + 挂一个
//!   absolute 的 `ContextMenu` 子元素，**不影响父元素布局**。
//! - `menu/context_menu.rs:223-237`：它向 taffy 只要一个 `Position::Absolute` 的空占位，
//!   所以老实现里的「菜单进内容流把 `flex_1` 列表挤下去」那个坑（`ctx_menu.rs` 文首注释）
//!   组件版压根不存在。
//! - `menu/context_menu.rs:180-201`：内部就是 `deferred(anchored().position(..).snap_to_window_with_margin(px(8.)))`，
//!   和老实现同一个套路，但位置/翻转交给组件。
//! - `menu/context_menu.rs:399-407`：右键（`MouseButton::Right`）在 trigger 的 hitbox 内
//!   `stop_propagation` 后开菜单——所以行自己的菜单会吃掉事件，外层容器上的「空白菜单」不会被连带打开。
//! - `menu/context_menu.rs:584-638`：官方测试证明「菜单项的 action 会沿 trigger 的祖先链
//!   冒泡到祖先元素上的 `.on_action(...)`」——这就是下面接线方式的出处。
//! - `icon.rs:59-63`：`impl<T: IconNamed> From<T> for Icon`，所以 `gpui_kit::assets::IconName`
//!   可以直接当 `menu_with_icon` 的图标参数（不用再包一层 `gpui_component::Icon`）。
//! - `gpui-pre-0.3.12/src/action.rs:25-41` 与 `derive_action.rs:121-128`：带字段的动作要
//!   `#[derive(Action)]`；`#[action(no_json)]` 可以免掉 `serde::Serialize` / `schemars::JsonSchema`
//!   的负担（我们不从 JSON 建动作）。
//!
//! # 接线（`book_window.rs`，由 lead 落地；`MenuAct` / `apply_menu_ui` 是那个模块的私有项，
//! 只能写在那里）
//!
//! ```ignore
//! // ① render 开头先建 root（book_window.rs:955-959 那一段），补三行动作处理器
//! let mut root = div()
//!     .flex().flex_col().size_full()
//!     .track_focus(&focus)
//!     .on_action(cx.listener(Self::on_group_action))   // ← 新增
//!     .on_action(cx.listener(Self::on_host_action))    // ← 新增
//!     .on_action(cx.listener(Self::on_blank_action))   // ← 新增
//!     .on_key_down(cx.listener(...));                  // 原有过滤/退格逻辑不动
//!
//! // ② 三个处理器（放在 impl BookView 里；把动作翻成 MenuAct 后复用现有 apply_menu_ui）
//! impl BookView {
//!     fn on_group_action(&mut self, a: &crate::book_menu::GroupAction, w: &mut Window, cx: &mut Context<Self>) {
//!         use crate::book_menu::GroupMenuItem as I;
//!         let act = match a.item {
//!             I::Rename => MenuAct::Rename,
//!             I::Delete => MenuAct::Delete,
//!             I::Up => MenuAct::Up,
//!             I::Down => MenuAct::Down,
//!         };
//!         self.apply_menu_ui(MenuTarget::Group(a.group), act, w, cx);
//!         cx.notify();
//!     }
//!     fn on_host_action(&mut self, a: &crate::book_menu::HostAction, w: &mut Window, cx: &mut Context<Self>) {
//!         use crate::book_menu::HostMenuItem as I;
//!         let act = match a.item {
//!             I::RemoteControl => MenuAct::RemoteControl,
//!             I::RemoteMonitor => MenuAct::RemoteMonitor,
//!             I::SetKey => MenuAct::SetKey,
//!             I::Push => MenuAct::Push,
//!             I::Edit => MenuAct::Rename,   // 主机那项老代码里就叫 Rename（标签写「编辑」）
//!             I::Delete => MenuAct::Delete,
//!             I::Up => MenuAct::Up,
//!             I::Down => MenuAct::Down,
//!         };
//!         self.apply_menu_ui(MenuTarget::Host(a.group, a.host), act, w, cx);
//!         cx.notify();
//!     }
//!     fn on_blank_action(&mut self, a: &crate::book_menu::BlankAction, w: &mut Window, cx: &mut Context<Self>) {
//!         use crate::book_menu::BlankMenuItem as I;
//!         let act = match a.item { I::NewGroup => MenuAct::NewGroup, I::NewHost => MenuAct::NewHost };
//!         self.apply_menu_ui(MenuTarget::Blank, act, w, cx);
//!         cx.notify();
//!     }
//! }
//!
//! // ③ 组头（book_window.rs:822-845 那个 div）：加一行 context_menu，右边右键分支可以删掉
//! let gname = group.name.clone();          // 闭包 Fn + 'static，得先 clone 出来
//! let group_count = self.groups.len();
//! list = list.child(
//!     div()
//!         .id(("group", gi))               // 建议给稳定 id；没有也会退回 CodeLocation（见下）
//!         .px_2().py_1() /* ...原有样式... */
//!         .context_menu(move |menu, _w, _cx| {
//!             crate::book_menu::group_menu(menu, format!("分组：{gname}"), gi, gi > 0, gi + 1 < group_count)
//!         })
//! );
//!
//! // ④ 主机行（book_window.rs:879-947 那个 div）：同样加一行
//! .context_menu(move |menu, _w, _cx| {
//!     crate::book_menu::host_menu(
//!         menu,
//!         format!("主机：{}  {}", name_for_menu, addr_for_menu),
//!         gi, hi, hi > 0, hi + 1 < host_count,
//!     )
//! })
//!
//! // ⑤ 空白处：挂在外层列表容器上（book_window.rs:1080）
//! root = root.child(
//!     div().flex_1().overflow_hidden()
//!         .context_menu(|menu, _w, _cx| crate::book_menu::blank_menu(menu, "通讯录"))
//!         .child(list)
//! );
//! ```
//!
//! 需要 `use gpui_component::menu::ContextMenuExt as _;`（扩展 trait，不在 prelude 里）。
//!
//! 行元素没有 `.id()` 也行：`ContextMenuExt` 会退回 `ElementId::CodeLocation(caller)`
//! （`context_menu.rs:30-39`），官方测试 `item_click_fires_once_from_rows_without_an_id`
//! （`context_menu.rs:670-726`）正是「同一处调用点渲染多行、只开被点的那一份」。给稳定 id
//! 只是更稳。

use gpui_component::menu::PopupMenu;
use gpui_kit::assets::IconName;
use gpui_kit::{px, Action, App, Entity, SharedString, Window};

/// 菜单最小宽度（官方默认 8rem≈128px；通讯录里的标题是「主机：名字 地址:端口」，给宽一点）。
pub const MENU_MIN_WIDTH: f32 = 216.0;

// ─────────────────────────── 分组菜单 ───────────────────────────

/// 分组右键菜单里的四项。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GroupMenuItem {
    Rename,
    Delete,
    Up,
    Down,
    Import,
    Export,
}

impl GroupMenuItem {
    /// 菜单上显示的文字。
    pub fn label(self) -> &'static str {
        match self {
            GroupMenuItem::Rename => "重命名",
            GroupMenuItem::Delete => "删除",
            GroupMenuItem::Up => "上移",
            GroupMenuItem::Down => "下移",
            GroupMenuItem::Import => "导入通讯录",
            GroupMenuItem::Export => "导出通讯录",
        }
    }

    /// 左侧图标（gpui-kit 内置 Lucide，与老菜单 `book_window.rs:304-317` 一一对应）。
    pub fn icon(self) -> IconName {
        match self {
            GroupMenuItem::Rename => IconName::Pencil,
            GroupMenuItem::Delete => IconName::Trash,
            GroupMenuItem::Up => IconName::ArrowUp,
            GroupMenuItem::Down => IconName::ArrowDown,
            GroupMenuItem::Import => IconName::FileDown,
            GroupMenuItem::Export => IconName::FileUp,
        }
    }
}

/// 分组菜单被点中的动作：带上组下标。
///
/// 带字段的动作必须走 `#[derive(Action)]`（`actions!` 宏只生成 unit struct，
/// 见 `gpui-pre-0.3.12/src/action.rs:25-41`）。`no_json` 免掉序列化绑定
/// （`derive_action.rs:121-128`）：这些动作只由菜单直接派发，不从 keymap JSON 建。
#[derive(Clone, Debug, PartialEq, Eq, Action)]
#[action(namespace = opsdesk_book, no_json)]
pub struct GroupAction {
    /// 组下标（`BookView::groups` 的 0 基下标）。
    pub group: usize,
    /// 点了哪一项。
    pub item: GroupMenuItem,
}

// ─────────────────────────── 主机菜单 ───────────────────────────

/// 主机右键菜单里的六项。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HostMenuItem {
    /// 远程控制（界面行为；能否真的操作由服务端绑定的公钥角色决定）
    RemoteControl,
    /// 远程监视
    RemoteMonitor,
    SetKey,
    /// 打开文件传输（连这台主机）
    Transfer,
    Push,
    Edit,
    Delete,
    Up,
    Down,
}

impl HostMenuItem {
    /// 菜单上显示的文字（主机那项叫「编辑」，分组那项才叫「重命名」，
    /// 与老代码 `book_window.rs:1046-1048` 保持一致）。
    pub fn label(self) -> &'static str {
        match self {
            HostMenuItem::RemoteControl => "远程控制",
            HostMenuItem::RemoteMonitor => "远程监视",
            HostMenuItem::SetKey => "选择密钥…",
            HostMenuItem::Transfer => "文件传输…",
            HostMenuItem::Push => "推送",
            HostMenuItem::Edit => "编辑",
            HostMenuItem::Delete => "删除",
            HostMenuItem::Up => "上移",
            HostMenuItem::Down => "下移",
        }
    }

    /// 左侧图标。
    pub fn icon(self) -> IconName {
        match self {
            HostMenuItem::RemoteControl => IconName::Monitor,
            HostMenuItem::RemoteMonitor => IconName::Minus,
            HostMenuItem::SetKey => IconName::Key,
            HostMenuItem::Transfer => IconName::Folder,
            HostMenuItem::Push => IconName::Upload,
            HostMenuItem::Edit => IconName::Pencil,
            HostMenuItem::Delete => IconName::Trash,
            HostMenuItem::Up => IconName::ArrowUp,
            HostMenuItem::Down => IconName::ArrowDown,
        }
    }
}

/// 主机菜单被点中的动作：带上组下标与主机下标。
#[derive(Clone, Debug, PartialEq, Eq, Action)]
#[action(namespace = opsdesk_book, no_json)]
pub struct HostAction {
    /// 组下标。
    pub group: usize,
    /// 主机在组内的下标。
    pub host: usize,
    /// 点了哪一项。
    pub item: HostMenuItem,
}

// ─────────────────────────── 空白处菜单 ───────────────────────────

/// 空白处右键菜单的两项。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BlankMenuItem {
    NewGroup,
    NewHost,
    Import,
    Export,
}

impl BlankMenuItem {
    /// 菜单上显示的文字。
    pub fn label(self) -> &'static str {
        match self {
            BlankMenuItem::NewGroup => "新增分组",
            BlankMenuItem::NewHost => "新增主机",
            BlankMenuItem::Import => "导入通讯录",
            BlankMenuItem::Export => "导出通讯录",
        }
    }

    /// 左侧图标。
    pub fn icon(self) -> IconName {
        match self {
            BlankMenuItem::NewGroup => IconName::FolderPlus,
            BlankMenuItem::NewHost => IconName::Plus,
            BlankMenuItem::Import => IconName::FileDown,
            BlankMenuItem::Export => IconName::FileUp,
        }
    }
}

/// 空白处菜单被点中的动作（没有下标：作用于「最后一个分组 / 整本通讯录」，
/// 具体落点由 `apply_menu` 决定，见 `book_window.rs:483-512`）。
#[derive(Clone, Debug, PartialEq, Eq, Action)]
#[action(namespace = opsdesk_book, no_json)]
pub struct BlankAction {
    /// 点了哪一项。
    pub item: BlankMenuItem,
}

// ─────────────────────────── 三个构造函数 ───────────────────────────

/// 分组菜单：`重命名 / 删除 ── 上移 / 下移`。
///
/// - `title`：顶部那条不可点的标题（老菜单的「分组：车间A」）。
/// - `can_move_up` / `can_move_down`：首项/末项时把「上移」「下移」置灰
///   （`menu_with_icon_and_disabled`，`popup_menu.rs:571-580`）。
pub fn group_menu(
    menu: PopupMenu,
    title: impl Into<SharedString>,
    group: usize,
    can_move_up: bool,
    can_move_down: bool,
) -> PopupMenu {
    let mut menu = menu.min_w(px(MENU_MIN_WIDTH)).label(title).separator();
    for item in [GroupMenuItem::Rename, GroupMenuItem::Delete] {
        menu = menu.menu_with_icon(
            item.label(),
            item.icon(),
            Box::new(GroupAction { group, item }),
        );
    }
    menu = menu.separator();
    for (item, enabled) in [
        (GroupMenuItem::Up, can_move_up),
        (GroupMenuItem::Down, can_move_down),
    ] {
        menu = menu.menu_with_icon_and_disabled(
            item.label(),
            item.icon(),
            Box::new(GroupAction { group, item }),
            !enabled,
        );
    }
    menu
}

/// 主机菜单：`打开会话 / 推送 ── 编辑 / 删除 ── 上移 / 下移`。
pub fn host_menu(
    menu: PopupMenu,
    title: impl Into<SharedString>,
    group: usize,
    host: usize,
    can_move_up: bool,
    can_move_down: bool,
) -> PopupMenu {
    let mut menu = menu.min_w(px(MENU_MIN_WIDTH)).label(title).separator();
    for item in [
        HostMenuItem::RemoteControl,
        HostMenuItem::RemoteMonitor,
        HostMenuItem::Push,
    ] {
        menu = menu.menu_with_icon(
            item.label(),
            item.icon(),
            Box::new(HostAction { group, host, item }),
        );
    }
    menu = menu.separator();
    for item in [HostMenuItem::Edit, HostMenuItem::Delete] {
        menu = menu.menu_with_icon(
            item.label(),
            item.icon(),
            Box::new(HostAction { group, host, item }),
        );
    }
    menu = menu.separator();
    for (item, enabled) in [
        (HostMenuItem::Up, can_move_up),
        (HostMenuItem::Down, can_move_down),
    ] {
        menu = menu.menu_with_icon_and_disabled(
            item.label(),
            item.icon(),
            Box::new(HostAction { group, host, item }),
            !enabled,
        );
    }
    menu
}

/// 空白处菜单：`新增分组 / 新增主机`。
pub fn blank_menu(menu: PopupMenu, title: impl Into<SharedString>) -> PopupMenu {
    // 不写标题/分隔线：菜单更矮，贴近窗口底部时不容易被裁
    let _ = title;
    let mut menu = menu.min_w(px(MENU_MIN_WIDTH));
    for item in [
        BlankMenuItem::NewGroup,
        BlankMenuItem::NewHost,
        BlankMenuItem::Import,
        BlankMenuItem::Export,
    ] {
        menu = menu.menu_with_icon(
            item.label(),
            item.icon(),
            Box::new(BlankAction { item }),
        );
    }
    menu
}

// ─────────────── 需要独立 Entity<PopupMenu> 时的构造入口 ───────────────
//
// `.context_menu(..)` 已经包好 build + 定位 + 生命周期，正常接线用不上下面三个。
// 只有「不挂在某个触发元素上、自己管 Entity」时才用它们（例如将来做一个右键长按菜单）。

/// 像 [`group_menu`]，但直接建一个 `Entity<PopupMenu>`（`popup_menu.rs:372-378`）。
pub fn build_group_menu(
    window: &mut Window,
    cx: &mut App,
    title: impl Into<SharedString>,
    group: usize,
    can_move_up: bool,
    can_move_down: bool,
) -> Entity<PopupMenu> {
    let title = title.into();
    PopupMenu::build(window, cx, move |menu, _w, _cx| {
        group_menu(menu, title, group, can_move_up, can_move_down)
    })
}

/// 像 [`host_menu`]，但直接建一个 `Entity<PopupMenu>`。
pub fn build_host_menu(
    window: &mut Window,
    cx: &mut App,
    title: impl Into<SharedString>,
    group: usize,
    host: usize,
    can_move_up: bool,
    can_move_down: bool,
) -> Entity<PopupMenu> {
    let title = title.into();
    PopupMenu::build(window, cx, move |menu, _w, _cx| {
        host_menu(menu, title, group, host, can_move_up, can_move_down)
    })
}

/// 像 [`blank_menu`]，但直接建一个 `Entity<PopupMenu>`。
pub fn build_blank_menu(
    window: &mut Window,
    cx: &mut App,
    title: impl Into<SharedString>,
) -> Entity<PopupMenu> {
    let title = title.into();
    PopupMenu::build(window, cx, move |menu, _w, _cx| blank_menu(menu, title))
}

//! 通讯录 → `gpui-component` 的 `Tree` 适配层。
//!
//! 为什么不直接手写列表：分组折叠、键盘上下/左右导航、虚拟滚动、右键定位这几件事
//! `Tree` 已经做了，我们只负责「数据 → TreeItem」和「TreeEntry → ListItem」。
//!
//! # 3 个必须知道的引擎事实（都有源码行号，不是猜的）
//!
//! 1. **`TreeItem` 的展开态在 `Rc<RefCell<TreeItemState>>` 里，克隆即共享**
//!    （`gpui-base-0.9.1/src/tree.rs:40-46`、`:604-607` 的测试断言 `leaf.clone().expanded(true)`
//!    之后 `leaf.is_expanded() == true`）。所以「复用」= 缓存住同一个 `TreeItem`，
//!    `sync` 时把它的 `id` / `label` / `children`（都是 `pub` 字段，`:41-46`）就地更新，
//!    **不要**每帧 `TreeItem::new` —— 那样每次都拿到一个新的 `RefCell`，展开态全丢。
//!
//! 2. **`TreeState::set_items` 会静默清掉选中**（`gpui-base-0.9.1/src/tree.rs:221-226`：
//!    `selected_ix = None; right_clicked_ix = None`），而且 `set_items` 不发事件
//!    （`:835-854` 的测试 `set_items` 之后事件列表里没有它）。所以 `sync` 必须
//!    **结构没变就不调 `set_items`**，变了则自己按 id 把选中还原回去。
//!
//! 3. **`Tree` 内部是 `uniform_list`：只量第一行，其余行按第一行的高度排**
//!    （`gpui-pre-0.3.12/src/elements/uniform_list.rs:1-5` 文件头注释、
//!    `:43 item_to_measure_index: 0`）。分组行一行、主机行两行混排时，
//!    高度不一致就会串行错位/被裁。本模块的解法：**两种行都钉死 [`ROW_HEIGHT`]**。
//!
//! # 事件
//!
//! `Tree` 的选中不发事件（`gpui-component-0.9.1/src/tree.rs:93-96` 的
//! `TreeEvent` 只有 `Expanded`/`Collapsed`；`SelectUp`/`SelectDown` 那套是
//! `gpui-base` 内部的 `selected_ix`，`:428-439`），因此选中/双击由本模块在
//! `render_item` 里用 `ListItem::on_click` / `ListItem::on_mouse_down` 抛给调用方。
//! 注意 `gpui-base` 在**行外层**还挂了一个 `on_click`（`:470-475`），点分组行时
//! 它会自己 `toggle_expand`（`:441-445`），我们不用重写折叠逻辑。
//!
//! # 集成（lead 侧）
//!
//! 1. `lib.rs` 注册模块；2. `BookView` 里放一个 `BookTree`；3. 数据变化后调
//! `sync`；4. `render` 的返回值放进一个**有确定高度**的容器（`flex_1()` + `min_w_0()`），
//! 否则 `uniform_list` 没有可视高度。

use std::collections::HashMap;
use std::rc::Rc;

use gpui_component::{
    ActiveTheme as _, Icon, h_flex,
    list::ListItem,
    menu::PopupMenu,
    tree::{Tree, TreeEntry, TreeItem, TreeState, tree},
};
use gpui_kit::assets::IconName;
use gpui_kit::{
    App, AppContext, Entity, FontWeight, SharedString, Window, div, prelude::*, px,
};

use crate::infra::book_io::Group;

// ---------------------------------------------------------------- 常量

/// 单行高度。分组行与主机行**必须一样高**：`Tree` 内部 `uniform_list` 只按第一行量
/// （uniform_list.rs:1-5, :43）。主机行是「名字 + 地址」两行，按 `text_sm`(14px→约 21px 行高)
/// + `gap(1)` + `text_xs`(12px→约 18px) ≈ 40px，再加 `ListItem` 自带的 `py_1`（上下各 4px）
/// 得 48。改字号时同步改这里，否则两行内容会被压。
pub const ROW_HEIGHT: f32 = 30.0;

/// 分组节点 id 前缀（调试/日志里用，代码里不要靠解析 id 反推业务）。
pub const GROUP_ID_PREFIX: &str = "g:";

/// 主机节点 id 前缀。
pub const HOST_ID_PREFIX: &str = "h:";

// ---------------------------------------------------------------- id

/// 分组节点 id。`ordinal` 是「同名分组里的第几个」（0 基），用来保证 id 唯一。
pub fn group_id(name: &str, ordinal: usize) -> SharedString {
    if ordinal == 0 {
        format!("{GROUP_ID_PREFIX}{name}").into()
    } else {
        format!("{GROUP_ID_PREFIX}{name}#{ordinal}").into()
    }
}

/// 主机节点 id。`group` 传**分组名**，`ordinal` 是「同组同地址里的第几个」。
///
/// 用「地址 + 出现序号」而不是下标：插入/删除一台主机不会让后面所有行换 id，
/// 缓存复用和 `TreeState` 的选中还原才靠得住（官方 Non-negotiable：id 不能来自下标）。
pub fn host_id(group: &str, addr: &str, ordinal: usize) -> SharedString {
    format!("{HOST_ID_PREFIX}{group}\u{1f}{addr}#{ordinal}").into()
}

/// 同一 key 出现第几次（0 基）。分组名、主机地址各自去重时共用。
fn next_ordinal(seen: &mut HashMap<String, usize>, key: &str) -> usize {
    let slot = seen.entry(key.to_string()).or_insert(0);
    let ordinal = *slot;
    *slot += 1;
    ordinal
}

// ---------------------------------------------------------------- 业务节点

/// 一棵树上的一行对应的业务对象；`render` 的回调把它抛给调用方。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BookNode {
    /// 分组行。
    Group { name: String },
    /// 主机行。`identity` 是这台主机要用的私钥路径（`None` = 客户端默认私钥）。
    Host {
        group: String,
        name: String,
        addr: String,
        identity: Option<String>,
    },
}

impl BookNode {
    /// 该节点在树里的 id（和 `TreeItem::id` 是同一个值）。
    pub fn id(&self) -> SharedString {
        match self {
            BookNode::Group { name } => group_id(name, 0),
            BookNode::Host { group, addr, .. } => host_id(group, addr, 0),
        }
    }

    /// 主机节点的 `地址:端口`；分组节点返回 `None`。
    pub fn host_addr(&self) -> Option<&str> {
        match self {
            BookNode::Host { addr, .. } => Some(addr.as_str()),
            BookNode::Group { .. } => None,
        }
    }

    /// 主机节点的身份私钥路径（可能要连的机器才知道，所以跟节点一起抛出去）。
    pub fn identity(&self) -> Option<&str> {
        match self {
            BookNode::Host { identity, .. } => identity.as_deref(),
            BookNode::Group { .. } => None,
        }
    }

    pub fn group_name(&self) -> &str {
        match self {
            BookNode::Group { name } => name.as_str(),
            BookNode::Host { group, .. } => group.as_str(),
        }
    }

    pub fn is_host(&self) -> bool {
        matches!(self, BookNode::Host { .. })
    }
}

// ---------------------------------------------------------------- 行数据

/// `render_item` 需要的全部信息。渲染时只查这张表，**不扫 `groups`**：
/// 一个帧里 `uniform_list` 会为每个可见行调一次 render_item。
#[derive(Clone, Debug)]
enum Row {
    Group {
        name: SharedString,
        /// 该组的主机数（组行右侧的数字）
        count: usize,
    },
    Host {
        group: SharedString,
        name: SharedString,
        addr: SharedString,
        identity: Option<SharedString>,
        /// 备注（鼠标悬浮时浮出）
        note: SharedString,
        reachable: bool,
        /// 上次推给这台机器的版本号（账本里有才显示）
        version: Option<SharedString>,
    },
}

impl Row {
    fn to_node(&self) -> BookNode {
        match self {
            Row::Group { name, .. } => BookNode::Group {
                name: name.to_string(),
            },
            Row::Host {
                group,
                name,
                addr,
                identity,
                ..
            } => BookNode::Host {
                group: group.to_string(),
                name: name.to_string(),
                addr: addr.to_string(),
                identity: identity.as_ref().map(|s| s.to_string()),
            },
        }
    }
}

/// `TreeItem::id` → 行数据。
type RowTable = HashMap<SharedString, Row>;

// ---------------------------------------------------------------- 缓存

/// 一个分组的可复用节点。
///
/// `item` 与 `hosts` 里的 `TreeItem` 都是**长期持有**的：交给 `TreeState::set_items`
/// 的是它们的 `clone()`，`clone` 共享 `Rc<RefCell<TreeItemState>>`，所以用户在界面上
/// 折叠/展开的态不会被下一次 `sync` 抹掉。
struct GroupCache {
    /// 组名（写回 JSON / `expansion_states` 用，不做 id 字符串解析）
    name: SharedString,
    /// 复用的分组节点
    item: TreeItem,
    /// 该组的主机节点缓存：`(主机 id, TreeItem)`
    hosts: Vec<(SharedString, TreeItem)>,
}

impl GroupCache {
    fn new(name: &str, id: SharedString, expanded: bool) -> Self {
        Self {
            name: name.into(),
            // `.expanded()` 只在这里调一次：之后展开态归用户/`TreeState` 所有，
            // 每次 sync 再按 JSON 里的 `open` 覆盖就会和用户点击打架。
            item: TreeItem::new(id, name).expanded(expanded),
            hosts: Vec::new(),
        }
    }
}

// ---------------------------------------------------------------- BookTree

/// 通讯录树。持有 `Entity<TreeState>`（每帧 clone 进 `Tree`，共享展开态与选中态）。
pub struct BookTree {
    /// 鼠标悬停的行：(主机名, 备注, 地址)。给 BookView 画悬浮提示用。
    pub hover: std::rc::Rc<std::cell::RefCell<Option<(String, String, String)>>>,
    state: Entity<TreeState>,
    /// 可复用的分组/主机节点（保住展开态）
    cache: Vec<GroupCache>,
    /// 当前行的渲染数据；`sync` / `set_reachability` 换新的 `Rc`，`render` 只 clone 这个 `Rc`
    rows: Rc<RowTable>,
    /// 可达性：`地址:端口` → 是否可达（和 `book_window::probe_once` 的 key 一致）
    reach: HashMap<String, bool>,
    /// 上一次同步后的结构签名 `[(分组 id, [主机 id...])]`。
    /// 一样就不调 `set_items`（否则选中态会被清掉，见文件头事实 2）。
    structure: Vec<(SharedString, Vec<SharedString>)>,
}

impl BookTree {
    /// 创建。`window` 目前用不上（`TreeState::new` 只吃 `App`，gpui-base tree.rs:204），
    /// 但保留这个参数是为了和 `InputState::new(window, cx)` 之类组件同形，
    /// 以后要在这里挂焦点/窗口级快捷键时不用改签名。
    pub fn new<C: AppContext>(_window: &mut Window, cx: &mut C) -> Self {
        Self {
            hover: std::rc::Rc::new(std::cell::RefCell::new(None)),
            // `Context<TreeState>` DerefMut 到 `App`（gpui-pre app/context.rs:33），
            // 所以 TreeState::new(cx) 直接吃它
            state: cx.new(|cx| TreeState::new(cx)),
            cache: Vec::new(),
            rows: Rc::new(RowTable::new()),
            reach: HashMap::new(),
            structure: Vec::new(),
        }
    }

    /// 给 `Tree::new(&state, ..)` 用的实体句柄。lead 想直接 `cx.notify()` /
    /// `reveal_item` / 订阅 `TreeEvent` 时用这个。
    pub fn state(&self) -> Entity<TreeState> {
        self.state.clone()
    }

    /// 当前树里的行数（含有数据的行，不含折叠后看不见的）。
    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// 增量同步：把 `groups`（`book_json::Group`）映射进 `TreeState`。
    ///
    /// - 分组/主机节点按 id **复用**（`cache`），只有新出现的才 `TreeItem::new`；
    ///   `label`/`children` 是 `pub` 字段，直接就地改，不重建节点（重建会丢展开态）。
    /// - 结构没变 → 不碰 `TreeState`（否则 `set_items` 会清掉选中）；
    ///   结构变了 → `set_items` 后按 id 把选中还原回去。
    /// - 可达性变了但结构没变时，也会刷新行数据（`rows`），只是不重建条目。
    ///
    /// 返回「树条目是否被重建」。**调用时机是数据变化后**（加载/增删/改名/导入），
    /// 不要放在 `render` 里每帧调（虽然不会重建条目，但会重建 `rows` 表）。
    pub fn sync<C: AppContext>(
        &mut self,
        groups: &[Group],
        versions: &HashMap<String, String>,
        cx: &mut C,
    ) -> bool {
        let mut next_cache: Vec<GroupCache> = Vec::with_capacity(groups.len());
        let mut rows: RowTable = HashMap::with_capacity(groups.len());
        let mut structure: Vec<(SharedString, Vec<SharedString>)> = Vec::with_capacity(groups.len());
        // 有节点的 `label` 被就地改过：`TreeState` 里的 entry 是旧 clone，
        // `label` 是普通字段（不像展开态那样共享），所以也得重建条目，
        // 否则辅助技术的 `aria_label`（gpui-base tree.rs:464）会停在旧名字上。
        let mut relabeled = false;
        let mut seen_groups: HashMap<String, usize> = HashMap::new();

        for group in groups {
            let group_ordinal = next_ordinal(&mut seen_groups, &group.name);
            let gid = group_id(&group.name, group_ordinal);

            // ── 复用分组节点（保住展开态）
            let mut gc = match self.cache.iter().position(|c| c.item.id == gid) {
                Some(ix) => self.cache.swap_remove(ix),
                None => GroupCache::new(&group.name, gid.clone(), group.open),
            };
            // 组名改过：`TreeItem.label` 是 pub 字段，就地改（gpui-base tree.rs:41-46）
            if gc.item.label.as_ref() != group.name.as_str() {
                gc.item.label = group.name.clone().into();
                gc.name = group.name.clone().into();
                relabeled = true;
            }

            rows.insert(
                gid.clone(),
                Row::Group {
                    name: group.name.clone().into(),
                    count: group.hosts.len(),
                },
            );

            // ── 主机节点
            let mut seen_addrs: HashMap<String, usize> = HashMap::new();
            let mut child_ids: Vec<SharedString> = Vec::with_capacity(group.hosts.len());
            let mut children: Vec<TreeItem> = Vec::with_capacity(group.hosts.len());

            for host in &group.hosts {
                let host_ordinal = next_ordinal(&mut seen_addrs, &host.addr);
                let hid = host_id(&group.name, &host.addr, host_ordinal);

                let mut item = match gc.hosts.iter().position(|(id, _)| id == &hid) {
                    Some(ix) => gc.hosts.remove(ix).1,
                    None => TreeItem::new(hid.clone(), host.name.clone()),
                };
                if item.label.as_ref() != host.name.as_str() {
                    item.label = host.name.clone().into();
                    relabeled = true;
                }

                let reachable = *self.reach.get(&host.addr).unwrap_or(&false);
                rows.insert(
                    hid.clone(),
                    Row::Host {
                        group: group.name.clone().into(),
                        name: host.name.clone().into(),
                        addr: host.addr.clone().into(),
                        note: host.note.clone().into(),
                        identity: host.identity.clone().map(Into::into),
                        reachable,
                        version: versions.get(&host.addr).map(|v| v.clone().into()),
                    },
                );

                child_ids.push(hid.clone());
                // clone 共享 state Rc → 这一份进 TreeState，缓存里的那一份照样看得到展开态
                children.push(item.clone());
                gc.hosts.push((hid, item));
            }

            // 已删除的主机：从缓存里摘掉（它的 state Rc 跟着释放，不会残留）
            let keep: std::collections::HashSet<&SharedString> = child_ids.iter().collect();
            gc.hosts.retain(|(id, _)| keep.contains(id));

            gc.item.children = children;
            structure.push((gid, child_ids));
            next_cache.push(gc);
        }

        // 结构变了（增删/换序）→ 必须重建条目；只是改名字 → 也重建（见 `relabeled` 注释）；
        // 两者都没有 → 一个字节都不碰 `TreeState`，用户的选中和展开态原样保留。
        let changed = relabeled || structure != self.structure;
        self.cache = next_cache;
        self.rows = Rc::new(rows);
        self.structure = structure.clone();

        if changed {
            self.push_items(cx);
        }
        changed
    }

    /// 更新可达性（`book_window` 的 `reach: HashMap<地址, bool>` 直接丢进来）。
    ///
    /// 只刷行数据、**不动树条目**：可达性变了不该重建条目（会清选中、丢滚动位置）。
    /// 返回是否有行发生了变化。
    pub fn set_reachability<C: AppContext>(
        &mut self,
        reach: &HashMap<String, bool>,
        cx: &mut C,
    ) -> bool {
        self.reach = reach.clone();
        let mut next: RowTable = (*self.rows).clone();
        let mut changed = false;
        for row in next.values_mut() {
            if let Row::Host {
                addr, reachable, ..
            } = row
            {
                let now = *reach.get(addr.as_ref()).unwrap_or(&false);
                if now != *reachable {
                    *reachable = now;
                    changed = true;
                }
            }
        }
        if changed {
            self.rows = Rc::new(next);
            // 行数据在渲染里读；通知 TreeState 让宿主视图重画（render 会重新读 self.rows）
            self.state.update(cx, |_, cx| cx.notify());
        }
        changed
    }

    /// 某地址当前是否被判为可达（默认 false）。
    pub fn reachable(&self, addr: &str) -> bool {
        *self.reach.get(addr).unwrap_or(&false)
    }

    /// 显式设置某分组展开/折叠（例如从搜索跳转、或外部按钮全展开）。
    /// 内部会重建条目以让 `TreeState` 看见新态（选中按 id 还原）。
    pub fn set_expanded<C: AppContext>(&mut self, group: &str, expanded: bool, cx: &mut C) -> bool {
        let Some(gc) = self.cache.iter_mut().find(|c| c.name.as_ref() == group) else {
            return false;
        };
        if gc.item.is_expanded() == expanded {
            return false;
        }
        // `.expanded()` 消费 self、改的是共享的 `Rc<RefCell<..>>`
        gc.item = gc.item.clone().expanded(expanded);
        self.push_items(cx);
        true
    }

    /// 各组当前展开态，按树的顺序。lead 保存通讯录前把它写回 `Group.open`
    /// （JSON 里的 `open` 只负责「首次创建节点时的初值」，之后归用户）。
    pub fn expansion_states(&self) -> Vec<(String, bool)> {
        self.cache
            .iter()
            .map(|gc| (gc.name.to_string(), gc.item.is_expanded()))
            .collect()
    }

    /// 当前选中节点的 id（`TreeState` 是唯一真源，这里只是读它）。
    pub fn selected_id<C: AppContext>(&self, cx: &C) -> Option<SharedString> {
        self.state
            .read_with(cx, |state, _| state.selected_item().map(|item| item.id.clone()))
    }

    /// 按 id 选中（折叠在分组里的节点会先展开祖先并滚动到可见）。
    /// 返回是否找到该节点。
    pub fn select_id<C: AppContext>(&mut self, id: &SharedString, cx: &mut C) -> bool {
        self.reveal_id(id, cx)
    }

    /// 展开祖先 + 滚动到该 id。返回是否找到。
    pub fn reveal_id<C: AppContext>(&mut self, id: &SharedString, cx: &mut C) -> bool {
        let mut found = false;
        self.state.update(cx, |state, cx| {
            state.reveal_item(id, gpui_kit::ScrollStrategy::Center, cx);
            if let Some(ix) = state.index_of(id) {
                state.set_selected_index(Some(ix), cx);
                found = true;
            }
        });
        found
    }

    /// 方便的定位：按「组名 + 地址」找主机 id（`select_id` / 右键定位用）。
    /// 同组同地址重复时返回第一个。
    pub fn find_host_id(&self, group: &str, addr: &str) -> Option<SharedString> {
        self.rows.iter().find_map(|(id, row)| match row {
            Row::Host {
                group: g, addr: a, ..
            } if g.as_ref() == group && a.as_ref() == addr => Some(id.clone()),
            _ => None,
        })
    }

    /// 把缓存里的分组节点推给 `TreeState`（会清选中，所以这里自己按 id 还原）。
    fn push_items<C: AppContext>(&mut self, cx: &mut C) {
        let roots: Vec<TreeItem> = self.cache.iter().map(|gc| gc.item.clone()).collect();
        // set_items 会清 selected_ix（gpui-base tree.rs:221-226），先记住再还原
        let previous = self
            .state
            .read_with(&*cx, |state, _| state.selected_item().map(|item| item.id.clone()));
        self.state.update(cx, |state, cx| {
            state.set_items(roots, cx);
            if let Some(id) = previous {
                if let Some(ix) = state.index_of(&id) {
                    state.set_selected_index(Some(ix), cx);
                }
            }
        });
    }

    // ------------------------------------------------------------ 渲染

    /// 渲染树。`on_select` 单击（左键释放）抛出，`on_double_click` 双击抛出。
    ///
    /// 返回值要放进**有确定高度**的容器：`uniform_list` 需要可视高度才会裁剪/滚动。
    ///
    /// ```ignore
    /// // BookView::render 里
    /// div()
    ///     .flex_1()
    ///     .min_w_0()
    ///     .child(self.tree.render(
    ///         cx.listener(|this, node: BookNode, _, cx| this.on_tree_select(node, cx)),
    ///         cx.listener(|this, node: BookNode, _, cx| this.on_tree_open(node, cx)),
    ///     ))
    /// ```
    pub fn render<F, G>(&self, on_select: F, on_double_click: G) -> Tree
    where
        F: Fn(BookNode, &mut Window, &mut App) + 'static,
        G: Fn(BookNode, &mut Window, &mut App) + 'static,
    {
        self.build_tree(Rc::new(on_select), Rc::new(on_double_click))
    }

    /// 同上，但带官方 `Tree::context_menu`（右键菜单）。
    ///
    /// `gpui-component-0.9.1/src/tree.rs:57-64` 的签名是
    /// `Fn(usize, &TreeEntry, PopupMenu, &mut Window, &mut Context<TreeState>) -> PopupMenu`，
    /// 这里包一层，把行数据换成 `BookNode` 抛给调用方。
    pub fn render_with_menu<F, G, M>(
        &self,
        on_select: F,
        on_double_click: G,
        build_menu: M,
    ) -> Tree
    where
        F: Fn(BookNode, &mut Window, &mut App) + 'static,
        G: Fn(BookNode, &mut Window, &mut App) + 'static,
        M: Fn(BookNode, PopupMenu, &mut Window, &mut App) -> PopupMenu + 'static,
    {
        let rows = self.rows.clone();
        let tree = self.build_tree(Rc::new(on_select), Rc::new(on_double_click));
        tree.context_menu(move |_ix, entry, menu, window, cx| {
            // 官方这里提醒过：只 clone id，别 clone 整棵子树（tree.rs:93-95）
            let id = entry.item().id.clone();
            match rows.get(&id) {
                Some(row) => build_menu(row.to_node(), menu, window, cx),
                None => menu,
            }
        })
    }

    /// `render` / `render_with_menu` 的公共部分。
    ///
    /// `render_item` 的签名来自 `gpui-component-0.9.1/src/tree.rs:18-23`：
    /// `Fn(usize, &TreeEntry, bool, &mut Window, &mut App) -> ListItem`，
    /// 其中 `bool` 是 `entry_state.is_selected()`（同文件 :98）。
    fn build_tree(
        &self,
        on_select: Rc<dyn Fn(BookNode, &mut Window, &mut App)>,
        on_double_click: Rc<dyn Fn(BookNode, &mut Window, &mut App)>,
    ) -> Tree {
        let rows = self.rows.clone();

        let hover = self.hover.clone();
        tree(
            &self.state,
            move |_ix: usize,
                  entry: &TreeEntry,
                  selected: bool,
                  _window: &mut Window,
                  cx: &mut App|
                  -> ListItem {
                // ElementId 用 `entry.item().id`（官方 Non-negotiable：不用下标）
                let id = entry.item().id.clone();
                let theme = cx.theme();
                let muted = theme.muted_foreground;
                let success = theme.success;

                let mut item = ListItem::new(id.clone())
                    // 两种行同高：uniform_list 只量第一行（uniform_list.rs:1-5, :43）
                    .h(px(ROW_HEIGHT))
                    .w_full()
                    .min_w_0()
                    .selected(selected);

                match rows.get(&id) {
                    // ── 分组行：chevron + 组名 + 数量
                    Some(Row::Group { name, count }) => {
                        let chevron = if entry.is_expanded() {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        };
                        let rows_a = rows.clone();
                        let on_select_a = on_select.clone();
                        let id_a = id.clone();
                        item = item
                            .accessibility_label(format!("{}，{} 台", name, *count))
                            .child(
                                h_flex()
                                    .w_full()
                                    .min_w_0()
                                    .gap_2()
                                    .child(
                                        Icon::new(chevron)
                                            .w(px(14.))
                                            .h(px(14.))
                                            .flex_shrink_0()
                                            .text_color(muted),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_sm()
                                            .font_weight(FontWeight::BOLD)
                                            .child(name.clone()),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .text_xs()
                                            .text_color(muted)
                                            .child(format!("{}", count)),
                                    ),
                            )
                            .on_click(move |_ev, window, cx| {
                                if let Some(row) = rows_a.get(&id_a) {
                                    on_select_a(row.to_node(), window, cx);
                                }
                            });
                    }
                    // ── 主机行：可达性圆点 + 名字 / 地址（两行）
                    Some(Row::Host {
                        name,
                        addr,
                        note,
                        reachable,
                        version,
                        ..
                    }) => {
                        let dot = if *reachable { success } else { muted };
                        let hover_c = hover.clone();
                        let (h_name, h_addr, h_note) =
                            (name.to_string(), addr.to_string(), note.to_string());
                        let rows_a = rows.clone();
                        let on_select_a = on_select.clone();
                        let id_a = id.clone();
                        let rows_b = rows.clone();
                        let on_double_b = on_double_click.clone();
                        let id_b = id.clone();
                        item = item
                            .accessibility_label(format!("{}，{}", name, addr))
                            .on_click(move |ev, window, cx| {
                                let Some(row) = rows_a.get(&id_a) else {
                                    return;
                                };
                                on_select_a(row.to_node(), window, cx);
                                // 双击判定放在 on_click 里：ListItem 上再挂一个
                                // on_mouse_down 会和这里的 click 抢同一个事件，
                                // 而 click_count 由平台的双击间隔算出，只有 click
                                // 侧能稳定拿到 2。
                                if ev.click_count() >= 2 {
                                    if let Some(row) = rows_b.get(&id_b) {
                                        on_double_b(row.to_node(), window, cx);
                                    }
                                }
                            })
                            .on_mouse_enter({
                                let slot = hover_c.clone();
                                let (n, t, a) = (h_name.clone(), h_note.clone(), h_addr.clone());
                                move |_ev, _w, _cx| {
                                    *slot.borrow_mut() = Some((n.clone(), t.clone(), a.clone()));
                                }
                            })
                            .child({
                                // 官方文档：任意 div + .id() 就能挂 Tooltip（无需 Button 承载）
                                let tip_note = h_note.clone();
                                let tip_addr = h_addr.clone();
                                div()
                                    .id(gpui_kit::SharedString::from(format!("tip-{h_addr}")))
                                    .h(px(ROW_HEIGHT - 4.0))
                                    .w_full()
                                    .min_w_0()
                                    .tooltip(move |window, cx| {
                                        let note = tip_note.clone();
                                        let addr = tip_addr.clone();
                                        gpui_component::tooltip::Tooltip::element(move |_w, cx| {
                                            gpui_component::v_flex()
                                                .gap_1()
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(cx.theme().popover_foreground)
                                                        .child(if note.is_empty() {
                                                            "（无备注）".to_string()
                                                        } else {
                                                            note.clone()
                                                        }),
                                                )
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(cx.theme().muted_foreground)
                                                        .child(addr.clone()),
                                                )
                                        })
                                        .build(window, cx)
                                    })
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
                                            )
                                            .children(version.clone().map(|v| {
                                                div()
                                                    .flex_shrink_0()
                                                    .text_xs()
                                                    .text_color(muted)
                                                    .child(v)
                                            })),
                                    )
                            });
                    }
                    None => {}
                }

                item
            },
        )
    }
}

// ---------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_and_host_ids_are_domain_derived_and_unique() {
        assert_eq!(group_id("自测", 0).as_ref(), "g:自测");
        assert_eq!(group_id("自测", 1).as_ref(), "g:自测#1");
        // 同组同地址两台机器：靠 ordinal 区分，不靠下标
        let a = host_id("自测", "127.0.0.1:31361", 0);
        let b = host_id("自测", "127.0.0.1:31361", 1);
        assert_ne!(a, b);
        // 不同组的同地址不撞
        assert_ne!(host_id("A", "1.2.3.4:1", 0), host_id("B", "1.2.3.4:1", 0));
    }

    #[test]
    fn ordinal_counts_duplicates_from_zero() {
        let mut seen: HashMap<String, usize> = HashMap::new();
        assert_eq!(next_ordinal(&mut seen, "x"), 0);
        assert_eq!(next_ordinal(&mut seen, "x"), 1);
        assert_eq!(next_ordinal(&mut seen, "y"), 0);
        assert_eq!(next_ordinal(&mut seen, "x"), 2);
    }

    /// 「复用 TreeItem 就保住展开态」是整模块成立的前提，用真类型验一遍：
    /// `TreeItem` 的展开态在 `Rc<RefCell<TreeItemState>>` 里（gpui-base tree.rs:40-46），
    /// 交给 `TreeState` 的是 clone，用户点击改的是同一块共享状态。
    #[test]
    fn cloned_tree_items_share_expansion_state() {
        let cached = TreeItem::new("g:A", "A").expanded(false);
        // 假装这是交给 TreeState::set_items 的那一份
        let handed_to_state = cached.clone();
        assert!(!cached.is_expanded());

        // 用户在界面里点开分组：TreeState 改的是 handed_to_state 的 state
        let expanded = handed_to_state.clone().expanded(true);
        assert!(expanded.is_expanded());
        // 缓存里的那一份跟着变 → 下一次 sync 不会再按 JSON 的 open 覆盖用户操作
        assert!(cached.is_expanded());

        // 反过来：如果每帧 TreeItem::new（新建 state）就保不住
        let rebuilt = TreeItem::new("g:A", "A");
        assert!(!rebuilt.is_expanded());
    }

    #[test]
    fn row_maps_back_to_business_node() {
        let row = Row::Host {
            group: "自测".into(),
            name: "本机".into(),
            addr: "127.0.0.1:31361".into(),
            identity: Some("C:\\keys\\a.pem".into()),
            note: "车间东侧".into(),
            reachable: true,
            version: None,
        };
        let node = row.to_node();
        assert_eq!(node.host_addr(), Some("127.0.0.1:31361"));
        assert_eq!(node.identity(), Some("C:\\keys\\a.pem"));
        assert_eq!(node.group_name(), "自测");
        assert!(node.is_host());

        let group = Row::Group {
            name: "自测".into(),
            count: 3,
        };
        assert_eq!(group.to_node(), BookNode::Group { name: "自测".into() });
        assert!(!group.to_node().is_host());
        assert_eq!(group.to_node().host_addr(), None);
    }
}

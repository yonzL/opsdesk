//! 通讯录「内联编辑面板」：`重命名分组` / `编辑主机` 共用。
//!
//! 形态：**标题 + N 行 (label, 输入框) + 底部 [确定] [取消]**。
//!
//! 设计约束（给宿主 BookView 用）：
//! - 只吃 / 只吐**字符串**，不认识 `book_window` 的 Host/Group，也不 import 它；
//! - 每行一个 gpui-component 的 `InputState`，值按行顺序回传；
//! - 结果通过两种方式之一交给宿主（二选一即可，可同时用）：
//!   1. `EventEmitter<EditPanelEvent>`：`cx.subscribe(&panel, |this: &mut BookView, _, ev: &EditPanelEvent, cx| ...)`；
//!   2. 构造时挂回调：`.on_confirm(|values, window, cx| ...)` / `.on_cancel(...)`。
//!
//! 典型用法（宿主里）：
//!
//! ```ignore
//! // 右键 → 重命名分组：
//! let spec = book_edit::EditSpec::rename_group(&groups[gi].name);
//! let panel = cx.new(|cx| ai::EditPanel::new(spec, window, cx).on_confirm(...));
//! let sub = cx.subscribe(&panel, |this: &mut BookView, _, ev: &EditPanelEvent, cx| { ... });
//! // 渲染：div().child(panel.clone())
//! // 扔掉面板：*this.edit = None;（sub 一起 drop 即退订）
//! ```
//!
//! 交互细节：
//! - 面板出现时**第一行自动获得焦点**（不需要宿主额外 `w.focus(...)`）；
//! - 输入框里按 `Enter` = 点「确定」；
//! - 值为空（默认）不提交，面板内显示红字提示，宿主不会被误改；
//! - 值在提交前统一 `trim()`。

use gpui_kit::{
    div, prelude::*, App, Context, Entity, EventEmitter, IntoElement, MouseButton, Render,
    Subscription, Window,
};
use gpui_component::ActiveTheme as _;
use gpui_component::input::{Input, InputEvent, InputState};

// ---------------------------------------------------------------- 配色（与 book_window 一致的暗色）
const CARD_BG: u32 = 0x1b2130;
const CARD_BORDER: u32 = 0x3a4356;
const LABEL_FG: u32 = 0x8fa3bf;
const TEXT_FG: u32 = 0xe6edf5;
const PRIMARY_BG: u32 = 0x2f6fd0;
const PRIMARY_HOVER: u32 = 0x3b7fe0;
const SECONDARY_BG: u32 = 0x3a4152;
const SECONDARY_HOVER: u32 = 0x474f63;
const ERROR_FG: u32 = 0xff7a7a;

/// 默认的空值提示。
pub const EMPTY_ERROR: &str = "内容不能为空";

// ---------------------------------------------------------------- 规格：纯数据

/// 面板里的一行：标签 + 初始值 + 占位提示。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditField {
    pub label: String,
    pub value: String,
    pub placeholder: String,
}

impl EditField {
    /// 新建一行（label + 初始值）。
    pub fn new(label: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
            placeholder: String::new(),
        }
    }

    /// 设置占位提示。
    pub fn with_placeholder(mut self, placeholder: impl Into<String>) -> Self {
        self.placeholder = placeholder.into();
        self
    }
}

/// 一次编辑的完整描述：标题 + 若干行 + 按钮文案。
#[derive(Clone, Debug)]
pub struct EditSpec {
    pub title: String,
    pub fields: Vec<EditField>,
    pub confirm_label: String,
    pub cancel_label: String,
    /// 行值为空时的提示文案；`None` 表示允许空值（不校验）。
    pub empty_error: Option<String>,
    /// 标题是否由外部（窗口 TitleBar）显示，卡片里不再重复
    pub hide_title: bool,
    /// 每行要做的额外校验（与 `fields` 一一对应，空 = 不校验）。
    pub checks: Vec<FieldCheck>,
}

/// 单行的额外校验。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldCheck {
    /// 不校验
    None,
    /// IPv4 点分十进制
    Ipv4,
    /// 1..=65535 的端口号
    Port,
}

impl EditSpec {
    /// 通用构造：标题 + 若干行。
    pub fn new(title: impl Into<String>, fields: Vec<EditField>) -> Self {
        Self {
            title: title.into(),
            fields,
            confirm_label: "确定".into(),
            cancel_label: "取消".into(),
            empty_error: Some(EMPTY_ERROR.into()),
            hide_title: false,
            checks: Vec::new(),
        }
    }

    /// 只有一行：标题 + label + 初始值。分组重命名、只改一个字段时用。
    pub fn single(
        title: impl Into<String>,
        label: impl Into<String>,
        value: impl Into<String>,
    ) -> Self {
        Self::new(title, vec![EditField::new(label, value)])
    }

    /// 「重命名分组」：一行「分组名」。
    pub fn rename_group(name: &str) -> Self {
        Self::single("重命名分组", "分组名", name)
            .with_placeholder_in_row(0, "例如：办公室 / Win10 实验机")
    }

    /// 「编辑主机」：三行「显示名」「地址:端口」「密钥名称」。
    pub fn edit_host(name: &str, addr: &str, key_name: &str) -> Self {
        Self::new(
            "编辑主机",
            vec![
                EditField::new("显示名", name).with_placeholder("通讯录里显示的名字"),
                EditField::new("地址:端口", addr).with_placeholder("192.168.1.10:21118"),
                EditField::new("密钥名称（留空=默认密钥）", key_name)
                    .with_placeholder("这台机器用哪把钥匙，留空用默认"),
            ],
        )
    }

    /// 「新增主机」：三行「显示名」「地址:端口」「密钥名称」，空值起步。
    pub fn new_host(group: &str) -> Self {
        Self::new(
            format!("新增主机（{}）", group),
            vec![
                EditField::new("显示名", "").with_placeholder("例如：A线-1号"),
                EditField::new("地址:端口", "").with_placeholder("192.168.1.10:21118"),
                EditField::new("密钥名称（留空=默认密钥）", "")
                    .with_placeholder("如：运维密钥 / 值班密钥"),
            ],
        )
        .with_confirm_label("添加")
    }

    /// 改「确定」按钮文案。
    pub fn with_confirm_label(mut self, label: impl Into<String>) -> Self {
        self.confirm_label = label.into();
        self
    }

    /// 改「取消」按钮文案。
    pub fn with_cancel_label(mut self, label: impl Into<String>) -> Self {
        self.cancel_label = label.into();
        self
    }

    /// 允许空值（默认不允许）。
    pub fn allow_empty(mut self) -> Self {
        self.empty_error = None;
        self
    }

    /// 给第 `row` 行设占位提示（越界时原样返回）。
    pub fn with_placeholder_in_row(mut self, row: usize, placeholder: impl Into<String>) -> Self {
        if let Some(f) = self.fields.get_mut(row) {
            f.placeholder = placeholder.into();
        }
        self
    }

    /// 行数。
    pub fn row_count(&self) -> usize {
        self.fields.len()
    }

    /// 第 `row` 行的标签。
    pub fn label_of(&self, row: usize) -> Option<&str> {
        self.fields.get(row).map(|f| f.label.as_str())
    }
}

/// 校验并规范化行值：统一 `trim()`，并按 `empty_error` 检查空值。
///
/// 返回 `Ok(已 trim 的值)` 或 `Err(给用户看的提示)`。`submit()` 与单测共用这一段，
/// 所以校验逻辑不必起窗口就能测。
pub fn normalize_values(spec: &EditSpec, raw: &[String]) -> Result<Vec<String>, String> {
    // 最后一行的标签里带「密钥名称」时允许为空（空 = 用默认密钥）
    let values: Vec<String> = raw.iter().map(|v| v.trim().to_string()).collect();
    if let Some(msg) = &spec.empty_error {
        // 允许为空的行：标签里含「密钥名称」的那些
        let optional: Vec<usize> = spec
            .fields
            .iter()
            .enumerate()
            .filter(|(_, f)| f.label.contains("密钥名称"))
            .map(|(i, _)| i)
            .collect();
        let has_empty = values
            .iter()
            .enumerate()
            .any(|(i, v)| v.is_empty() && !optional.contains(&i));
        if has_empty {
            return Err(msg.clone());
        }
    }
    for (i, check) in spec.checks.iter().enumerate() {
        let v = values.get(i).map(|s| s.as_str()).unwrap_or("");
        match check {
            FieldCheck::None => {}
            FieldCheck::Ipv4 => {
                let ok = {
                    let parts: Vec<&str> = v.split('.').collect();
                    parts.len() == 4 && parts.iter().all(|p| {
                        !p.is_empty() && p.len() <= 3 && p.chars().all(|c| c.is_ascii_digit())
                            && p.parse::<u16>().map(|n| n <= 255).unwrap_or(false)
                    })
                };
                if !ok {
                    return Err(format!("第 {} 行不是合法的 IPv4 地址：{v}", i + 1));
                }
            }
            FieldCheck::Port => {
                if !matches!(v.parse::<u16>(), Ok(p) if p > 0) {
                    return Err(format!("第 {} 行端口必须是 1-65535 的数字：{v}", i + 1));
                }
            }
        }
    }
    Ok(values)
}

// ---------------------------------------------------------------- 事件

/// 面板对外的结果事件。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditPanelEvent {
    /// 点「确定」/ 按回车，且校验通过。值按行顺序排列（已 `trim()`）。
    Confirmed(Vec<String>),
    /// 点「取消」。
    Cancelled,
}

impl EditPanelEvent {
    /// 是「确定」就把值借出来。
    pub fn confirmed_values(&self) -> Option<&[String]> {
        match self {
            EditPanelEvent::Confirmed(v) => Some(v.as_slice()),
            EditPanelEvent::Cancelled => None,
        }
    }
}

/// 确定回调：`(行值, window, cx)`。
pub type ConfirmCallback = Box<dyn FnMut(&[String], &mut Window, &mut App) + 'static>;
/// 取消回调：`(window, cx)`。
pub type CancelCallback = Box<dyn FnMut(&mut Window, &mut App) + 'static>;

// ---------------------------------------------------------------- 面板实体

/// 内联编辑面板（一个 `Entity<EditPanel>`，宿主持有并渲染）。
pub struct EditPanel {
    spec: EditSpec,
    /// 每行一个输入框，下标与 `spec.fields` 对齐。
    inputs: Vec<Entity<InputState>>,
    error: Option<String>,
    on_confirm: Option<ConfirmCallback>,
    on_cancel: Option<CancelCallback>,
    /// 输入框事件订阅（必须持有，否则订阅立刻失效）。
    _subs: Vec<Subscription>,
}

impl EventEmitter<EditPanelEvent> for EditPanel {}

impl EditPanel {
    /// 建面板。`window` 用来创建输入框（`InputState::new` 要窗口）。
    ///
    /// 建完第一行即获得焦点；宿主不需要再 `w.focus(...)`。
    pub fn new(spec: EditSpec, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut inputs: Vec<Entity<InputState>> = Vec::with_capacity(spec.fields.len());
        let mut subs: Vec<Subscription> = Vec::with_capacity(spec.fields.len());

        for field in &spec.fields {
            let value = field.value.clone();
            let placeholder = field.placeholder.clone();
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder.clone())
                    .default_value(value.clone())
            });
            // 输入框里按 Enter：等价于点「确定」。
            // 用 subscribe_in 而不是 subscribe：提交需要 window。
            subs.push(cx.subscribe_in(
                &input,
                &*window,
                |this: &mut Self, _input, ev: &InputEvent, window, cx| {
                    if matches!(ev, InputEvent::PressEnter { .. }) {
                        this.submit(window, cx);
                    }
                },
            ));
            inputs.push(input);
        }

        if let Some(first) = inputs.first() {
            // 建完就聚焦第一行（与原生输入对话框一致）
            first.update(cx, |state, cx| state.focus(window, cx));
        }

        Self {
            spec,
            inputs,
            error: None,
            on_confirm: None,
            on_cancel: None,
            _subs: subs,
        }
    }

    /// 挂「确定」回调（与 `EditPanelEvent::Confirmed` 同时触发）。
    pub fn on_confirm(
        mut self,
        f: impl FnMut(&[String], &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_confirm = Some(Box::new(f));
        self
    }

    /// 挂「取消」回调（与 `EditPanelEvent::Cancelled` 同时触发）。
    pub fn on_cancel(mut self, f: impl FnMut(&mut Window, &mut App) + 'static) -> Self {
        self.on_cancel = Some(Box::new(f));
        self
    }

    /// 标题。
    pub fn title(&self) -> &str {
        &self.spec.title
    }

    /// 行数。
    pub fn row_count(&self) -> usize {
        self.inputs.len()
    }

    /// 读取当前全部行值（未 trim，原样）。
    pub fn values(&self, cx: &App) -> Vec<String> {
        self.inputs
            .iter()
            .map(|i| i.read(cx).value().to_string())
            .collect()
    }

    /// 读第 `row` 行当前值。
    pub fn value_at(&self, row: usize, cx: &App) -> Option<String> {
        self.inputs.get(row).map(|i| i.read(cx).value().to_string())
    }

    /// 以代码方式设置第 `row` 行的值（改完要 `cx.notify()`）。
    pub fn set_value_at(&mut self, row: usize, value: impl Into<String>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(input) = self.inputs.get(row) {
            let value = value.into();
            input.update(cx, |state, cx| state.set_value(value, window, cx));
            cx.notify();
        }
    }

    /// 让第一行重新获得焦点（例如宿主又把面板从菜单里叫出来时）。
    pub fn focus_first(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(first) = self.inputs.first() {
            first.update(cx, |state, cx| state.focus(window, cx));
        }
    }

    /// 面板内的错误提示（`None` = 无错误）。
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// 由宿主设置一条错误提示（例如地址:端口 解析失败）。
    pub fn set_error(&mut self, msg: impl Into<String>, cx: &mut Context<Self>) {
        self.error = Some(msg.into());
        cx.notify();
    }

    /// 清掉错误提示；返回之前是否有错误。
    pub fn clear_error(&mut self, cx: &mut Context<Self>) -> bool {
        let had = self.error.take().is_some();
        if had {
            cx.notify();
        }
        had
    }

    /// 点「确定」/ 按回车走这里：trim → 校验 → 回调 + `Confirmed` 事件。
    ///
    /// 校验不过时**不**派发事件，只在面板里显示红字提示。
    pub fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.values(cx);
        match normalize_values(&self.spec, &raw) {
            Ok(values) => {
                self.error = None;
                if let Some(f) = self.on_confirm.as_mut() {
                    f(&values, window, cx);
                }
                cx.emit(EditPanelEvent::Confirmed(values));
            }
            Err(msg) => {
                self.error = Some(msg);
            }
        }
        cx.notify();
    }

    /// 点「取消」走这里：回调 + `Cancelled` 事件（宿主收到后把面板置空即可）。
    pub fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.error = None;
        if let Some(f) = self.on_cancel.as_mut() {
            f(window, cx);
        }
        cx.emit(EditPanelEvent::Cancelled);
        cx.notify();
    }
}

// ---------------------------------------------------------------- 渲染

/// 底部按钮（自绘，跟 book_window 的 icon_button 同色系）。
fn action_button(
    label: String,
    primary: bool,
    confirm: bool,
    cx: &mut Context<EditPanel>,
) -> impl IntoElement {
    let (bg, fg, hover_bg) = if primary {
        (PRIMARY_BG, 0xffffff, PRIMARY_HOVER)
    } else {
        (SECONDARY_BG, TEXT_FG, SECONDARY_HOVER)
    };

    div()
        .px_3()
        .py_1()
        .rounded_md()
        .bg(gpui_kit::rgb(bg))
        .text_color(gpui_kit::rgb(fg))
        .hover(move |s| s.bg(gpui_kit::rgb(hover_bg)))
        .child(label)
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this: &mut EditPanel, _e, window, cx| {
                if confirm {
                    this.submit(window, cx);
                } else {
                    this.cancel(window, cx);
                }
            }),
        )
}

impl Render for EditPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut card = div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded_md()
            .border_1()
            .border_color(gpui_kit::rgb(CARD_BORDER))
            .bg(gpui_component::Theme::global(&*cx).popover)
            .text_color(gpui_kit::rgb(TEXT_FG))
            .when(!self.spec.hide_title, |this| {
                this.child(div().text_sm().font_weight(gpui_kit::FontWeight::BOLD).child(self.spec.title.clone()))
            });

        // N 行：(label, 输入框)
        for (row, field) in self.spec.fields.iter().enumerate() {
            let label = field.label.clone();
            let input = self.inputs.get(row).cloned();
            let mut row_el = div()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_xs().text_color(cx.theme().muted_foreground).child(label));
            if let Some(input) = input {
                // Input 的 render 根节点是 size_full()，必须给高度约束，否则它会吃满整张卡片把按钮挤出可视区
                row_el = row_el.child(gpui_kit::div().h(gpui_kit::px(34.0)).child(Input::new(&input)));
            }
            card = card.child(row_el);
        }

        // 错误提示
        if let Some(err) = self.error.clone() {
            card = card.child(div().text_xs().text_color(cx.theme().danger).child(err));
        }

        // 底部：[取消] [确定]
        let cancel = action_button(self.spec.cancel_label.clone(), false, false, cx);
        let confirm = action_button(self.spec.confirm_label.clone(), true, true, cx);
        card.child(div().flex().gap_2().justify_start().child(cancel).child(confirm))
    }
}

// ---------------------------------------------------------------- 最小构造（给宿主/单测用）

/// 最小可用构造：一个「改名」面板的规格（纯数据，不需要窗口）。
pub fn demo_spec() -> EditSpec {
    EditSpec::single("改名", "名称", "未命名")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rename_group_spec_has_one_row() {
        let spec = EditSpec::rename_group("办公室");
        assert_eq!(spec.title, "重命名分组");
        assert_eq!(spec.row_count(), 1);
        assert_eq!(spec.label_of(0), Some("分组名"));
        assert_eq!(spec.fields[0].value, "办公室");
        assert!(spec.empty_error.is_some());
    }

    #[test]
    fn key_name_may_be_empty_and_means_default_key() {
        let spec = EditSpec::edit_host("D1", "1.2.3.4:21118", "");
        assert_eq!(spec.fields.len(), 3, "显示名/地址/密钥名称 三行");
        assert!(spec.fields[2].label.contains("密钥名称"));
        // 空值不触发校验错误（交给控制端回落到默认密钥）
        let out = normalize_values(&spec, &["D1".into(), "1.2.3.4:21118".into(), "".into()]);
        assert!(out.is_ok(), "空密钥名称应被接受：{out:?}");
    }

    #[test]
    fn edit_host_spec_has_name_and_addr_rows() {
        let spec = EditSpec::edit_host("D1", "192.168.99.191:21118", "运维密钥");
        assert_eq!(spec.title, "编辑主机");
        assert_eq!(spec.row_count(), 3);
        assert_eq!(spec.label_of(0), Some("显示名"));
        assert_eq!(spec.label_of(1), Some("地址:端口"));
        assert!(spec.label_of(2).unwrap().contains("密钥名称"));
        assert_eq!(spec.fields[1].value, "192.168.99.191:21118");
    }

    #[test]
    fn normalize_trims_and_rejects_empty() {
        let spec = EditSpec::edit_host("  D1 ", " 1.2.3.4:1 ", "");
        let out = normalize_values(&spec, &[" D1 ".into(), " 1.2.3.4:1 ".into()]).unwrap();
        assert_eq!(out, vec!["D1".to_string(), "1.2.3.4:1".to_string()]);

        let err = normalize_values(&spec, &["D1".into(), "   ".into()]).unwrap_err();
        assert_eq!(err, EMPTY_ERROR);
    }

    #[test]
    fn allow_empty_skips_validation() {
        let spec = EditSpec::single("备注", "备注", "").allow_empty();
        assert_eq!(normalize_values(&spec, &[String::new()]).unwrap(), vec![String::new()]);
    }

    #[test]
    fn placeholder_helper_is_bounds_checked() {
        let spec = EditSpec::rename_group("x").with_placeholder_in_row(9, "越界");
        assert_eq!(spec.row_count(), 1);
        assert!(spec.fields[0].placeholder.starts_with("例如"));
    }

    #[test]
    fn demo_spec_is_minimal() {
        assert_eq!(demo_spec().row_count(), 1);
    }
}

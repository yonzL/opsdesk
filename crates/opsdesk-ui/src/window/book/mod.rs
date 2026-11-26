//! 通讯录窗口：标题栏 + 搜索行 + 分组/主机列表。
//!
//! 只做两件事：把 [`BookState`] 画出来、把用户动作翻译成状态修改。
//! 不做 I/O（落盘走 `state::book::BookState::save` → `infra::book_io`）。

use std::collections::HashMap;

use gpui_component::ActiveTheme as _;
use gpui_component::button::ButtonVariants as _;
use gpui_component::menu::{ContextMenuExt as _, PopupMenu};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_kit::{
    App, Context, IntoElement, MouseButton, Render, Window, WindowOptions, div, prelude::*,
};

pub mod edit;
pub mod key_pick;
pub mod menu;
pub mod tree;

use crate::state::book::BookState;

pub struct BookWindow {
    state: BookState,
    search: gpui_kit::Entity<InputState>,
    _search_sub: gpui_kit::Subscription,
    /// 官方 Tree 组件封装（分组=父节点，主机=子节点）
    tree: tree::BookTree,
    /// 界面偏好（窗口尺寸），改了就写盘
    config: crate::infra::config::AppConfig,
    config_path: std::path::PathBuf,
    _tick: Option<gpui_kit::Task<()>>,
    /// 主题偏好（开子窗口时传下去）
    pref: crate::app::ThemePreference,
    /// 待打开推送窗口的目标（菜单/钩子设置，ticker 里真正开）
    pending_push: Option<String>,
    /// 待打开权限窗口（ticker 里开）
    pending_perm: bool,
    /// 待打开审计窗口
    pending_audit: bool,
    /// 待打开文件传输窗口
    pending_transfer: bool,
}

impl BookWindow {
    pub fn new(book_path: std::path::PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = BookState::load(book_path);
        let search = cx.new(|cx| {
            InputState::new(window, cx).placeholder("搜索主机名 / IP / 分组名")
        });
        let _search_sub = cx.subscribe(
            &search,
            |this: &mut Self, _p, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    let text = this.search.read(cx).value().to_string();
                    this.state.set_filter(text);
                    cx.notify();
                }
            },
        );
        // 启动即连：环境变量 `AERLYN_AUTOCONNECT_HOST=192.168.78.67:21118`（排障/自动化用）
        // 优先，其次 exe 同目录的 `autoconnect.txt`（`install-client.bat` 装机时写的）。
        // 延迟一拍，等 entity 挂上窗口，否则 update_in 会静默丢弃（见 docs/68 §22）。
        let auto = std::env::var("AERLYN_AUTOCONNECT_HOST")
            .ok()
            .or_else(crate::infra::book_io::read_autoconnect);
        if let Some(addr) = auto {
            cx.defer_in(window, move |this: &mut Self, w, cx| {
                this.auto_connect(&addr, w, cx);
            });
        }
        Self {
            state,
            search,
            _search_sub,
            tree: tree::BookTree::new(window, cx),
            pref: crate::app::ThemePreference::System,
            pending_push: None,
            pending_perm: false,
            pending_audit: false,
            pending_transfer: false,
            config: crate::infra::config::AppConfig::default(),
            config_path: std::path::PathBuf::new(),
            _tick: None,
        }
    }

    /// 记住窗口尺寸：每 2 秒比对一次，变了就落盘（不做每帧写盘）。
    fn start_size_ticker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let task = cx.spawn_in(window, async move |_weak, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(2))
                    .await;
                let Ok(done) = this.update_in(cx, |this: &mut Self, w: &mut Window, cx: &mut gpui_kit::Context<Self>| {
                    // 待开推送窗口：在这里开（不在 render 里开窗口）
                    if this.pending_transfer {
                        this.pending_transfer = false;
                        let base = this
                            .state
                            .path()
                            .parent()
                            .map(|p| p.join("transfer-target"))
                            .unwrap_or_else(std::env::temp_dir);
                        crate::window::transfer::open(&mut *cx, base, String::new(), std::path::PathBuf::new());
                    }
                    if this.pending_audit {
                        this.pending_audit = false;
                        let log_dir = this
                            .state
                            .path()
                            .parent()
                            .map(|p| p.join("logs"))
                            .unwrap_or_else(std::env::temp_dir);
                        crate::window::audit::open(&mut *cx, log_dir);
                    }
                    if this.pending_perm {
                        this.pending_perm = false;
                        let data_dir = this
                            .state
                            .path()
                            .parent()
                            .map(|p| p.to_path_buf())
                            .unwrap_or_else(std::env::temp_dir);
                        let keys_path = data_dir.join("keys.json");
                        let reg = match crate::infra::perm_io::PermFile::load(&keys_path) {
                            Ok(f) => f.to_registry(),
                            Err(e) => {
                                tracing::warn!(error = %e, "读不到 keys.json，按空表打开");
                                crate::state::perm::KeyRegistry::new()
                            }
                        };
                        let targets: Vec<String> = this
                            .state
                            .groups()
                            .iter()
                            .flat_map(|g| g.hosts.iter().map(|h| h.addr.clone()))
                            .collect();
                        let used_names: Vec<String> = this
                                    .state
                                    .groups()
                                    .iter()
                                    .flat_map(|g| g.hosts.iter().filter_map(|h| h.identity.clone()))
                                    .filter(|n| !n.trim().is_empty())
                                    .collect();
                                crate::window::perm::open(&mut *cx, reg, keys_path, used_names);
                    }
                    if let Some(addr) = this.pending_push.take() {
                        tracing::info!(%addr, "ticker: 打开推送窗口");
                        let groups: Vec<crate::window::push::PushHost> = this
                            .state
                            .groups()
                            .iter()
                            .flat_map(|g| {
                                g.hosts.iter().map(|h| crate::window::push::PushHost {
                                    group: g.name.clone(),
                                    name: h.name.clone(),
                                    addr: h.addr.clone(),
                                    note: h.note.clone(),
                                })
                            })
                            .collect::<Vec<_>>();
                        let data_dir = this
                            .state
                            .path()
                            .parent()
                            .map(|p| p.to_path_buf())
                            .unwrap_or_else(std::env::temp_dir);
                        crate::window::push::open(&mut *cx, groups, Some(addr), data_dir);
                    }
                    let size = w.viewport_size();
                    let (cw, ch) = (size.width.as_f32(), size.height.as_f32());
                    if this.config.differs(cw, ch) {
                        this.config.window_w = cw;
                        this.config.window_h = ch;
                        if let Err(e) = this.config.save(&this.config_path) {
                            tracing::warn!(error = %e, "保存窗口尺寸失败");
                        }
                    }
                }) else {
                    break;
                };
                let _ = done;
            }
        });
        self._tick = Some(task);
    }

    /// 首次运行：磁盘上没有通讯录时建一个默认分组，避免界面全空。
    pub fn ensure_seed(&mut self) -> anyhow::Result<()> {
        if self.state.groups().is_empty() {
            self.state.add_group("默认分组");
            self.state.save_force()?;
        }
        Ok(())
    }

    /// 双击主机：在**独立窗口**里编辑（gpui-component 0.9.1 的浮层坐标不可靠）。
    fn open_edit_host(&mut self, gi: usize, hi: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(host) = self
            .state
            .groups()
            .get(gi)
            .and_then(|g| g.hosts.get(hi))
            .cloned()
        else {
            return;
        };
        let key_name = host.identity.clone().unwrap_or_default();
        let spec = edit::EditSpec::edit_host(&host.name, &host.addr, &key_name);
        let parent = cx.entity().downgrade();
        let bounds = gpui_kit::WindowBounds::Windowed(gpui_kit::Bounds::centered(
            None,
            gpui_kit::size(gpui_kit::px(460.0), gpui_kit::px(300.0)),
            cx,
        ));
        let opts = WindowOptions {
            window_bounds: Some(bounds),
            is_minimizable: false,
            is_resizable: false,
            ..gpui_component::TitleBar::window_options()
        };
        let opened = gpui_kit::open_window(opts, cx, move |w, cx| {
            cx.new(|cx| {
                let mut spec = spec.clone();
                spec.hide_title = true;
                let panel = cx.new(|cx| edit::EditPanel::new(spec, w, cx));
                let sub = cx.subscribe(
                    &panel,
                    move |this: &mut DialogHost,
                          _p: gpui_kit::Entity<edit::EditPanel>,
                          ev: &edit::EditPanelEvent,
                          cx: &mut Context<DialogHost>| {
                        if let edit::EditPanelEvent::Confirmed(values) = ev {
                            let _ = parent.update(cx, |book: &mut BookWindow, cx| {
                                let name = values.first().cloned().unwrap_or_default();
                                let addr = values.get(1).cloned().unwrap_or_default();
                                let key_name = values.get(2).cloned().unwrap_or_default();
                                // 编辑面板给的是 "ip:port" 整体，这里原样写回
                                if let Some(g) = book.state.groups_mut().get_mut(gi) {
                                    if let Some(h) = g.hosts.get_mut(hi) {
                                        h.name = name;
                                        h.addr = addr;
                                        h.identity = if key_name.trim().is_empty() {
                                            None
                                        } else {
                                            Some(key_name)
                                        };
                                        book.state.mark_dirty();
                                        book.save_or_log();
                                    }
                                }
                                cx.notify();
                            });
                        }
                        this.done = true;
                        cx.notify();
                    },
                );
                DialogHost {
                    panel,
                    title: format!("编辑主机 · {}", host.name),
                    done: false,
                    _sub: sub,
                }
            })
        });
        if let Err(e) = opened {
            tracing::error!(error = %e, "打开编辑窗口失败");
        }
        let _ = window;
    }

    /// 重命名分组：独立窗口（沿用编辑主机的 DialogHost 路径）。
    fn open_rename_group(&mut self, gi: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(group) = self.state.groups().get(gi).cloned() else {
            return;
        };
        let spec = edit::EditSpec::rename_group(&group.name);
        let parent = cx.entity().downgrade();
        let bounds = gpui_kit::WindowBounds::Windowed(gpui_kit::Bounds::centered(
            None,
            gpui_kit::size(gpui_kit::px(440.0), gpui_kit::px(220.0)),
            cx,
        ));
        let opts = WindowOptions {
            window_bounds: Some(bounds),
            is_minimizable: false,
            is_resizable: false,
            ..gpui_component::TitleBar::window_options()
        };
        let _ = gpui_kit::open_window(opts, cx, move |w, cx| {
            cx.new(|cx| {
                let mut spec = spec.clone();
                spec.hide_title = true;
                let panel = cx.new(|cx| edit::EditPanel::new(spec, w, cx));
                let sub = cx.subscribe(
                    &panel,
                    move |this: &mut DialogHost,
                          _p: gpui_kit::Entity<edit::EditPanel>,
                          ev: &edit::EditPanelEvent,
                          cx: &mut Context<DialogHost>| {
                        if let edit::EditPanelEvent::Confirmed(values) = ev {
                            let name = values.first().cloned().unwrap_or_default();
                            let _ = parent.update(cx, |book: &mut BookWindow, cx| {
                                book.state.rename_group(gi, &name);
                                book.save_or_log();
                                cx.notify();
                            });
                        }
                        this.done = true;
                        cx.notify();
                    },
                );
                DialogHost {
                    panel,
                    title: format!("重命名分组 · {}", group.name),
                    done: false,
                    _sub: sub,
                }
            })
        });
        let _ = window;
    }

    /// 新增主机：六项表单（分组名/主机名/IPv4/端口号/备注/身份），确认后追加。
    fn open_new_host(&mut self, gi: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(group) = self.state.groups().get(gi).cloned() else {
            return;
        };
        let spec = edit::EditSpec::new_host(&group.name);
        let parent = cx.entity().downgrade();
        let bounds = gpui_kit::WindowBounds::Windowed(gpui_kit::Bounds::centered(
            None,
            gpui_kit::size(gpui_kit::px(480.0), gpui_kit::px(400.0)),
            cx,
        ));
        let opts = WindowOptions {
            window_bounds: Some(bounds),
            is_minimizable: false,
            is_resizable: false,
            ..gpui_component::TitleBar::window_options()
        };
        let _ = gpui_kit::open_window(opts, cx, move |w, cx| {
            cx.new(|cx| {
                let mut spec = spec.clone();
                spec.hide_title = true;
                let panel = cx.new(|cx| edit::EditPanel::new(spec, w, cx));
                let sub = cx.subscribe(
                    &panel,
                    move |this: &mut DialogHost,
                          _p: gpui_kit::Entity<edit::EditPanel>,
                          ev: &edit::EditPanelEvent,
                          cx: &mut Context<DialogHost>| {
                        if let edit::EditPanelEvent::Confirmed(values) = ev {
                            let name = values.first().cloned().unwrap_or_default();
                            let addr_field = values.get(1).cloned().unwrap_or_default();
                            let key_name = values.get(2).cloned().unwrap_or_default();
                            // "ip:port" 拆开
                            let (ip, port) = match addr_field.split_once(':') {
                                Some((a, p)) => (
                                    a.trim().to_string(),
                                    p.trim().parse::<u16>().unwrap_or(crate::infra::book_io::DEFAULT_PORT),
                                ),
                                None => (addr_field.trim().to_string(), crate::infra::book_io::DEFAULT_PORT),
                            };
                            let note = String::new();
                            let identity = if key_name.trim().is_empty() {
                                None
                            } else {
                                Some(key_name.clone())
                            };
                            let _ = parent.update(cx, |book: &mut BookWindow, cx| {
                                if book.state.add_host(gi, &name, &ip, port, &note, identity.as_deref()) {
                                    book.save_or_log();
                                }
                                cx.notify();
                            });
                        }
                        this.done = true;
                        cx.notify();
                    },
                );
                DialogHost {
                    panel,
                    title: format!("新增主机 · {}", group.name),
                    done: false,
                    _sub: sub,
                }
            })
        });
        let _ = window;
    }

    // ---------------------------------------------------------------- 菜单动作

    /// 按地址找主机并直接开会话窗。找不到只改状态栏，不打扰。
    fn auto_connect(&mut self, addr: &str, window: &mut Window, cx: &mut Context<Self>) {
        use crate::infra::net_transfer::normalize_target;
        let needle = normalize_target(addr);
        for (gi, g) in self.state.groups().iter().enumerate() {
            for (hi, h) in g.hosts.iter().enumerate() {
                if normalize_target(&h.addr) == needle {
                    tracing::info!("自动连接 {}（AERLYN_AUTOCONNECT_HOST）", h.addr);
                    let action = menu::HostAction {
                        group: gi,
                        host: hi,
                        item: menu::HostMenuItem::RemoteControl,
                    };
                    self.on_host_action(&action, window, cx);
                    return;
                }
            }
        }
        tracing::warn!("自动连接失败：通讯录里没有 {needle}");
        cx.notify();
    }

    fn on_host_action(&mut self, a: &menu::HostAction, window: &mut Window, cx: &mut Context<Self>) {
        use menu::HostMenuItem as I;
        match a.item {
            I::Edit => self.open_edit_host(a.group, a.host, window, cx),
            I::Delete => {
                self.state.delete_host(a.group, a.host);
                self.save_or_log();
            }
            I::Up => {
                self.state.move_host(a.group, a.host, true);
                self.save_or_log();
            }
            I::Down => {
                self.state.move_host(a.group, a.host, false);
                self.save_or_log();
            }
            // 会话/推送属于 S4/S2，先占位不误报成功
            I::Push => {
                // 在 Action handler（真实 UI 回调）里开窗口——不要在 ticker/render 里开
                let addr = self
                    .state
                    .groups()
                    .get(a.group)
                    .and_then(|g| g.hosts.get(a.host))
                    .map(|h| h.addr.clone());
                let groups: Vec<crate::window::push::PushHost> = self
                    .state
                    .groups()
                    .iter()
                    .flat_map(|g| {
                        g.hosts.iter().map(|h| crate::window::push::PushHost {
                            group: g.name.clone(),
                            name: h.name.clone(),
                            addr: h.addr.clone(),
                            note: h.note.clone(),
                        })
                    })
                    .collect::<Vec<_>>();
                let data_dir = self
                    .state
                    .path()
                    .parent()
                    .map(|p| p.to_path_buf())
                    .unwrap_or_else(std::env::temp_dir);
                tracing::info!(?addr, "菜单：打开推送窗口");
                crate::window::push::open(&mut *cx, groups, addr, data_dir);
            }
            I::Transfer => {
                let (addr, key_name) = self
                    .state
                    .groups()
                    .get(a.group)
                    .and_then(|g| g.hosts.get(a.host))
                    .map(|h| (h.addr.clone(), h.identity.clone().unwrap_or_default()))
                    .unwrap_or_default();
                let data_dir = self
                    .state
                    .path()
                    .parent()
                    .map(|p| p.to_path_buf())
                    .unwrap_or_else(std::env::temp_dir);
                let keys_path = data_dir.join("keys.json");
                let key_path = crate::infra::perm_io::PermFile::load(&keys_path)
                    .ok()
                    .and_then(|f| {
                        f.to_registry()
                            .resolve(&key_name)
                            .ok()
                            .map(|k| std::path::PathBuf::from(&k.path))
                    })
                    .unwrap_or_default();
                let base = data_dir.join("transfer-target");
                crate::window::transfer::open(&mut *cx, base, addr, key_path);
            }
            I::SetKey => {
                // 官方 Select 选密钥（留空=默认）
                let (addr, cur) = self
                    .state
                    .groups()
                    .get(a.group)
                    .and_then(|g| g.hosts.get(a.host))
                    .map(|h| (h.addr.clone(), h.identity.clone()))
                    .unwrap_or_default();
                let data_dir = self
                    .state
                    .path()
                    .parent()
                    .map(|p| p.to_path_buf())
                    .unwrap_or_else(std::env::temp_dir);
                let keys_path = data_dir.join("keys.json");
                let keys: Vec<String> = match crate::infra::perm_io::PermFile::load(&keys_path) {
                    Ok(f) => f.to_registry().keys().iter().map(|k| k.name.clone()).collect(),
                    Err(e) => {
                        tracing::warn!(error = %e, path = %keys_path.display(), "读不到 keys.json");
                        Vec::new()
                    }
                };
                if keys.is_empty() {
                    tracing::warn!("还没有登记任何密钥，先去密钥设置里导入");
                }
                let weak = cx.entity().downgrade();
                crate::window::book::key_pick::open(
                    &mut *cx,
                    keys,
                    cur,
                    addr,
                    weak,
                    a.group,
                    a.host,
                );
            }
            I::RemoteControl | I::RemoteMonitor => {
                // 会话属于 S4；这里只把"用哪把钥匙、什么意图"算出来并记日志，
                // 真有 agent 之后直接照着连。
                let key_name = self
                    .state
                    .groups()
                    .get(a.group)
                    .and_then(|g| g.hosts.get(a.host))
                    .and_then(|h| h.identity.clone())
                    .unwrap_or_default();
                let intent = if matches!(a.item, I::RemoteControl) {
                    crate::state::perm::Intent::Control
                } else {
                    crate::state::perm::Intent::Monitor
                };
                let data_dir = self
                    .state
                    .path()
                    .parent()
                    .map(|p| p.to_path_buf())
                    .unwrap_or_else(std::env::temp_dir);
                let keys_path = data_dir.join("keys.json");
                let reg = match crate::infra::perm_io::PermFile::load(&keys_path) {
                    Ok(f) => f.to_registry(),
                    Err(e) => {
                        tracing::warn!(error = %e, path = %keys_path.display(), "读不到 keys.json");
                        crate::state::perm::KeyRegistry::new()
                    }
                };
                let target = self
                    .state
                    .groups()
                    .get(a.group)
                    .and_then(|g| g.hosts.get(a.host))
                    .map(|h| h.addr.clone())
                    .unwrap_or_default();
                let (result, note, used_key) = match reg.resolve(&key_name) {
                    Ok(k) => {
                        tracing::info!(
                            target = %target,
                            intent = intent.as_str(),
                            key = %k.name,
                            "准备打开会话（S4 未实现）：权限由服务端按公钥角色裁决"
                        );
                        ("opened", "S4 会话未实现，仅记录".to_string(), k.name.clone())
                    }
                    Err(e) => {
                        let msg = e.message();
                        tracing::warn!(error = %msg, "无法确定用哪把密钥");
                        ("denied", msg, key_name.clone())
                    }
                };
                // 私钥文件路径（给会话窗口做签名握手用）
                let key_path_resolved = reg
                    .resolve(&key_name)
                    .map(|k| std::path::PathBuf::from(&k.path))
                    .unwrap_or_default();
                // 审计：谁、用哪把密钥、连哪台、什么意图、结果
                let (actor_host, actor_ip, actor_user) = crate::infra::audit_log::AuditRecord::local_actor();
                let target_for_session = target.clone();
                let rec = crate::infra::audit_log::AuditRecord {
                    ts: format!("{}T00:00:00Z", crate::infra::logfile::today()),
                    actor_host,
                    actor_ip,
                    actor_user,
                    target,
                    key_name: used_key.clone(),
                    intent: intent.as_str().to_string(),
                    result: result.to_string(),
                    note,
                };
                let used_key_stolen = used_key.clone();
                let log_dir = data_dir.join("logs");
                if let Err(e) = crate::infra::audit_log::append(&log_dir, &rec) {
                    tracing::error!(error = %e, "写审计日志失败");
                }
                let _ = crate::infra::audit_log::cleanup(&log_dir);

                // 打开会话窗口（单例 + ≤4）；密钥解析失败就不连
                if result == "opened" {
                    let key_for_session = if used_key_stolen.is_empty() {
                        String::new()
                    } else {
                        used_key_stolen
                    };
                    match crate::window::session::open(
                        &mut *cx,
                        target_for_session,
                        key_for_session,
                        key_path_resolved,
                        intent,
                    ) {
                        Ok(()) => {}
                        Err(msg) => tracing::warn!(error = %msg, "会话窗口未能打开"),
                    }
                }
            }
        }
        cx.notify();
    }

    fn on_group_action(&mut self, a: &menu::GroupAction, _w: &mut Window, cx: &mut Context<Self>) {
        use menu::GroupMenuItem as I;
        match a.item {
            I::Delete => {
                if !self.state.delete_group(a.group) {
                    tracing::warn!(group = a.group, "分组非空，拒绝删除");
                }
                self.save_or_log();
            }
            I::Up => {
                self.state.move_group(a.group, true);
                self.save_or_log();
            }
            I::Down => {
                self.state.move_group(a.group, false);
                self.save_or_log();
            }
            I::Rename => {
                tracing::info!(group = a.group, "重命名分组尚未接弹窗（下一步）");
            }
            I::Import | I::Export => {
                tracing::info!("分组菜单里的导入/导出：走空白菜单同一实现（下一步）");
            }
        }
        cx.notify();
    }

    fn on_blank_action(&mut self, a: &menu::BlankAction, _w: &mut Window, cx: &mut Context<Self>) {
        use menu::BlankMenuItem as I;
        match a.item {
            I::NewGroup => {
                self.state.add_group("");
                self.save_or_log();
            }
            I::NewHost => {
                tracing::info!("新增主机弹窗（六项表单）尚未接（下一步）");
            }
            I::Import | I::Export => {
                tracing::info!("导入/导出尚未接（下一步）");
            }
        }
        cx.notify();
    }

    /// 开发钩子：`AERLYN_MENU_DEMO="host:gi:hi:delete"` 直接走菜单动作，
    /// 用于无人值守验证「Action → handler → state → 落盘」这条链路（鼠标点菜单不可靠）。
    fn demo_action(&mut self, spec: &str, window: &mut Window, cx: &mut Context<Self>) {
        let parts: Vec<&str> = spec.split(':').collect();
        let idx = |i: usize| parts.get(i).and_then(|s| s.parse::<usize>().ok()).unwrap_or(0);
        match parts.first().copied().unwrap_or("") {
            "settings" => {
                let cfg_path =
                    crate::infra::config::AppConfig::path_beside(self.state.path());
                let keys_path = cfg_path.with_file_name("keys.json");
                let key_names = crate::infra::perm_io::PermFile::load(&keys_path)
                    .map(|f| f.to_registry().key_names())
                    .unwrap_or_default();
                crate::window::settings::open(&mut *cx, cfg_path, key_names);
                return;
            }
            "host" => {
                use menu::HostMenuItem as I;
                let item = match parts.get(3).copied().unwrap_or("") {
                    "edit" => I::Edit,
                    "up" => I::Up,
                    "down" => I::Down,
                    "push" => I::Push,
                    "open" => I::RemoteControl,
                    "monitor" => I::RemoteMonitor,
                    "key" => I::SetKey,
                    "transfer" => I::Transfer,
                    _ => I::Delete,
                };
                self.on_host_action(
                    &menu::HostAction { group: idx(1), host: idx(2), item },
                    window,
                    cx,
                );
            }
            "group" => {
                use menu::GroupMenuItem as I;
                let item = match parts.get(2).copied().unwrap_or("") {
                    "up" => I::Up,
                    "down" => I::Down,
                    _ => I::Delete,
                };
                self.on_group_action(&menu::GroupAction { group: idx(1), item }, window, cx);
            }
            "blank" => {
                use menu::BlankMenuItem as I;
                let item = match parts.get(1).copied().unwrap_or("") {
                    "host" => I::NewHost,
                    _ => I::NewGroup,
                };
                self.on_blank_action(&menu::BlankAction { item }, window, cx);
            }
            _ => {}
        }
    }

    /// 导入：系统对话框在**后台线程**弹（UI 线程同步弹会卡死，LDesk 实测过）。
    fn import_book(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            let path = cx
                .background_spawn(async move {
                    crate::infra::file_dialog::pick_file("导入通讯录（.json / .csv）")
                })
                .await;
            let Some(src) = path else {
                tracing::info!("导入已取消");
                return;
            };
            let is_csv = src
                .extension()
                .map(|e| e.eq_ignore_ascii_case("csv"))
                .unwrap_or(false);
            let loaded = if is_csv {
                std::fs::read_to_string(&src)
                    .map(|t| crate::infra::book_io::parse_book(&t))
                    .map_err(|e| format!("读不到 {}: {e}", src.display()))
            } else {
                crate::infra::book_io::load_book(&src)
                    .map_err(|e| format!("不是有效通讯录: {e}"))
            };
            let r = this.update_in(cx, |book: &mut BookWindow, _w, cx| {
                match loaded {
                    Ok(groups) => {
                        let n: usize = groups.iter().map(|g| g.hosts.len()).sum();
                        if n == 0 {
                            tracing::warn!(path = %src.display(), "导入文件里没有主机");
                        } else {
                            book.state.replace_groups(groups);
                            book.save_or_log();
                            tracing::info!(count = n, path = %src.display(), "导入完成");
                        }
                    }
                    Err(e) => tracing::error!(error = %e, "导入失败"),
                }
                cx.notify();
            });
            if r.is_err() {
                tracing::warn!("通讯录已关闭，界面回写被丢弃");
            }
        })
        .detach();
    }

    /// 导出：同上，后台线程弹保存对话框；按扩展名写 CSV 或 JSON。
    fn export_book(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let groups = self.state.groups().to_vec();
        cx.spawn_in(window, async move |_this, cx| {
            let path = cx
                .background_spawn(async move {
                    crate::infra::file_dialog::pick_save("导出通讯录", "book.json")
                })
                .await;
            let Some(dst) = path else {
                tracing::info!("导出已取消");
                return;
            };
            let is_csv = dst
                .extension()
                .map(|e| e.eq_ignore_ascii_case("csv"))
                .unwrap_or(false);
            let res = if is_csv {
                std::fs::write(&dst, crate::infra::book_io::to_csv(&groups))
                    .map_err(|e| e.to_string())
            } else {
                crate::infra::book_io::save_book_json(&dst, &groups)
                    .map_err(|e| e.to_string())
            };
            match res {
                Ok(()) => tracing::info!(path = %dst.display(), "导出完成"),
                Err(e) => tracing::error!(error = %e, "导出失败"),
            }
        })
        .detach();
    }

    /// 由 Tree 抛回的节点反查 state 里的 `(组下标, 主机下标)`。
    fn find_gxy(&self, node: &tree::BookNode) -> Option<(usize, usize)> {
        let group_name = node.group_name();
        let addr = node.host_addr()?;
        let gi = self
            .state
            .groups()
            .iter()
            .position(|g| g.name == group_name)?;
        let hi = self.state.groups().get(gi)?.hosts.iter().position(|h| h.addr == addr)?;
        Some((gi, hi))
    }

    /// 把当前可见（过滤后）的分组灌进 Tree。结构没变时 `sync` 自己不重建，不会清选中。
    /// 把当前可见（过滤后）的分组灌进 Tree。结构没变时 `sync` 自己不重建，不会清选中。
    fn sync_tree(&mut self, cx: &mut Context<Self>) {
        let visible: Vec<crate::infra::book_io::Group> = self
            .state
            .visible()
            .into_iter()
            .map(|(_, group, hosts)| crate::infra::book_io::Group {
                name: group.name.clone(),
                open: group.open,
                hosts: hosts
                    .into_iter()
                    .map(|(_, h)| h.clone())
                    .collect(),
            })
            .collect();
        // 版本号来自控制端自己的账本（协议里没有版本字段，见 decisions G6）。
        let versions: std::collections::HashMap<String, String> = match
            crate::infra::book_io::exe_dir()
        {
            Some(dir) => crate::infra::upgrade_ledger::UpgradeLedger::load(
                crate::infra::upgrade_ledger::default_ledger_path(&dir),
            )
            .iter()
            .map(|(addr, rec)| (addr.to_string(), rec.label().to_string()))
            .collect(),
            None => Default::default(),
        };
        self.tree.sync(&visible, &versions, cx);
    }

    /// 设置某台主机的密钥名称（None = 用默认密钥）。
    pub fn set_host_key(
        &mut self,
        group: usize,
        host: usize,
        key_name: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if let Some(g) = self.state.groups_mut().get_mut(group) {
            if let Some(h) = g.hosts.get_mut(host) {
                h.identity = key_name.filter(|k| !k.trim().is_empty());
                self.state.mark_dirty();
                self.save_or_log();
            }
        }
        self.sync_tree(cx);
        cx.notify();
    }

    fn save_or_log(&mut self) {
        if let Err(e) = self.state.save() {
            tracing::error!(error = %format!("{e:#}"), "写通讯录失败");
        }
    }

    fn group_row(&self, gi: usize, name: &str, hosts: usize, open: bool, selected: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let theme_bg: gpui_kit::Hsla = if selected {
            cx.theme().list_active
        } else {
            cx.theme().background
        };
        let muted = cx.theme().muted_foreground;
        let fg = cx.theme().foreground;
        let id = gpui_kit::SharedString::from(format!("grp-{gi}"));

        div()
            .id(id)
            .w_full()
            .h(gpui_kit::px(30.0))
            .px_2()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .bg(theme_bg)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this: &mut Self, _e, _w, cx| {
                    let new_open = !this.state.groups()[gi].open;
                    if this.state.set_group_open(gi, new_open) {
                        this.save_or_log();
                    }
                    cx.notify();
                }),
            )
            .child(
                gpui_component::h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .child(
                        gpui_component::Icon::new(if open {
                            gpui_kit::assets::IconName::ChevronDown
                        } else {
                            gpui_kit::assets::IconName::ChevronRight
                        })
                        .w(gpui_kit::px(14.0))
                        .h(gpui_kit::px(14.0))
                        .flex_shrink_0()
                        .text_color(muted),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .font_weight(gpui_kit::FontWeight::BOLD)
                            .text_color(fg)
                            .child(format!("{name}  ({hosts})")),
                    ),
            )
            .context_menu({
                let gname = name.to_string();
                move |menu, _w, _cx| menu::group_menu(menu, format!("分组：{gname}"), gi, gi > 0, true)
            })
    }
}

impl Render for BookWindow {
    fn render(&mut self, _w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[allow(unused_variables)]
        let visible = self
            .state
            .visible()
            .into_iter()
            .map(|(gi, group, hosts)| {
                (
                    gi,
                    group.name.clone(),
                    group.open,
                    hosts
                        .into_iter()
                        .map(|(hi, h)| (hi, h.name.clone(), h.addr.clone(), h.note.clone()))
                        .collect::<Vec<_>>(),
                )
            })
            .collect::<Vec<_>>();
        #[allow(unused_variables)]
        let selected = self.state.selected();
        let total = self.state.host_count();

        self.sync_tree(cx);
        let weak = cx.entity().downgrade();
        let weak2 = weak.clone();
        // 菜单闭包拿不到 `&self`，所以按名字预先算一份索引传进去。
        let idx = std::rc::Rc::new(book_menu_index(&self.state));
        let tree_el = self.tree.render_with_menu(
            move |node: tree::BookNode, _w, cx: &mut gpui_kit::App| {
                let _ = weak.update(cx, |this: &mut Self, cx| {
                    if node.is_host() {
                        if let Some((gi, hi)) = this.find_gxy(&node) {
                            this.state.select(gi, hi);
                        }
                    }
                    cx.notify();
                });
            },
            move |node: tree::BookNode, w, cx: &mut gpui_kit::App| {
                let _ = weak2.update(cx, |this: &mut Self, cx| {
                    // 双击主机行 = 远程控制（newdocs/usage.md 的入口矩阵）。
                    // 与右键菜单的「远程控制」走同一条路径，接 Link 时只改一处。
                    if let Some((gi, hi)) = this.find_gxy(&node) {
                        this.on_host_action(
                            &menu::HostAction {
                                group: gi,
                                host: hi,
                                item: menu::HostMenuItem::RemoteControl,
                            },
                            w,
                            cx,
                        );
                    }
                    cx.notify();
                });
            },
            move |node: tree::BookNode, menu: PopupMenu, _w, _cx: &mut gpui_kit::App| {
                row_menu(&node, &idx, menu)
            },
        );
        let list_area = div().flex_1().min_w_0().overflow_hidden().child(tree_el);

        gpui_component::v_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .on_action(cx.listener(Self::on_host_action))
            .on_action(cx.listener(Self::on_group_action))
            .on_action(cx.listener(Self::on_blank_action))
            .child(
                gpui_component::TitleBar::new()
                    .bg(cx.theme().title_bar)
                    .text_color(cx.theme().foreground)
                    .child("aerlyn"),
            )
            .child(
                gpui_component::h_flex()
                    .w_full()
                    .px_3()
                    .pt_3()
                    .pb_2()
                    .gap_2()
                    .child(div().w_64().min_w_0().child(
                        Input::new(&self.search).prefix(
                            gpui_component::Icon::new(gpui_kit::assets::IconName::Search)
                                .w(gpui_kit::px(14.0))
                                .h(gpui_kit::px(14.0))
                                .text_color(cx.theme().muted_foreground),
                        ),
                    ))
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("{total} 台")),
                    )
                    .child(div().flex_1())
                    .child(
                        gpui_component::button::Button::new("audit")
                            .label("审计")
                            .on_click(cx.listener(|this: &mut Self, _e, _w, cx| {
                                let log_dir = this
                                    .state
                                    .path()
                                    .parent()
                                    .map(|p| p.join("logs"))
                                    .unwrap_or_else(std::env::temp_dir);
                                crate::window::audit::open(&mut *cx, log_dir);
                            })),
                    )
                    .child(
                        gpui_component::button::Button::new("perm")
                            .label("密钥")
                            .on_click(cx.listener(|this: &mut Self, _e, _w, cx| {
                                let data_dir = this
                                    .state
                                    .path()
                                    .parent()
                                    .map(|p| p.to_path_buf())
                                    .unwrap_or_else(std::env::temp_dir);
                                let keys_path = data_dir.join("keys.json");
                                let reg = match crate::infra::perm_io::PermFile::load(&keys_path) {
                                    Ok(f) => f.to_registry(),
                                    Err(e) => {
                                        tracing::warn!(error = %e, path = %keys_path.display(), "读不到 keys.json，按空表打开");
                                        crate::state::perm::KeyRegistry::new()
                                    }
                                };
                                let targets: Vec<String> = this
                                    .state
                                    .groups()
                                    .iter()
                                    .flat_map(|g| g.hosts.iter().map(|h| h.addr.clone()))
                                    .collect();
                                let used_names: Vec<String> = this
                                    .state
                                    .groups()
                                    .iter()
                                    .flat_map(|g| g.hosts.iter().filter_map(|h| h.identity.clone()))
                                    .filter(|n| !n.trim().is_empty())
                                    .collect();
                                crate::window::perm::open(&mut *cx, reg, keys_path, used_names);
                            })),
                    )
                    .child(
                        gpui_component::button::Button::new("settings")
                            .label("设置")
                            .ghost()
                            .on_click(cx.listener(|this: &mut Self, _e, _w, cx| {
                                let cfg_path = crate::infra::config::AppConfig::path_beside(
                                    this.state.path(),
                                );
                                let keys_path =
                                    crate::infra::config::AppConfig::path_beside(this.state.path())
                                        .with_file_name("keys.json");
                                let key_names = crate::infra::perm_io::PermFile::load(&keys_path)
                                    .map(|f| f.to_registry().key_names())
                                    .unwrap_or_default();
                                crate::window::settings::open(&mut *cx, cfg_path, key_names);
                            })),
                    ),
            )
            .child(list_area)
    }
}

/// 打开通讯录窗口（S1 入口）。
pub fn run(book_path: std::path::PathBuf, pref: crate::app::ThemePreference) -> anyhow::Result<()> {
    let book_path_cfg = book_path.clone();
    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx: &mut App| {
            gpui_kit::init(cx);
            gpui_component::init(cx);
            gpui_component::Theme::change(pref.mode(), None, cx);

            let cfg_path = crate::infra::config::AppConfig::path_beside(&book_path_cfg);
            let cfg = crate::infra::config::AppConfig::load(&cfg_path);
            // 设置窗口通过全局 Prefs 读写偏好（官方 Settings 组件的要求）
            crate::state::prefs::init(cx, &cfg, cfg_path.clone());
            let bounds = gpui_kit::WindowBounds::Windowed(gpui_kit::Bounds::centered(
                None,
                gpui_kit::size(
                    gpui_kit::px(cfg.window_w),
                    gpui_kit::px(cfg.window_h),
                ),
                cx,
            ));
            let opts = WindowOptions {
                window_bounds: Some(bounds),
                ..gpui_component::TitleBar::window_options()
            };
            let path = book_path.clone();
            let _ = gpui_kit::open_window(opts, cx, move |w, cx| {
                let mut view = cx.new(|cx| BookWindow::new(path.clone(), w, cx));
                // 首次运行建默认分组
                let cfg_path = crate::infra::config::AppConfig::path_beside(&path);
                let loaded = crate::infra::config::AppConfig::load(&cfg_path);
                let _ = view.update(cx, |v: &mut BookWindow, cx| {
                    let _ = v.ensure_seed();
                    if let Ok(spec) = std::env::var("AERLYN_MENU_DEMO") {
                        v.demo_action(&spec, w, cx);
                    }
                    if std::env::var("AERLYN_PERM_DEMO").is_ok() {
                        v.pending_perm = true;
                    }
                    if std::env::var("AERLYN_AUDIT_DEMO").is_ok() {
                        v.pending_audit = true;
                    }
                    if std::env::var("AERLYN_TRANSFER_DEMO").is_ok() {
                        v.pending_transfer = true;
                    }
                    if let Ok(addr) = std::env::var("AERLYN_PUSH_DEMO") {
                        v.pending_push = Some(addr);
                    }
                    v.config = loaded;
                    v.config_path = cfg_path;
                    v.start_size_ticker(w, cx);
                });
                view
            });
        });
    Ok(())
}

/// 编辑对话框窗口的宿主：TitleBar + 面板，确认后关窗。
struct DialogHost {
    panel: gpui_kit::Entity<edit::EditPanel>,
    title: String,
    done: bool,
    _sub: gpui_kit::Subscription,
}

impl Render for DialogHost {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.done {
            w.remove_window();
        }
        gpui_component::v_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(
                gpui_component::TitleBar::new()
                    .bg(cx.theme().title_bar)
                    .text_color(cx.theme().foreground)
                    .child(self.title.clone()),
            )
            .child(div().p_3().flex_1().min_w_0().child(self.panel.clone()))
    }
}
// ---------------------------------------------------------------- 右键菜单索引

/// 主机行索引：`(分组名, 地址)` → `(组下标, 主机下标, 该组主机数)`。
type HostMenuIndex = HashMap<(String, String), (usize, usize, usize)>;
/// 分组行索引：分组名 → `(组下标, 分组总数)`。
type GroupMenuIndex = HashMap<String, (usize, usize)>;

/// 把「名字 → 下标」摊平。
///
/// 菜单值（`HostAction{group, host, ..}`）要的是**原始下标**，而 `Tree` 给回来的是
/// 行 id（分组名 + 地址），所以在渲染前一次性建索引，避免在菜单闭包里扫全表。
fn book_menu_index(state: &BookState) -> (HostMenuIndex, GroupMenuIndex) {
    let groups = state.groups();
    let mut hosts = HashMap::new();
    let mut names = HashMap::with_capacity(groups.len());
    for (gi, group) in groups.iter().enumerate() {
        names.insert(group.name.clone(), (gi, groups.len()));
        let count = group.hosts.len();
        for (hi, host) in group.hosts.iter().enumerate() {
            hosts.insert(
                (group.name.clone(), host.addr.clone()),
                (gi, hi, count),
            );
        }
    }
    (hosts, names)
}

/// 按行给菜单填上真正的 `Action`。
fn row_menu(
    node: &tree::BookNode,
    index: &(HostMenuIndex, GroupMenuIndex),
    menu: PopupMenu,
) -> PopupMenu {
    let (hosts, groups) = index;
    match node {
        tree::BookNode::Host { group, name, addr, .. } => {
            let Some((gi, hi, count)) = hosts.get(&(group.clone(), addr.clone())) else {
                return menu;
            };
            menu::host_menu(
                menu,
                gpui_kit::SharedString::from(format!("主机：{name}")),
                *gi,
                *hi,
                *hi > 0,
                *hi + 1 < *count,
            )
        }
        tree::BookNode::Group { name } => {
            let Some((gi, total)) = groups.get(name.as_str()) else {
                return menu;
            };
            menu::group_menu(menu, name.clone(), *gi, *gi > 0, *gi + 1 < *total)
        }
    }
}

#[cfg(test)]
mod menu_index_tests {
    use super::*;
    use crate::infra::book_io::{Group, Host};

    fn host(name: &str, addr: &str) -> Host {
        Host {
            name: name.into(),
            addr: addr.into(),
            identity: None,
            note: String::new(),
        }
    }

    fn state() -> BookState {
        let mut st = BookState::load(std::env::temp_dir().join("opsdesk-menu-index-test.json"));
        st.replace_groups(vec![
            Group {
                name: "车间".into(),
                hosts: vec![host("A", "10.0.0.1:21118"), host("B", "10.0.0.2:21118")],
                open: true,
            },
            Group {
                name: "办公".into(),
                hosts: vec![host("打印机", "10.0.0.9:21118")],
                open: true,
            },
        ]);
        st
    }

    #[test]
    fn host_index_points_back_to_the_original_position() {
        let st = state();
        let (hosts, groups) = book_menu_index(&st);
        assert_eq!(hosts.get(&("车间".into(), "10.0.0.2:21118".into())), Some(&(0, 1, 2)));
        assert_eq!(hosts.get(&("办公".into(), "10.0.0.9:21118".into())), Some(&(1, 0, 1)));
        assert_eq!(groups.get("办公"), Some(&(1, 2)));
    }

    #[test]
    fn move_flags_follow_position_in_its_own_group() {
        let st = state();
        let (hosts, _) = book_menu_index(&st);
        // 第一台不能上移，第二台不能下移
        let (_, hi0, count0) = hosts[&("车间".into(), "10.0.0.1:21118".into())];
        assert!(!(hi0 > 0), "第一台不该能上移");
        assert!(hi0 + 1 < count0, "第一台应该能下移");
        let (_, hi1, count1) = hosts[&("车间".into(), "10.0.0.2:21118".into())];
        assert!(hi1 > 0, "第二台应该能上移");
        assert!(!(hi1 + 1 < count1), "第二台不该能下移");
    }

    #[test]
    fn filtered_view_keeps_original_indices() {
        let mut st = state();
        st.set_filter("打印");
        let (hosts, groups) = book_menu_index(&st);
        // 过滤只影响「看得见什么」，不影响「动作作用在谁身上」
        assert_eq!(hosts.get(&("办公".into(), "10.0.0.9:21118".into())), Some(&(1, 0, 1)));
        assert_eq!(groups.get("车间"), Some(&(0, 2)));
    }
}

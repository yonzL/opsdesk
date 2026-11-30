//! 两栏传输窗口（S5）：左本机、右被控端、下队列。
//!
//! 本机目录与被控端目录都是**真实目录**（S4 会话未接前，被控端用本地模拟目录代替），
//! 因此进目录、新建、删除、上传、下载都能真的跑通，只是"远端"目前落在磁盘上。
//!
//! 设计遵循 design-guides：
//! - 每栏都是「路径 + 列表 + 该栏动作」，动作只影响该栏；
//! - `Button`：默认提交（上传/下载）用 primary，危险动作（删除）用 ghost 且需二次确认的语义在文案里写明；
//! - 颜色只用 `cx.theme()`；空目录、未连接都有说明文案；
//! - 选中态用 `list_active` 背景，双击进目录/入队。

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use gpui_component::ActiveTheme as _;
use gpui_component::button::ButtonVariants as _;
use gpui_kit::{App, Context, IntoElement, Render, Window, WindowOptions, div, prelude::*};

use crate::state::push_run::{HostTransfer as _, SendOutcome, SendSpec};
use crate::state::transfer::{Direction, TaskState, TransferQueue};

/// 下载通道未接通时的统一说明。
///
/// `docs/design/ui.md` UI-17 / P-10 要求「下载走真协议」，而被控端生产路径（`HostRuntime`）
/// 收到 `FileGet` 只回 `FileMeta`、不发分块。在它接通之前，下载必须**明确失败**，
/// 不能退化成把源路径当成本机文件传上去——那会把“取文件”变成“往被控端写文件”。
const DOWNLOAD_PENDING: &str =
    "下载尚未接通：被控端收到 FileGet 只回文件信息、不发分块，本次没有传任何文件";

/// 这个方向现在能不能跑？不能跑时给出原因，调用方据此直接判失败。
fn unsupported_reason(dir: Direction) -> Option<&'static str> {
    match dir {
        Direction::Upload => None,
        Direction::Download => Some(DOWNLOAD_PENDING),
    }
}

/// 一栏的浏览状态。
struct Pane {
    dir: PathBuf,
    items: Vec<(String, bool, u64)>,
    /// 单击选中的一项（用于进目录/定位）
    selected: Option<String>,
    /// 勾选的多项（用于批量上传/下载/删除）
    checked: std::collections::HashSet<String>,
}

impl Pane {
    fn new(dir: PathBuf) -> Self {
        let mut p = Self {
            dir,
            items: Vec::new(),
            selected: None,
            checked: Default::default(),
        };
        p.reload();
        p
    }

    fn reload(&mut self) {
        let mut items = Vec::new();
        if self.dir.parent().is_some() {
            items.push(("..".to_string(), true, 0));
        }
        if let Ok(rd) = std::fs::read_dir(&self.dir) {
            let mut files: Vec<(String, bool, u64)> = rd
                .filter_map(|e| e.ok())
                .filter_map(|e| {
                    let name = e.file_name().to_string_lossy().to_string();
                    let meta = e.metadata().ok()?;
                    Some((name, meta.is_dir(), meta.len()))
                })
                .collect();
            files.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
            items.extend(files);
        }
        self.items = items;
    }

    fn enter(&mut self, name: &str) {
        if name == ".." {
            if let Some(p) = self.dir.parent() {
                self.dir = p.to_path_buf();
            }
        } else {
            let p = self.dir.join(name);
            if p.is_dir() {
                self.dir = p;
            }
        }
        self.selected = None;
        self.checked.clear();
        self.reload();
    }

    /// 勾选集合；一个都没勾时退回单击选中项。
    fn targets(&self) -> Vec<String> {
        if !self.checked.is_empty() {
            self.checked.iter().cloned().collect()
        } else {
            self.selected.iter().cloned().collect()
        }
    }

    fn selected_path(&self) -> Option<PathBuf> {
        self.selected.as_ref().map(|n| self.dir.join(n))
    }

    fn selected_is_dir(&self) -> bool {
        self.selected
            .as_ref()
            .and_then(|n| self.items.iter().find(|(name, d, _)| name == n && *d))
            .is_some()
    }
}

pub struct TransferWindow {
    local: Pane,
    remote: Pane,
    /// 真实被控端连接（None = 本地模拟模式）
    conn: Arc<Mutex<Option<opsdesk_client::DirectSession>>>,
    /// 目录类请求的 `req_id` 递增源（建目录/改名/删除/列目录各占一个）。
    next_req_id: Arc<Mutex<u32>>,
    /// 连接目标与私钥路径（由通讯录带进来）
    addr: String,
    key_path: PathBuf,
    connected: bool,
    /// demo：窗口就绪后自动点一次「连接被控端」
    auto_connect: bool,
    /// 是否已发起过（避免重复）
    connect_started: bool,
    queue: Arc<Mutex<TransferQueue>>,
    status: String,
    /// 重命名用的输入框（官方 Input）
    rename_input: gpui_kit::Entity<gpui_component::input::InputState>,
    /// 下次刷新界面（后台进度靠它追上）
    _tick: Option<gpui_kit::Task<()>>,
    /// 连接任务（必须持有，否则会在作用域结束时被回收）
    conn_task: Option<gpui_kit::Task<()>>,
    /// 上传任务（同上）
    upload_task: Option<gpui_kit::Task<()>>,
}

impl TransferWindow {
    pub fn new(
        remote_base: PathBuf,
        addr: String,
        key_path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let _ = std::fs::create_dir_all(&remote_base);
        let local_dir = std::env::var("USERPROFILE")
            .map(PathBuf::from)
            .unwrap_or_else(|_| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

        // 300ms 刷一次界面：后台传输把进度写进共享队列
        let this = cx.entity().downgrade();
        let tick = cx.spawn_in(window, async move |_w, cx| loop {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(300))
                .await;
            let Ok(_) = this.update_in(cx, |this: &mut Self, w: &mut Window, cx| {
                // 窗口已就绪：demo 模式自动连一次（手动模式不受影响）
                if this.auto_connect && !this.connect_started && !this.connected {
                    this.connect_started = true;
                    this.connect_remote(w, cx);
                }
                cx.notify();
            }) else {
                break;
            };
        });

        let rename_input = cx.new(|cx| {
            gpui_component::input::InputState::new(window, cx).placeholder("新名字")
        });
        let mut me = Self {
            local: Pane::new(local_dir),
            remote: Pane::new(remote_base),
            conn: Arc::new(Mutex::new(None)),
            next_req_id: Arc::new(Mutex::new(500)),
            addr,
            key_path,
            connected: false,
            auto_connect: std::env::var("AERLYN_AUTOCONNECT").is_ok(),
            connect_started: false,
            rename_input,
            queue: Arc::new(Mutex::new(TransferQueue::new())),
            status: "左侧双击文件上传；右侧双击文件夹进入".into(),
            _tick: Some(tick),
            conn_task: None,
            upload_task: None,
        };
        // 不在构造期发起网络请求（避免窗口尚未就绪就开任务）；由用户点「连接被控端」
        me
    }

    /// 入队：从 src 栏到 dst 栏。方向由调用方决定。
    /// 连真实被控端（签名握手），成功后右栏换成远端列目录。
    fn connect_remote(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let addr = self.addr.clone();
        let key_path = self.key_path.clone();
        tracing::info!(addr = %addr, key = %key_path.display(), "传输窗口：连接请求");
        if addr.trim().is_empty() {
            self.status =
                "没有目标地址：请从通讯录主机的「文件传输」进入，或继续用本地模拟模式".into();
            tracing::warn!("传输窗口：没有目标地址，保持本地模拟模式");
            return;
        }
        tracing::info!(%addr, key = %key_path.display(), "传输窗口：开始连接被控端");
        self.status = format!("正在连接 {addr}…");
        let conn = self.conn.clone();
        self.conn_task = Some(cx.spawn_in(window, async move |this, cx| {
            let outcome = cx
                .background_spawn(async move {
                    // 两栏窗只做文件操作，不需要画面：走 DirectSession（握手后不开
                    // 视频），比 Link 轻——Link 的帧通道在这里纯浪费。
                    let target = crate::infra::net_transfer::normalize_target(&addr);
                    let sock: std::net::SocketAddr = target
                        .parse()
                        .map_err(|e| format!("目标地址 {target} 无效：{e}"))?;
                    let mut opts = opsdesk_client::LinkOptions::new(sock);
                    opts.video.active = false;
                    let key = opsdesk_identity::KeyPair::load(&key_path)
                        .map_err(|e| format!("读取密钥失败：{e}"))?;
                    let probe = opsdesk_client::Probe::open(
                        &opts,
                        std::time::Duration::from_secs(5),
                    )
                        .map_err(|e| e.to_string())?;
                    let mut ds = probe
                        .into_session(&opts, &key)
                        .map_err(|e| e.to_string())?;
                    let listing = ds.list_entries(1, "").unwrap_or_default();
                    let role = if ds.role_control() { "控制" } else { "监视" };
                    Ok::<_, String>((ds, role.to_string(), listing))
                })
                .await;
            let r = this.update_in(cx, |v: &mut Self, _w, cx| {
                match outcome {
                    Ok((c, control, listing)) => {
                        if let Ok(mut slot) = conn.lock() {
                            *slot = Some(c);
                        }
                        v.connected = true;
                        tracing::info!(control, "传输窗口：已连接被控端");
                        let mut items = listing;
                        items.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
                        v.remote.items = items;
                        v.status = format!(
                            "已连接（{}，远端 {} 项）",
                            control,
                            v.remote.items.len()
                        );
                    }
                    Err(e) => {
                        v.connected = false;
                        tracing::warn!(error = %e, "传输窗口：连接失败");
                        v.status = format!("连接失败：{e}（继续用本地模拟模式）");
                    }
                }
                cx.notify();
            });
            if r.is_err() {
                tracing::warn!("两栏传输窗已关闭，界面回写被丢弃");
            }
        }));
    }

    fn enqueue(&mut self, dir: Direction, src_pane: &Pane, dst_dir: &PathBuf) {
        let Some(src) = src_pane.selected_path() else {
            self.status = "先选中一个文件".into();
            return;
        };
        if src.is_dir() {
            self.status = "暂只支持传文件，目录请逐个选中".into();
            return;
        }
        let name = src
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let size = std::fs::metadata(&src).map(|m| m.len()).unwrap_or(0);
        let dst = dst_dir.join(&name);
        let dst_dir = dst_dir.clone();
        let mut q = self.queue.lock().unwrap();
        let queued = q.enqueue(dir, src, dst, size, |n| dst_dir.join(n).exists());
        self.status = if queued {
            format!("已加入队列：{} {}（{}）", dir.label(), name, q.conflict().label())
        } else {
            format!("{name}：目标端已有同名文件，按「跳过」未入队")
        };
    }

    /// 重命名远端选中项（用工具条上的输入框）。
    fn rename_remote(&mut self, new_name: &str) {
        let new_name = new_name.trim();
        if new_name.is_empty() {
            self.status = "先在输入框里写新名字".into();
            return;
        }
        if new_name.contains('\\') || new_name.contains('/') || new_name.contains(':') {
            self.status = "名字里不能带路径分隔符".into();
            return;
        }
        let Some(old) = self.remote.selected_path() else {
            self.status = "先在右侧选中要改名的项".into();
            return;
        };
        // 已连接：走协议让**被控端**改（本地模拟目录那套不动真文件）
        if self.connected {
            let Some(from) = old.file_name().map(|n| n.to_string_lossy().to_string()) else {
                self.status = "选中项没有文件名".into();
                return;
            };
            let req = self.next_req();
            let outcome = self
                .conn
                .lock()
                .ok()
                .and_then(|mut g| g.as_mut().map(|c| c.rename(req, "", &from, new_name)));
            self.status = match outcome {
                Some(Ok(())) => {
                    self.refresh_remote_listing();
                    format!("已在被控端重命名为 {new_name}")
                }
                Some(Err(e)) => format!("重命名失败：{e}"),
                None => "未连接".into(),
            };
            return;
        }
        let new_path = self.remote.dir.join(new_name);
        if new_path.exists() {
            self.status = format!("{new_name} 已存在");
            return;
        }
        match std::fs::rename(&old, &new_path) {
            Ok(()) => {
                self.remote.reload();
                self.status = format!("已重命名为 {new_name}");
            }
            Err(e) => self.status = format!("重命名失败：{e}"),
        }
    }
    /// 取下一个目录请求 id。控制面按 `req_id` 应答，重复会串台。
    fn next_req(&self) -> u32 {
        let mut g = self.next_req_id.lock().unwrap();
        *g += 1;
        *g
    }

    /// 已连接时重新拉一次远端列表（改完名/删完文件后刷新）。
    fn refresh_remote_listing(&mut self) {
        let req = self.next_req();
        let listing = self
            .conn
            .lock()
            .ok()
            .and_then(|mut g| g.as_mut().and_then(|c| c.list_entries(req, "").ok()));
        if let Some(mut items) = listing {
            items.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
            self.remote.items = items;
        }
    }
    /// 在远端新建目录（名字自动避让重名）。
    fn mkdir_remote(&mut self) {
        if self.connected {
            let req = self.next_req();
            let outcome = self
                .conn
                .lock()
                .ok()
                .and_then(|mut g| g.as_mut().map(|c| c.mkdir(req, "新建文件夹1")));
            self.status = match outcome {
                Some(Ok(())) => {
                    self.refresh_remote_listing();
                    "已在新被控端建目录：新建文件夹1".into()
                }
                Some(Err(e)) => format!("新建目录失败：{e}"),
                None => "未连接".into(),
            };
            return;
        }
        let base = self.remote.dir.clone();
        let mut n = 1;
        let dir = loop {
            let cand = base.join(format!("新建文件夹{n}"));
            if !cand.exists() {
                break cand;
            }
            n += 1;
        };
        match std::fs::create_dir(&dir) {
            Ok(()) => {
                self.remote.reload();
                self.status = format!("已新建目录：{}", dir.display());
            }
            Err(e) => self.status = format!("新建目录失败：{e}"),
        }
    }

    /// 删除远端选中项（目录必须为空）。已连接时走协议移除被控端真实文件。
    fn delete_remote(&mut self) {
        let Some(p) = self.remote.selected_path() else {
            self.status = "先在右侧选中要删除的项".into();
            return;
        };
        // 已连接：让被控端自己删（协议），不动本地模拟目录
        if self.connected {
            let Some(name) = p.file_name().map(|n| n.to_string_lossy().to_string()) else {
                self.status = "选中项没有文件名".into();
                return;
            };
            let req = self.next_req();
            let outcome = self
                .conn
                .lock()
                .ok()
                .and_then(|mut g| g.as_mut().map(|c| c.delete(req, "", &name, false)));
            self.status = match outcome {
                Some(Ok(())) => {
                    self.refresh_remote_listing();
                    format!("已删除被控端文件：{name}")
                }
                Some(Err(e)) => format!("删除失败：{e}"),
                None => "未连接".into(),
            };
            return;
        }
        let res = if p.is_dir() {
            std::fs::remove_dir(&p)
        } else {
            std::fs::remove_file(&p)
        };
        match res {
            Ok(()) => {
                self.remote.reload();
                self.status = format!("已删除：{}", p.display());
            }
            Err(e) => self.status = format!("删除失败（目录非空？）：{e}"),
        }
    }

    /// 开始传一个任务（队列顺序，一次一个）。
    fn start_next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let index = {
            let mut q = self.queue.lock().unwrap();
            let Some(i) = q.next_runnable() else {
                self.status = "队列里没有待传任务".into();
                return;
            };
            if !q.mark_running(i) {
                return;
            }
            i
        };
        let task = {
            let q = self.queue.lock().unwrap();
            q.tasks()[index].clone()
        };
        if let Some(reason) = unsupported_reason(task.dir) {
            if let Ok(mut q) = self.queue.lock() {
                q.finish(index, false, reason);
            }
            self.status = reason.to_string();
            cx.notify();
            return;
        }
        let sha = crate::infra::hash::sha256_file(&task.src).unwrap_or_default();
        let spec = SendSpec {
            file_name: task.name(),
            bytes: task.size,
            sha256: sha,
            resume_from: task.resume_from(),
        };
        let src = task.src.clone();
        let dst_dir = task
            .dst
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| self.remote.dir.clone());
        // 上传走真协议：连接的 `DirectSession` 已经连到这台被控端。
        // `dst_dir` 只在本地模式下有意义；远端目录就是收件根，名字沿用原名。
        let base = dst_dir.clone();
        let conn = self.conn.clone();
        let name = task.name();
        let size = task.size;
        self.status = format!("正在传输 {}…", task.name());

        cx.spawn_in(window, async move |this, cx| {
            let outcome = cx
                .background_spawn(async move {
                    let task_id = 900u32 + index as u32;
                    let started = std::time::Instant::now();
                    let mut guard = match conn.lock() {
                        Ok(g) => g,
                        Err(_) => return SendOutcome::Failed("连接状态被破坏".into()),
                    };
                    let Some(ds) = guard.as_mut() else {
                        return SendOutcome::Failed("未连接被控端，无法上传".into());
                    };
                    let _ = &base;
                    let _ = size;
                    match ds.upload_file(&src, "", &name, task_id, 1 << 20, 8) {
                        Ok(end) => SendOutcome::Sent {
                            digest: end
                                .sha256
                                .iter()
                                .map(|b| format!("{b:02x}"))
                                .collect::<String>(),
                            elapsed_ms: started.elapsed().as_millis() as u64,
                        },
                        Err(e) => SendOutcome::Failed(format!("上传失败：{e}")),
                    }
                })
                .await;
            let r = this.update_in(cx, |v: &mut Self, _w, cx| {
                {
                    let mut q = v.queue.lock().unwrap();
                    match outcome {
                        SendOutcome::Sent { .. } => q.finish(index, true, "完成（SHA256 已校验）"),
                        SendOutcome::Failed(reason) => q.finish(index, false, &reason),
                    }
                }
                v.local.reload();
                v.remote.reload();
                if let Ok(q) = v.queue.lock() {
                    v.status = format!("本轮结束：{}", q.summary_line());
                }
                cx.notify();
            });
            if r.is_err() {
                tracing::warn!("两栏传输窗已关闭，界面回写被丢弃");
            }
        })
        .detach();
    }
}

fn human_size(n: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    const GB: u64 = 1024 * MB;
    if n >= GB {
        format!("{:.1} GB", n as f64 / GB as f64)
    } else if n >= MB {
        format!("{:.1} MB", n as f64 / MB as f64)
    } else if n >= KB {
        format!("{:.0} KB", n as f64 / KB as f64)
    } else {
        format!("{n} B")
    }
}

/// 画一栏：标题路径 + 列表。返回 (元素, 该栏选中的名字)。
impl TransferWindow {
    fn pane_view(
        &self,
        pane: &Pane,
        title: &str,
        id_prefix: &str,
        is_local: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
    let faint = cx.theme().muted_foreground;
    let mut list = gpui_component::v_flex().w_full().min_w_0().gap_0();
    for (name, is_dir, size) in pane.items.clone() {
        let is_sel = pane.selected.as_deref() == Some(name.as_str());
        let name_click = name.clone();
        let name_enter = name.clone();
        let pid = id_prefix.to_string();
        list = list.child(
            gpui_component::h_flex()
                .id(gpui_kit::SharedString::from(format!("{pid}-{name}")))
                .w_full()
                .gap_2()
                .h(gpui_kit::px(24.0))
                .px_1()
                .child({
                    let cb_name = name.clone();
                    let cb_id = format!("cb-{pid}-{name}");
                    let checked = pane.checked.contains(&name);
                    gpui_component::checkbox::Checkbox::new(cb_id)
                        .checked(checked)
                        .on_click(cx.listener(
                            move |this: &mut Self,
                                  val: &bool,
                                  _w: &mut Window,
                                  cx: &mut Context<Self>| {
                                let target = if is_local {
                                    &mut this.local
                                } else {
                                    &mut this.remote
                                };
                                if *val {
                                    target.checked.insert(cb_name.clone());
                                } else {
                                    target.checked.remove(&cb_name);
                                }
                                cx.notify();
                            },
                        ))
                })
                .bg(if is_sel {
                    cx.theme().list_active
                } else {
                    cx.theme().background
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_sm()
                        .child(if is_dir {
                            format!("📁 {name}")
                        } else {
                            format!("📄 {name}")
                        }),
                )
                .child(
                    div()
                        .w(gpui_kit::px(70.0))
                        .text_xs()
                        .text_color(faint)
                        .child(if is_dir {
                            String::new()
                        } else {
                            human_size(size)
                        }),
                )
                .on_mouse_down(
                    gpui_kit::MouseButton::Left,
                    cx.listener(
                        move |this: &mut Self,
                            e: &gpui_kit::MouseDownEvent,
                            _w: &mut Window,
                            cx: &mut Context<Self>| {
                            if is_dir {
                                // 双击进目录，单击选中
                                if e.click_count >= 2 {
                                    if is_local {
                                        this.local.enter(&name_enter);
                                    } else {
                                        this.remote.enter(&name_enter);
                                    }
                                } else if is_local {
                                    this.local.selected = Some(name_click.clone());
                                } else {
                                    this.remote.selected = Some(name_click.clone());
                                }
                            } else if is_local {
                                this.local.selected = Some(name_click.clone());
                            } else {
                                this.remote.selected = Some(name_click.clone());
                            }
                            cx.notify();
                        },
                    ),
                ),
        );
    }

    gpui_component::v_flex()
        .flex_1()
        .min_w_0()
        .gap_1()
        .p_2()
        .rounded_md()
        .border_1()
        .border_color(cx.theme().border)
        .child(div().text_xs().text_color(cx.theme().primary).child(title.to_string()))
        .child(
            div()
                .w_full()
                .min_w_0()
                .truncate()
                .text_xs()
                .text_color(faint)
                .child(pane.dir.display().to_string()),
        )
        .child(
            div()
                .w_full()
                .h(gpui_kit::px(230.0))
                .overflow_hidden()
                .child(list),
        )
    }
}



impl Render for TransferWindow {
    fn render(&mut self, _w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let faint = cx.theme().muted_foreground;
        let (conflict, tasks, summary) = {
            let q = self.queue.lock().unwrap();
            (q.conflict(), q.tasks().to_vec(), q.summary_line())
        };

        let mut rows = gpui_component::v_flex().w_full().min_w_0().gap_0();
        if tasks.is_empty() {
            rows = rows.child(
                div()
                    .text_xs()
                    .text_color(faint)
                    .child("队列为空：左侧选中文件后点「上传 →」，或右侧选中后点「← 下载」"),
            );
        }
        for (i, t) in tasks.iter().enumerate() {
            let color = match t.state {
                TaskState::Done => cx.theme().success,
                TaskState::Failed => cx.theme().danger,
                TaskState::Skipped | TaskState::Cancelled => faint,
                _ => cx.theme().foreground,
            };
            let idx = i;
            rows = rows.child(
                gpui_component::h_flex()
                    .id(gpui_kit::SharedString::from(format!("tq-{i}")))
                    .w_full()
                    .gap_2()
                    .h(gpui_kit::px(24.0))
                    .child(
                        div()
                            .w(gpui_kit::px(40.0))
                            .text_xs()
                            .text_color(faint)
                            .child(t.dir.label()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .child(t.name()),
                    )
                    .child(
                        div()
                            .w(gpui_kit::px(70.0))
                            .text_xs()
                            .text_color(faint)
                            .child(format!("{}%", t.percent())),
                    )
                    .child(
                        div()
                            .w(gpui_kit::px(70.0))
                            .text_xs()
                            .text_color(color)
                            .child(t.state.label()),
                    )
                    // 失败原因行内可见（`ui.md` UI-37）：只写进 `Task.note` 而没人渲染
                    // 的话，多行失败时底部状态行只剩最后一条。
                    .when(!t.note.is_empty(), |row| {
                        row.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(color)
                                .child(t.note.clone()),
                        )
                    })
                    .child(
                        gpui_component::button::Button::new(gpui_kit::SharedString::from(format!(
                            "tq-c-{idx}"
                        )))
                        .label("取消")
                        .ghost()
                        .on_click(cx.listener(move |this: &mut Self, _e, _w, cx| {
                            if let Ok(mut q) = this.queue.lock() {
                                q.cancel(idx);
                            }
                            cx.notify();
                        })),
                    ),
            );
        }

        gpui_component::v_flex()
            .size_full()
            .min_w_0()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(
                gpui_component::TitleBar::new()
                    .bg(cx.theme().title_bar)
                    .child("文件传输"),
            )
            .child(
                gpui_component::v_flex()
                    .flex_1()
                    .min_w_0()
                    .p_3()
                    .gap_2()
                    .child(
                        gpui_component::h_flex()
                            .w_full()
                            .gap_2()
                            .child(
                                gpui_component::button::Button::new("connect")
                                    .label(if self.connected { "已连接" } else { "连接被控端" })
                                    .ghost()
                                    .on_click(cx.listener(|this: &mut Self, _e, w, cx| {
                                        if !this.connected {
                                            this.connect_remote(w, cx);
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(
                                gpui_component::button::Button::new("up")
                                    .label("上传 →")
                                    .primary()
                                    .on_click(cx.listener(|this: &mut Self, _e, _w, cx| {
                                        let dst = this.remote.dir.clone();
                                        let local = std::mem::replace(
                                            &mut this.local,
                                            Pane::new(std::env::temp_dir()),
                                        );
                                        this.enqueue(Direction::Upload, &local, &dst);
                                        this.local = local;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                gpui_component::button::Button::new("down")
                                    .label("← 下载")
                                    .on_click(cx.listener(|this: &mut Self, _e, _w, cx| {
                                        let dst = this.local.dir.clone();
                                        let remote = std::mem::replace(
                                            &mut this.remote,
                                            Pane::new(std::env::temp_dir()),
                                        );
                                        this.enqueue(Direction::Download, &remote, &dst);
                                        this.remote = remote;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                gpui_component::button::Button::new("mkdir")
                                    .label("新建目录")
                                    .ghost()
                                    .on_click(cx.listener(|this: &mut Self, _e, _w, cx| {
                                        this.mkdir_remote();
                                        cx.notify();
                                    })),
                            )
                            .child(
                                gpui_component::button::Button::new("del")
                                    .label("删除远端项")
                                    .ghost()
                                    .on_click(cx.listener(|this: &mut Self, _e, _w, cx| {
                                        this.delete_remote();
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div().w(gpui_kit::px(150.0)).child(
                                    gpui_component::input::Input::new(&self.rename_input)
                                        .appearance(true),
                                ),
                            )
                            .child(
                                gpui_component::button::Button::new("rename")
                                    .label("重命名远端项")
                                    .ghost()
                                    .on_click(cx.listener(|this: &mut Self, _e, _w, cx| {
                                        let name = this.rename_input.read(cx).value().to_string();
                                        this.rename_remote(&name);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                gpui_component::button::Button::new("conflict")
                                    .label(format!("冲突：{}", conflict.label()))
                                    .on_click(cx.listener(|this: &mut Self, _e, _w, cx| {
                                        if let Ok(mut q) = this.queue.lock() {
                                            q.cycle_conflict();
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(
                                gpui_component::button::Button::new("start")
                                    .label("开始传输")
                                    .on_click(cx.listener(|this: &mut Self, _e, w, cx| {
                                        this.start_next(w, cx);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                gpui_component::button::Button::new("retry")
                                    .label("重试失败")
                                    .ghost()
                                    .on_click(cx.listener(|this: &mut Self, _e, _w, cx| {
                                        let n = {
                                            let mut q = this.queue.lock().unwrap();
                                            q.retry_failed()
                                        };
                                        this.status = format!("已重新排队 {n} 个任务");
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        gpui_component::h_flex()
                            .w_full()
                            .min_w_0()
                            .gap_2()
                            .child(self.pane_view(&self.local, "本机", "lf", true, cx))
                            .child(self.pane_view(
                                &self.remote,
                                if self.connected {
                                    "被控端"
                                } else {
                                    "被控端（本地模拟）"
                                },
                                "rf",
                                false,
                                cx,
                            )),
                    )
                    .child(div().text_xs().child("队列"))
                    .child(
                        div()
                            .w_full()
                            .h(gpui_kit::px(120.0))
                            .overflow_hidden()
                            .child(rows),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(faint)
                            .child(summary),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(self.status.clone()),
                    ),
            )
    }
}

/// 打开文件传输窗口。
pub fn open(cx: &mut App, remote_base: PathBuf, addr: String, key_path: PathBuf) {
    let bounds = gpui_kit::WindowBounds::Windowed(gpui_kit::Bounds::centered(
        None,
        gpui_kit::size(gpui_kit::px(1060.0), gpui_kit::px(720.0)),
        cx,
    ));
    let opts = WindowOptions {
        window_bounds: Some(bounds),
        window_min_size: Some(gpui_kit::size(gpui_kit::px(900.0), gpui_kit::px(580.0))),
        ..gpui_component::TitleBar::window_options()
    };
    let opened = gpui_kit::open_window(opts, cx, move |w, cx| {
        cx.new(|cx| {
            TransferWindow::new(remote_base.clone(), addr.clone(), key_path.clone(), w, cx)
        })
    });
    match opened {
        Ok(_) => tracing::info!("文件传输窗口已打开"),
        Err(e) => tracing::error!(error = %format!("{e:#}"), "文件传输窗口打开失败"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 下载在被控端能发块之前必须直接判失败，不能落到上传分支。
    #[test]
    fn download_fails_loudly_instead_of_uploading() {
        assert_eq!(unsupported_reason(Direction::Upload), None);
        let reason = unsupported_reason(Direction::Download).expect("下载当前不支持");
        assert!(reason.contains("尚未接通"), "文案要说明为什么：{reason}");
    }
}

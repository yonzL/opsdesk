//! 被控端最小实现：**按公钥决定角色，并且在服务端强制**。
//!
//! 与 `docs/24` 对齐的关键点（抄 TightVNC 2.8.90 的思路）：
//! - 握手时客户端只说"我用的是哪把公钥"；**角色由服务端绑定关系决定**；
//! - 监视角色连上后，**文件传输等写操作一律 `Denied`**（不是靠客户端自觉）；
//! - 不认识的公钥 → `UnknownKey`，连接直接结束；
//! - 落盘目录固定为 `inbox/`，客户端不能指定绝对路径（防目录穿越）。
//!
//! 没有做真实签名交换（ed25519）：当前用"公钥指纹"作为凭据，
//! S4 真机联调前再补签名握手——但那一步只影响"谁能冒充"，不影响本文件的角色裁决逻辑。

use std::collections::BTreeMap;
use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::infra::hash;
use crate::infra::wire::{self, Hello, Request, Response, Welcome};

/// 服务端绑定的两把公钥指纹。
#[derive(Clone, Debug, Default)]
pub struct BoundKeys {
    /// 控制公钥指纹
    pub control: Option<String>,
    /// 监视公钥指纹
    pub monitor: Option<String>,
}

impl BoundKeys {
    /// 校验绑定关系：两把公钥**不能相同**，且至少要绑一把。
    ///
    /// 为什么必须拦：同一把公钥既是控制又是监视时，"服务端按公钥判角色"这条规则失效
    /// ——用户以为给自己配了只读，实际拿到的是控制权限（TightVNC 里两个密码设一样
    /// 就是这个问题：先命中主密码，直接得到完全控制）。
    pub fn validate(&self) -> Result<(), String> {
        let c = self.control.as_deref().filter(|s| !s.trim().is_empty());
        let m = self.monitor.as_deref().filter(|s| !s.trim().is_empty());
        match (c, m) {
            (None, None) => Err("没有绑定任何公钥：控制与监视至少要绑一把".into()),
            (Some(c), Some(m)) if c == m => Err(format!(
                "控制公钥与监视公钥不能相同（都是 {c}）：\
                 同一把钥匙无法区分控制与监视，会导致只读身份意外获得控制权限"
            )),
            _ => Ok(()),
        }
    }
}
/// 续传用的临时文件路径：`<name>.part`。
pub fn part_path(final_path: &std::path::Path) -> std::path::PathBuf {
    let name = final_path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    final_path.with_file_name(format!("{name}.part"))
}
/// 认证后的角色。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PeerRole {
    Control,
    Monitor,
}

impl BoundKeys {
    /// 按客户端出示的指纹判断角色。
    pub fn role_of(&self, fp: &str) -> Option<PeerRole> {
        if self.control.as_deref() == Some(fp) {
            Some(PeerRole::Control)
        } else if self.monitor.as_deref() == Some(fp) {
            Some(PeerRole::Monitor)
        } else {
            None
        }
    }
}

/// 被控端配置。
#[derive(Clone, Debug)]
pub struct AgentConfig {
    pub keys: BoundKeys,
    /// 落盘根目录（收到的文件都放这里）
    pub inbox: PathBuf,
}

/// 一次连接的处理结果（测试与日志用）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionReport {
    pub role: Option<PeerRole>,
    pub written_bytes: u64,
    pub sha_match: Option<bool>,
    pub denied_ops: usize,
}

/// 处理一条连接（阻塞直到对端关闭）。
pub fn handle_connection(stream: TcpStream, cfg: &AgentConfig) -> std::io::Result<SessionReport> {
    let mut reader = stream.try_clone()?;
    let mut writer = stream;

    // ── 握手：出示公钥 → 挑战 → 签名验证（服务端据此判定角色）
    let hello: Hello = wire::read_frame(&mut reader)?;
    let public = match crate::infra::keys::public_from_b64(&hello.public_b64) {
        Some(p) => p,
        None => {
            wire::write_frame(&mut writer, &Welcome::UnknownKey)?;
            return Ok(SessionReport {
                role: None,
                written_bytes: 0,
                sha_match: None,
                denied_ops: 0,
            });
        }
    };
    let fp = crate::infra::keys::fingerprint_of(&public);
    let role = cfg.keys.role_of(&fp);

    // 无论认不认识，都发挑战（避免用"是否发挑战"探测哪些公钥被绑定）
    let nonce = new_nonce();
    wire::write_frame(&mut writer, &wire::Challenge { nonce: nonce.to_vec() })?;
    let auth: wire::Auth = wire::read_frame(&mut reader)?;

    let verified = role.is_some()
        && crate::infra::keys::authenticate(&hello.public_b64, &nonce, &auth.sig_b64, |f| {
            cfg.keys.role_of(f).is_some()
        })
        .is_some();

    let welcome = match (role, verified) {
        (Some(PeerRole::Control), true) => Welcome::Ok { control: true },
        (Some(PeerRole::Monitor), true) => Welcome::Ok { control: false },
        (Some(_), false) => Welcome::Rejected {
            reason: "签名校验失败".into(),
        },
        (None, _) => Welcome::UnknownKey,
    };
    wire::write_frame(&mut writer, &welcome)?;
    let Some(role) = role.filter(|_| verified) else {
        return Ok(SessionReport {
            role: None,
            written_bytes: 0,
            sha_match: None,
            denied_ops: 0,
        });
    };

    std::fs::create_dir_all(&cfg.inbox)?;
    let mut report = SessionReport {
        role: Some(role),
        written_bytes: 0,
        sha_match: None,
        denied_ops: 0,
    };

    // ── 会话内容
    let mut current: Option<(PathBuf, std::fs::File, u64)> = None;
    loop {
        let req: Request = match wire::read_frame(&mut reader) {
            Ok(r) => r,
            Err(_) => break, // 对端关闭
        };

        // **服务端强制**：监视角色只能读，写类操作一律拒
        let is_write = matches!(
            req,
            Request::PutStart { .. } | Request::PutChunk { .. } | Request::PutEnd { .. }
        );
        if is_write && role == PeerRole::Monitor {
            report.denied_ops += 1;
            wire::write_frame(
                &mut writer,
                &Response::Denied {
                    reason: "监视密钥不能传文件（服务端拒绝）".into(),
                },
            )?;
            continue;
        }
        // **服务端强制**：监视角色不注入任何键鼠（TightVNC 2.8.90 同款做法）
        if matches!(
            req,
            Request::Input { .. }
                | Request::InputFire { .. }
                | Request::SetClipboard { .. }
                | Request::SendCad
                | Request::Delete { .. }
                | Request::Rename { .. }
        ) && role == PeerRole::Monitor
        {
            report.denied_ops += 1;
            wire::write_frame(
                &mut writer,
                &Response::Denied {
                    reason: "监视密钥不能操作键鼠/剪贴板/组合键（服务端拒绝）".into(),
                },
            )?;
            continue;
        }

        match req {
            Request::Ping => wire::write_frame(&mut writer, &Response::Pong)?,
            Request::InputFire { ev } => {
                // 不写回应：客户端不等，服务端也不该制造无主帧
                match &ev {
                    wire::InputEvent::MouseMove { x, y } => {
                        tracing::info!(kind = "move", x, y, "inject pointer (fire)")
                    }
                    wire::InputEvent::MouseButton {
                        button,
                        down,
                        x,
                        y,
                    } => tracing::info!(
                        kind = "button",
                        button = *button as i32,
                        action = if *down { 1 } else { 0 },
                        x,
                        y,
                        "inject pointer (fire)"
                    ),
                    wire::InputEvent::Wheel { delta, x, y } => {
                        tracing::info!(kind = "wheel", delta, x, y, "inject pointer (fire)")
                    }
                    wire::InputEvent::Key { vk, down } => tracing::info!(
                        kind = "key",
                        vk,
                        action = if *down { 1 } else { 0 },
                        "inject key (fire)"
                    ),
                }
                if crate::infra::input::dry_run() {
                    // 干跑：只记录坐标，不动光标（回环测精度时用，避免反馈环）
                } else if let Err(e) = crate::infra::input::inject(&ev) {
                    tracing::warn!(error = %e, "注入失败(fire)");
                }
            }
            Request::Input { ev } => match {
                // 注入前先记一条：这是"输入链路真的通了"的唯一可核对证据
                match &ev {
                    wire::InputEvent::MouseMove { x, y } => {
                        tracing::info!(kind = "move", x, y, "inject pointer")
                    }
                    wire::InputEvent::MouseButton {
                        button,
                        down,
                        x,
                        y,
                    } => tracing::info!(
                        kind = "button",
                        button = *button as i32,
                        action = if *down { 1 } else { 0 },
                        x,
                        y,
                        "inject pointer"
                    ),
                    wire::InputEvent::Wheel { delta, x, y } => tracing::info!(
                        kind = "wheel",
                        delta,
                        x,
                        y,
                        "inject pointer"
                    ),
                    wire::InputEvent::Key { vk, down } => tracing::info!(
                        kind = "key",
                        vk,
                        action = if *down { 1 } else { 0 },
                        "inject key"
                    ),
                }
                crate::infra::input::inject(&ev)
            } {
                Ok(()) => wire::write_frame(&mut writer, &Response::Ok)?,
                Err(e) => wire::write_frame(
                    &mut writer,
                    &Response::Error {
                        reason: format!("注入失败: {e}"),
                    },
                )?,
            },
            Request::Delete { name } => {
                let clean = sanitize_name(&name);
                if clean.is_empty() {
                    wire::write_frame(
                        &mut writer,
                        &Response::Error {
                            reason: "文件名非法".into(),
                        },
                    )?;
                } else {
                    let path = cfg.inbox.join(&clean);
                    match std::fs::remove_file(&path) {
                        Ok(()) => wire::write_frame(&mut writer, &Response::Ok)?,
                        Err(e) => wire::write_frame(
                            &mut writer,
                            &Response::Error {
                                reason: format!("删除失败: {e}"),
                            },
                        )?,
                    }
                }
            }
            Request::Rename { from, to } => {
                let a = sanitize_name(&from);
                let b = sanitize_name(&to);
                if a.is_empty() || b.is_empty() {
                    wire::write_frame(
                        &mut writer,
                        &Response::Error {
                            reason: "文件名非法".into(),
                        },
                    )?;
                } else {
                    let src = cfg.inbox.join(&a);
                    let dst = cfg.inbox.join(&b);
                    if dst.exists() {
                        wire::write_frame(
                            &mut writer,
                            &Response::Error {
                                reason: format!("目标已存在：{b}"),
                            },
                        )?;
                    } else {
                        match std::fs::rename(&src, &dst) {
                            Ok(()) => wire::write_frame(&mut writer, &Response::Ok)?,
                            Err(e) => wire::write_frame(
                                &mut writer,
                                &Response::Error {
                                    reason: format!("重命名失败: {e}"),
                                },
                            )?,
                        }
                    }
                }
            }
            Request::SetClipboard { text } => match crate::infra::clipboard::set_text(&text) {
                Ok(()) => wire::write_frame(&mut writer, &Response::Ok)?,
                Err(e) => wire::write_frame(
                    &mut writer,
                    &Response::Error {
                        reason: format!("写剪贴板失败: {e}"),
                    },
                )?,
            },
            Request::GetClipboard => match crate::infra::clipboard::get_text() {
                Ok(text) => wire::write_frame(&mut writer, &Response::Clipboard { text })?,
                Err(e) => wire::write_frame(
                    &mut writer,
                    &Response::Error {
                        reason: format!("读剪贴板失败: {e}"),
                    },
                )?,
            },
            Request::SendCad => match crate::infra::input::send_cad() {
                Ok(()) => wire::write_frame(&mut writer, &Response::Ok)?,
                Err(e) => wire::write_frame(
                    &mut writer,
                    &Response::Error {
                        reason: format!("发送 Ctrl+Alt+Del 失败: {e}"),
                    },
                )?,
            },
            Request::Screenshot => {
                // 存到被控端自己的 inbox，回路径给客户端
                let name = format!("screenshot-{}.jpg", crate::infra::logfile::today());
                let path = cfg.inbox.join(&name);
                match crate::infra::screen::capture_selected(0).and_then(|c| {
                    crate::infra::screen::encode_jpeg(&c, 85)
                }) {
                    Ok(jpg) => {
                        let _ = std::fs::write(&path, &jpg);
                        wire::write_frame(
                            &mut writer,
                            &Response::Saved {
                                path: path.display().to_string(),
                            },
                        )?
                    }
                    Err(e) => wire::write_frame(
                        &mut writer,
                        &Response::Error {
                            reason: format!("截图失败: {e}"),
                        },
                    )?,
                }
            }
            Request::Frame { monitor } => {
                // 两种角色都能看（监视角色本来就是"只看+截图"）
                // 抓屏后立刻压成 JPEG（原始 BGRA 太大，见 screen.rs 注释）
                match crate::infra::screen::capture_selected(monitor).and_then(|c| {
                    crate::infra::screen::encode_jpeg(&c, 70).map(|jpg| (c.width, c.height, jpg))
                }) {
                    Ok((w, h, jpg)) => wire::write_frame_pixels(&mut writer, w, h, &jpg)?,
                    // 错误也走裸帧协议（宽=0），否则客户端会把 JSON 当像素读，出现乱码尺寸
                    Err(e) => wire::write_frame_pixels(
                        &mut writer,
                        0,
                        0,
                        format!("抓屏失败: {e}").as_bytes(),
                    )?,
                }
            }
            Request::List { dir } => {
                let base = safe_join(&cfg.inbox, &dir);
                let mut items = Vec::new();
                if let Ok(rd) = std::fs::read_dir(&base) {
                    for e in rd.flatten() {
                        let name = e.file_name().to_string_lossy().to_string();
                        let meta = match e.metadata() {
                            Ok(m) => m,
                            Err(_) => continue,
                        };
                        items.push((name, meta.is_dir(), meta.len()));
                    }
                }
                items.sort();
                wire::write_frame(&mut writer, &Response::Listing(items))?;
            }
            Request::PutStart { name, size } => {
                let name = sanitize_name(&name);
                if name.is_empty() {
                    wire::write_frame(
                        &mut writer,
                        &Response::Error {
                            reason: "文件名非法".into(),
                        },
                    )?;
                    continue;
                }
                let path = cfg.inbox.join(&name);
                // 续传：写到 `<name>.part`，已有多少就告诉客户端从哪继续
                let part = part_path(&path);
                let received = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
                let received = received.min(size); // 源文件变小了就从 0 重来
                let f = if received == 0 {
                    let _ = std::fs::remove_file(&part);
                    std::fs::File::create(&part)?
                } else {
                    std::fs::OpenOptions::new().append(true).open(&part)?
                };
                current = Some((path, f, received));
                report.written_bytes = received;
                wire::write_frame(&mut writer, &Response::Accepted { received })?;
            }
            Request::PutChunk { offset, data } => {
                match current.as_mut() {
                    Some((_, f, written)) => {
                        if offset != *written {
                            wire::write_frame(
                                &mut writer,
                                &Response::Error {
                                    reason: format!("偏移不连续：期望 {written}，收到 {offset}"),
                                },
                            )?;
                            continue;
                        }
                        f.write_all(&data)?;
                        *written += data.len() as u64;
                        report.written_bytes = *written;
                        wire::write_frame(&mut writer, &Response::Accepted { received: *written })?;
                    }
                    None => wire::write_frame(
                        &mut writer,
                        &Response::Error {
                            reason: "还没开始上传".into(),
                        },
                    )?,
                }
            }
            Request::PutEnd { sha256 } => {
                if let Some((path, f, written)) = current.take() {
                    f.sync_all()?;
                    drop(f);
                    // 校验对象是 `.part`：通过才改名成正式文件，失败就删掉残片
                    let part = crate::infra::agent::part_path(&path);
                    let actual = hash::sha256_file(&part).unwrap_or_default();
                    let ok = hash::digest_eq(&actual, &sha256);
                    report.sha_match = Some(ok);
                    report.written_bytes = written;
                    if ok {
                        let _ = std::fs::rename(&part, &path);
                    } else {
                        let _ = std::fs::remove_file(&part);
                    }
                    wire::write_frame(&mut writer, &Response::Verified { sha256_match: ok })?;
                } else {
                    wire::write_frame(
                        &mut writer,
                        &Response::Error {
                            reason: "没有进行中的上传".into(),
                        },
                    )?;
                }
            }
        }
    }
    Ok(report)
}

/// 生成 32 字节挑战（用哈希混合时间/进程/计数器，够用；真机可换 getrandom）。
fn new_nonce() -> [u8; 32] {
    use sha2::{Digest, Sha256};
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let mut h = Sha256::new();
    h.update(t.to_be_bytes());
    h.update(n.to_be_bytes());
    h.update(std::process::id().to_be_bytes());
    let d = h.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&d[..32]);
    out
}

/// 只允许纯文件名，挡掉目录穿越。
fn sanitize_name(name: &str) -> String {
    let base = name
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(name)
        .trim()
        .to_string();
    if base == "." || base == ".." || base.contains(':') {
        String::new()
    } else {
        base
    }
}

/// 相对路径拼到根目录下；任何 `..` 都退回根。
fn safe_join(root: &Path, rel: &str) -> PathBuf {
    let mut out = root.to_path_buf();
    for part in rel.split(['\\', '/']) {
        let p = part.trim();
        if p.is_empty() || p == "." || p == ".." {
            continue;
        }
        out.push(p);
    }
    out
}

/// 启动一个监听（回环，端口由系统分配），返回端口与 JoinHandle。
///
/// 只服务一次连接，供测试与"最小可用被控端"使用。
pub fn serve_once(
    cfg: AgentConfig,
) -> std::io::Result<(u16, std::thread::JoinHandle<Option<SessionReport>>)> {
    serve_on(0, cfg)
}

/// 长期监听：循环接受连接（被控端真实形态——一台机器会被反复连接）。
pub fn serve_loop(
    port: u16,
    cfg: AgentConfig,
    max_connections: Option<usize>,
) -> std::io::Result<(u16, std::thread::JoinHandle<Vec<SessionReport>>)> {
    // 启动即校验：配置非法就别开监听（宁可起不来，也不要带着错配置跑）
    cfg.keys.validate().map_err(|e| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, e)
    })?;
    let listener = TcpListener::bind(("127.0.0.1", port))?;
    let addr = listener.local_addr()?;
    let cfg = Arc::new(cfg);
    let handle = std::thread::spawn(move || {
        // **每条连接一个线程**：会话同时会有"取帧"和"输入"两条连接，
        // 串行 handle_connection 会让第二条永远等不到处理（实测症状：
        // 输入连接建立不起来，钩子转发静默失效）。
        let reports = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let limit = max_connections.unwrap_or(usize::MAX);
        let mut spawned = Vec::new();
        for _ in 0..limit {
            let Ok((stream, _peer)) = listener.accept() else {
                break;
            };
            let cfg = cfg.clone();
            let reports = reports.clone();
            spawned.push(std::thread::spawn(move || {
                if let Ok(r) = handle_connection(stream, &cfg) {
                    if let Ok(mut g) = reports.lock() {
                        g.push(r);
                    }
                }
            }));
        }
        for t in spawned {
            let _ = t.join();
        }
        std::sync::Arc::try_unwrap(reports)
            .map(|m| m.into_inner().unwrap_or_default())
            .unwrap_or_default()
    });
    Ok((addr.port(), handle))
}
/// 指定端口监听（0 = 由系统分配）。
pub fn serve_on(
    port: u16,
    cfg: AgentConfig,
) -> std::io::Result<(u16, std::thread::JoinHandle<Option<SessionReport>>)> {
    cfg.keys.validate().map_err(|e| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, e)
    })?;
    let listener = TcpListener::bind(("127.0.0.1", port))?;
    let port = listener.local_addr()?.port();
    let cfg = Arc::new(cfg);
    let handle = std::thread::spawn(move || {
        let (stream, _peer) = listener.accept().ok()?;
        handle_connection(stream, &cfg).ok()
    });
    Ok((port, handle))
}

/// 测试/工具：把一组响应收集成 map 便于断言。
pub fn collect_responses(responses: &[Response]) -> BTreeMap<String, usize> {
    let mut m = BTreeMap::new();
    for r in responses {
        let key = match r {
            Response::Ok => "ok",
            Response::Denied { .. } => "denied",
            Response::Error { .. } => "error",
            Response::Accepted { .. } => "accepted",
            Response::Verified { .. } => "verified",
            Response::Listing(_) => "listing",
            Response::Pong => "pong",
            Response::Clipboard { .. } => "clipboard",
            Response::Saved { .. } => "saved",

        };
        *m.entry(key.to_string()).or_insert(0) += 1;
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::net::TcpStream;

    fn ctrl_key() -> crate::infra::keys::KeyPair {
        // 固定种子，测试可复现
        let mut seed = [0u8; crate::infra::keys::SEED_LEN];
        seed[0] = 7;
        crate::infra::keys::KeyPair::from_seed(&seed)
    }

    fn mon_key() -> crate::infra::keys::KeyPair {
        let mut seed = [0u8; crate::infra::keys::SEED_LEN];
        seed[0] = 9;
        crate::infra::keys::KeyPair::from_seed(&seed)
    }

    /// 简易客户端：完成签名握手，返回 (welcome, reader, writer)。
    fn handshake(
        port: u16,
        key: &crate::infra::keys::KeyPair,
    ) -> (Welcome, TcpStream, TcpStream) {
        let mut s = TcpStream::connect(("127.0.0.1", port)).expect("连上");
        let mut reader = s.try_clone().unwrap();
        wire::write_frame(
            &mut s,
            &Hello {
                public_b64: key.public_b64(),
                actor_host: "OPS-PC".into(),
            },
        )
        .unwrap();
        let chal: wire::Challenge = wire::read_frame(&mut reader).unwrap();
        let sig = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            key.sign(&chal.nonce),
        );
        wire::write_frame(&mut s, &wire::Auth { sig_b64: sig }).unwrap();
        let welcome: Welcome = wire::read_frame(&mut reader).unwrap();
        (welcome, s, reader)
    }
    fn cfg(name: &str) -> AgentConfig {
        let inbox = std::env::temp_dir().join(format!("opsdesk-agent-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&inbox);
        AgentConfig {
            keys: BoundKeys {
                control: Some(ctrl_key().fingerprint()),
                monitor: Some(mon_key().fingerprint()),
            },
            inbox,
        }
    }

    /// 走一遍真实 TCP：签名握手 + 上传一个文件 + 校验
    fn client_upload(
        port: u16,
        key: &crate::infra::keys::KeyPair,
        payload: &[u8],
    ) -> (Welcome, Vec<Response>) {
        let mut s = TcpStream::connect(("127.0.0.1", port)).expect("连上");
        let mut reader = s.try_clone().unwrap();

        wire::write_frame(
            &mut s,
            &Hello {
                public_b64: key.public_b64(),
                actor_host: "OPS-PC".into(),
            },
        )
        .unwrap();
        let chal: wire::Challenge = wire::read_frame(&mut reader).unwrap();
        let sig = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            key.sign(&chal.nonce),
        );
        wire::write_frame(&mut s, &wire::Auth { sig_b64: sig }).unwrap();
        let welcome: Welcome = wire::read_frame(&mut reader).unwrap();
        if welcome != (Welcome::Ok { control: true }) && welcome != (Welcome::Ok { control: false }) {
            return (welcome, Vec::new());
        }

        let sha = crate::infra::hash::sha256_bytes(payload);
        let mut resps = Vec::new();
        wire::write_frame(
            &mut s,
            &Request::PutStart {
                name: "payload.bin".into(),
                size: payload.len() as u64,
            },
        )
        .unwrap();
        resps.push(wire::read_frame::<_, Response>(&mut reader).unwrap());

        for (i, chunk) in payload.chunks(64 * 1024).enumerate() {
            wire::write_frame(
                &mut s,
                &Request::PutChunk {
                    offset: (i * 64 * 1024) as u64,
                    data: chunk.to_vec(),
                },
            )
            .unwrap();
            resps.push(wire::read_frame::<_, Response>(&mut reader).unwrap());
        }

        wire::write_frame(&mut s, &Request::PutEnd { sha256: sha }).unwrap();
        resps.push(wire::read_frame::<_, Response>(&mut reader).unwrap());
        // 必须显式关掉两端：reader 是同一 socket 的克隆，只 drop(s) 服务端读不到 EOF
        let _ = s.shutdown(std::net::Shutdown::Both);
        drop(reader);
        drop(s);
        (welcome, resps)
    }

    #[test]
    fn same_key_for_both_roles_is_rejected() {
        let keys = BoundKeys {
            control: Some("SHA256:same".into()),
            monitor: Some("SHA256:same".into()),
        };
        let err = keys.validate().expect_err("同一把钥匙必须被拒");
        assert!(err.contains("不能相同"), "{err}");
        assert!(err.contains("只读身份意外获得控制权限"), "原因要说清楚：{err}");
    }

    #[test]
    fn empty_padding_is_treated_as_unbound() {
        let keys = BoundKeys {
            control: Some("  ".into()),
            monitor: Some("  ".into()),
        };
        assert!(keys.validate().expect_err("都没绑").contains("至少要绑一把"));
    }

    #[test]
    fn distinct_keys_pass_validation() {
        let keys = BoundKeys {
            control: Some("SHA256:a".into()),
            monitor: Some("SHA256:b".into()),
        };
        assert!(keys.validate().is_ok());
        // 只绑一把也允许
        let only_control = BoundKeys {
            control: Some("SHA256:a".into()),
            monitor: None,
        };
        assert!(only_control.validate().is_ok());
    }

    #[test]
    fn serve_loop_refuses_invalid_config() {
        let cfg = AgentConfig {
            keys: BoundKeys {
                control: Some("SHA256:dup".into()),
                monitor: Some("SHA256:dup".into()),
            },
            inbox: std::env::temp_dir(),
        };
        let err = super::serve_loop(0, cfg, Some(1)).expect_err("应拒绝启动");
        assert!(err.to_string().contains("不能相同"), "{err}");
    }

    #[test]
    fn control_key_can_upload_and_sha_matches() {
        let cfg = cfg("ctrl");
        let inbox = cfg.inbox.clone();
        let (port, handle) = serve_once(cfg).expect("起监听");

        let payload = vec![7u8; 200 * 1024];
        let (welcome, resps) = client_upload(port, &ctrl_key(), &payload);
        assert_eq!(welcome, Welcome::Ok { control: true });

        let report = handle.join().unwrap().expect("有会话报告");
        assert_eq!(report.role, Some(PeerRole::Control));
        assert_eq!(report.written_bytes, 200 * 1024);
        assert_eq!(report.sha_match, Some(true));

        // 文件真的落到 inbox 里
        let got = std::fs::read(inbox.join("payload.bin")).expect("文件应存在");
        assert_eq!(got.len(), 200 * 1024);
        assert!(matches!(resps.last(), Some(Response::Verified { sha256_match: true })));
        let _ = std::fs::remove_dir_all(&inbox);
    }

    #[test]
    fn monitor_key_is_denied_file_transfer_by_server() {
        let cfg = cfg("mon");
        let inbox = cfg.inbox.clone();
        let (port, handle) = serve_once(cfg).expect("起监听");

        let payload = vec![1u8; 1024];
        let (welcome, resps) = client_upload(port, &mon_key(), &payload);
        assert_eq!(welcome, Welcome::Ok { control: false }, "监视公钥要认出来但不给控制");

        let denied = resps
            .iter()
            .filter(|r| matches!(r, Response::Denied { .. }))
            .count();
        assert!(denied >= 3, "PutStart/PutChunk/PutEnd 都应被拒，实际 {denied}");

        let report = handle.join().unwrap().expect("有会话报告");
        assert_eq!(report.role, Some(PeerRole::Monitor));
        assert_eq!(report.written_bytes, 0, "监视角色一个字都不该写");
        assert!(!inbox.join("payload.bin").exists(), "不该产生文件");
        let _ = std::fs::remove_dir_all(&inbox);
    }

    #[test]
    fn unknown_key_is_rejected_at_handshake() {
        let cfg = cfg("unknown");
        let (port, handle) = serve_once(cfg).expect("起监听");

        let stranger = crate::infra::keys::KeyPair::generate();
        let (welcome, s, reader) = handshake(port, &stranger);
        assert_eq!(welcome, Welcome::UnknownKey);

        let _ = s.shutdown(std::net::Shutdown::Both);
        drop(reader);
        drop(s);
        let report = handle.join().unwrap().expect("有报告");
        assert_eq!(report.role, None);
    }

    #[test]
    fn path_traversal_in_filename_is_neutralised() {
        let cfg = cfg("trav");
        let inbox = cfg.inbox.clone();
        let (port, handle) = serve_once(cfg).expect("起监听");

        let (welcome, mut s, mut reader) = handshake(port, &ctrl_key());
        assert!(matches!(welcome, Welcome::Ok { control: true }));

        wire::write_frame(
            &mut s,
            &Request::PutStart {
                name: "../../evil.exe".into(),
                size: 1,
            },
        )
        .unwrap();
        let _: Response = wire::read_frame(&mut reader).unwrap();
        wire::write_frame(
            &mut s,
            &Request::PutChunk {
                offset: 0,
                data: vec![0u8],
            },
        )
        .unwrap();
        let _: Response = wire::read_frame(&mut reader).unwrap();
        let sha = crate::infra::hash::sha256_bytes(&[0u8]);
        wire::write_frame(&mut s, &Request::PutEnd { sha256: sha }).unwrap();
        let _: Response = wire::read_frame(&mut reader).unwrap();
        let _ = s.shutdown(std::net::Shutdown::Both);
        drop(reader);
        drop(s);
        let _ = handle.join();

        // 只允许落在 inbox 内，且是扁平文件名
        assert!(inbox.join("evil.exe").exists(), "应被削成扁平文件名");
        let _ = std::fs::remove_dir_all(&inbox);
    }

    #[test]
    fn ping_and_unknown_offset_are_handled() {
        let cfg = cfg("ping");
        let inbox = cfg.inbox.clone();
        let (port, handle) = serve_once(cfg).expect("起监听");
        let (welcome, mut s, mut reader) = handshake(port, &ctrl_key());
        assert!(matches!(welcome, Welcome::Ok { control: true }));

        wire::write_frame(&mut s, &Request::Ping).unwrap();
        let pong: Response = wire::read_frame(&mut reader).unwrap();
        assert_eq!(pong, Response::Pong);

        // 没 PutStart 就发块 → Error
        wire::write_frame(
            &mut s,
            &Request::PutChunk {
                offset: 0,
                data: vec![1],
            },
        )
        .unwrap();
        let r: Response = wire::read_frame(&mut reader).unwrap();
        assert!(matches!(r, Response::Error { .. }));
        let _ = s.shutdown(std::net::Shutdown::Both);
        drop(reader);
        drop(s);
        let _ = handle.join();
        let _ = std::fs::remove_dir_all(&inbox);
    }

    #[test]
    fn sanitize_name_strips_paths() {
        assert_eq!(sanitize_name("../../a.exe"), "a.exe");
        assert_eq!(sanitize_name("dir//b.txt"), "b.txt");
        assert_eq!(sanitize_name(".."), "");
        assert_eq!(sanitize_name("C:evil"), "");

        let root = Path::new("C:/inbox");
        assert_eq!(safe_join(root, "../x"), Path::new("C:/inbox/x"));
        assert_eq!(safe_join(root, "a/b"), Path::new("C:/inbox/a/b"));
    }

    #[test]
    fn collect_responses_counts_kinds() {
        let m = collect_responses(&[
            Response::Ok,
            Response::Denied { reason: "x".into() },
            Response::Pong,
        ]);
        assert_eq!(m.get("ok"), Some(&1));
        assert_eq!(m.get("denied"), Some(&1));
        assert_eq!(m.get("pong"), Some(&1));
    }

    #[test]
    fn unused_read_import_is_kept_for_clarity() {
        // 保证 Read 的导入被使用（测试里读 exact 由 wire 完成）
        let mut buf = Vec::new();
        let mut c = std::io::Cursor::new(b"ab".to_vec());
        let n = c.read_to_end(&mut buf).unwrap();
        assert_eq!(n, 2);
    }
}

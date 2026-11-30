//! opsDesk 被控端的可复用部分。
//!
//! `main.rs` 只负责命令行与 accept 循环；真正的"一条连接怎么服务"放在这里，
//! 这样集成测试能拿 `FakeHost` 跑同一段代码，不必在 CI 里真抓屏。

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use aerlyn_wire::session::Role;
use aerlyn_wire::{ServerConfig, Side, Verifier};
use opsdesk_host_core::{HostBackend, Win32Host};
use opsdesk_identity::{fingerprint_of, fingerprint_of_bytes, PUBLIC_LEN};
use opsdesk_net::plane_conn::PlaneConnection;
use opsdesk_net::PlaneIo;
use opsdesk_service::runtime::{serve_loop, HostRuntime};

/// 默认监听端口：与 `newdocs/usage.md`、安装页、「主机」CSV 的 21118 一致。
pub const DEFAULT_PORT: u16 = 21118;
/// 协议版本由 aerlyn-wire 1.1.0 固定（单版本号，无协商）。
pub const PROTO_VERSION: u16 = 400;

/// 控制/监视指纹绑定表。
///
/// 为什么要两张表而不是一张带角色的表：`K3` 要求"两把公钥必须不同"，
/// 分成两组之后，同一个指纹同时出现在两边时 `role_of` 会先命中 control，
/// 所以加载配置时还要单独查重（见 [`Roles::overlaps`]）。
#[derive(Debug, Clone, Default)]
pub struct Roles {
    pub control: Vec<String>,
    pub monitor: Vec<String>,
}

impl Roles {
    /// 查这把公钥绑的是什么角色。
    pub fn role_of(&self, public_key: &[u8]) -> Option<Role> {
        if public_key.len() != PUBLIC_LEN {
            return None;
        }
        let mut pk = [0u8; PUBLIC_LEN];
        pk.copy_from_slice(public_key);
        let fp = fingerprint_of(&pk);
        if self.control.iter().any(|k| same_fp(k, &fp)) {
            return Some(Role::Control);
        }
        if self.monitor.iter().any(|k| same_fp(k, &fp)) {
            return Some(Role::Monitor);
        }
        None
    }

    /// 同一个指纹被同时绑成控制与监视时返回它（部署错误，必须拒绝启动）。
    pub fn overlaps(&self) -> Option<String> {
        for c in &self.control {
            if self.monitor.iter().any(|m| same_fp(c, m)) {
                return Some(c.trim().to_owned());
            }
        }
        None
    }

    pub fn is_empty(&self) -> bool {
        self.control.is_empty() && self.monitor.is_empty()
    }

    /// 把 `authorized_keys` 里的指纹并进来（去重；命令行给的优先保留）。
    ///
    /// 合并而不是替换：`--control` 是装机时写进服务命令行的那一份，
    /// 而 `authorized_keys` 是运维之后手工加人的地方，两者都得算数。
    pub fn absorb(&mut self, control: Vec<String>, monitor: Vec<String>) {
        for fp in control {
            if !self.control.iter().any(|k| same_fp(k, &fp)) {
                self.control.push(fp);
            }
        }
        for fp in monitor {
            if !self.monitor.iter().any(|k| same_fp(k, &fp)) {
                self.monitor.push(fp);
            }
        }
    }
}

/// 被控端上的两个用户。名字直接当授权文件名：`<exe>/keys/<name>_authorized_keys`。
///
/// 为什么是"用户"而不是"角色"：一把钥匙属于某个人，人只能拥有一种身份（K1），
/// 这与 OpenSSH 的 `~/.ssh/authorized_keys` 是同一个模型——钥匙放在哪个用户的
/// 文件里，它就拥有那个用户的权限。
pub const USERS: [&str; 2] = ["control", "monitor"];

/// 读 `<keys_dir>/<user>_authorized_keys`，返回其中的公钥指纹。
///
/// 文件不存在就是空授权（不是错误）：新装的机器先没有任何人，运维再把
/// 控制端生成的 `<name>.pub` 一行行粘进去。
///
/// `keys_dir` 由调用方给（正常是 exe 同级的 `keys\`），测试才能指到临时目录——
/// 之前写死 exe 目录，测试要么污染构建产物、要么没法断言。
pub fn read_authorized(keys_dir: &std::path::Path, user: &str) -> Vec<String> {
    let path = keys_dir.join(format!("{user}_authorized_keys"));
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    opsdesk_identity::openssh::parse_authorized_keys(&text)
        .into_iter()
        .map(|e| fingerprint_of(&e.key))
        .collect()
}

/// 把若干 `.pub` 合并进一个授权文件：**按指纹换行**。
///
/// 规则（与安装脚本的口径一致）：
/// * 文件里指纹属于待写入那几把的行 → 删掉（旧默认公钥、上一次安装留下的同一把）；
/// * 其余行原样保留（第三方公钥、`#` 注释、空行、行序都不动）；
/// * 最后追加当前这几把的公钥行。
///
/// 返回 `(删掉几行, 写进去几行)`。
pub fn merge_authorized(
    file: &std::path::Path,
    add: &[std::path::PathBuf],
    drop_comments: &[String],
) -> std::io::Result<(usize, usize)> {
    use opsdesk_identity::openssh;

    let mut keep_keys: Vec<[u8; 32]> = Vec::new();
    let mut lines: Vec<String> = Vec::new();
    for path in add {
        let text = std::fs::read_to_string(path)?;
        let first = text
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("{} 是空的，不是公钥文件", path.display()),
                )
            })?;
        // 读不出公钥就报错，不能 warn 一下就继续：调用方（安装脚本）会把
        // 旧行删掉、新行写不进去，最后一次“安装完成”留下一台谁也连不上的机器。
        let Some(entry) = openssh::parse_line(first) else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("{} 不是合法的 ssh-ed25519 公钥行", path.display()),
            ));
        };
        keep_keys.push(entry.key);
        lines.push(first.to_string());
    }

    let existing = std::fs::read_to_string(file).unwrap_or_default();
    let mut kept: Vec<String> = Vec::new();
    let mut removed = 0usize;
    for raw in existing.lines() {
        let parsed = openssh::parse_line(raw);
        let duplicate = match &parsed {
            Some(e) if keep_keys.iter().any(|k| *k == e.key) => true,
            // 旧默认公钥、上一台机的身份公钥：指纹对不上（密钥已经重建），
            // 但注释名字是我们自己写的，按注释认出来一起换掉。
            Some(e) => drop_comments
                .iter()
                .any(|c| e.comment.trim().eq_ignore_ascii_case(c.trim())),
            None => false,
        };
        if duplicate {
            removed += 1;
        } else {
            kept.push(raw.to_string());
        }
    }

    let added = lines.len();
    kept.extend(lines);
    let mut out = kept.join("\n");
    out.push('\n');
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(file, out)?;
    Ok((removed, added))
}

/// 指纹比较：容忍大小写差异与首尾空白（安装页是手抄的）。
fn same_fp(a: &str, b: &str) -> bool {
    a.trim().eq_ignore_ascii_case(b.trim())
}

/// 握手签名校验器。
///
/// `transcript` 的尾部 32 字节就是客户端公钥（见 `aerlyn_wire::transcript`），
/// 这里只验"签名对不对"；"这把钥匙是谁"由 [`Roles`] 裁决，两件事分开做，
/// 所以监视角色也能通过验签，只是在分派时拿不到写权限。
pub struct KeyVerifier {
    control: Vec<String>,
    monitor: Vec<String>,
}

impl KeyVerifier {
    pub fn new(roles: &Roles) -> Self {
        Self {
            control: roles.control.clone(),
            monitor: roles.monitor.clone(),
        }
    }
}

impl Verifier for KeyVerifier {
    fn verify(&self, transcript: &[u8], signature: &[u8]) -> bool {
        if transcript.len() < PUBLIC_LEN || signature.len() != 64 {
            return false;
        }
        let mut pk = [0u8; PUBLIC_LEN];
        pk.copy_from_slice(&transcript[transcript.len() - PUBLIC_LEN..]);
        let roles = Roles {
            control: self.control.clone(),
            monitor: self.monitor.clone(),
        };
        if roles.role_of(&pk).is_none() {
            log::warn!("rejecting unbound key {}", fingerprint_of(&pk));
            return false;
        }
        opsdesk_identity::verify(&pk, transcript, signature)
    }
}

/// 起一个监听 `bind` 的自签 QUIC 端点，连同客户端 TOFU 要核对的指纹一起返回。
pub struct BoundServer {
    pub endpoint: quinn::Endpoint,
    /// 证书指纹（`SHA256:base64`）：安装页上那行"主机指纹"。
    pub host_fp: String,
    /// 派生好的握手配置（`host_fp` 字段是证书的 sha256，不是上面那行字符串）。
    pub config: ServerConfig,
}

pub fn bind(bind: SocketAddr) -> anyhow::Result<BoundServer> {
    let (endpoint, cert_der) =
        opsdesk_net::server_endpoint_self_signed_on(bind).map_err(anyhow::Error::msg)?;
    let host_fp = fingerprint_of_bytes(&cert_der);
    let config = server_config(&cert_der);
    Ok(BoundServer {
        endpoint,
        host_fp,
        config,
    })
}

/// 用（或第一次生成并落盘）`state` 目录里的自签证书启动服务端。
///
/// 证书必须跨重启稳定：客户端 TOFU 记的是这份证书的指纹，每次启动换证书
/// 等于每次都换一台机器，用户会看到"主机指纹已变化"而连不上。
pub fn bind_with_state(bind: SocketAddr, state: &std::path::Path) -> anyhow::Result<BoundServer> {
    let cert_path = state.join("host.crt.pem");
    let key_path = state.join("host.key.pem");

    let (cert_pem, key_pem) = match (std::fs::read_to_string(&cert_path), std::fs::read_to_string(&key_path)) {
        (Ok(c), Ok(k)) if !c.trim().is_empty() && !k.trim().is_empty() => (c, k),
        _ => {
            let (c, k, _der) = opsdesk_net::self_signed_pem().map_err(anyhow::Error::msg)?;
            std::fs::create_dir_all(state)?;
            std::fs::write(&cert_path, &c)?;
            std::fs::write(&key_path, &k)?;
            log::info!("已生成主机证书：{}", cert_path.display());
            (c, k)
        }
    };

    let endpoint =
        opsdesk_net::server_endpoint_from_pem_str_on(bind, cert_pem.as_bytes(), key_pem.as_bytes())
            .map_err(anyhow::Error::msg)?;
    let cert_der = opsdesk_net::cert_der_from_pem(&cert_pem).map_err(anyhow::Error::msg)?;
    let host_fp = fingerprint_of_bytes(&cert_der);
    let config = server_config(&cert_der);
    Ok(BoundServer {
        endpoint,
        host_fp,
        config,
    })
}

/// 由证书派生的服务端握手配置。
///
/// `host_fp` 必须是证书的 sha256（32 字节）：客户端 TOFU 记住的是这份证书，
/// 两者对不上就是"换了台机器"，要拦在连接阶段。
pub fn server_config(cert_der: &[u8]) -> ServerConfig {
    ServerConfig {
        version: PROTO_VERSION,
        host_fp: sha256(cert_der),
        nonce: random_32().to_vec(),
        caps: opsdesk_net::CAPS,
        session_id: now_ms(),
        token: random_32().to_vec(),
        resume_ticket: None,
    }
}

/// 一条连接的一生：开八条平面流 → 握手 → 按公钥定角色 → 常驻分派。
///
/// 返回 `Some(路径)` 表示这次会话是被升级包打断的：调用方该去拉起那个脚本，
/// 然后让本进程退出——脚本会替换掉正在跑的 exe。
pub fn serve_conn(
    conn: quinn::Connection,
    handle: tokio::runtime::Handle,
    cfg: &ServerConfig,
    roles: &Roles,
    inbox: &Path,
) -> anyhow::Result<Option<PathBuf>> {
    let backend = Win32Host::new(inbox);
    // 权威审计写在被控端自己的 `<exe>\audit\` 下：会话是它接受的、权限是它裁决的，
    // 所以它记的是事实（`docs/known-issues.md` 第 3 条）。打不开就不记，不拦会话。
    let audit = shared_audit();
    serve_conn_inner(conn, handle, cfg, roles, backend, inbox, audit)
}

/// 被控端审计目录：`<exe>\audit`。与日志（`<exe>\logs`）、状态（`<exe>\state`）并列。
pub fn audit_dir() -> PathBuf {
    opsdesk_host_core::paths::exe_dir().join("audit")
}

/// 进程内共享的审计写入器。
///
/// 每个会话各自 `Audit::open` 会让多个句柄同时滚动同一个文件：一个把文件改名后，
/// 另一个的句柄还在写被改名的 `.1`，下一次滚动再把对方的历史删掉。整个进程一个写者，
/// 滚动就只发生在一个地方。
fn shared_audit() -> Option<Arc<Mutex<opsdesk_service::audit::Audit>>> {
    static AUDIT: OnceLock<Option<Arc<Mutex<opsdesk_service::audit::Audit>>>> = OnceLock::new();
    AUDIT
        .get_or_init(|| match opsdesk_service::audit::Audit::open(audit_dir()) {
            Ok(a) => Some(Arc::new(Mutex::new(a))),
            Err(e) => {
                log::warn!("审计目录打不开，本进程不记审计：{e}");
                None
            }
        })
        .clone()
}

/// 未认证阶段的截止时间：建面 + 应用层握手。
///
/// 默认 8 s（评审判据是“未认证连接 10 s 内被关”，留 2 s 余量）；
/// `OPSDESK_HANDSHAKE_DEADLINE_MS` 可覆盖——测试用它把预算缩到几百毫秒。
pub fn handshake_budget() -> std::time::Duration {
    std::env::var("OPSDESK_HANDSHAKE_DEADLINE_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .map(std::time::Duration::from_millis)
        .unwrap_or_else(|| std::time::Duration::from_secs(8))
}

/// 同上，但后端由调用方给（测试用 `FakeHost`）。
pub fn serve_conn_with<B: HostBackend>(
    conn: quinn::Connection,
    handle: tokio::runtime::Handle,
    cfg: &ServerConfig,
    roles: &Roles,
    backend: B,
    root: &Path,
) -> anyhow::Result<Option<PathBuf>> {
    // 测试走这条：不写审计（测试不得有副作用）。
    serve_conn_inner(conn, handle, cfg, roles, backend, root, None)
}

fn serve_conn_inner<B: HostBackend>(
    conn: quinn::Connection,
    handle: tokio::runtime::Handle,
    cfg: &ServerConfig,
    roles: &Roles,
    backend: B,
    root: &Path,
    audit: Option<Arc<Mutex<opsdesk_service::audit::Audit>>>,
) -> anyhow::Result<Option<PathBuf>> {
    let peer = conn.remote_address().to_string();
    log::info!("接入 {peer}");
    // 认证之前的两个阶段都没有读超时：建面（等 8 条流）与应用层握手（等 Hello/Auth）。
    // 守卫到点就关掉 QUIC 连接，让阻塞中的 `recv` 以错误返回——否则一个只完成 TLS、
    // 不开流也不发 Hello 的对端就能把这个 blocking 线程钉死。
    let budget = handshake_budget();
    let guard = opsdesk_net::DeadlineGuard::start(budget, {
        let conn = conn.clone();
        move || {
            log::warn!("未认证阶段超过 {:?}，关闭连接", budget);
            conn.close(0u32.into(), b"handshake timeout");
        }
    });
    let mut plane = PlaneConnection::accept(conn, handle)?;
    let verifier = KeyVerifier::new(roles);
    let session = aerlyn_wire::server_handshake(&mut plane, cfg, &verifier)
        .map_err(|e| anyhow::anyhow!("handshake: {e:?}"))?;
    // 握手过了：后面是长会话，不再受这个预算约束。
    guard.disarm();
    let role = roles.role_of(&session.public_key).ok_or_else(|| {
        anyhow::anyhow!(
            "public key {} is not bound to any role",
            fingerprint_of_bytes(&session.public_key)
        )
    })?;
    log::info!(
        "session {} role {}",
        session.session_id,
        if role.can_write() { "control" } else { "monitor" }
    );

    let mut io = PlaneIo::new(plane, Side::Host, role);
    io.machine_mut()
        .set_channel_token_at(session.token.clone(), session.token_issued_ms);

    let key_fp = fingerprint_of_bytes(&session.public_key);
    let mut runtime = HostRuntime::new(io, backend, PathBuf::from(root))
        .with_role(role)
        .with_peer(peer, key_fp);
    if let Some(audit) = audit {
        runtime = runtime.with_audit(audit);
    }
    runtime.note(
        "session.open",
        format!("session {}", session.session_id),
        "ok",
        if role.can_write() {
            "控制"
        } else {
            "监视（只读）"
        },
    );
    // 显示器列表只能由 host 主动推（客户端没有"请求刷新"这条消息）。
    // 失败不致命：客户端后续可以用 `DisplayChanged` 拿到更新的列表，这里只是省一次往返。
    if let Err(code) = runtime.push_display_list() {
        log::warn!("push DisplayList failed: {code:?}");
    }
    let outcome = serve_loop(&mut runtime);
    match &outcome {
        Ok(()) => runtime.note("session.close", "", "ok", "对端断开或正常结束"),
        Err(code) => runtime.note("session.close", "", "failed", &format!("{code:?}")),
    }
    outcome.map_err(|e| anyhow::anyhow!("{e:?}"))?;
    Ok(runtime.take_upgrade())
}

pub fn sha256(bytes: &[u8]) -> Vec<u8> {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes).to_vec()
}

/// 32 字节伪随机：握手 nonce 与会话 token 用。
///
/// 只要"每次连接不同"就够——它们不是密钥，真正的身份凭据是 ed25519 签名。
pub fn random_32() -> [u8; 32] {
    let t = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO);
    let mut h = sha256(&t.as_nanos().to_be_bytes());
    h.extend_from_slice(&sha256(&std::process::id().to_be_bytes()));
    let digest = sha256(&h);
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest[..32]);
    out
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

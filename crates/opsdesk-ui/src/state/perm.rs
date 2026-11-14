//! 权限模型（简化版）：**两个角色**，不是能力矩阵。
//!
//! 依据（用户决策 2026-11-15，取代原先的 grant caps 位图）：
//! - 只有两种身份：**控制钥匙**（全功能）、**监视钥匙**（只能看 + 截图）；
//! - 不再按"目标 × 能力"逐项授权——200 台现场那套矩阵配错一次就是事故；
//! - 参照 TightVNC 2.8.90：服务端只按"握手用的是哪把钥匙"定服务级别
//!   （`rfb-sconn/RfbInitializer.cpp:194-211`），只读会话**不可就地升级**
//!   （`RfbClient.cpp:148` 的 `value || m_viewOnlyAuth`）。
//!
//! 保留的复杂度只有一处：**TOFU known_hosts**。它属于"目标身份"而不是"权限"，
//! 用来防冒名顶替与中间人，与角色简化无关。

use std::collections::BTreeMap;

/// 一把钥匙的角色。只有两种，够用且不会配错。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// 控制：看 + 键鼠 + 剪贴板 + 上传下载 + 电源 + 截图
    Control,
    /// 监视：只能看 + 截图
    Monitor,
}

impl Role {
    /// 角色对应的权限（写死，不做可配置）。
    pub fn allows(self, msg: MsgKind) -> bool {
        match self {
            Role::Control => true,
            // 监视钥匙：只放行"看"和"截图"，其余一律不放
            Role::Monitor => matches!(msg, MsgKind::Frame | MsgKind::Screenshot),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Role::Control => "控制",
            Role::Monitor => "监视",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Role::Control => "可查看、键鼠控制、剪贴板、文件上传下载、电源操作、截图",
            Role::Monitor => "只能查看屏幕与截图，不能操作、不能传文件、不能读剪贴板",
        }
    }
}

/// 一条消息的种类（逐消息校验的对象）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MsgKind {
    Frame,
    Input,
    /// 读被控端剪贴板
    ClipboardRead,
    /// 往被控端写剪贴板
    ClipboardWrite,
    FileUp,
    FileDown,
    /// Ctrl+Alt+Del / 电源
    Power,
    Screenshot,
    /// 文件分发（S2 推送）
    Push,
}

impl MsgKind {
    pub fn name(self) -> &'static str {
        match self {
            MsgKind::Frame => "屏幕帧",
            MsgKind::Input => "键鼠输入",
            MsgKind::ClipboardRead => "读剪贴板",
            MsgKind::ClipboardWrite => "写剪贴板",
            MsgKind::FileUp => "上传",
            MsgKind::FileDown => "下载",
            MsgKind::Power => "电源/会话",
            MsgKind::Screenshot => "截图",
            MsgKind::Push => "文件分发",
        }
    }

    /// 全部消息类型（界面与自查用）。
    pub fn all() -> [MsgKind; 9] {
        [
            MsgKind::Frame,
            MsgKind::Screenshot,
            MsgKind::Input,
            MsgKind::ClipboardRead,
            MsgKind::ClipboardWrite,
            MsgKind::FileUp,
            MsgKind::FileDown,
            MsgKind::Power,
            MsgKind::Push,
        ]
    }
}

/// 拒绝原因。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Deny {
    /// 没装这把钥匙
    UnknownKey,
    /// 监视钥匙想干控制的事
    MonitorCannot { msg: MsgKind },
    /// 目标指纹与 known_hosts 不一致
    HostKeyMismatch { expected: String, got: String },
    /// 首次见到的目标，需要手工绑定
    HostUnknown { got: String },
}

impl Deny {
    pub fn message(&self) -> String {
        match self {
            Deny::UnknownKey => "未安装该公钥".into(),
            Deny::MonitorCannot { msg } => format!(
                "监视钥匙不能执行「{}」（只有控制钥匙可以）",
                msg.name()
            ),
            Deny::HostKeyMismatch { expected, got } => {
                format!("目标指纹不匹配（期望 {expected}，实际 {got}），已拒绝连接")
            }
            Deny::HostUnknown { got } => format!("首次连接该目标（指纹 {got}），请先手工绑定"),
        }
    }
}

/// 一把已安装的公钥。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyEntry {
    /// 指纹（`SHA256:...` 或任意稳定标识）
    pub fp: String,
    /// 人类可读备注，比如"控制钥匙（运维机）"
    pub label: String,
    pub role: Role,
}

/// 一个会话：握手时定死角色，之后不再改变。
///
/// **不可升级**是刻意抄 TightVNC 的语义：用监视钥匙连上的会话，
/// 想控制必须断开、用控制钥匙重新握手。
#[derive(Clone, Debug)]
pub struct Session {
    pub target: String,
    pub key_fp: String,
    pub host_fp: String,
    pub role: Role,
}

/// 钥匙表 + known_hosts：权限判断的唯一入口。
#[derive(Clone, Debug, Default)]
pub struct Authorizer {
    keys: Vec<KeyEntry>,
    /// 目标 → 已信任指纹（TOFU）
    known_hosts: BTreeMap<String, String>,
}

impl Authorizer {
    pub fn new() -> Self {
        Self::default()
    }

    /// 安装/更新一把钥匙。同一指纹重复安装会覆盖角色与备注。
    pub fn install_key(&mut self, fp: impl Into<String>, label: impl Into<String>, role: Role) {
        let fp = fp.into();
        let label = label.into();
        if let Some(k) = self.keys.iter_mut().find(|k| k.fp == fp) {
            k.label = label;
            k.role = role;
        } else {
            self.keys.push(KeyEntry { fp, label, role });
        }
    }

    pub fn keys(&self) -> &[KeyEntry] {
        &self.keys
    }

    pub fn key_count(&self) -> usize {
        self.keys.len()
    }

    pub fn role_of(&self, fp: &str) -> Option<Role> {
        self.keys.iter().find(|k| k.fp == fp).map(|k| k.role)
    }

    /// 改动某把钥匙的角色（界面用）。
    pub fn set_role(&mut self, fp: &str, role: Role) -> bool {
        match self.keys.iter_mut().find(|k| k.fp == fp) {
            Some(k) => {
                k.role = role;
                true
            }
            None => false,
        }
    }

    /// 移除一把钥匙。
    pub fn remove_key(&mut self, fp: &str) -> bool {
        let before = self.keys.len();
        self.keys.retain(|k| k.fp != fp);
        self.keys.len() != before
    }

    pub fn bind_host(&mut self, target: impl Into<String>, fp: impl Into<String>) {
        self.known_hosts.insert(target.into(), fp.into());
    }

    pub fn unbind_host(&mut self, target: &str) -> bool {
        self.known_hosts.remove(target).is_some()
    }

    pub fn hosts(&self) -> impl Iterator<Item = (&String, &String)> {
        self.known_hosts.iter()
    }

    pub fn host_count(&self) -> usize {
        self.known_hosts.len()
    }

    pub fn known_host(&self, target: &str) -> Option<&str> {
        self.known_hosts.get(target).map(|s| s.as_str())
    }

    /// TOFU 校验。
    pub fn verify_host(&self, target: &str, got: &str) -> Result<(), Deny> {
        match self.known_hosts.get(target) {
            Some(expected) if expected == got => Ok(()),
            Some(expected) => Err(Deny::HostKeyMismatch {
                expected: expected.clone(),
                got: got.to_string(),
            }),
            None => Err(Deny::HostUnknown {
                got: got.to_string(),
            }),
        }
    }

    /// 握手阶段建立会话：钥匙必须在、指纹必须对。
    pub fn session(&self, target: &str, key_fp: &str, host_fp: &str) -> Result<Session, Deny> {
        let role = self.role_of(key_fp).ok_or(Deny::UnknownKey)?;
        self.verify_host(target, host_fp)?;
        Ok(Session {
            target: target.to_string(),
            key_fp: key_fp.to_string(),
            host_fp: host_fp.to_string(),
            role,
        })
    }

    /// 逐消息校验（热路径）：一次布尔判断，不做查表。
    ///
    /// 角色在建会话时就已经定死，因此这里**不需要**再碰授权表——
    /// 这也是"权限简化"带来的最直接好处：热路径退化成纯函数调用。
    pub fn check(&self, session: &Session, msg: MsgKind) -> Result<(), Deny> {
        if session.role.allows(msg) {
            Ok(())
        } else {
            Err(Deny::MonitorCannot { msg })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONTROL: &str = "SHA256:ctrl";
    const MONITOR: &str = "SHA256:mon";
    const HOST: &str = "192.168.99.191:21118";
    const HOST_FP: &str = "SHA256:host";

    fn setup() -> Authorizer {
        let mut a = Authorizer::new();
        a.install_key(CONTROL, "控制钥匙（运维机）", Role::Control);
        a.install_key(MONITOR, "监视钥匙（值班室）", Role::Monitor);
        a.bind_host(HOST, HOST_FP);
        a
    }

    #[test]
    fn control_key_allows_everything() {
        let a = setup();
        let s = a.session(HOST, CONTROL, HOST_FP).expect("建会话");
        for msg in MsgKind::all() {
            assert!(a.check(&s, msg).is_ok(), "{} 应放行", msg.name());
        }
    }

    #[test]
    fn monitor_key_only_views_and_screenshots() {
        let a = setup();
        let s = a.session(HOST, MONITOR, HOST_FP).expect("建会话");
        assert!(a.check(&s, MsgKind::Frame).is_ok());
        assert!(a.check(&s, MsgKind::Screenshot).is_ok());
        for msg in [
            MsgKind::Input,
            MsgKind::ClipboardRead,
            MsgKind::ClipboardWrite,
            MsgKind::FileUp,
            MsgKind::FileDown,
            MsgKind::Power,
            MsgKind::Push,
        ] {
            let err = a.check(&s, msg).expect_err("监视钥匙不该放行");
            assert!(err.message().contains("只有控制钥匙可以"), "{}", err.message());
        }
    }

    #[test]
    fn session_role_is_fixed_and_cannot_be_upgraded() {
        // 抄 TightVNC：只读会话不可就地升级，必须重连
        let mut a = setup();
        let s = a.session(HOST, MONITOR, HOST_FP).expect("建会话");
        assert_eq!(s.role, Role::Monitor);
        // 就算管理员事后把这把钥匙改成控制，已有会话的角色不变
        a.set_role(MONITOR, Role::Control);
        assert_eq!(s.role, Role::Monitor, "会话角色在握手时定死");
        assert!(a.check(&s, MsgKind::Input).is_err());
        // 重新握手才拿到控制权限
        let s2 = a.session(HOST, MONITOR, HOST_FP).expect("重连");
        assert_eq!(s2.role, Role::Control);
        assert!(a.check(&s2, MsgKind::Input).is_ok());
    }

    #[test]
    fn unknown_key_is_rejected_at_handshake() {
        let a = setup();
        assert_eq!(
            a.session(HOST, "someone-else", HOST_FP).err(),
            Some(Deny::UnknownKey)
        );
    }

    #[test]
    fn tofu_unknown_host_must_be_bound_first() {
        let a = setup();
        let fresh = "10.9.9.9:21118";
        assert!(matches!(
            a.verify_host(fresh, "fp-new"),
            Err(Deny::HostUnknown { .. })
        ));
    }

    #[test]
    fn tofu_mismatch_is_rejected() {
        let a = setup();
        match a.verify_host(HOST, "SHA256:evil") {
            Err(Deny::HostKeyMismatch { expected, got }) => {
                assert_eq!(expected, HOST_FP);
                assert_eq!(got, "SHA256:evil");
            }
            other => panic!("应是指纹不匹配，实际 {other:?}"),
        }
    }

    #[test]
    fn installing_same_key_twice_updates_role() {
        let mut a = setup();
        assert_eq!(a.key_count(), 2);
        a.install_key(MONITOR, "改名了", Role::Control);
        assert_eq!(a.key_count(), 2, "不重复添加");
        assert_eq!(a.role_of(MONITOR), Some(Role::Control));
    }

    #[test]
    fn removing_key_takes_effect_immediately() {
        let mut a = setup();
        assert!(a.remove_key(MONITOR));
        assert_eq!(
            a.session(HOST, MONITOR, HOST_FP).err(),
            Some(Deny::UnknownKey)
        );
    }

    #[test]
    fn hot_path_is_a_single_bool_test() {
        let a = setup();
        let s = a.session(HOST, CONTROL, HOST_FP).expect("建会话");
        let t0 = std::time::Instant::now();
        for _ in 0..100_000 {
            assert!(a.check(&s, MsgKind::Frame).is_ok());
        }
        let dt = t0.elapsed();
        assert!(dt.as_millis() < 50, "10 万次校验耗时 {dt:?}，过慢");
    }

    #[test]
    fn role_labels_are_human_readable() {
        assert_eq!(Role::Control.label(), "控制");
        assert_eq!(Role::Monitor.label(), "监视");
        assert!(Role::Monitor.description().contains("只能查看"));
    }
}

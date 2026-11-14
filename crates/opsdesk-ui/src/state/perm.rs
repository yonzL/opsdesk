//! 密钥登记表：**控制端只知道"用什么名字的钥匙"，权限由被控端裁决**。
//!
//! 模型（用户决策 2026-11-15，再次简化）：
//!
//! ```text
//! 被控端：安装时/命令行绑定两把公钥（控制公钥、监视公钥）
//! 控制端：通讯录里为每台主机指定"密钥名称"（不填 = 默认密钥）
//! 握手：控制端用这把私钥认证 → 被控端按**哪把公钥匹配**决定服务级别
//! 强制性：如果这台主机绑的是监视公钥，控制端就算选「远程控制」，
//!         被控端也**不响应控制消息**（输入、剪贴板、传文件、电源）
//! ```
//!
//! 因此控制端**不需要**、也**不应该**维护"目标 × 能力"矩阵：
//! 它只需要一张小表：名字 → 私钥文件 + 角色（角色仅用于界面提示与选择，
//! 真正的裁决在被控端）。

use std::collections::BTreeMap;

/// 密钥角色。只用于控制端判断"这把钥匙能否操作"。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// 控制：可操作
    Control,
    /// 监视：只能看（被控端会忽略控制类消息）
    Monitor,
}

impl Role {
    pub fn label(self) -> &'static str {
        match self {
            Role::Control => "控制",
            Role::Monitor => "监视",
        }
    }

    /// 只读角色的会话不允许发送控制类消息。
    pub fn can_operate(self) -> bool {
        matches!(self, Role::Control)
    }

    pub fn from_str(s: &str) -> Role {
        match s.trim().to_ascii_lowercase().as_str() {
            "control" | "控制" => Role::Control,
            _ => Role::Monitor,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Role::Control => "control",
            Role::Monitor => "monitor",
        }
    }
}

/// 一把登记在控制端的密钥。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeySpec {
    /// 通讯录里写的"密钥名称"，也是界面上显示的名字
    pub name: String,
    pub role: Role,
    /// 私钥文件路径（可空：先用名字占位，等 S4 握手时再补）
    pub path: String,
}

/// 密钥登记表 + 目标指纹（TOFU）。
#[derive(Clone, Debug, Default)]
pub struct KeyRegistry {
    keys: Vec<KeySpec>,
    /// 默认密钥名称（通讯录里没填密钥名的主机用它）
    default_key: Option<String>,
    /// 目标 → 已信任指纹
    known_hosts: BTreeMap<String, String>,
}

impl KeyRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn keys(&self) -> &[KeySpec] {
        &self.keys
    }

    pub fn key_count(&self) -> usize {
        self.keys.len()
    }

    /// 新增或更新（按名字去重）。
    pub fn upsert(&mut self, spec: KeySpec) {
        match self.keys.iter_mut().find(|k| k.name == spec.name) {
            Some(k) => *k = spec,
            None => self.keys.push(spec),
        }
    }

    pub fn remove(&mut self, name: &str) -> bool {
        let before = self.keys.len();
        self.keys.retain(|k| k.name != name);
        if self.default_key.as_deref() == Some(name) {
            self.default_key = None;
        }
        self.keys.len() != before
    }

    pub fn get(&self, name: &str) -> Option<&KeySpec> {
        self.keys.iter().find(|k| k.name == name)
    }

    /// 设置默认密钥。
    pub fn set_default(&mut self, name: Option<String>) -> bool {
        match name {
            None => {
                self.default_key = None;
                true
            }
            Some(n) => {
                if self.get(&n).is_some() {
                    self.default_key = Some(n);
                    true
                } else {
                    false
                }
            }
        }
    }

    pub fn default_key(&self) -> Option<&str> {
        self.default_key.as_deref()
    }

    /// **通讯录里的密钥名称解析**：空 → 默认密钥；填了但不存在 → 报错。
    ///
    /// 这是控制端唯一需要做的权限判断：决定用哪把钥匙。
    pub fn resolve(&self, key_name: &str) -> Result<&KeySpec, ResolveError> {
        let wanted = key_name.trim();
        if wanted.is_empty() {
            match self.default_key.as_deref() {
                Some(d) => self.get(d).ok_or(ResolveError::DefaultMissing(d.to_string())),
                None => Err(ResolveError::NoDefaultKey),
            }
        } else {
            self.get(wanted).ok_or_else(|| ResolveError::Unknown(wanted.to_string()))
        }
    }

    // ---- TOFU ----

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

    /// TOFU 校验：已知且一致 → 通过；首次 → 要求手工绑定；不一致 → 拒绝。
    pub fn verify_host(&self, target: &str, got: &str) -> Result<(), ResolveError> {
        match self.known_hosts.get(target) {
            Some(expected) if expected == got => Ok(()),
            Some(expected) => Err(ResolveError::HostKeyMismatch {
                expected: expected.clone(),
                got: got.to_string(),
            }),
            None => Err(ResolveError::HostUnknown {
                got: got.to_string(),
            }),
        }
    }
}

/// 解析/校验失败的原因。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolveError {
    /// 通讯录没填密钥名，且没有设置默认密钥
    NoDefaultKey,
    /// 通讯录取了密钥名，但表里没有
    Unknown(String),
    /// 默认密钥名指向一把不存在的钥匙
    DefaultMissing(String),
    /// 目标指纹与 known_hosts 不一致
    HostKeyMismatch { expected: String, got: String },
    /// 首次连接，需要手工绑定
    HostUnknown { got: String },
}

impl ResolveError {
    pub fn message(&self) -> String {
        match self {
            ResolveError::NoDefaultKey => {
                "这台主机没指定密钥，且没有默认密钥——请先在设置里选定默认密钥".into()
            }
            ResolveError::Unknown(name) => format!("找不到名为「{name}」的密钥"),
            ResolveError::DefaultMissing(name) => format!("默认密钥「{name}」不存在"),
            ResolveError::HostKeyMismatch { expected, got } => {
                format!("目标指纹不匹配（期望 {expected}，实际 {got}），已拒绝连接")
            }
            ResolveError::HostUnknown { got } => {
                format!("首次连接该目标（指纹 {got}），请先手工绑定")
            }
        }
    }
}

/// 一次会话的意图：控制还是监视（**界面选择**，不是权限）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Intent {
    Control,
    Monitor,
}

impl Intent {
    pub fn label(self) -> &'static str {
        match self {
            Intent::Control => "远程控制",
            Intent::Monitor => "远程监视",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Intent::Control => "control",
            Intent::Monitor => "monitor",
        }
    }

    pub fn from_str(s: &str) -> Intent {
        match s.trim().to_ascii_lowercase().as_str() {
            "monitor" | "监视" => Intent::Monitor,
            _ => Intent::Control,
        }
    }
}

/// 会话建立前的结论：用什么钥匙、会不会被降级。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub key_name: String,
    pub key_role: Role,
    /// 界面选的行为
    pub intent: Intent,
    /// 实际能拿到控制能力吗（= 钥匙角色必须是控制）
    pub effective_control: bool,
    /// 需要提醒用户的话（选了控制但钥匙是监视）
    pub notice: Option<String>,
}

/// 根据"界面的选择 + 该主机指定的钥匙"，算出这次会话实际上能做到什么。
///
/// **关键语义**（用户明确要求）：如果为主机指定的是监视密钥，即使界面选「远程控制」，
/// 被控端也不会响应控制消息——所以这里把 `effective_control` 定为 false，
/// 并给出一句明确提示，避免用户以为点错了。
pub fn plan(registry: &KeyRegistry, key_name: &str, intent: Intent) -> Result<Plan, ResolveError> {
    let spec = registry.resolve(key_name)?;
    let effective_control = spec.role.can_operate() && intent == Intent::Control;
    let notice = if intent == Intent::Control && !spec.role.can_operate() {
        Some(format!(
            "这台主机指定的是监视密钥「{}」：可以看，但被控端不会响应鼠标键盘/文件/电源操作",
            spec.name
        ))
    } else {
        None
    };
    Ok(Plan {
        key_name: spec.name.clone(),
        key_role: spec.role,
        intent,
        effective_control,
        notice,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registry() -> KeyRegistry {
        let mut r = KeyRegistry::new();
        r.upsert(KeySpec {
            name: "运维密钥".into(),
            role: Role::Control,
            path: "keys/ops_ctrl.id".into(),
        });
        r.upsert(KeySpec {
            name: "值班密钥".into(),
            role: Role::Monitor,
            path: "keys/duty_mon.id".into(),
        });
        r.set_default(Some("运维密钥".into()));
        r
    }

    #[test]
    fn empty_key_name_uses_default() {
        let r = registry();
        let spec = r.resolve("").expect("应回落到默认密钥");
        assert_eq!(spec.name, "运维密钥");
        assert_eq!(spec.role, Role::Control);
    }

    #[test]
    fn named_key_is_used_as_is() {
        let r = registry();
        assert_eq!(r.resolve("值班密钥").unwrap().role, Role::Monitor);
    }

    #[test]
    fn unknown_key_name_is_an_error() {
        let r = registry();
        assert_eq!(
            r.resolve("没有这把").err(),
            Some(ResolveError::Unknown("没有这把".into()))
        );
    }

    #[test]
    fn no_default_key_is_reported_clearly() {
        let mut r = registry();
        r.set_default(None);
        let err = r.resolve("").err().expect("应报错");
        assert!(err.message().contains("没有默认密钥"));
    }

    #[test]
    fn control_intent_with_monitor_key_is_downgraded_with_notice() {
        let r = registry();
        let p = plan(&r, "值班密钥", Intent::Control).expect("应能规划");
        assert!(!p.effective_control, "监视钥匙拿不到控制能力");
        assert_eq!(p.key_role, Role::Monitor);
        assert!(p.notice.unwrap().contains("不会响应"));
    }

    #[test]
    fn control_intent_with_control_key_gets_control() {
        let r = registry();
        let p = plan(&r, "运维密钥", Intent::Control).unwrap();
        assert!(p.effective_control);
        assert!(p.notice.is_none());
    }

    #[test]
    fn monitor_intent_never_gets_control_even_with_control_key() {
        let r = registry();
        let p = plan(&r, "运维密钥", Intent::Monitor).unwrap();
        assert!(!p.effective_control, "界面选了监视就不发控制消息");
        assert!(p.notice.is_none());
    }

    #[test]
    fn tofu_unknown_then_bound() {
        let mut r = registry();
        assert!(matches!(
            r.verify_host("10.0.0.9:21118", "fp9"),
            Err(ResolveError::HostUnknown { .. })
        ));
        r.bind_host("10.0.0.9:21118", "fp9");
        assert!(r.verify_host("10.0.0.9:21118", "fp9").is_ok());
    }

    #[test]
    fn tofu_mismatch_is_rejected() {
        let mut r = registry();
        r.bind_host("10.0.0.9:21118", "fp9");
        match r.verify_host("10.0.0.9:21118", "fp-evil") {
            Err(ResolveError::HostKeyMismatch { expected, got }) => {
                assert_eq!(expected, "fp9");
                assert_eq!(got, "fp-evil");
            }
            other => panic!("应是指纹不匹配，实际 {other:?}"),
        }
    }

    #[test]
    fn default_must_exist() {
        let mut r = registry();
        assert!(!r.set_default(Some("不存在的".into())));
        assert_eq!(r.default_key(), Some("运维密钥"));
    }

    #[test]
    fn removing_default_clears_it() {
        let mut r = registry();
        assert!(r.remove("运维密钥"));
        assert_eq!(r.default_key(), None);
        assert!(r.resolve("").is_err());
    }
}

//! 密钥表：**客户端把密钥当密码用**，不区分角色。
//!
//! 模型（用户决策 2026-11-15，最终版）：
//!
//! ```text
//! 服务端（被控端）：安装时/命令行把两把公钥绑成「控制公钥」「监视公钥」
//! 客户端（控制端）：只保管密钥（名字 + 私钥文件），就像保管密码
//!                   通讯录里为某台/某组主机指定用哪把密钥（不填 = 默认密钥）
//! 权限：**只**由"服务端给这把公钥绑的角色"决定
//! ```
//!
//! 因此客户端**没有**角色切换、没有 grant 矩阵、没有能力位图。
//! 客户端能做的只有两件事：
//! 1. 决定"这次用哪把钥匙"（按通讯录配置，或默认钥匙）；
//! 2. 在备注里写一句"这台是监视"之类的提示——它只是**给人看的备注**，不参与任何判断。
//!
//! 如果服务端把这把钥匙绑成监视，客户端就算点「远程控制」，服务端也只会送画面。

use std::collections::BTreeMap;

/// 一把客户端保管的密钥。等价于"一条密码记录"。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeySpec {
    /// 通讯录里引用的名称（也是界面上显示的名字）
    pub name: String,
    /// 私钥文件路径（可空：先占位，等握手时再补）
    pub path: String,
    /// 备注，纯给人看
    pub note: String,
}

/// 一次连接的意图：**界面选择**，不是权限。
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

/// 密钥表 + 目标指纹（TOFU）。
#[derive(Clone, Debug, Default)]
pub struct KeyRegistry {
    keys: Vec<KeySpec>,
    /// 默认密钥名称（通讯录没填的主机用它）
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

    /// 所有密钥名称（供设置窗口列出可选项）。
    pub fn key_names(&self) -> Vec<String> {
        self.keys.iter().map(|k| k.name.clone()).collect()
    }

    pub fn key_count(&self) -> usize {
        self.keys.len()
    }

    /// 新增或更新（按名字去重）。名字就是身份，没有角色。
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

    /// 通讯录里的密钥名称 → 实际使用的密钥。空 = 默认密钥。
    ///
    /// 这是客户端**唯一**的选择逻辑：选哪把钥匙。选完之后能不能操作，
    /// 由服务端按公钥绑定的角色裁决，客户端无权决定也无从更改。
    pub fn resolve(&self, key_name: &str) -> Result<&KeySpec, ResolveError> {
        let wanted = key_name.trim();
        if wanted.is_empty() {
            match self.default_key.as_deref() {
                Some(d) => self.get(d).ok_or(ResolveError::DefaultMissing(d.to_string())),
                None => Err(ResolveError::NoDefaultKey),
            }
        } else {
            self.get(wanted)
                .ok_or_else(|| ResolveError::Unknown(wanted.to_string()))
        }
    }

    // ---- TOFU：目标身份（与权限无关）----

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

/// 解析失败原因。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolveError {
    NoDefaultKey,
    Unknown(String),
    DefaultMissing(String),
    HostKeyMismatch { expected: String, got: String },
    HostUnknown { got: String },
}

impl ResolveError {
    pub fn message(&self) -> String {
        match self {
            ResolveError::NoDefaultKey => {
                "这台主机没指定密钥，且没有默认密钥——请先在密钥设置里选定默认密钥".into()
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

#[cfg(test)]
mod tests {
    use super::*;

    fn registry() -> KeyRegistry {
        let mut r = KeyRegistry::new();
        r.upsert(KeySpec {
            name: "运维密钥".into(),
            path: "keys/ops.id".into(),
            note: "控制用".into(),
        });
        r.upsert(KeySpec {
            name: "值班密钥".into(),
            path: "keys/duty.id".into(),
            note: "值班室保管".into(),
        });
        r.set_default(Some("运维密钥".into()));
        r
    }

    #[test]
    fn empty_name_uses_default_key() {
        let r = registry();
        assert_eq!(r.resolve("").unwrap().name, "运维密钥");
    }

    #[test]
    fn named_key_is_used_as_is() {
        let r = registry();
        assert_eq!(r.resolve("值班密钥").unwrap().path, "keys/duty.id");
    }

    #[test]
    fn unknown_name_is_reported() {
        let r = registry();
        assert_eq!(
            r.resolve("没这把").err(),
            Some(ResolveError::Unknown("没这把".into()))
        );
    }

    #[test]
    fn no_default_is_reported() {
        let mut r = registry();
        r.set_default(None);
        assert!(r.resolve("").unwrap_err().message().contains("没有默认密钥"));
    }

    #[test]
    fn keys_have_no_role_field() {
        // 结构上就没有角色：客户端不判断能不能操作
        let r = registry();
        let k = r.get("值班密钥").unwrap();
        assert_eq!(k.note, "值班室保管", "备注只是给人看");
    }

    #[test]
    fn intent_is_only_a_ui_choice() {
        assert_eq!(Intent::from_str("monitor"), Intent::Monitor);
        assert_eq!(Intent::from_str("监视"), Intent::Monitor);
        assert_eq!(Intent::from_str("control"), Intent::Control);
        assert_eq!(Intent::from_str(""), Intent::Control);
    }

    #[test]
    fn upsert_by_name_updates_in_place() {
        let mut r = registry();
        r.upsert(KeySpec {
            name: "运维密钥".into(),
            path: "keys/ops2.id".into(),
            note: "换路径".into(),
        });
        assert_eq!(r.key_count(), 2);
        assert_eq!(r.get("运维密钥").unwrap().path, "keys/ops2.id");
    }

    #[test]
    fn removing_default_clears_it() {
        let mut r = registry();
        assert!(r.remove("运维密钥"));
        assert_eq!(r.default_key(), None);
        assert!(r.resolve("").is_err());
    }

    #[test]
    fn tofu_still_applies() {
        let mut r = registry();
        assert!(matches!(
            r.verify_host("10.0.0.9:21118", "fp9"),
            Err(ResolveError::HostUnknown { .. })
        ));
        r.bind_host("10.0.0.9:21118", "fp9");
        assert!(r.verify_host("10.0.0.9:21118", "fp9").is_ok());
        assert!(matches!(
            r.verify_host("10.0.0.9:21118", "fp-evil"),
            Err(ResolveError::HostKeyMismatch { .. })
        ));
    }
}

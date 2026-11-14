//! 权限模型：两把公钥 + grant caps + **逐消息**校验 + TOFU 信任。
//!
//! 设计要点（`docs/24-key-permission-model.md`、`docs/25-decisions.md` §7）：
//!
//! - **控制钥匙**与**监视钥匙**是两把独立的公钥（K1）。监视钥匙能看不能动。
//! - 权限挂在 `grant(目标, 钥匙) -> caps` 上，不是挂在钥匙上。
//!   这是与 Veyon 的关键差别：Veyon 的钥匙不带权限，控制/监视靠功能与配置拆分；
//!   我们把权限做成**数据**，因此可以给同一把钥匙在不同目标上不同能力。
//! - **逐消息校验**（不是只在连接时校验一次）：Veyon 只在握手时检查身份，
//!   连接建立后不再按消息核对。这里每条消息都带 `MsgKind`，每次都要过 [`Authorizer::check`]。
//! - **TOFU**：首次连接记录目标指纹（known_hosts），之后必须一致；
//!   不认识的指纹要用户手工绑定（像 OpenSSH）。
//! - 缺少钥匙或权限不够时**必须在连接前就拒绝**并标红（K2），不要连上再说没权限。

use std::collections::BTreeMap;

/// 能力位（可组合）。用 u32 位图而不是枚举集合，便于存取 JSON。
pub const CAP_VIEW: u32 = 1 << 0; // 看屏幕
pub const CAP_CONTROL: u32 = 1 << 1; // 键鼠注入
pub const CAP_CLIPBOARD: u32 = 1 << 2; // 文本剪贴板
pub const CAP_FILE_UP: u32 = 1 << 3; // 上传到目标
pub const CAP_FILE_DOWN: u32 = 1 << 4; // 从目标下载
pub const CAP_POWER: u32 = 1 << 5; // Ctrl+Alt+Del / 关机等
pub const CAP_SCREENSHOT: u32 = 1 << 6; // 截图落盘

/// 监视钥匙的默认能力：只能看。
pub const MONITOR_CAPS: u32 = CAP_VIEW | CAP_SCREENSHOT;
/// 控制钥匙的默认能力：看 + 动 + 传 + 电源。
pub const CONTROL_CAPS: u32 =
    CAP_VIEW | CAP_CONTROL | CAP_CLIPBOARD | CAP_FILE_UP | CAP_FILE_DOWN | CAP_POWER | CAP_SCREENSHOT;

/// 一条消息的种类——**逐消息校验**的对象。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MsgKind {
    /// 请求屏幕帧
    Frame,
    /// 键鼠输入
    Input,
    /// 剪贴板文本
    Clipboard,
    /// 上传文件块
    FileUp,
    /// 下载文件块
    FileDown,
    /// 发送 Ctrl+Alt+Del / 电源操作
    Power,
    /// 请求截图
    Screenshot,
    /// 分发文件（S2 的推送）
    Push,
}

impl MsgKind {
    /// 这条消息需要哪个能力位。
    pub fn required_cap(self) -> u32 {
        match self {
            MsgKind::Frame => CAP_VIEW,
            MsgKind::Input => CAP_CONTROL,
            MsgKind::Clipboard => CAP_CLIPBOARD,
            MsgKind::FileUp => CAP_FILE_UP,
            MsgKind::FileDown => CAP_FILE_DOWN,
            MsgKind::Power => CAP_POWER,
            MsgKind::Screenshot => CAP_SCREENSHOT,
            MsgKind::Push => CAP_FILE_UP,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            MsgKind::Frame => "屏幕帧",
            MsgKind::Input => "键鼠输入",
            MsgKind::Clipboard => "剪贴板",
            MsgKind::FileUp => "上传",
            MsgKind::FileDown => "下载",
            MsgKind::Power => "电源/会话",
            MsgKind::Screenshot => "截图",
            MsgKind::Push => "文件分发",
        }
    }
}

/// 拒绝原因（界面要能直接显示中文）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Deny {
    /// 没有这把钥匙的任何授权
    NoGrant,
    /// 有授权但缺这个能力
    MissingCap { need: u32, have: u32 },
    /// 不认识的钥匙（没装公钥）
    UnknownKey,
    /// 目标指纹与 known_hosts 不一致
    HostKeyMismatch { expected: String, got: String },
    /// 首次见到的目标，需要手工绑定
    HostUnknown { got: String },
}

impl Deny {
    pub fn message(&self) -> String {
        match self {
            Deny::NoGrant => "没有授权".into(),
            Deny::MissingCap { need, have } => format!(
                "权限不足：需要 {}，实际 {}",
                caps_label(*need),
                caps_label(*have)
            ),
            Deny::UnknownKey => "未安装该公钥".into(),
            Deny::HostKeyMismatch { expected, got } => {
                format!("目标指纹不匹配（期望 {expected}，实际 {got}），已拒绝连接")
            }
            Deny::HostUnknown { got } => format!("首次连接该目标（指纹 {got}），请先手工绑定"),
        }
    }
}

/// 能力位 → 中文标签。
pub fn caps_label(caps: u32) -> String {
    let mut parts = Vec::new();
    for (bit, name) in [
        (CAP_VIEW, "查看"),
        (CAP_CONTROL, "控制"),
        (CAP_CLIPBOARD, "剪贴板"),
        (CAP_FILE_UP, "上传"),
        (CAP_FILE_DOWN, "下载"),
        (CAP_POWER, "电源"),
        (CAP_SCREENSHOT, "截图"),
    ] {
        if caps & bit != 0 {
            parts.push(name);
        }
    }
    if parts.is_empty() {
        "无".to_string()
    } else {
        parts.join("+")
    }
}

/// 一个会话的能力缓存。
///
/// **性能与权限的平衡点**：
/// - 连接时算一次（`Authorizer::session`）：查钥匙、验指纹、汇总能力位，代价 O(授权条数)；
/// - 逐消息（`Authorizer::check_session`）：正常情况下只做一次 `u32` 位与，**常数时间**；
/// - 只有授权表真的变了（`generation` 变化）才重算——因此"会话中途收权"依然**立刻生效**，
///   不会为了省那点 CPU 把权限判断降级成"连接时一次性"。
#[derive(Clone, Debug)]
pub struct SessionCaps {
    target: String,
    key_fp: String,
    host_fp: String,
    caps: u32,
    /// 建会话时的授权表版本
    generation: u64,
    /// 重算次数（测试与诊断用：正常会话应当是 1）
    recomputes: u32,
}

impl SessionCaps {
    pub fn caps(&self) -> u32 {
        self.caps
    }

    /// 这个会话累计重算了几次（正常 = 1；收权/加权后会增加）
    pub fn recomputes(&self) -> u32 {
        self.recomputes
    }
}

/// 一条授权：哪个钥匙在哪个目标上有哪些能力。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Grant {
    /// 目标地址 `ip:port`
    pub target: String,
    /// 钥匙指纹（公钥的 SHA256 十六进制）
    pub key_fp: String,
    pub caps: u32,
}

/// 授权表 + known_hosts：权限判断的唯一入口。
#[derive(Clone, Debug, Default)]
pub struct Authorizer {
    grants: Vec<Grant>,
    /// 目标 → 已信任的指纹
    known_hosts: BTreeMap<String, String>,
    /// 已安装的公钥指纹（控制/监视两把，或更多）
    installed_keys: BTreeMap<String, String>, // fp → 备注
    /// 授权表版本号：任何 grant/revoke/bind 变化都 +1，
    /// 会话缓存靠它判断"要不要重算"（见 [`SessionCaps`]）
    generation: u64,
}

impl Authorizer {
    pub fn new() -> Self {
        Self::default()
    }

    /// 安装一把公钥（`fp` 是指纹，`label` 是"控制钥匙"这类备注）。
    pub fn install_key(&mut self, fp: impl Into<String>, label: impl Into<String>) {
        self.installed_keys.insert(fp.into(), label.into());
        self.generation = self.generation.wrapping_add(1);
    }

    pub fn is_installed(&self, fp: &str) -> bool {
        self.installed_keys.contains_key(fp)
    }

    /// 已安装公钥（指纹 → 备注），供落盘用。
    pub fn installed_keys(&self) -> impl Iterator<Item = (&String, &String)> {
        self.installed_keys.iter()
    }

    /// 全部授权（供落盘/界面展示）。
    pub fn grants(&self) -> &[Grant] {
        &self.grants
    }

    /// 全部 known_hosts（目标 → 指纹）。
    pub fn known_hosts(&self) -> impl Iterator<Item = (&String, &String)> {
        self.known_hosts.iter()
    }

    pub fn install_key_count(&self) -> usize {
        self.installed_keys.len()
    }

    /// 授予权限。同一 `(目标, 钥匙)` 重复授权则合并能力位。
    pub fn grant(&mut self, target: impl Into<String>, key_fp: impl Into<String>, caps: u32) {
        let target = target.into();
        let key_fp = key_fp.into();
        if let Some(g) = self
            .grants
            .iter_mut()
            .find(|g| g.target == target && g.key_fp == key_fp)
        {
            g.caps |= caps;
        } else {
            self.grants.push(Grant {
                target,
                key_fp,
                caps,
            });
        }
        self.generation = self.generation.wrapping_add(1);
    }

    /// 收回某把钥匙在某个目标上的某几位能力。
    pub fn revoke_caps(&mut self, target: &str, key_fp: &str, caps: u32) -> bool {
        if let Some(g) = self
            .grants
            .iter_mut()
            .find(|g| g.target == target && g.key_fp == key_fp)
        {
            g.caps &= !caps;
            if g.caps == 0 {
                self.grants.retain(|g| !(g.target == target && g.key_fp == key_fp));
            }
            self.generation = self.generation.wrapping_add(1);
            true
        } else {
            false
        }
    }

    pub fn caps_for(&self, target: &str, key_fp: &str) -> u32 {
        self.grants
            .iter()
            .filter(|g| g.target == target && g.key_fp == key_fp)
            .fold(0, |acc, g| acc | g.caps)
    }

    /// TOFU：把目标指纹写进 known_hosts（手工绑定）。
    pub fn bind_host(&mut self, target: impl Into<String>, fp: impl Into<String>) {
        self.known_hosts.insert(target.into(), fp.into());
        self.generation = self.generation.wrapping_add(1);
    }

    pub fn known_host(&self, target: &str) -> Option<&str> {
        self.known_hosts.get(target).map(|s| s.as_str())
    }

    /// 校验目标指纹：已知且一致 → Ok；首次 → `HostUnknown`；不一致 → 拒绝。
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

    /// **逐消息**校验：每条消息都要过这里（不是只在连接时校验）。
    ///
    /// 顺序有意为之：先看钥匙是否安装 → 再看目标指纹 → 最后看能力位。
    /// 这样界面能给出最准确的原因（"没装钥匙"比"权限不足"更该先报）。
    pub fn check(
        &self,
        target: &str,
        key_fp: &str,
        host_fp: &str,
        msg: MsgKind,
    ) -> Result<(), Deny> {
        if !self.installed_keys.contains_key(key_fp) {
            return Err(Deny::UnknownKey);
        }
        self.verify_host(target, host_fp)?;
        let have = self.caps_for(target, key_fp);
        if have == 0 {
            return Err(Deny::NoGrant);
        }
        let need = msg.required_cap();
        if have & need == 0 {
            return Err(Deny::MissingCap { need, have });
        }
        Ok(())
    }

    /// 连接前的预检（K2）：没钥匙、没权限、指纹不符都在**连接之前**拒绝。
    pub fn preflight_connect(&self, target: &str, key_fp: &str, host_fp: &str) -> Result<(), Deny> {
        if !self.installed_keys.contains_key(key_fp) {
            return Err(Deny::UnknownKey);
        }
        self.verify_host(target, host_fp)?;
        if self.caps_for(target, key_fp) == 0 {
            return Err(Deny::NoGrant);
        }
        Ok(())
    }

    /// 建立会话缓存：**连接时**做一次完整校验。
    pub fn session(
        &self,
        target: &str,
        key_fp: &str,
        host_fp: &str,
    ) -> Result<SessionCaps, Deny> {
        self.preflight_connect(target, key_fp, host_fp)?;
        Ok(SessionCaps {
            target: target.to_string(),
            key_fp: key_fp.to_string(),
            host_fp: host_fp.to_string(),
            caps: self.caps_for(target, key_fp),
            generation: self.generation,
            recomputes: 1,
        })
    }

    /// 逐消息校验（热路径）。
    ///
    /// 正常情况：`generation` 没变 → 只做一次位运算；
    /// 授权表变了 → 重算一次（顺带重新验指纹），之后的判断继续走常数时间。
    pub fn check_session(&self, s: &mut SessionCaps, msg: MsgKind) -> Result<(), Deny> {
        if s.generation != self.generation {
            // 授权表动过：重算，保证"收权立刻生效"
            if !self.installed_keys.contains_key(&s.key_fp) {
                return Err(Deny::UnknownKey);
            }
            self.verify_host(&s.target, &s.host_fp)?;
            s.caps = self.caps_for(&s.target, &s.key_fp);
            s.generation = self.generation;
            s.recomputes = s.recomputes.saturating_add(1);
        }
        let need = msg.required_cap();
        if s.caps & need == 0 {
            return Err(Deny::MissingCap {
                need,
                have: s.caps,
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONTROL_KEY: &str = "ctrl-key-fp";
    const MONITOR_KEY: &str = "mon-key-fp";
    const HOST: &str = "192.168.99.191:21118";
    const HOST_FP: &str = "host-fp-aaaa";

    fn setup() -> Authorizer {
        let mut a = Authorizer::new();
        a.install_key(CONTROL_KEY, "控制钥匙");
        a.install_key(MONITOR_KEY, "监视钥匙");
        a.bind_host(HOST, HOST_FP);
        a.grant(HOST, CONTROL_KEY, CONTROL_CAPS);
        a.grant(HOST, MONITOR_KEY, MONITOR_CAPS);
        a
    }

    #[test]
    fn monitor_key_can_view_but_cannot_control() {
        let a = setup();
        assert!(a.check(HOST, MONITOR_KEY, HOST_FP, MsgKind::Frame).is_ok());
        assert!(a.check(HOST, MONITOR_KEY, HOST_FP, MsgKind::Screenshot).is_ok());

        let err = a
            .check(HOST, MONITOR_KEY, HOST_FP, MsgKind::Input)
            .expect_err("监视钥匙不该能注入键鼠");
        match err {
            Deny::MissingCap { need, have } => {
                assert_eq!(need, CAP_CONTROL);
                assert_eq!(have, MONITOR_CAPS);
            }
            other => panic!("应是权限不足，实际 {other:?}"),
        }
    }

    #[test]
    fn control_key_has_all_caps() {
        let a = setup();
        for msg in [
            MsgKind::Frame,
            MsgKind::Input,
            MsgKind::Clipboard,
            MsgKind::FileUp,
            MsgKind::FileDown,
            MsgKind::Power,
            MsgKind::Screenshot,
            MsgKind::Push,
        ] {
            assert!(a.check(HOST, CONTROL_KEY, HOST_FP, msg).is_ok(), "{msg:?} 应放行");
        }
    }

    #[test]
    fn per_message_check_catches_escalation_after_connect() {
        // 连接预检通过（有 Frame 权限）
        let mut a = Authorizer::new();
        a.install_key(MONITOR_KEY, "监视钥匙");
        a.bind_host(HOST, HOST_FP);
        a.grant(HOST, MONITOR_KEY, CAP_VIEW);
        assert!(a.preflight_connect(HOST, MONITOR_KEY, HOST_FP).is_ok());

        // 连接建立之后想发键鼠消息 → 逐消息校验必须拦住
        let err = a
            .check(HOST, MONITOR_KEY, HOST_FP, MsgKind::Input)
            .expect_err("连接后也不能越权");
        assert!(matches!(err, Deny::MissingCap { .. }));
    }

    #[test]
    fn revoking_caps_takes_effect_on_next_message() {
        let mut a = setup();
        assert!(a.check(HOST, MONITOR_KEY, HOST_FP, MsgKind::Frame).is_ok());
        assert!(a.revoke_caps(HOST, MONITOR_KEY, CAP_VIEW));
        assert!(a.check(HOST, MONITOR_KEY, HOST_FP, MsgKind::Frame).is_err());
        // 控制钥匙不受影响
        assert!(a.check(HOST, CONTROL_KEY, HOST_FP, MsgKind::Input).is_ok());
    }

    #[test]
    fn unknown_key_is_rejected_first() {
        let a = setup();
        let err = a
            .check(HOST, "some-other-key", HOST_FP, MsgKind::Frame)
            .expect_err("没装的钥匙必须拒绝");
        assert_eq!(err, Deny::UnknownKey);
        assert!(err.message().contains("未安装"));
    }

    #[test]
    fn tofu_requires_manual_bind_on_first_contact() {
        let mut a = setup();
        let fresh = "10.9.9.9:21118";
        let err = a
            .verify_host(fresh, "new-host-fp")
            .expect_err("首次连接应要求绑定");
        assert!(matches!(err, Deny::HostUnknown { .. }));

        a.bind_host(fresh, "new-host-fp");
        assert!(a.verify_host(fresh, "new-host-fp").is_ok());
    }

    #[test]
    fn host_fingerprint_mismatch_is_rejected() {
        let a = setup();
        let err = a
            .verify_host(HOST, "host-fp-BBBB")
            .expect_err("指纹不一致必须拒绝");
        match err {
            Deny::HostKeyMismatch { expected, got } => {
                assert_eq!(expected, HOST_FP);
                assert_eq!(got, "host-fp-BBBB");
            }
            other => panic!("应是指纹不匹配，实际 {other:?}"),
        }
    }

    #[test]
    fn preflight_blocks_before_connect_when_no_grant() {
        let mut a = setup();
        let other_host = "10.0.0.5:21118";
        a.bind_host(other_host, "h5");
        // 钥匙装了但没给这个目标授权
        let err = a
            .preflight_connect(other_host, CONTROL_KEY, "h5")
            .expect_err("没授权必须连接前就拒绝");
        assert_eq!(err, Deny::NoGrant);
    }

    #[test]
    fn grants_merge_and_are_per_target() {
        let mut a = Authorizer::new();
        a.install_key(MONITOR_KEY, "监视钥匙");
        a.grant(HOST, MONITOR_KEY, CAP_VIEW);
        a.grant(HOST, MONITOR_KEY, CAP_SCREENSHOT);
        assert_eq!(a.caps_for(HOST, MONITOR_KEY), CAP_VIEW | CAP_SCREENSHOT);

        let other = "10.0.0.6:21118";
        a.bind_host(other, "h6");
        a.grant(other, MONITOR_KEY, CAP_VIEW | CAP_CONTROL);
        // 同一把钥匙在不同目标上能力可以不同
        assert_eq!(a.caps_for(other, MONITOR_KEY), CAP_VIEW | CAP_CONTROL);
        assert_eq!(a.caps_for(HOST, MONITOR_KEY), CAP_VIEW | CAP_SCREENSHOT);
    }

    #[test]
    fn caps_label_is_human_readable() {
        assert_eq!(caps_label(0), "无");
        assert_eq!(caps_label(CAP_VIEW), "查看");
        assert_eq!(caps_label(CAP_VIEW | CAP_CONTROL), "查看+控制");
        assert_eq!(
            caps_label(MONITOR_CAPS),
            "查看+截图",
            "监视钥匙默认就是看+截图"
        );
    }

    #[test]
    fn session_caches_caps_and_only_recomputes_when_grants_change() {
        let a = setup();
        let mut s = a.session(HOST, MONITOR_KEY, HOST_FP).expect("建会话");
        assert_eq!(s.caps(), MONITOR_CAPS);
        assert_eq!(s.recomputes(), 1, "建会话算一次");

        // 连发 1000 条消息：热路径不应重算
        for _ in 0..1000 {
            assert!(a.check_session(&mut s, MsgKind::Frame).is_ok());
        }
        assert_eq!(s.recomputes(), 1, "授权表没变就不该重算");

        // 越权消息依旧被拦（不重算也能拦）
        assert!(a.check_session(&mut s, MsgKind::Input).is_err());
        assert_eq!(s.recomputes(), 1);
    }

    #[test]
    fn revoking_mid_session_takes_effect_immediately() {
        let mut a = setup();
        let mut s = a.session(HOST, MONITOR_KEY, HOST_FP).expect("建会话");
        assert!(a.check_session(&mut s, MsgKind::Frame).is_ok());

        // 会话进行中收掉「查看」
        a.revoke_caps(HOST, MONITOR_KEY, CAP_VIEW);
        let err = a
            .check_session(&mut s, MsgKind::Frame)
            .expect_err("收权必须立刻生效");
        assert!(matches!(err, Deny::MissingCap { .. }));
        assert_eq!(s.recomputes(), 2, "授权表变了才重算一次");
    }

    #[test]
    fn host_fingerprint_change_mid_session_also_invalidates() {
        let mut a = setup();
        let mut s = a.session(HOST, CONTROL_KEY, HOST_FP).expect("建会话");
        // 有人把 known_hosts 改成别的指纹（模拟中间人 / 目标重装）
        a.bind_host(HOST, "host-fp-EVIL");
        let err = a
            .check_session(&mut s, MsgKind::Frame)
            .expect_err("指纹变了必须拒绝");
        assert!(matches!(err, Deny::HostKeyMismatch { .. }));
    }

    #[test]
    fn hot_path_is_bounded_even_with_many_grants() {
        // 200 台 × 2 把钥匙 = 400 条授权，模拟真实规模
        let mut a = Authorizer::new();
        a.install_key(MONITOR_KEY, "监视钥匙");
        for i in 0..200 {
            let t = format!("10.0.1.{i}:21118");
            a.bind_host(t.clone(), format!("h{i}"));
            a.grant(t, MONITOR_KEY, MONITOR_CAPS);
        }
        let target = "10.0.1.150:21118".to_string();
        let mut s = a.session(&target, MONITOR_KEY, "h150").expect("建会话");

        let t0 = std::time::Instant::now();
        for _ in 0..100_000 {
            assert!(a.check_session(&mut s, MsgKind::Frame).is_ok());
        }
        let dt = t0.elapsed();
        // 10 万次校验应在 50 ms 内（每次 < 500ns，留足余量避免 CI 抖动）
        assert!(
            dt.as_millis() < 50,
            "10 万次逐消息校验耗时 {:?}，热路径过慢",
            dt
        );
        assert_eq!(s.recomputes(), 1, "热路径不该重算授权表");
    }

    #[test]
    fn push_requires_upload_cap() {
        // 分发文件用的是"上传"能力（D 系列决策里分发走 FILE_UP）
        assert_eq!(MsgKind::Push.required_cap(), CAP_FILE_UP);
        let a = setup();
        assert!(a.check(HOST, CONTROL_KEY, HOST_FP, MsgKind::Push).is_ok());
        let err = a
            .check(HOST, MONITOR_KEY, HOST_FP, MsgKind::Push)
            .expect_err("监视钥匙不能分发文件");
        assert!(matches!(err, Deny::MissingCap { .. }));
    }
}

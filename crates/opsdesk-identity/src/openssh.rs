//! OpenSSH 风格的公钥行：`ssh-ed25519 <base64> <comment>`。
//!
//! 为什么单独一层：被控端把「哪个用户允许哪把公钥」存在
//! `authorized_keys` 里，控制端生成的 `<name>.pub` 就是能直接粘进去的一行。
//! 只认 `ssh-ed25519`——我们全链路只有 ed25519，认别的算法等于给自己开后门。
//!
//! 解析刻意宽松：`#` 注释、空行、坏行一律跳过（不是报错），因为运维会用
//! 编辑器手工维护这个文件。但**匹配是严格的**：算法名必须是 `ssh-ed25519`，
//! base64 必须解出 32 字节。

use crate::PUBLIC_LEN;

/// 授权文件里认的算法名。
pub const ALGO: &str = "ssh-ed25519";

/// 一条授权记录。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// 公钥原始字节。
    pub key: [u8; PUBLIC_LEN],
    /// 行尾的备注（可能为空）。
    pub comment: String,
}

/// 生成一行 OpenSSH 公钥。
///
/// `comment` 为空时不留尾随空格；有内容时原样附在最后（可以带空格）。
pub fn public_line(public: &[u8; PUBLIC_LEN], comment: &str) -> String {
    use base64::Engine as _;
    let b64 = base64::engine::general_purpose::STANDARD.encode(public);
    let comment = comment.trim();
    if comment.is_empty() {
        format!("{ALGO} {b64}")
    } else {
        format!("{ALGO} {b64} {comment}")
    }
}

/// 解析一行。失败返回 `None`（调用方决定是跳过还是报警）。
///
/// 接受两种写法：
/// - `ssh-ed25519 AAAA... comment`
/// - `option1,option2 ssh-ed25519 AAAA... comment`（`authorized_keys` 允许前置选项）
pub fn parse_line(line: &str) -> Option<Entry> {
    use base64::Engine as _;
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let fields: Vec<&str> = line.split_whitespace().collect();
    let at = fields.iter().position(|f| *f == ALGO)?;
    let b64 = fields.get(at + 1)?;
    let raw = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
    if raw.len() != PUBLIC_LEN {
        return None;
    }
    let mut key = [0u8; PUBLIC_LEN];
    key.copy_from_slice(&raw);
    let comment = fields
        .get(at + 2..)
        .map(|rest| rest.join(" "))
        .unwrap_or_default();
    Some(Entry { key, comment })
}

/// 解析整份 `authorized_keys`。坏行跳过，不中断。
pub fn parse_authorized_keys(text: &str) -> Vec<Entry> {
    text.lines().filter_map(parse_line).collect()
}

/// 这份文本里是否授权了这把公钥。
pub fn authorizes(text: &str, public: &[u8; PUBLIC_LEN]) -> bool {
    parse_authorized_keys(text).iter().any(|e| &e.key == public)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::KeyPair;

    fn sample() -> ([u8; PUBLIC_LEN], String) {
        let kp = KeyPair::from_seed(&[7u8; 32]);
        let pk = kp.public_bytes();
        (pk, public_line(&pk, "controller@opsDesk"))
    }

    #[test]
    fn round_trip_keeps_key_and_comment() {
        let (pk, line) = sample();
        let e = parse_line(&line).expect("应当解析成功");
        assert_eq!(e.key, pk);
        assert_eq!(e.comment, "controller@opsDesk");
    }

    #[test]
    fn empty_comment_leaves_no_trailing_space() {
        let (pk, _) = sample();
        let line = public_line(&pk, "   ");
        assert!(!line.ends_with(' '), "行尾不该有空格: {line:?}");
        assert_eq!(parse_line(&line).unwrap().comment, "");
    }

    #[test]
    fn options_prefix_is_accepted() {
        let (pk, line) = sample();
        // authorized_keys 允许前面带选项，我们的行插到选项后面仍应被认出
        let with_opts = format!("no-pty,no-agent-forwarding {line}");
        let e = parse_line(&with_opts).expect("带选项的行应当解析成功");
        assert_eq!(e.key, pk);
    }

    #[test]
    fn junk_lines_are_skipped_not_fatal() {
        let (pk, line) = sample();
        let text = format!(
            "# 注释\n\n不是密钥的一行\nssh-rsa AAAAB3NzaC1yc2E= old@rsa\n{line}\nssh-ed25519 短了\ntrailing"
        );
        let entries = parse_authorized_keys(&text);
        assert_eq!(entries.len(), 1, "只该认出那一行 ed25519");
        assert_eq!(entries[0].key, pk);
        assert!(authorizes(&text, &pk));
    }

    #[test]
    fn other_algorithm_is_not_authorized() {
        // 同一串 base64，但算法名换成 rsa：不能当成我们的钥匙
        let (pk, line) = sample();
        let rsa = line.replacen(ALGO, "ssh-rsa", 1);
        assert!(!authorizes(&rsa, &pk));
    }
}

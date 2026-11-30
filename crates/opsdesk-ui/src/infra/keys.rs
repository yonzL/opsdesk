//! 密钥：**真实的 ed25519 密钥对 + 挑战应答签名**。
//!
//! 为什么必须做这一步：上一版握手只是"客户端说自己是 SHA256:ctrl"，
//! 任何人抄一个指纹就能冒充。改成签名后，服务端才真的验证"你手里有私钥"。
//!
//! 指纹格式对齐 OpenSSH：`SHA256:` + base64(sha256(公钥 32 字节))（去掉 `=` 填充）。

use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey, SECRET_KEY_LENGTH};
use sha2::{Digest, Sha256};

/// 公钥字节长度。
pub const PUBLIC_LEN: usize = 32;
/// 私钥种子长度。
pub const SEED_LEN: usize = SECRET_KEY_LENGTH;

/// 一对密钥（私钥就是种子，熵足够）。
pub struct KeyPair {
    signing: SigningKey,
}

impl KeyPair {
    /// 生成新密钥对。
    ///
    /// 种子直接取操作系统 CSPRNG（`getrandom`）。
    pub fn generate() -> Self {
        let mut seed = [0u8; SEED_LEN];
        getrandom::fill(&mut seed).expect("操作系统随机源不可用，拒绝生成弱密钥");
        Self {
            signing: SigningKey::from_bytes(&seed),
        }
    }

    /// 从种子恢复。
    pub fn from_seed(seed: &[u8; SEED_LEN]) -> Self {
        Self {
            signing: SigningKey::from_bytes(seed),
        }
    }

    pub fn seed_hex(&self) -> String {
        hex::encode(self.signing.to_bytes())
    }

    /// 从 hex 种子恢复。
    pub fn from_seed_hex(hex_str: &str) -> Result<Self, String> {
        let raw = hex::decode(hex_str.trim()).map_err(|e| format!("私钥不是合法 hex: {e}"))?;
        if raw.len() != SEED_LEN {
            return Err(format!("私钥长度应为 {SEED_LEN} 字节，实际 {}", raw.len()));
        }
        let mut seed = [0u8; SEED_LEN];
        seed.copy_from_slice(&raw);
        Ok(Self::from_seed(&seed))
    }

    pub fn public_bytes(&self) -> [u8; PUBLIC_LEN] {
        self.signing.verifying_key().to_bytes()
    }

    pub fn public_b64(&self) -> String {
        base64::Engine::encode(&base64::engine::general_purpose::STANDARD, self.public_bytes())
    }

    /// 本密钥的指纹（OpenSSH 风格）。
    pub fn fingerprint(&self) -> String {
        fingerprint_of(&self.public_bytes())
    }

    /// 对挑战签名。
    pub fn sign(&self, challenge: &[u8]) -> [u8; 64] {
        self.signing.sign(challenge).to_bytes()
    }

    /// 保存私钥（hex 一行）。落盘位置由调用方决定。
    pub fn save(&self, path: &std::path::Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        std::fs::write(path, self.seed_hex())
    }

    /// 保存成一对：`<stem>.key`（私钥）+ `<stem>.pub`（OpenSSH 公钥一行）。
    ///
    /// 为什么要 `.pub`：被控端把「哪个用户允许哪把公钥」存在
    /// `keys/<user>_authorized_keys` 里，运维要做的事就是把这一行粘进去，
    /// 与 `ssh-keygen` 的手感一致。返回私钥实际落盘路径。
    pub fn save_pair(
        &self,
        private_path: &std::path::Path,
        comment: &str,
    ) -> std::io::Result<std::path::PathBuf> {
        self.save(private_path)?;
        let pub_path = private_path.with_extension("pub");
        let line = self.public_line(comment);
        std::fs::write(&pub_path, format!("{line}\n"))?;
        Ok(pub_path)
    }

    /// 公钥的 OpenSSH 一行：`ssh-ed25519 <base64> <comment>`。
    ///
    /// 直接粘进被控端 `keys/control_authorized_keys` 或 `keys/monitor_authorized_keys`。
    pub fn public_line(&self, comment: &str) -> String {
        opsdesk_identity::openssh::public_line(&self.public_bytes(), comment)
    }

    pub fn load(path: &std::path::Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        Self::from_seed_hex(&text)
    }
}

/// 公钥指纹：`SHA256:` + base64(sha256(pubkey)) 去填充。
pub fn fingerprint_of(public: &[u8; PUBLIC_LEN]) -> String {
    let mut h = Sha256::new();
    h.update(public);
    let digest = h.finalize();
    let b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, digest);
    format!("SHA256:{}", b64.trim_end_matches('='))
}

/// 验证签名。
pub fn verify(public: &[u8; PUBLIC_LEN], challenge: &[u8], sig: &[u8]) -> bool {
    let Ok(vk) = VerifyingKey::from_bytes(public) else {
        return false;
    };
    let Ok(sig) = Signature::from_slice(sig) else {
        return false;
    };
    vk.verify(challenge, &sig).is_ok()
}

/// 解码 base64 公钥。
pub fn public_from_b64(s: &str) -> Option<[u8; PUBLIC_LEN]> {
    let raw = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, s.trim()).ok()?;
    if raw.len() != PUBLIC_LEN {
        return None;
    }
    let mut out = [0u8; PUBLIC_LEN];
    out.copy_from_slice(&raw);
    Some(out)
}

/// 一条挑战应答的完整校验：指纹必须在服务端绑定表里，且签名必须对。
pub fn authenticate(
    offered_public_b64: &str,
    challenge: &[u8],
    sig_b64: &str,
    is_bound: impl Fn(&str) -> bool,
) -> Option<String> {
    let public = public_from_b64(offered_public_b64)?;
    let fp = fingerprint_of(&public);
    if !is_bound(&fp) {
        return None;
    }
    let sig = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, sig_b64.trim()).ok()?;
    if !verify(&public, challenge, &sig) {
        return None;
    }
    Some(fp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generate_and_fingerprint_is_stable() {
        let k = KeyPair::generate();
        let fp1 = k.fingerprint();
        let fp2 = k.fingerprint();
        assert_eq!(fp1, fp2);
        assert!(fp1.starts_with("SHA256:"));
        assert!(!fp1.contains('='), "指纹不该带 base64 填充");
    }

    /// 种子必须来自 CSPRNG：连续生成 32 把互不相同，且没有一把是全零。
    #[test]
    fn generated_seeds_are_random() {
        let mut seeds = std::collections::HashSet::new();
        for _ in 0..32 {
            let k = KeyPair::generate();
            assert_ne!(k.seed_hex(), "00".repeat(SEED_LEN), "种子不能是全零");
            assert!(seeds.insert(k.seed_hex()), "两次生成撞出了同一个种子");
        }
    }

    #[test]
    fn seed_hex_roundtrip_restores_same_key() {
        let k = KeyPair::generate();
        let k2 = KeyPair::from_seed_hex(&k.seed_hex()).expect("能恢复");
        assert_eq!(k.fingerprint(), k2.fingerprint());
        assert_eq!(k.public_bytes(), k2.public_bytes());
    }

    #[test]
    fn bad_hex_and_wrong_length_are_rejected() {
        assert!(KeyPair::from_seed_hex("zzzz").is_err());
        assert!(KeyPair::from_seed_hex("0011").is_err());
    }

    #[test]
    fn sign_and_verify_roundtrip() {
        let k = KeyPair::generate();
        let challenge = b"challenge-bytes-32--------------";
        let sig = k.sign(challenge);
        assert!(verify(&k.public_bytes(), challenge, &sig));
    }

    #[test]
    fn tampered_challenge_breaks_verification() {
        let k = KeyPair::generate();
        let sig = k.sign(b"original");
        assert!(!verify(&k.public_bytes(), b"tampered", &sig), "改挑战必须失败");
    }

    #[test]
    fn other_key_cannot_sign_for_this_one() {
        let a = KeyPair::generate();
        let b = KeyPair::generate();
        let challenge = b"c";
        let sig = b.sign(challenge);
        assert!(!verify(&a.public_bytes(), challenge, &sig), "别人签的不能算过");
        assert_ne!(a.fingerprint(), b.fingerprint());
    }

    #[test]
    fn authenticate_requires_bound_fingerprint_and_valid_sig() {
        let k = KeyPair::generate();
        let fp = k.fingerprint();
        let challenge = b"chal";
        let sig_b64 = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            k.sign(challenge),
        );
        let pub_b64 = k.public_b64();

        // 绑定 + 签名正确 → 通过
        assert_eq!(
            authenticate(&pub_b64, challenge, &sig_b64, |f| f == fp),
            Some(fp.clone())
        );
        // 没绑定 → 拒
        assert_eq!(authenticate(&pub_b64, challenge, &sig_b64, |_| false), None);
        // 签名错 → 拒
        let bad_sig = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, [0u8; 64]);
        assert_eq!(authenticate(&pub_b64, challenge, &bad_sig, |f| f == fp), None);
        // 公钥 base64 非法 → 拒
        assert_eq!(authenticate("not-base64", challenge, &sig_b64, |_| true), None);
    }

    #[test]
    fn save_and_load_from_disk() {
        let dir = std::env::temp_dir().join(format!("aerlyn-keys-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("ctrl.key");
        let k = KeyPair::generate();
        k.save(&path).expect("保存");
        let back = KeyPair::load(&path).expect("加载");
        assert_eq!(k.fingerprint(), back.fingerprint());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

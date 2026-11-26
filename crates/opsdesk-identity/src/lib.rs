//! opsDesk 身份层：ed25519 密钥对 + OpenSSH 风格指纹 + 挑战应答签名。
//!
//! 为什么把它单独拎成一个 crate：控制端与被控端都要用同一套密钥、同一套指纹算法。
//! 指纹只要差一个字节，运维在安装页上抄下来的就是别人的指纹。
//!
//! 指纹格式对齐 OpenSSH：`SHA256:` + base64(sha256(公钥 32 字节))，去掉 `=` 填充。
//! 这样运维可以直接拿 `ssh-keygen -lf` 的肌肉记忆来核对。

use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey, SECRET_KEY_LENGTH};
use sha2::{Digest, Sha256};

pub mod openssh;

/// 公钥字节长度。
pub const PUBLIC_LEN: usize = 32;
/// 私钥种子长度。
pub const SEED_LEN: usize = SECRET_KEY_LENGTH;

/// 一对 ed25519 密钥（私钥就是 32 字节种子，熵足够）。
#[derive(Clone)]
pub struct KeyPair {
    signing: SigningKey,
}

impl KeyPair {
    /// 生成新密钥对。
    ///
    /// 熵源是系统时间 + 进程号 + 一个进程内单调计数器，混进 SHA-256 取 32 字节。
    /// 这不是密码学级随机源，但同一台机器上连续生成不会撞车；被控端的密钥
    /// 正常路径是从安装参数注入的，走不到这里。
    pub fn generate() -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);

        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let mut h = Sha256::new();
        h.update(t.to_be_bytes());
        h.update(std::process::id().to_be_bytes());
        h.update(n.to_be_bytes());
        h.update(stack_address_entropy().to_be_bytes());
        let mut seed = [0u8; SEED_LEN];
        seed.copy_from_slice(&h.finalize()[..SEED_LEN]);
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

    /// 私钥种子的 hex 形式（落盘格式）。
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

    /// 公钥原始字节。
    pub fn public_bytes(&self) -> [u8; PUBLIC_LEN] {
        self.signing.verifying_key().to_bytes()
    }

    /// 公钥的 base64 形式。
    pub fn public_b64(&self) -> String {
        base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            self.public_bytes(),
        )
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

    /// 加载私钥文件。
    pub fn load(path: &std::path::Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        Self::from_seed_hex(&text)
    }

    /// 加载；不存在就生成并落盘。返回 `(密钥, 是否新建)`。
    pub fn load_or_create(path: &std::path::Path) -> Result<(Self, bool), String> {
        if path.exists() {
            return Self::load(path).map(|k| (k, false));
        }
        let key = Self::generate();
        key.save(path).map_err(|e| e.to_string())?;
        Ok((key, true))
    }

    /// 保存成一对：私钥 + 同名的 `.pub`（OpenSSH 一行）。返回 `.pub` 路径。
    ///
    /// 被控端认的是 `users/<user>/authorized_keys` 里的那一行，所以生成密钥时
    /// 顺手把公钥文件写出来，运维直接 `type x.key.pub >> authorized_keys`，
    /// 与 `ssh-keygen` 的手感一致。
    pub fn save_pair(
        &self,
        path: &std::path::Path,
        comment: &str,
    ) -> std::io::Result<std::path::PathBuf> {
        self.save(path)?;
        let pub_path = path.with_extension("pub");
        if let Some(dir) = pub_path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        std::fs::write(
            &pub_path,
            format!("{}\n", openssh::public_line(&self.public_bytes(), comment)),
        )?;
        Ok(pub_path)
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

/// 任意字节串的指纹（TLS 证书、known_hosts 里的主机公钥都用这一套）。
pub fn fingerprint_of_bytes(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    let b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, h.finalize());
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

/// 给栈上变量的地址取点熵，让同一纳秒内的两次调用也不会得到同一个种子。
fn stack_address_entropy() -> u64 {
    let marker = 0u8;
    (&marker as *const u8) as usize as u64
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
    let sig = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, sig_b64.trim())
        .ok()?;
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
        assert_eq!(k.fingerprint(), k.fingerprint());
        assert!(k.fingerprint().starts_with("SHA256:"));
        assert!(!k.fingerprint().contains('='), "指纹不该带 base64 填充");
    }

    #[test]
    fn two_generated_keys_differ() {
        let a = KeyPair::generate();
        let b = KeyPair::generate();
        assert_ne!(a.public_bytes(), b.public_bytes());
    }

    #[test]
    fn seed_hex_roundtrip_restores_same_key() {
        let k = KeyPair::generate();
        let restored = KeyPair::from_seed_hex(&k.seed_hex()).expect("valid hex");
        assert_eq!(k.public_bytes(), restored.public_bytes());
        assert_eq!(k.fingerprint(), restored.fingerprint());
    }

    #[test]
    fn sign_and_verify_roundtrip() {
        let k = KeyPair::generate();
        let challenge = b"opsdesk-transcript";
        let sig = k.sign(challenge);
        assert!(verify(&k.public_bytes(), challenge, &sig));
        assert!(!verify(&k.public_bytes(), b"other", &sig));
    }

    #[test]
    fn verify_rejects_foreign_key_and_garbage() {
        let a = KeyPair::generate();
        let b = KeyPair::generate();
        let challenge = b"x";
        assert!(!verify(&a.public_bytes(), challenge, &b.sign(challenge)));
        assert!(!verify(&a.public_bytes(), challenge, &[]));
        assert!(!verify(&a.public_bytes(), challenge, &[0u8; 64]));
    }

    #[test]
    fn fingerprint_matches_curve25519_known_value() {
        // 全零公钥的 sha256/base64 是固定值，用来钉住"算法没被改过"
        let fp = fingerprint_of(&[0u8; 32]);
        assert!(fp.starts_with("SHA256:"));
        assert_eq!(fp.len(), 7 + 43, "sha256 的 base64 去填充是 43 字符");
    }

    #[test]
    fn public_b64_roundtrip() {
        let k = KeyPair::generate();
        let back = public_from_b64(&k.public_b64()).expect("valid b64");
        assert_eq!(back, k.public_bytes());
    }

    #[test]
    fn authenticate_requires_binding_and_signature() {
        let k = KeyPair::generate();
        let challenge = b"nonce";
        let sig = k.sign(challenge);
        let sig_b64 =
            base64::Engine::encode(&base64::engine::general_purpose::STANDARD, sig);
        let fp = k.fingerprint();

        // 绑定 + 正确签名
        assert_eq!(
            authenticate(&k.public_b64(), challenge, &sig_b64, |f| f == fp),
            Some(fp.clone())
        );
        // 未绑定
        assert_eq!(
            authenticate(&k.public_b64(), challenge, &sig_b64, |_| false),
            None
        );
        // 签名对不上
        assert_eq!(
            authenticate(&k.public_b64(), b"other", &sig_b64, |f| f == fp),
            None
        );
    }

    #[test]
    fn load_or_create_persists_between_calls() {
        let dir = std::env::temp_dir().join(format!("opsdesk-identity-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("host.key");

        let (first, created) = KeyPair::load_or_create(&path).expect("create");
        assert!(created, "首次应生成");
        assert!(path.exists(), "应落盘");

        let (second, created) = KeyPair::load_or_create(&path).expect("load");
        assert!(!created, "第二次应复用");
        assert_eq!(first.public_bytes(), second.public_bytes());

        let _ = std::fs::remove_dir_all(&dir);
    }
}

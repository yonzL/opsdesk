//! M2 传输骨架：quinn + TLS1.3 + ALPN `aerlyn/4`。
//!
//! 四平面映射：
//! - control：client 发起 bidi；
//! - input：client 发起 uni；
//! - feedback：client 发起 uni；
//! - video：server 发起 uni；
//! - file：T3 额外一条 client uni（V3 文件平面）。
//!
//! 消息体直接复用 `aerlyn_wire` 的 JSON/二进制编码，只在外层加 `u32 len` 分帧。

use std::sync::Arc;

use anyhow::{anyhow, Context, Result};
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use quinn::{Connection, Endpoint, RecvStream, SendStream};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, RootCertStore, SignatureScheme};

pub const ALPN: &[u8] = b"aerlyn/4";

/// 本端在 `Hello.caps` / `Welcome.caps` 里声明的能力位。
///
/// 只声明**实现过并有测试**的位：视频 H.264 与未压缩回退、长文本注入、文件浏览。
/// 位名来自 `aerlyn_wire::caps`（1.2.x 起提供命名常量）。没实现的位一律不声明——
/// 对端按位决定要不要发对应消息，虚报比不报更坏：它会把 `PrivacyState`、
/// `PreviewSubscription` 这类我们处理不了的消息真的发过来。
pub const CAPS: u64 = aerlyn_wire::caps::VIDEO_H264
    | aerlyn_wire::caps::VIDEO_RAW
    | aerlyn_wire::caps::FEATURE_TEXT_INPUT
    | aerlyn_wire::caps::FEATURE_FILE_BROWSER;


pub use backpressure::{
    BackpressureQueue, PlaneQueues, PushOutcome, QueueKind, QueuePolicy, QueueStats,
};
pub use plane_io::{DecodedPlaneEvent, PlaneEvent, PlaneIo};
pub use tcp_conn::{TCP_MAX_VIDEO_FPS, TCP_MAX_VIDEO_KBPS};
pub use deadline::DeadlineGuard;
pub use transport_trait::Transport;

pub mod backpressure;
pub mod deadline;
pub mod pacer;
pub mod plane_conn;
pub mod plane_io;
pub mod reconnect;
pub mod sync_conn;
pub mod tcp_conn;
pub mod transport;
pub mod transport_trait;

/// 测试用证书校验器：`accept=false` 用来验证 T5。
#[derive(Debug)]
pub struct TestVerifier {
    provider: Arc<rustls::crypto::CryptoProvider>,
    accept: bool,
}

impl TestVerifier {
    pub fn new(accept: bool) -> Arc<Self> {
        Arc::new(Self {
            provider: Arc::new(rustls::crypto::ring::default_provider()),
            accept,
        })
    }
}

impl ServerCertVerifier for TestVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        if self.accept {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General("test: certificate rejected".into()))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

pub fn install_crypto() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// 启动一个绑定 127.0.0.1:0 的 QUIC server。
pub fn server_endpoint() -> Result<Endpoint> {
    install_crypto();
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()])?;
    let cert_der = CertificateDer::from(cert.cert.der().to_vec());
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(cert.key_pair.serialize_der()));
    let mut crypto = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert_der], key)?;
    crypto.alpn_protocols = vec![ALPN.to_vec()];
    let quic = QuicServerConfig::try_from(crypto)?;
    let mut cfg = quinn::ServerConfig::with_crypto(Arc::new(quic));
    cfg.transport_config(transport::optimized_transport());
    Ok(Endpoint::server(cfg, "127.0.0.1:0".parse()?)?)
}

/// 从 PEM 证书里取 DER 字节（算指纹要用）。
///
/// 只处理单证书 PEM：去掉 `-----BEGIN/END CERTIFICATE-----` 行，把剩下的
/// base64 解出来就是 DER。多证书链只取第一张。
pub fn cert_der_from_pem(pem: &str) -> Result<Vec<u8>> {
    use base64::Engine as _;
    let body: String = pem
        .lines()
        .skip_while(|l| !l.trim_start().starts_with("-----BEGIN"))
        .skip(1)
        .take_while(|l| !l.trim_start().starts_with("-----END"))
        .map(|l| l.trim())
        .collect();
    if body.is_empty() {
        return Err(anyhow::anyhow!("pem has no certificate body"));
    }
    let der = base64::engine::general_purpose::STANDARD
        .decode(body.as_bytes())
        .map_err(|e| anyhow::anyhow!("pem base64: {e}"))?;
    Ok(der)
}

/// 生成一份自签证书，返回 `(cert_pem, key_pem, cert_der)`。
///
/// 为什么要落 PEM：TOFU 记住的是**这一份证书**的指纹，被控端每次启动都换证书
/// 就等于每次重启都变成"一台新机器"，客户端的信任记录会全部作废（实测过：
/// 重启前后 `host cert` 指纹不同，会话直接报"主机指纹已变化"）。
pub fn self_signed_pem() -> Result<(String, String, Vec<u8>)> {
    install_crypto();
    let cert = rcgen::generate_simple_self_signed(vec!["opsdesk.local".into()])?;
    let pem = cert.cert.pem();
    let key = cert.key_pair.serialize_pem();
    let der = cert.cert.der().to_vec();
    Ok((pem, key, der))
}

/// 启动一个绑定 `listen` 的自签 QUIC server，并把证书 DER 一起返回。
///
/// 返回证书是为了算 `host_fp`：客户端按 TOFU 记住的必须是**这一份证书**
/// 的指纹，所以服务端必须先拿到它，才能把它写进 `Welcome.host_fp` 与
/// 安装页上那行"主机指纹"。
pub fn server_endpoint_self_signed_on(
    listen: std::net::SocketAddr,
) -> Result<(Endpoint, Vec<u8>)> {
    install_crypto();
    let cert = rcgen::generate_simple_self_signed(vec!["opsdesk.local".into()])?;
    let der = cert.cert.der().to_vec();
    let cert_der = CertificateDer::from(der.clone());
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(cert.key_pair.serialize_der()));
    let mut crypto = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert_der], key)?;
    crypto.alpn_protocols = vec![ALPN.to_vec()];
    let quic = QuicServerConfig::try_from(crypto)?;
    let mut cfg = quinn::ServerConfig::with_crypto(Arc::new(quic));
    cfg.transport_config(transport::optimized_transport());
    Ok((Endpoint::server(cfg, listen)?, der))
}

pub fn client_endpoint(verifier: Arc<TestVerifier>) -> Result<Endpoint> {
    install_crypto();
    let mut crypto = rustls::ClientConfig::builder()
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    crypto.alpn_protocols = vec![ALPN.to_vec()];
    let quic = QuicClientConfig::try_from(crypto)?;
    // 绑 0.0.0.0:0，不能绑 127.0.0.1:0：后者只能连本机，跨机会在 sendmsg 时
    // 拿 WSAENETUNREACH（10051）——VM 连宿主机就是这么失败的。
    let mut endpoint = Endpoint::client("0.0.0.0:0".parse()?)?;
    let mut cfg = quinn::ClientConfig::new(Arc::new(quic));
    cfg.transport_config(transport::optimized_transport());
    endpoint.set_default_client_config(cfg);
    Ok(endpoint)
}

/// 从 PEM 加载 VPS 的 server 证书/私钥。
pub fn server_endpoint_from_pem(
    cert_path: impl AsRef<std::path::Path>,
    key_path: impl AsRef<std::path::Path>,
) -> Result<Endpoint> {
    server_endpoint_from_pem_on("0.0.0.0:4433".parse()?, cert_path, key_path)
}

pub fn server_endpoint_from_pem_on(
    listen: std::net::SocketAddr,
    cert_path: impl AsRef<std::path::Path>,
    key_path: impl AsRef<std::path::Path>,
) -> Result<Endpoint> {
    install_crypto();
    let cert = CertificateDer::from_pem_file(cert_path)?;
    let key = PrivateKeyDer::from_pem_file(key_path)?;
    build_server_endpoint(listen, cert, key)
}

/// 同 [`server_endpoint_from_pem_on`]，但证书/私钥直接给 PEM **文本**
/// （被控端把证书存在 state 目录又不想为它多开一次文件句柄时用）。
pub fn server_endpoint_from_pem_str_on(
    listen: std::net::SocketAddr,
    cert_pem: &[u8],
    key_pem: &[u8],
) -> Result<Endpoint> {
    install_crypto();
    let cert = CertificateDer::from_pem_slice(cert_pem)?;
    let key = PrivateKeyDer::from_pem_slice(key_pem)?;
    build_server_endpoint(listen, cert, key)
}

fn build_server_endpoint(
    listen: std::net::SocketAddr,
    cert: CertificateDer<'static>,
    key: PrivateKeyDer<'static>,
) -> Result<Endpoint> {
    let mut crypto = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)?;
    crypto.alpn_protocols = vec![ALPN.to_vec()];
    let quic = QuicServerConfig::try_from(crypto)?;
    let mut cfg = quinn::ServerConfig::with_crypto(Arc::new(quic));
    cfg.transport_config(transport::optimized_transport());
    Ok(Endpoint::server(cfg, listen)?)
}

/// 客户端信任测试 CA（`certs/ca.crt`），SNI 用 `aerlyn.test`。
pub fn client_endpoint_with_ca(ca_path: impl AsRef<std::path::Path>) -> Result<Endpoint> {
    install_crypto();
    let mut roots = RootCertStore::empty();
    roots.add(CertificateDer::from_pem_file(ca_path)?)?;
    let mut crypto = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    crypto.alpn_protocols = vec![ALPN.to_vec()];
    let quic = QuicClientConfig::try_from(crypto)?;
    let mut endpoint = Endpoint::client("0.0.0.0:0".parse()?)?;
    let mut cfg = quinn::ClientConfig::new(Arc::new(quic));
    cfg.transport_config(transport::optimized_transport());
    endpoint.set_default_client_config(cfg);
    Ok(endpoint)
}

pub async fn write_msg(send: &mut SendStream, bytes: &[u8]) -> Result<()> {
    if bytes.len() > 64 << 20 {
        return Err(anyhow!("message too large"));
    }
    send.write_all(&(bytes.len() as u32).to_be_bytes())
        .await
        .context("write len")?;
    send.write_all(bytes).await.context("write body")?;
    Ok(())
}

pub async fn read_msg(recv: &mut RecvStream) -> Result<Vec<u8>> {
    let mut len = [0u8; 4];
    recv.read_exact(&mut len).await.context("read len")?;
    let n = u32::from_be_bytes(len) as usize;
    if n > 64 << 20 {
        return Err(anyhow!("message too large: {n}"));
    }
    let mut buf = vec![0u8; n];
    recv.read_exact(&mut buf).await.context("read body")?;
    Ok(buf)
}

/// 控制面握手（传输级：Hello → Welcome，不做应用层签名）。
pub async fn client_handshake(conn: &Connection) -> Result<aerlyn_wire::ControlMessage> {
    let (mut send, mut recv) = conn.open_bi().await?;
    let hello = aerlyn_wire::ControlMessage::Hello(aerlyn_wire::Hello {
        version: 400,
        public_key: vec![7; 32],
        caps: CAPS,
        caps_required: 0,
        codec_caps: vec![aerlyn_wire::CodecCap::new(aerlyn_wire::Codec::H264)],
        caps_ext: Vec::new(),
        actor_host: "m2-client".into(),
        extensions: Vec::new(),
    });
    write_msg(
        &mut send,
        hello.to_json().map_err(|e| anyhow!("{e:?}"))?.as_bytes(),
    )
    .await?;
    let bytes = read_msg(&mut recv).await?;
    let welcome = aerlyn_wire::ControlMessage::from_json(std::str::from_utf8(&bytes)?)
        .map_err(|e| anyhow!("{e:?}"))?;
    send.finish()?;
    Ok(welcome)
}

pub async fn server_handshake(conn: &Connection) -> Result<aerlyn_wire::ControlMessage> {
    let (mut send, mut recv) = conn.accept_bi().await?;
    let bytes = read_msg(&mut recv).await?;
    let hello = aerlyn_wire::ControlMessage::from_json(std::str::from_utf8(&bytes)?)
        .map_err(|e| anyhow!("{e:?}"))?;
    if !matches!(hello, aerlyn_wire::ControlMessage::Hello(_)) {
        return Err(anyhow!("expected Hello"));
    }
    let welcome = aerlyn_wire::ControlMessage::Welcome(aerlyn_wire::Welcome {
        version: 400,
        caps: CAPS,
        session_id: 42,
        token: vec![3; 32],
        host_fp: vec![9; 32],
        resume_ticket: None,
        extensions: Vec::new(),
    });
    write_msg(
        &mut send,
        welcome.to_json().map_err(|e| anyhow!("{e:?}"))?.as_bytes(),
    )
    .await?;
    send.finish()?;
    Ok(welcome)
}

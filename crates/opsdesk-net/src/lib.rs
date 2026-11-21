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

pub use backpressure::{
    BackpressureQueue, PlaneQueues, PushOutcome, QueueKind, QueuePolicy, QueueStats,
};
pub use plane_io::{DecodedPlaneEvent, PlaneEvent, PlaneIo};
pub use tcp_conn::{TCP_MAX_VIDEO_FPS, TCP_MAX_VIDEO_KBPS};
pub use transport_trait::Transport;

pub mod backpressure;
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

pub fn client_endpoint(verifier: Arc<TestVerifier>) -> Result<Endpoint> {
    install_crypto();
    let mut crypto = rustls::ClientConfig::builder()
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    crypto.alpn_protocols = vec![ALPN.to_vec()];
    let quic = QuicClientConfig::try_from(crypto)?;
    let mut endpoint = Endpoint::client("127.0.0.1:0".parse()?)?;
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
        caps: 0x3,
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
        caps: 0x3,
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

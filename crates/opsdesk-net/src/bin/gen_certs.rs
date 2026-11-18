//! 生成测试用 CA + server 证书（PEM）。
//!
//! 产物：
//! - certs/ca.crt / ca.key       客户端信任根
//! - certs/server.crt / server.key  VPS 服务端
//!
//! 仅测试用；不要把 key 用于生产。

use std::fs;

use rcgen::{
    BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, KeyPair,
    KeyUsagePurpose,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    fs::create_dir_all("certs")?;

    // CA
    let mut ca_params = CertificateParams::new(Vec::<String>::new())?;
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params
        .distinguished_name
        .push(DnType::CommonName, "opsdesk test CA");
    ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let ca_key = KeyPair::generate()?;
    let ca_cert = ca_params.self_signed(&ca_key)?;

    // Server: SNI 用 opsdesk.test；也接受 localhost / 127.0.0.1
    let mut server_params = CertificateParams::new(vec![
        "opsdesk.test".into(),
        "localhost".into(),
        "127.0.0.1".into(),
    ])?;
    server_params
        .distinguished_name
        .push(DnType::CommonName, "opsdesk test server");
    server_params.is_ca = IsCa::NoCa;
    server_params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    server_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let server_key = KeyPair::generate()?;
    let server_cert = server_params.signed_by(&server_key, &ca_cert, &ca_key)?;

    fs::write("certs/ca.crt", ca_cert.pem())?;
    fs::write("certs/ca.key", ca_key.serialize_pem())?;
    fs::write("certs/server.crt", server_cert.pem())?;
    fs::write("certs/server.key", server_key.serialize_pem())?;

    println!("wrote certs/ca.crt");
    println!("wrote certs/ca.key");
    println!("wrote certs/server.crt");
    println!("wrote certs/server.key");
    Ok(())
}

//! Disposable loopback-only TLS peer for downstream qualification.
use std::{path::PathBuf, sync::Arc, time::Duration};
use rustls::crypto::aws_lc_rs::{default_provider, kx_group};
use rustls::{pki_types::PrivatePkcs8KeyDer, ServerConfig};
use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::TcpListener, time::timeout};
use tokio_rustls::TlsAcceptor;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let mut args = std::env::args_os().skip(1);
    let dir = PathBuf::from(args.next().expect("fixture directory"));
    let mut provider = default_provider();
    provider.kx_groups = match args.next().as_deref().and_then(|s| s.to_str()) {
        Some("mixed") => vec![kx_group::X25519MLKEM768, kx_group::X25519],
        Some("hybrid") => vec![kx_group::X25519MLKEM768],
        Some("classical") => vec![kx_group::X25519],
        _ => anyhow::bail!("peer mode required"),
    };
    let san = match args.next().as_deref().and_then(|s| s.to_str()) {
        Some("ip") => "127.0.0.1",
        Some("wrong") => "wrong.invalid",
        _ => anyhow::bail!("SAN mode required"),
    };
    let mut ca_params = rcgen::CertificateParams::default();
    ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    let ca_key = rcgen::KeyPair::generate()?;
    let ca = ca_params.self_signed(&ca_key)?;
    let leaf_params = rcgen::CertificateParams::new(vec![san.into()])?;
    let leaf_key = rcgen::KeyPair::generate()?;
    let leaf = leaf_params.signed_by(&leaf_key, &ca, &ca_key)?;
    std::fs::write(dir.join("ca.pem"), ca.pem())?;
    let mut config = ServerConfig::builder_with_provider(Arc::new(provider))
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_no_client_auth()
        .with_single_cert(vec![leaf.der().clone()], PrivatePkcs8KeyDer::from(leaf_key.serialize_der()).into())?;
    config.ignore_client_order = false;
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    std::fs::write(dir.join("port"), listener.local_addr()?.port().to_string())?;
    loop {
        let (socket, _) = listener.accept().await?;
        let mut tls = match timeout(Duration::from_secs(5), acceptor.accept(socket)).await {
            Ok(Ok(stream)) => stream,
            Ok(Err(error)) => { eprintln!("handshake rejected: {error}"); continue; }
            Err(_) => { eprintln!("handshake timeout"); continue; }
        };
        if let Some(group) = tls.get_ref().1.negotiated_key_exchange_group() {
            println!("group={:?}", group.name());
        }
        // Read the synthetic fixture's bounded request through its header/body.
        let mut request = Vec::new();
        let mut chunk = [0_u8; 1024];
        loop {
            let Ok(Ok(n)) = timeout(Duration::from_secs(5), tls.read(&mut chunk)).await else { break };
            if n == 0 { break; }
            request.extend_from_slice(&chunk[..n]);
            if request.len() > 8192 { break; }
            if let Some(index) = request.windows(4).position(|p| p == b"\r\n\r\n") {
                let end = index + 4;
                let headers = String::from_utf8_lossy(&request[..end]);
                let len = headers.lines().find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    if name.eq_ignore_ascii_case("content-length") { value.trim().parse::<usize>().ok() } else { None }
                }).unwrap_or(0);
                if request.len() >= end.saturating_add(len) {
                    let _ = tls.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok").await;
                    let _ = tls.shutdown().await;
                    break;
                }
            }
        }
    }
}

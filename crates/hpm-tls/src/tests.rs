use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::thread;

use rustls::crypto::{CryptoProvider, SupportedKxGroup, aws_lc_rs};
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use rustls::{ClientConfig, ClientConnection, RootCertStore, ServerConfig, ServerConnection};

use super::*;

fn group_ids(groups: &[&'static dyn SupportedKxGroup]) -> Vec<String> {
    groups.iter().map(|g| format!("{:?}", g.name())).collect()
}

/// One-shot loopback TLS server offering only `server_groups`; returns its address, the cert to
/// trust, and a handle yielding the key-exchange group it negotiated (or the handshake error).
fn spawn_server(
    server_groups: Vec<&'static dyn SupportedKxGroup>,
) -> (
    std::net::SocketAddr,
    rustls::pki_types::CertificateDer<'static>,
    thread::JoinHandle<Result<String, String>>,
) {
    let key = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).expect("cert");
    let cert_der = key.cert.der().clone();
    let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.signing_key.serialize_der()));
    let provider = CryptoProvider {
        kx_groups: server_groups,
        ..aws_lc_rs::default_provider()
    };
    let config = ServerConfig::builder_with_provider(Arc::new(provider))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .expect("versions")
        .with_no_client_auth()
        .with_single_cert(vec![cert_der.clone()], key_der)
        .expect("server config");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let handle = thread::spawn(move || {
        let (mut sock, _) = listener.accept().map_err(|e| e.to_string())?;
        let mut conn = ServerConnection::new(Arc::new(config)).map_err(|e| e.to_string())?;
        while conn.is_handshaking() {
            conn.complete_io(&mut sock).map_err(|e| e.to_string())?;
        }
        let name = conn
            .negotiated_key_exchange_group()
            .map(|g| format!("{:?}", g.name()))
            .ok_or("no group")?;
        // Drain the client's byte so it can finish cleanly.
        let mut tls = rustls::Stream::new(&mut conn, &mut sock);
        let mut buf = [0_u8; 1];
        let _ = tls.read(&mut buf);
        let _ = tls.write_all(b"k");
        Ok(name)
    });
    (addr, cert_der, handle)
}

fn client_config(
    provider: CryptoProvider,
    trust: rustls::pki_types::CertificateDer<'static>,
) -> Arc<ClientConfig> {
    let mut roots = RootCertStore::empty();
    roots.add(trust).expect("root");
    Arc::new(
        ClientConfig::builder_with_provider(Arc::new(provider))
            .with_safe_default_protocol_versions()
            .expect("versions")
            .with_root_certificates(roots)
            .with_no_client_auth(),
    )
}

fn connect(addr: std::net::SocketAddr, config: Arc<ClientConfig>) -> Result<(), String> {
    let mut sock = TcpStream::connect(addr).map_err(|e| e.to_string())?;
    let name = ServerName::try_from("localhost").expect("name");
    let mut conn = ClientConnection::new(config, name).map_err(|e| e.to_string())?;
    let mut tls = rustls::Stream::new(&mut conn, &mut sock);
    tls.write_all(b"x").map_err(|e| e.to_string())?;
    let mut buf = [0_u8; 1];
    tls.read_exact(&mut buf).map_err(|e| e.to_string())
}

#[test]
fn policy_groups_are_mlkem1024_then_hybrid_then_classical_then_nist() {
    assert_eq!(
        group_ids(&kx_groups()),
        group_ids(&[
            aws_lc_rs::kx_group::MLKEM1024,
            aws_lc_rs::kx_group::X25519MLKEM768,
            aws_lc_rs::kx_group::X25519,
            aws_lc_rs::kx_group::SECP256R1,
            aws_lc_rs::kx_group::SECP384R1,
        ])
    );
    assert_eq!(group_ids(&provider().kx_groups), group_ids(&kx_groups()));
}

#[test]
fn client_negotiates_mlkem1024_with_an_mlkem1024_only_server() {
    let (addr, cert, server) = spawn_server(vec![aws_lc_rs::kx_group::MLKEM1024]);
    connect(addr, client_config(provider(), cert)).expect("client handshake");
    assert_eq!(
        server.join().expect("server thread").as_deref(),
        Ok("MLKEM1024")
    );
}

#[test]
fn client_falls_back_to_x25519_for_a_classical_only_third_party() {
    let (addr, cert, server) = spawn_server(vec![aws_lc_rs::kx_group::X25519]);
    connect(addr, client_config(provider(), cert)).expect("client handshake");
    assert_eq!(
        server.join().expect("server thread").as_deref(),
        Ok("X25519")
    );
}

#[test]
fn client_reaches_a_server_that_offers_only_a_nist_curve() {
    for (group, name) in [
        (aws_lc_rs::kx_group::SECP256R1, "secp256r1"),
        (aws_lc_rs::kx_group::SECP384R1, "secp384r1"),
    ] {
        let (addr, cert, server) = spawn_server(vec![group]);
        connect(addr, client_config(provider(), cert)).expect("client handshake");
        assert_eq!(server.join().expect("server thread").as_deref(), Ok(name));
    }
}

#[test]
fn a_classical_only_client_cannot_reach_an_mlkem1024_only_server() {
    // Control: proves the server really is restricted, so the positive test above is meaningful.
    let (addr, cert, server) = spawn_server(vec![aws_lc_rs::kx_group::MLKEM1024]);
    let classical = CryptoProvider {
        kx_groups: vec![aws_lc_rs::kx_group::X25519],
        ..aws_lc_rs::default_provider()
    };
    assert!(connect(addr, client_config(classical, cert)).is_err());
    assert!(server.join().expect("server thread").is_err());
}

#[test]
fn ensure_default_installs_the_policy_provider_once() {
    ensure_default().expect("first call");
    ensure_default().expect("idempotent");
    let installed = installed().expect("process default");
    assert_eq!(group_ids(&installed.kx_groups), group_ids(&kx_groups()));
}

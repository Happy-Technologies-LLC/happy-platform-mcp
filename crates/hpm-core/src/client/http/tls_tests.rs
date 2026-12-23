//! The production transport negotiates the PQC key exchange (HAP-3277): against a loopback TLS 1.3
//! server that offers ONLY ML-KEM-1024, `ReqwestTransport` completes a handshake and an HTTP
//! round trip, and the server records that `MLKEM1024` was the group it negotiated.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::thread;

use rustls::crypto::{CryptoProvider, SupportedKxGroup, aws_lc_rs};
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::{ServerConfig, ServerConnection};

use super::*;

/// Serves one HTTP/1.1 200 over TLS 1.3 restricted to `groups`; the join handle yields the
/// negotiated key-exchange group, or the handshake error.
fn spawn_tls_server(
    groups: Vec<&'static dyn SupportedKxGroup>,
) -> (
    u16,
    reqwest::Certificate,
    thread::JoinHandle<Result<String, String>>,
) {
    let key = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).expect("cert");
    let root = reqwest::Certificate::from_der(key.cert.der()).expect("root");
    let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.signing_key.serialize_der()));
    let provider = CryptoProvider {
        kx_groups: groups,
        ..aws_lc_rs::default_provider()
    };
    let config = ServerConfig::builder_with_provider(Arc::new(provider))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .expect("versions")
        .with_no_client_auth()
        .with_single_cert(vec![key.cert.der().clone()], key_der)
        .expect("server config");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let handle = thread::spawn(move || {
        let (mut sock, _) = listener.accept().map_err(|e| e.to_string())?;
        let mut conn = ServerConnection::new(Arc::new(config)).map_err(|e| e.to_string())?;
        while conn.is_handshaking() {
            conn.complete_io(&mut sock).map_err(|e| e.to_string())?;
        }
        let group = conn
            .negotiated_key_exchange_group()
            .map(|g| format!("{:?}", g.name()))
            .ok_or("no key-exchange group negotiated")?;
        let mut tls = rustls::Stream::new(&mut conn, &mut sock);
        let mut request = [0_u8; 1024];
        let _ = tls.read(&mut request);
        tls.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok")
            .map_err(|e| e.to_string())?;
        tls.conn.send_close_notify();
        let _ = tls.flush();
        Ok(group)
    });
    (port, root, handle)
}

#[tokio::test]
async fn reqwest_transport_negotiates_mlkem1024_with_an_mlkem1024_only_server() {
    let (port, root, server) = spawn_tls_server(vec![aws_lc_rs::kx_group::MLKEM1024]);
    let transport = ReqwestTransport::build(Some(root)).expect("transport");
    let response = transport
        .send(HttpRequest::new(
            Method::Get,
            format!("https://localhost:{port}/"),
        ))
        .await
        .expect("round trip over an ML-KEM-1024-only link");
    assert_eq!(response.status, 200);
    assert_eq!(response.body, b"ok");
    assert_eq!(
        server.join().expect("server thread").as_deref(),
        Ok("MLKEM1024")
    );
}

#[tokio::test]
async fn reqwest_transport_still_reaches_a_classical_only_third_party() {
    let (port, root, server) = spawn_tls_server(vec![aws_lc_rs::kx_group::X25519]);
    let transport = ReqwestTransport::build(Some(root)).expect("transport");
    let response = transport
        .send(HttpRequest::new(
            Method::Get,
            format!("https://localhost:{port}/"),
        ))
        .await
        .expect("classical fallback");
    assert_eq!(response.status, 200);
    assert_eq!(
        server.join().expect("server thread").as_deref(),
        Ok("X25519")
    );
}

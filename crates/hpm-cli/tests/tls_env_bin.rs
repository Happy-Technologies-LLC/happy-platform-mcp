//! The TLS environment variables as the real binaries read them, against a loopback ServiceNow
//! stub whose certificate is issued by a private CA.
// Process plumbing outside `#[test]` fns: failures should abort loudly.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::thread;

use base64::Engine as _;
use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
use rustls::crypto::{CryptoProvider, SupportedKxGroup, aws_lc_rs};
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::{ServerConfig, ServerConnection};
use serde_json::{Value, json};

const MARKER: &str = "record-behind-private-ca";

/// A TLS stub speaking only `groups`; writes its CA to `ca.pem` in `dir`. Returns the port. The
/// accept thread lives until the test process exits.
fn spawn_stub(dir: &Path, groups: Vec<&'static dyn SupportedKxGroup>) -> u16 {
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca_key = KeyPair::generate().unwrap();
    let ca = ca_params.self_signed(&ca_key).unwrap();
    let issuer = Issuer::new(ca_params, ca_key);
    let leaf_key = KeyPair::generate().unwrap();
    let leaf = CertificateParams::new(vec!["localhost".to_owned()])
        .unwrap()
        .signed_by(&leaf_key, &issuer)
        .unwrap();
    std::fs::write(
        dir.join("ca.pem"),
        format!(
            "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
            base64::engine::general_purpose::STANDARD.encode(ca.der())
        ),
    )
    .unwrap();

    let provider = CryptoProvider {
        kx_groups: groups,
        ..aws_lc_rs::default_provider()
    };
    let config = Arc::new(
        ServerConfig::builder_with_provider(Arc::new(provider))
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![leaf.der().clone()],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_key.serialize_der())),
            )
            .unwrap(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for sock in listener.incoming() {
            let mut sock = sock.unwrap();
            let mut conn = ServerConnection::new(config.clone()).unwrap();
            let mut tls = rustls::Stream::new(&mut conn, &mut sock);
            let mut request = [0_u8; 4096];
            // A client that refuses the certificate or the groups ends here.
            if tls.read(&mut request).is_err() {
                continue;
            }
            let body = json!({"result": [{"sys_id": "0".repeat(32), "name": MARKER}]}).to_string();
            let _ = write!(
                tls,
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
                 connection: close\r\n\r\n{body}",
                body.len()
            );
            tls.conn.send_close_notify();
            let _ = tls.flush();
        }
    });
    port
}

fn command(exe: &str, dir: &Path, vars: &[(&str, &str)]) -> Command {
    let mut cmd = Command::new(exe);
    cmd.env_clear();
    for keep in ["PATH", "SystemRoot", "SYSTEMROOT", "TEMP", "TMP"] {
        if let Some(v) = std::env::var_os(keep) {
            cmd.env(keep, v);
        }
    }
    cmd.current_dir(dir)
        .env("HOME", dir)
        .env("USERPROFILE", dir)
        .env("HAPPY_CONFIG_PATH", dir.join("instances.json"))
        .envs(vars.iter().copied())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

/// One `SN-Query-Table` call through the stdio binary; returns the tool text and stderr.
fn query(dir: &Path, port: u16, vars: &[(&str, &str)]) -> (String, String) {
    let url = format!("https://localhost:{port}");
    let mut all = vec![
        ("SERVICENOW_INSTANCE_URL", url.as_str()),
        ("SERVICENOW_USERNAME", "u"),
        ("SERVICENOW_PASSWORD", "p"),
    ];
    all.extend_from_slice(vars);
    let mut child = command(env!("CARGO_BIN_EXE_happy-platform-mcp"), dir, &all)
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for message in [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
            "protocolVersion":"2025-06-18","capabilities":{},
            "clientInfo":{"name":"t","version":"0"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{
            "name":"SN-Query-Table","arguments":{"table_name":"sys_user","limit":1}}}),
    ] {
        writeln!(stdin, "{message}").unwrap();
    }
    let text = BufReader::new(child.stdout.take().unwrap())
        .lines()
        .map(|line| serde_json::from_str::<Value>(&line.unwrap()).unwrap())
        .find(|reply| reply["id"] == 2)
        .map(|reply| reply["result"].to_string());
    drop(stdin);
    let stderr = String::from_utf8_lossy(&child.wait_with_output().unwrap().stderr).into_owned();
    (
        text.unwrap_or_else(|| panic!("no tool result; stderr: {stderr}")),
        stderr,
    )
}

#[test]
fn a_private_ca_is_trusted_only_when_a_variable_names_it() {
    let dir = tempfile::tempdir().unwrap();
    let port = spawn_stub(dir.path(), aws_lc_rs::default_provider().kx_groups);
    let ca = dir.path().join("ca.pem");
    let ca = ca.to_str().unwrap();

    for vars in [
        &[][..],
        // Blank means unset.
        &[("NODE_EXTRA_CA_CERTS", "  "), ("SSL_CERT_FILE", "")],
    ] {
        let (text, stderr) = query(dir.path(), port, vars);
        assert!(text.contains("UnknownIssuer"), "{vars:?}: {text}");
        assert!(!stderr.contains("cannot load"), "{vars:?}: {stderr}");
    }
    for var in ["NODE_EXTRA_CA_CERTS", "SSL_CERT_FILE"] {
        let (text, stderr) = query(dir.path(), port, &[(var, ca)]);
        assert!(text.contains(MARKER), "{var}: {text}\n{stderr}");
        assert!(!stderr.contains(var), "{stderr}");
    }
}

#[test]
fn an_unusable_ca_file_is_named_once_and_does_not_hide_the_other_variable() {
    let dir = tempfile::tempdir().unwrap();
    let port = spawn_stub(dir.path(), aws_lc_rs::default_provider().kx_groups);
    let ca = dir.path().join("ca.pem");
    let missing = dir.path().join("missing.pem");
    let empty = dir.path().join("not-a-cert.pem");
    std::fs::write(&empty, "no certificate here\n").unwrap();

    for bad in [&missing, &empty] {
        let bad = bad.to_str().unwrap();
        let (text, stderr) = query(
            dir.path(),
            port,
            &[
                ("NODE_EXTRA_CA_CERTS", bad),
                ("SSL_CERT_FILE", ca.to_str().unwrap()),
            ],
        );
        assert!(text.contains(MARKER), "{text}\n{stderr}");
        let warnings: Vec<&str> = stderr.lines().filter(|l| l.contains(bad)).collect();
        assert_eq!(warnings.len(), 1, "{stderr}");
        assert!(
            warnings[0].contains("cannot load NODE_EXTRA_CA_CERTS file"),
            "{stderr}"
        );
    }
}

#[test]
fn a_p256_only_server_is_reached_without_tls_groups() {
    let dir = tempfile::tempdir().unwrap();
    let port = spawn_stub(dir.path(), vec![aws_lc_rs::kx_group::SECP256R1]);
    let ca = dir.path().join("ca.pem");
    let (text, stderr) = query(
        dir.path(),
        port,
        &[("NODE_EXTRA_CA_CERTS", ca.to_str().unwrap())],
    );
    assert!(text.contains(MARKER), "{text}\n{stderr}");
}

/// 6.2.0 `TLS_GROUPS`: the binaries offer exactly the listed groups.
#[test]
fn tls_groups_replaces_the_offered_groups() {
    let dir = tempfile::tempdir().unwrap();
    let port = spawn_stub(dir.path(), vec![aws_lc_rs::kx_group::SECP256R1]);
    let ca = dir.path().join("ca.pem");
    let ca = ("NODE_EXTRA_CA_CERTS", ca.to_str().unwrap());

    let (text, stderr) = query(dir.path(), port, &[ca, ("TLS_GROUPS", "MLKEM1024:P-256")]);
    assert!(text.contains(MARKER), "{text}\n{stderr}");
    assert!(!stderr.contains("TLS_GROUPS"), "{stderr}");

    let (text, stderr) = query(dir.path(), port, &[ca, ("TLS_GROUPS", "X25519")]);
    assert!(text.contains("HandshakeFailure"), "{text}");
    assert!(
        stderr.contains("TLS_GROUPS \"X25519\" has no ML-KEM group"),
        "{stderr}"
    );
}

#[test]
fn an_unknown_tls_group_stops_every_binary_at_startup() {
    let dir = tempfile::tempdir().unwrap();
    for (exe, args) in [
        (env!("CARGO_BIN_EXE_happy-platform-mcp"), &[][..]),
        (
            env!("CARGO_BIN_EXE_happy-platform-mcp"),
            &["instance", "list"],
        ),
        (env!("CARGO_BIN_EXE_servicenow-mcp-server"), &[]),
        (env!("CARGO_BIN_EXE_happy-platform-mcp-http"), &[]),
    ] {
        let output = command(exe, dir.path(), &[("TLS_GROUPS", "X25519:Kyber")])
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{exe} {args:?}: {stderr}");
        assert!(
            stderr.contains("unknown group \"Kyber\""),
            "{exe} {args:?}: {stderr}"
        );
    }
}

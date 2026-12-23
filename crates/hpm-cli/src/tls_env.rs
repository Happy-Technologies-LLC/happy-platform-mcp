//! TLS settings the binaries take from the process environment. Only the composition roots
//! ([`crate::cli::main`] and [`crate::http::main`]) call this: the library crates read none of
//! these variables, so a program that embeds them is not affected. A `.env` file cannot set them.

use std::path::Path;

use rustls::RootCertStore;
use rustls::crypto::{SupportedKxGroup, aws_lc_rs::kx_group};
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;

use crate::NAME;

/// PEM files whose certificates are ADDED to the built-in roots. `NODE_EXTRA_CA_CERTS` is what
/// 6.x (Node) users already set; `SSL_CERT_FILE` is the OpenSSL name.
const CA_FILE_VARS: [&str; 2] = ["NODE_EXTRA_CA_CERTS", "SSL_CERT_FILE"];

/// The names [`group`] accepts, for the startup error.
const GROUP_NAMES: &str =
    "MLKEM1024, X25519MLKEM768, SecP256r1MLKEM768, MLKEM768, X25519, P-256, P-384";

/// Call once, before the first client is built. Warnings are printed to stderr; an unusable
/// `TLS_GROUPS` is returned for the caller to refuse to start with.
pub(crate) fn apply_process_env() -> Result<(), String> {
    apply_tls_groups()?;
    let mut roots = Vec::new();
    for var in CA_FILE_VARS {
        let Some(value) = std::env::var_os(var) else {
            continue;
        };
        if value.to_str().is_some_and(|v| v.trim().is_empty()) {
            continue;
        }
        // A file that cannot be used is a warning for both variables, not a startup error: both
        // are often set machine-wide for other programs (6.x only warned about the first and did
        // not read the second), and they only ADD trust, so skipping one never accepts a
        // certificate that would otherwise be refused.
        let path = Path::new(&value);
        match read_roots(path) {
            Ok((found, refused)) => {
                if refused > 0 {
                    eprintln!(
                        "{NAME}: {var} file {}: skipped {refused} certificate(s) that cannot be \
                         used as a certificate authority.",
                        path.display()
                    );
                }
                roots.extend(found);
            }
            Err(why) => eprintln!(
                "{NAME}: cannot load {var} file {}: {why}. Its certificates are not trusted.",
                path.display()
            ),
        }
    }
    if !roots.is_empty() {
        hpm_tls::add_root_certificates(roots);
    }
    Ok(())
}

/// 6.2.0 `TLS_GROUPS` (`src/tls-groups.js`): replaces the default key-exchange list.
fn apply_tls_groups() -> Result<(), String> {
    let value = std::env::var_os("TLS_GROUPS").unwrap_or_default();
    let list = value.to_string_lossy();
    let list = list.trim();
    if list.is_empty() {
        return Ok(());
    }
    let groups = parse_groups(list)?;
    if !list.to_ascii_lowercase().contains("mlkem") {
        eprintln!(
            "{NAME}: TLS_GROUPS \"{list}\" has no ML-KEM group; TLS key exchange stays classical."
        );
    }
    hpm_tls::ensure_default_with(groups).map_err(|e| e.to_string())
}

/// A colon-separated list of OpenSSL group names, in preference order; repeats are dropped.
fn parse_groups(list: &str) -> Result<Vec<&'static dyn SupportedKxGroup>, String> {
    let mut groups: Vec<&'static dyn SupportedKxGroup> = Vec::new();
    for name in list.split(':') {
        let group = group(name).ok_or_else(|| {
            format!(
                "invalid TLS_GROUPS \"{list}\": unknown group \"{name}\" (supported: {GROUP_NAMES})"
            )
        })?;
        if !groups.iter().any(|g| g.name() == group.name()) {
            groups.push(group);
        }
    }
    Ok(groups)
}

/// OpenSSL's names (any case, as OpenSSL takes them) for the groups aws-lc-rs offers in rustls.
fn group(name: &str) -> Option<&'static dyn SupportedKxGroup> {
    Some(match name.to_ascii_lowercase().as_str() {
        "mlkem1024" => kx_group::MLKEM1024,
        "x25519mlkem768" => kx_group::X25519MLKEM768,
        "secp256r1mlkem768" => kx_group::SECP256R1MLKEM768,
        "mlkem768" => kx_group::MLKEM768,
        "x25519" => kx_group::X25519,
        "p-256" | "prime256v1" | "secp256r1" => kx_group::SECP256R1,
        "p-384" | "secp384r1" => kx_group::SECP384R1,
        _ => return None,
    })
}

/// The certificates of a PEM file that rustls accepts as trust anchors, and how many it refused.
/// Checked here because one bad anchor would otherwise make every client fail to build.
fn read_roots(path: &Path) -> Result<(Vec<reqwest::Certificate>, usize), String> {
    let pem = std::fs::read(path).map_err(|e| e.to_string())?;
    let mut store = RootCertStore::empty();
    let mut roots = Vec::new();
    let mut refused = 0;
    for der in CertificateDer::pem_slice_iter(&pem) {
        let der = der.map_err(|e| format!("invalid PEM: {e}"))?;
        let root = reqwest::Certificate::from_der(&der).map_err(|e| e.to_string())?;
        match store.add(der) {
            Ok(()) => roots.push(root),
            Err(_) => refused += 1,
        }
    }
    if roots.is_empty() {
        return Err("it holds no usable PEM certificate".to_owned());
    }
    Ok((roots, refused))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &str) -> Result<Vec<String>, String> {
        parse_groups(list).map(|g| g.iter().map(|g| format!("{:?}", g.name())).collect())
    }

    #[test]
    fn openssl_names_keep_their_order_and_repeats_are_dropped() {
        assert_eq!(
            names("prime256v1:MLKEM1024:x25519mlkem768:P-256:secp384r1").unwrap(),
            ["secp256r1", "MLKEM1024", "X25519MLKEM768", "secp384r1",]
        );
        assert!(parse_groups(GROUP_NAMES.replace(", ", ":").as_str()).is_ok());
    }

    #[test]
    fn an_unknown_or_empty_name_is_refused_by_name() {
        for (list, bad) in [("X25519:MLKEM2048", "MLKEM2048"), ("X25519:", "")] {
            let error = names(list).unwrap_err();
            assert!(
                error.contains(&format!("unknown group \"{bad}\"")),
                "{error}"
            );
        }
    }
}

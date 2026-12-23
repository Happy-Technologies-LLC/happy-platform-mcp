//! TLS settings the binaries take from the process environment. Only the composition roots
//! ([`crate::cli::main`] and [`crate::http::main`]) call this: the library crates read none of
//! these variables, so a program that embeds them is not affected. A `.env` file cannot set them.

use std::path::Path;

use rustls::RootCertStore;
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;

use crate::NAME;

/// PEM files whose certificates are ADDED to the built-in roots. `NODE_EXTRA_CA_CERTS` is what
/// 6.x (Node) users already set; `SSL_CERT_FILE` is the OpenSSL name.
const CA_FILE_VARS: [&str; 2] = ["NODE_EXTRA_CA_CERTS", "SSL_CERT_FILE"];

/// Call once, before the first client is built. Problems are printed to stderr.
pub(crate) fn apply_process_env() {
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

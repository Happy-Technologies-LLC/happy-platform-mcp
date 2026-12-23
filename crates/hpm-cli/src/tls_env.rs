//! TLS settings the binaries take from the process environment. Only the composition roots
//! ([`crate::cli::main`] and [`crate::http::main`]) call this: the library crates read none of
//! these variables, so a program that embeds them is not affected. A `.env` file cannot set them.

use std::path::Path;

use rustls::RootCertStore;
use rustls::crypto::{SupportedKxGroup, aws_lc_rs::kx_group};
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;
use x509_parser::certificate::X509Certificate;
use x509_parser::prelude::FromDer;
use x509_parser::x509::X509Version;

use crate::NAME;

/// PEM files whose CA certificates are ADDED to the built-in roots. `NODE_EXTRA_CA_CERTS` is what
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
            Ok(file) => {
                let shown = path.display();
                for subject in &file.not_ca {
                    eprintln!(
                        "{NAME}: {var} file {shown}: skipped {subject:?}: it is not a CA \
                         certificate."
                    );
                }
                if file.unusable > 0 {
                    eprintln!(
                        "{NAME}: {var} file {shown}: skipped {} certificate block(s) that are \
                         malformed or cannot be used.",
                        file.unusable
                    );
                }
                if file.unread > 0 {
                    eprintln!(
                        "{NAME}: {var} file {shown}: did not read {} certificate(s): each \
                         \"-----BEGIN CERTIFICATE-----\" must start its own line.",
                        file.unread
                    );
                }
                if file.roots.is_empty()
                    && file.not_ca.is_empty()
                    && file.unusable == 0
                    && file.unread == 0
                {
                    eprintln!(
                        "{NAME}: cannot load {var} file {shown}: it holds no PEM certificate. Its \
                         certificates are not trusted."
                    );
                }
                roots.extend(file.roots);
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

/// What one CA file yields.
#[derive(Default)]
struct CaFile {
    roots: Vec<reqwest::Certificate>,
    /// Subjects of the certificates left out because they are not CA certificates.
    not_ca: Vec<String>,
    /// Malformed PEM blocks, and certificates that cannot be parsed or used.
    unusable: usize,
    /// `BEGIN CERTIFICATE` markers that started no block, so their certificates were not seen:
    /// the PEM reader needs each at the start of a line.
    unread: usize,
}

/// The CA certificates of a PEM file. rustls does not look at basicConstraints on a trust anchor,
/// so a server certificate listed here would be able to sign for every host: only [`is_ca`]
/// certificates are kept. Each anchor is also checked, because one bad one would otherwise make
/// every client fail to build.
fn read_roots(path: &Path) -> Result<CaFile, String> {
    let pem = without_line_boms(&std::fs::read(path).map_err(|e| e.to_string())?);
    let mut store = RootCertStore::empty();
    let mut file = CaFile::default();
    let mut blocks = 0;
    for der in CertificateDer::pem_slice_iter(&pem) {
        blocks += 1;
        // The iterator resumes after a malformed block, so the other certificates still count.
        let Ok(der) = der else {
            file.unusable += 1;
            continue;
        };
        match X509Certificate::from_der(&der) {
            Ok((_, cert)) if is_ca(&cert) => {}
            Ok((_, cert)) => {
                file.not_ca.push(cert.subject().to_string());
                continue;
            }
            Err(_) => {
                file.unusable += 1;
                continue;
            }
        }
        let root = reqwest::Certificate::from_der(&der).map_err(|e| e.to_string())?;
        match store.add(der) {
            Ok(()) => file.roots.push(root),
            Err(_) => file.unusable += 1,
        }
    }
    const BEGIN: &[u8] = b"-----BEGIN CERTIFICATE-----";
    let markers = pem.windows(BEGIN.len()).filter(|w| *w == BEGIN).count();
    file.unread = markers.saturating_sub(blocks);
    Ok(file)
}

/// `pem` without the UTF-8 byte-order marks that start a line (an editor's, or one per joined
/// file): the PEM reader does not see a `-----BEGIN` behind one.
fn without_line_boms(pem: &[u8]) -> Vec<u8> {
    pem.split_inclusive(|byte| matches!(byte, b'\n' | b'\r'))
        .flat_map(|line| line.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(line))
        .copied()
        .collect()
}

/// basicConstraints CA:TRUE, or a self-signed X.509 v1 certificate (old corporate roots). A
/// keyUsage without keyCertSign rules a certificate out. This is stricter than OpenSSL's
/// `X509_check_ca`, which also accepts a v3 certificate that has keyCertSign and no
/// basicConstraints.
fn is_ca(cert: &X509Certificate<'_>) -> bool {
    let may_sign = cert
        .key_usage()
        .is_ok_and(|usage| usage.is_none_or(|usage| usage.value.key_cert_sign()));
    may_sign
        && match cert.basic_constraints() {
            Ok(Some(constraints)) => constraints.value.ca,
            Ok(None) => {
                cert.version() == X509Version::V1
                    && cert.subject().as_raw() == cert.issuer().as_raw()
            }
            Err(_) => false,
        }
}

#[cfg(test)]
mod tests {
    use base64::Engine as _;
    use rcgen::{
        BasicConstraints, CertificateParams, DistinguishedName, DnType, IsCa, KeyPair,
        KeyUsagePurpose,
    };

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

    fn pem(der: &[u8]) -> String {
        format!(
            "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
            base64::engine::general_purpose::STANDARD.encode(der)
        )
    }

    fn certificate(name: &str, is_ca: IsCa, usages: &[KeyUsagePurpose]) -> String {
        let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
        params.distinguished_name = DistinguishedName::new();
        params.distinguished_name.push(DnType::CommonName, name);
        params.is_ca = is_ca;
        params.key_usages = usages.to_vec();
        pem(params
            .self_signed(&KeyPair::generate().unwrap())
            .unwrap()
            .der())
    }

    fn ca(name: &str) -> String {
        certificate(name, ca_true(), &[])
    }

    fn read(text: &str) -> CaFile {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ca.pem");
        std::fs::write(&path, text).unwrap();
        read_roots(&path).unwrap()
    }

    #[test]
    fn a_byte_order_mark_hides_no_certificate() {
        let (one, two) = (ca("one"), ca("two"));
        for (text, expected) in [
            (format!("\u{feff}{one}"), 1),
            (format!("\u{feff}{one}{two}"), 2),
            (format!("{one}\u{feff}{two}"), 2),
            (format!("{one}\u{feff}{two}").replace('\n', "\r\n"), 2),
        ] {
            let file = read(&text);
            assert_eq!(file.roots.len(), expected, "{text:?}");
            assert_eq!(file.unusable, 0, "{text:?}");
        }
    }

    #[test]
    fn a_malformed_block_costs_only_itself() {
        let good = ca("good");
        let bad = "-----BEGIN CERTIFICATE-----\n!!not base64!!\n-----END CERTIFICATE-----\n";
        let not_der = pem(b"not a certificate");
        let truncated = &good[..good.len() / 2];
        for (text, unusable) in [
            (format!("{bad}{good}{bad}"), 2),
            (format!("{not_der}{good}"), 1),
            (format!("{good}{truncated}"), 1),
        ] {
            let file = read(&text);
            assert_eq!(file.roots.len(), 1, "{text:?}");
            assert_eq!(file.unusable, unusable, "{text:?}");
        }
    }

    #[test]
    fn only_ca_certificates_are_kept() {
        let signing = [KeyUsagePurpose::KeyCertSign];
        let serving = [KeyUsagePurpose::DigitalSignature];
        let constrained = IsCa::Ca(BasicConstraints::Constrained(0));
        let file = read(
            &[
                certificate("no extensions", IsCa::NoCa, &[]),
                certificate("ca false", IsCa::ExplicitNoCa, &[]),
                certificate("signing without constraints", IsCa::NoCa, &signing),
                certificate("ca that may not sign", ca_true(), &serving),
                certificate("signing ca", constrained, &signing),
            ]
            .concat(),
        );
        assert_eq!(file.roots.len(), 1);
        assert_eq!(
            file.not_ca,
            [
                "CN=no extensions",
                "CN=ca false",
                "CN=signing without constraints",
                "CN=ca that may not sign",
            ]
        );
    }

    fn ca_true() -> IsCa {
        IsCa::Ca(BasicConstraints::Unconstrained)
    }
}

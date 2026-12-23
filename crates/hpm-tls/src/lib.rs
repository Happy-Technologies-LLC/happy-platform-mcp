//! TLS key-exchange policy of happy-platform-mcp (PQC migration, HAP-3277).
//!
//! Every outbound TLS client in this workspace is reqwest on rustls. reqwest is built with the
//! `*-no-provider` feature, so it takes whatever rustls crypto provider is the process default.
//! This crate builds that provider and installs it once: the `aws-lc-rs` provider (the `ring`
//! provider has no ML-KEM) with the key-exchange groups
//! `[MLKEM1024, X25519MLKEM768, X25519, SECP256R1, SECP384R1]` in that preference order. The hello
//! leads with an ML-KEM-1024 key share and carries an X25519 one; a server that speaks only another
//! listed group (the NIST curves are for endpoints and proxies that offer nothing else) answers
//! with a HelloRetryRequest and the handshake continues on that group. ServiceNow, GitHub (docs
//! sync) and the usage-telemetry endpoint are third parties, so the classical fallback stays until
//! the founder sets a removal date. The enterprise edition installs the same list in the same
//! process, so the two must stay identical.
//!
//! Every reqwest client is built from [`client_builder`], which installs the provider first. Without
//! a process default reqwest panics, so forgetting it fails loudly instead of silently dropping to
//! a classical group. This crate reads no environment variable and no file: a binary that wants
//! extra trust anchors passes them to [`add_root_certificates`].

use std::sync::{Arc, OnceLock};

use rustls::crypto::{CryptoProvider, SupportedKxGroup, aws_lc_rs};

/// The policy's group list, in preference order.
pub fn kx_groups() -> Vec<&'static dyn SupportedKxGroup> {
    vec![
        aws_lc_rs::kx_group::MLKEM1024,
        aws_lc_rs::kx_group::X25519MLKEM768,
        aws_lc_rs::kx_group::X25519,
        aws_lc_rs::kx_group::SECP256R1,
        aws_lc_rs::kx_group::SECP384R1,
    ]
}

/// The aws-lc-rs provider restricted to the policy's key-exchange groups.
pub fn provider() -> CryptoProvider {
    CryptoProvider {
        kx_groups: kx_groups(),
        ..aws_lc_rs::default_provider()
    }
}

/// A rustls crypto provider other than ours was installed first, so the key-exchange policy
/// cannot be guaranteed for this process.
#[derive(Debug, thiserror::Error)]
#[error(
    "a different rustls crypto provider is already the process default (key-exchange groups: {found}); \
     expected {expected}"
)]
pub struct ProviderConflict {
    found: String,
    expected: String,
}

fn group_names(groups: &[&'static dyn SupportedKxGroup]) -> Vec<String> {
    groups
        .iter()
        .map(|group| format!("{:?}", group.name()))
        .collect()
}

/// The group names asked for by the first install, and those of the resulting process default.
static INSTALLED: OnceLock<(Vec<String>, Vec<String>)> = OnceLock::new();

fn install(groups: Vec<&'static dyn SupportedKxGroup>) -> (Vec<String>, Vec<String>) {
    let requested = group_names(&groups);
    // `Err` from install_default means a default already exists; that is fine only when it
    // carries the same groups (for example another call site beat us to it).
    let _ = CryptoProvider {
        kx_groups: groups,
        ..aws_lc_rs::default_provider()
    }
    .install_default();
    let found = CryptoProvider::get_default().map_or_else(Vec::new, |p| group_names(&p.kx_groups));
    (requested, found)
}

fn verdict(found: &[String], expected: &[String]) -> Result<(), ProviderConflict> {
    if found == expected {
        Ok(())
    } else {
        Err(ProviderConflict {
            found: format!("[{}]", found.join(", ")),
            expected: format!("[{}]", expected.join(", ")),
        })
    }
}

/// Install the policy provider as the rustls process default, once per process. Idempotent and
/// thread-safe. Fails only when something else installed a different provider first; after
/// [`ensure_default_with`] the groups chosen there are the policy.
pub fn ensure_default() -> Result<(), ProviderConflict> {
    let (requested, found) = INSTALLED.get_or_init(|| install(kx_groups()));
    verdict(found, requested)
}

/// [`ensure_default`] with an operator's group list in place of the policy's, for a binary's
/// composition root: call it before anything else installs a provider. Fails when the process
/// default already has other groups.
pub fn ensure_default_with(
    groups: Vec<&'static dyn SupportedKxGroup>,
) -> Result<(), ProviderConflict> {
    let expected = group_names(&groups);
    let (_, found) = INSTALLED.get_or_init(|| install(groups));
    verdict(found, &expected)
}

static EXTRA_ROOTS: OnceLock<Vec<reqwest::Certificate>> = OnceLock::new();

/// Trust `roots` in addition to the built-in webpki roots in every client [`client_builder`] builds
/// from now on. For a binary's composition root, before its first client; only the first call takes
/// effect. A process that never calls it trusts the built-in roots only.
pub fn add_root_certificates(roots: Vec<reqwest::Certificate>) {
    let _ = EXTRA_ROOTS.set(roots);
}

/// The builder every outbound client of this workspace starts from: the policy provider is the
/// process default and the [`add_root_certificates`] anchors are trusted.
pub fn client_builder() -> Result<reqwest::ClientBuilder, ProviderConflict> {
    ensure_default()?;
    Ok(EXTRA_ROOTS
        .get()
        .into_iter()
        .flatten()
        .fold(reqwest::Client::builder(), |builder, root| {
            builder.add_root_certificate(root.clone())
        }))
}

/// The installed process default; for tests and diagnostics.
pub fn installed() -> Option<Arc<CryptoProvider>> {
    CryptoProvider::get_default().cloned()
}

#[cfg(test)]
mod tests;

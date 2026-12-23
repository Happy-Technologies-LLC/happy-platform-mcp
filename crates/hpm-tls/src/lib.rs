//! TLS key-exchange policy of happy-platform-mcp (PQC migration, HAP-3277).
//!
//! Every outbound TLS client in this workspace is reqwest on rustls. reqwest is built with the
//! `*-no-provider` feature, so it takes whatever rustls crypto provider is the process default.
//! This crate builds that provider and installs it once: the `aws-lc-rs` provider (the `ring`
//! provider has no ML-KEM) with the key-exchange groups
//! `[MLKEM1024, X25519MLKEM768, X25519]` in that preference order. The hello then leads with an
//! ML-KEM-1024 key share; a server that only speaks a classical group answers with a
//! HelloRetryRequest and the handshake continues on X25519. ServiceNow, GitHub (docs sync) and the
//! usage-telemetry endpoint are third parties, so the classical fallback stays until the founder
//! sets a removal date.
//!
//! Call [`ensure_default`] before building any reqwest client. Without a process default reqwest
//! panics, so forgetting it fails loudly instead of silently dropping to a classical group.

use std::sync::{Arc, OnceLock};

use rustls::crypto::{CryptoProvider, SupportedKxGroup, aws_lc_rs};

/// The policy's group list, in preference order.
pub fn kx_groups() -> Vec<&'static dyn SupportedKxGroup> {
    vec![
        aws_lc_rs::kx_group::MLKEM1024,
        aws_lc_rs::kx_group::X25519MLKEM768,
        aws_lc_rs::kx_group::X25519,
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
     expected [MLKEM1024, X25519MLKEM768, X25519]"
)]
pub struct ProviderConflict {
    found: String,
}

fn group_names(provider: &CryptoProvider) -> Vec<String> {
    provider
        .kx_groups
        .iter()
        .map(|group| format!("{:?}", group.name()))
        .collect()
}

static INSTALLED: OnceLock<Result<(), String>> = OnceLock::new();

/// Install the policy provider as the rustls process default, once per process. Idempotent and
/// thread-safe. Fails only when something else installed a different provider first.
pub fn ensure_default() -> Result<(), ProviderConflict> {
    INSTALLED
        .get_or_init(|| {
            let ours = provider();
            let expected = group_names(&ours);
            // `Err` from install_default means a default already exists; that is fine only when it
            // carries the same groups (for example another call site beat us to it).
            let _ = ours.install_default();
            let found = CryptoProvider::get_default().map_or_else(Vec::new, |p| group_names(p));
            if found == expected {
                Ok(())
            } else {
                Err(format!("{found:?}"))
            }
        })
        .clone()
        .map_err(|found| ProviderConflict { found })
}

/// The installed process default; for tests and diagnostics.
pub fn installed() -> Option<Arc<CryptoProvider>> {
    CryptoProvider::get_default().cloned()
}

#[cfg(test)]
mod tests;

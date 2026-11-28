//! HTTP authentication: the pluggable [`HttpAuthenticator`] seam, its single-user
//! static bearer implementation, and the per-peer authentication-failure limiter
//! (6.2.0 `validateApiToken`, `bearerMatches`, `createAuthFailureLimiter`).

use std::collections::VecDeque;
use std::fmt;
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use hpm_types::BoxFut;
use hpm_types::context::{ClientIdentity, Principal, VerifiedHttpIdentity};

use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use super::limits::ConfigError;

/// What an [`HttpAuthenticator`] sees of a request. The front guard has already
/// passed the Host and Origin checks; no body has been read. The failure limiter
/// has not run: a request that authenticates is never refused by it.
#[derive(Clone, Copy, Debug)]
pub struct AuthRequest<'a> {
    pub headers: &'a HeaderMap,
    pub method: &'a Method,
    pub path: &'a str,
    /// Socket peer address (forwarding headers are never consulted).
    pub peer: IpAddr,
}

/// A refusal. The front guard answers `status` with a JSON error body and this
/// `WWW-Authenticate` value.
#[derive(Clone, Debug)]
pub struct AuthChallenge {
    /// 401 or 403 (503 for fail-closed).
    pub status: StatusCode,
    pub www_authenticate: HeaderValue,
    /// Whether the refusal counts toward the per-peer failure limiter. Set it only
    /// for a credential that could be a guess (one presented and not recognised):
    /// not for a missing or non-bearer credential, nor for an expired, revoked or
    /// disabled-principal one (build such a challenge with `counts_as_failure: false`
    /// and keep `error="invalid_token"`, RFC 6750 §3.1), nor for 403 and 503. A
    /// counted refusal is answered 429 instead of the challenge once the peer's
    /// budget is spent.
    pub counts_as_failure: bool,
}

impl AuthChallenge {
    /// 401 with a bare `Bearer` challenge, or `Bearer resource_metadata="<url>"`
    /// when a protected-resource metadata URL is configured. Counts as a failure:
    /// use it when a credential was presented and rejected.
    pub fn unauthorized(resource_metadata: Option<&str>) -> Self {
        Self::challenge(resource_metadata, true)
    }

    /// The same 401 challenge for a request that presented no bearer credential (no
    /// `Authorization` header, another scheme such as `Basic`, or an empty `Bearer`).
    /// Does **not** count as a failure: nothing was guessed, and a client discovering
    /// the authorization server starts exactly this way, so behind a shared address
    /// such probes must not lock each other out.
    pub fn credentials_missing(resource_metadata: Option<&str>) -> Self {
        Self::challenge(resource_metadata, false)
    }

    fn challenge(resource_metadata: Option<&str>, counts_as_failure: bool) -> Self {
        let www_authenticate = resource_metadata
            .and_then(|url| {
                HeaderValue::from_str(&format!("Bearer resource_metadata=\"{url}\"")).ok()
            })
            .unwrap_or_else(|| HeaderValue::from_static("Bearer"));
        Self {
            status: StatusCode::UNAUTHORIZED,
            www_authenticate,
            counts_as_failure,
        }
    }
}

/// Authenticates every HTTP request before any body read or session allocation.
/// The returned identity is inserted into the request extensions; Streamable
/// sessions bind to its principal.
///
/// Guidance for implementors, because the per-peer failure limiter now sits behind
/// the authenticator (it only decides whether a refusal is answered 401 or 429):
///
/// - The authenticator runs for every request, including those from a peer whose
///   failure budget is spent. One that calls an identity provider per token must
///   cache rejected tokens and bound its outbound calls, or a locked peer can drive
///   unbounded IdP traffic.
/// - Count (`AuthChallenge::unauthorized`) only credentials that could be guesses.
///   Use a non-counting refusal (`AuthChallenge::credentials_missing`, or a 403/503)
///   for a missing or non-bearer credential. For an expired, revoked or
///   disabled-principal credential build an `AuthChallenge` with
///   `counts_as_failure: false` that keeps `error="invalid_token"` (RFC 6750 §3.1).
///   Otherwise, once a shared address is locked, a client whose token has expired is
///   answered 429 instead of the 401 that makes it refresh its token.
/// - An authenticator that answers a missing header with `unauthorized` keeps the
///   pre-7.2.4 accounting for it: those requests count and are limited.
pub trait HttpAuthenticator: Send + Sync {
    fn authenticate<'a>(
        &'a self,
        req: AuthRequest<'a>,
    ) -> BoxFut<'a, Result<VerifiedHttpIdentity, AuthChallenge>>;

    /// RFC 9728 body for GET /.well-known/oauth-protected-resource; None in single-user.
    fn protected_resource_metadata(&self) -> Option<serde_json::Value> {
        None
    }
}

/// The single-user authenticator: exactly one `Authorization: Bearer <token>`
/// matching [`ApiToken`], yielding [`operator_identity`]. The default of
/// [`super::HttpApp::new`].
#[derive(Clone, Debug)]
pub struct StaticBearerAuthenticator {
    token: ApiToken,
}

impl StaticBearerAuthenticator {
    pub fn new(token: ApiToken) -> Self {
        Self { token }
    }
}

impl HttpAuthenticator for StaticBearerAuthenticator {
    fn authenticate<'a>(
        &'a self,
        req: AuthRequest<'a>,
    ) -> BoxFut<'a, Result<VerifiedHttpIdentity, AuthChallenge>> {
        let result = if self.token.matches(req.headers) {
            Ok(operator_identity(&self.token))
        } else if !bearer_credential_presented(req.headers) {
            // No bearer credential was presented, so nothing was guessed: not a failure.
            Err(AuthChallenge::credentials_missing(None))
        } else {
            Err(AuthChallenge::unauthorized(None))
        };
        Box::pin(std::future::ready(result))
    }
}

/// Whether the request presents something that could be a bearer-token guess:
/// exactly one UTF-8 `Authorization` value of the form `Bearer <non-empty>`.
/// No header, another scheme (RFC 6750 §3.1: no credentials for this protection
/// space) and an empty `Bearer` carry no guess; repeated or non-UTF-8 values are
/// malformed attempts and do count.
fn bearer_credential_presented(headers: &HeaderMap) -> bool {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let (Some(value), None) = (values.next(), values.next()) else {
        return headers.contains_key(header::AUTHORIZATION);
    };
    let Ok(value) = value.to_str() else {
        return true;
    };
    match value.split_once(' ') {
        Some((scheme, token)) => scheme.eq_ignore_ascii_case("bearer") && !token.is_empty(),
        None => false,
    }
}

/// Owner decision O3 (2026-11-13): the token comes only from the process
/// environment; `.env` files are not read (6.2.0 loaded them).
const TOKEN_GUIDANCE: &str = "generate one with `openssl rand -hex 32` and set it in the process environment (.env files are not read)";

pub const API_TOKEN_CLIENT_ID: &str = "happy-mcp-api-token";

/// 32 random bytes as 64 hex or 43 canonical base64url characters.
fn well_formed(token: &str) -> bool {
    let b = token.as_bytes();
    if b.len() == 64 && b.iter().all(u8::is_ascii_hexdigit) {
        return true;
    }
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    if b.len() != 43 || !b.iter().all(|c| ALPHABET.contains(c)) {
        return false;
    }
    // 43 chars carry 258 bits; canonical encoding leaves the last 2 bits zero.
    let last = ALPHABET.iter().position(|c| *c == b[42]).unwrap_or(0);
    last & 0b11 == 0
}

/// The configured secret, held only as its SHA-256 digest (wiped on drop).
/// `Debug` never prints it.
#[derive(Clone)]
pub struct ApiToken(Zeroizing<[u8; 32]>);

impl fmt::Debug for ApiToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ApiToken(<redacted>)")
    }
}

/// Constant-time equality of two digests; `black_box` keeps the optimiser from
/// turning the fold into an early-exit compare.
fn digests_equal(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let diff = a
        .iter()
        .zip(b)
        .fold(0u8, |acc, (x, y)| acc | std::hint::black_box(x ^ y));
    std::hint::black_box(diff) == 0
}

impl ApiToken {
    pub fn parse(token: Option<&str>) -> Result<Self, ConfigError> {
        let token = token.filter(|t| !t.is_empty()).ok_or_else(|| {
            ConfigError(format!(
                "HAPPY_MCP_API_TOKEN is required for the HTTP transport; {TOKEN_GUIDANCE}"
            ))
        })?;
        if !well_formed(token) {
            return Err(ConfigError(format!(
                "HAPPY_MCP_API_TOKEN must be 32 random bytes encoded as 64 hex or 43 base64url characters; {TOKEN_GUIDANCE}"
            )));
        }
        Ok(Self(Zeroizing::new(
            Sha256::digest(token.as_bytes()).into(),
        )))
    }

    /// SHA-256 of the token: the session binding of the single-user principal.
    pub fn fingerprint(&self) -> [u8; 32] {
        *self.0
    }

    /// Exactly one `Authorization: Bearer <token>`, compared in constant time
    /// (digest against digest, so the length is fixed too).
    pub fn matches(&self, headers: &HeaderMap) -> bool {
        let mut values = headers.get_all(header::AUTHORIZATION).iter();
        let (Some(value), None) = (values.next(), values.next()) else {
            return false;
        };
        let Ok(value) = value.to_str() else {
            return false;
        };
        let Some((scheme, presented)) = value.split_once(' ') else {
            return false;
        };
        if !scheme.eq_ignore_ascii_case("bearer") || !well_formed(presented) {
            return false;
        }
        let presented: [u8; 32] = Sha256::digest(presented.as_bytes()).into();
        digests_equal(&presented, &self.0)
    }
}

/// The identity every authenticated single-user HTTP request carries. The only
/// place the single-user bearer principal is built; sessions bind to the SHA-256
/// fingerprint of the token, never the token.
pub fn operator_identity(token: &ApiToken) -> VerifiedHttpIdentity {
    VerifiedHttpIdentity::new(
        Principal::LocalBearer {
            token_fingerprint: token.fingerprint(),
        },
        ClientIdentity {
            client_id: API_TOKEN_CLIENT_ID.into(),
            verified: true,
        },
        Vec::<String>::new().into(),
    )
}

struct Entry {
    peer: String,
    window_start: Instant,
    failures: u32,
}

/// Fixed-window failure counter per remote peer, bounded in tracked peers.
pub struct AuthFailureLimiter {
    limit: u32,
    window: Duration,
    max_peers: usize,
    /// Window-start order, like the JS `Map` insertion order.
    peers: Mutex<VecDeque<Entry>>,
}

impl AuthFailureLimiter {
    pub fn new(limit: u32, window: Duration, max_peers: usize) -> Self {
        Self {
            limit,
            window,
            max_peers,
            peers: Mutex::new(VecDeque::new()),
        }
    }

    fn expired(&self, e: &Entry, now: Instant) -> bool {
        now.duration_since(e.window_start) >= self.window
    }

    pub fn size(&self) -> usize {
        self.peers.lock().map_or(0, |p| p.len())
    }

    pub fn retry_after_seconds(&self, peer: &str, now: Instant) -> Option<u64> {
        let mut peers = self.peers.lock().ok()?;
        let idx = peers.iter().position(|e| e.peer == peer)?;
        if self.expired(&peers[idx], now) {
            peers.remove(idx);
            return None;
        }
        let e = &peers[idx];
        if e.failures < self.limit {
            return None;
        }
        let left = (e.window_start + self.window).saturating_duration_since(now);
        Some(left.as_millis().div_ceil(1000).max(1) as u64)
    }

    /// `false` when the peer table is full of live windows (caller answers 429).
    pub fn record_failure(&self, peer: &str, now: Instant) -> bool {
        let Ok(mut peers) = self.peers.lock() else {
            return false;
        };
        if let Some(idx) = peers.iter().position(|e| e.peer == peer) {
            if self.expired(&peers[idx], now) {
                peers.remove(idx);
            } else {
                peers[idx].failures += 1;
                return true;
            }
        }
        if peers.len() >= self.max_peers {
            while peers.front().is_some_and(|e| self.expired(e, now)) {
                peers.pop_front();
            }
        }
        if peers.len() >= self.max_peers {
            return false;
        }
        peers.push_back(Entry {
            peer: peer.to_owned(),
            window_start: now,
            failures: 1,
        });
        true
    }

    pub fn window(&self) -> Duration {
        self.window
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    const HEX: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    // http-server.test.js 'rejects a missing or malformed API token'
    #[test]
    fn token_validation() {
        let e = ApiToken::parse(None).expect_err("missing");
        assert!(e.0.contains("HAPPY_MCP_API_TOKEN is required"));
        assert!(e.0.contains("openssl rand -hex 32"));
        for bad in [
            "short",
            &HEX[..63],
            &format!("{HEX}0"),
            &"g".repeat(64),
            &"A".repeat(42),
        ] {
            let e = ApiToken::parse(Some(bad)).expect_err(bad);
            assert!(e.0.contains("64 hex or 43 base64url"), "{bad}");
            assert!(!e.0.contains(bad), "token echoed");
        }
        ApiToken::parse(Some(HEX)).expect("hex");
        ApiToken::parse(Some(&"A".repeat(43))).expect("b64url");
        // Non-canonical trailing bits.
        ApiToken::parse(Some(&format!("{}B", "A".repeat(42)))).expect_err("noncanonical");
        assert_eq!(
            format!("{:?}", ApiToken::parse(Some(HEX)).expect("ok")),
            "ApiToken(<redacted>)"
        );
    }

    fn auth(values: &[&str]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for v in values {
            h.append(header::AUTHORIZATION, HeaderValue::from_str(v).expect("hv"));
        }
        h
    }

    // 'rejects %s credentials'
    #[test]
    fn bearer_matching() {
        let t = ApiToken::parse(Some(HEX)).expect("ok");
        assert!(t.matches(&auth(&[&format!("Bearer {HEX}")])));
        assert!(t.matches(&auth(&[&format!("bearer {HEX}")])));
        for bad in [
            String::new(),
            HEX.to_string(),
            format!("Basic {HEX}"),
            format!("Bearer {}", "f".repeat(64)),
            format!("Bearer  {HEX}"),
            format!("Bearer {HEX} "),
        ] {
            assert!(!t.matches(&auth(&[&bad])), "{bad}");
        }
        assert!(!t.matches(&auth(&[])));
        let one = format!("Bearer {HEX}");
        assert!(!t.matches(&auth(&[&one, &one])));
    }

    // 'tracks failures per peer…', 'bounds tracked peers…'
    #[test]
    fn limiter_windows_and_bounds() {
        let l = AuthFailureLimiter::new(2, Duration::from_millis(1000), 2);
        let t0 = Instant::now();
        assert_eq!(l.retry_after_seconds("a", t0), None);
        assert!(l.record_failure("a", t0));
        assert_eq!(l.retry_after_seconds("a", t0), None);
        assert!(l.record_failure("a", t0));
        assert_eq!(
            l.retry_after_seconds("a", t0 + Duration::from_millis(100)),
            Some(1)
        );
        assert_eq!(l.retry_after_seconds("b", t0), None);
        assert!(l.record_failure("b", t0));
        assert!(!l.record_failure("c", t0), "table full of live windows");
        let later = t0 + Duration::from_millis(1000);
        assert_eq!(l.retry_after_seconds("a", later), None);
        assert!(l.record_failure("c", later), "expired peers pruned");
        assert!(l.size() <= 2);
    }
}

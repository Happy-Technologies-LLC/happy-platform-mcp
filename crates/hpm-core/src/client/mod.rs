//! ServiceNow client core (ports `ServiceNowClient` of `src/servicenow-client.js`):
//! instance generations, Basic and OAuth auth (password, client_credentials,
//! refresh and authorization_code + PKCE), keychain credential references,
//! the Table API, the UI pickers and `/sys.scripts.do`.
//!
//! Every await re-checks the instance generation: a `set_instance` in between
//! fails the call with `INSTANCE_STALE_DURING_REQUEST` instead of mixing two
//! instances' credentials or responses.

use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use hpm_types::BoxFut;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;
use url::Url;
use zeroize::Zeroize;

use crate::credential::{CredentialStoreError, InstanceCredentialStore, parse_credential_ref};
use crate::keychain::{SERVICE_NAME, SecretStore, SecretStoreError};

pub mod cicd_atf;
pub mod error;
mod flight;
pub mod http;
pub mod oauth_code;
pub mod oauth_policy;
mod pickers;
mod pinned;
pub mod script_processor;
mod scripts;
#[cfg(test)]
mod tests;

pub use error::{ClientError, RawError, Redactor};
use flight::Flights;
use http::{Clock, HttpRequest, HttpResponse, HttpTransport, Method, form_encode};
use oauth_code::{AuthCodeFlow, AuthCodeFlowConfig, HttpTokenPoster, TokenPoster};
use oauth_policy::{
    MAX_URL_LENGTH, TRUSTED_OAUTH_ORIGINS_ENV, assert_approved_oauth_endpoint,
    resolve_oauth_endpoints, trim_trailing_slashes,
};
pub use pickers::{PickerChange, SessionContext};
pub use pinned::PinnedClient;
pub use scripts::{ProcessorOptions, ProcessorRun, TriggerOptions};

/// One call's progress route (6.2.0 per-request `progressContext`): the call's
/// sink plus its monotonically increasing counter. Never shared across calls.
struct CallProgress {
    sink: Arc<dyn hpm_types::context::ProgressSink>,
    last: Mutex<f64>,
}

pub const REST_USER_AGENT: &str = "axios/1.20.0";
pub const UI_USER_AGENT: &str = "ServiceNow-MCP-Client/2.0";
const REFRESH_TOKEN_IDENTITY_PREFIX: &str = "identity-v1-";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AuthType {
    #[default]
    Basic,
    OAuth,
}

impl AuthType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Basic => "basic",
            Self::OAuth => "oauth",
        }
    }
}

/// `setInstance` arguments. `password`/`client_secret` are legacy inline
/// secrets; `credential_ref` is the 6.x keychain reference (a string, or an
/// object with `password`/`clientSecret`/`passwordRef`/`clientSecretRef`).
#[derive(Clone, Default)]
pub struct InstanceConfig {
    pub url: String,
    pub name: Option<String>,
    pub username: Option<String>,
    pub password: Option<String>,
    pub auth_type: AuthType,
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    pub grant_type: Option<String>,
    pub scope: Option<String>,
    pub authorize_url: Option<String>,
    pub token_url: Option<String>,
    pub redirect_port: Option<u16>,
    pub callback_path: Option<String>,
    pub credential_ref: Option<Value>,
}

/// `Some("<redacted>")` / `None` for an optional secret in `Debug` output.
pub(crate) fn redacted<T>(value: &Option<T>) -> Option<&'static str> {
    value.as_ref().map(|_| "<redacted>")
}

impl fmt::Debug for InstanceConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InstanceConfig")
            .field("url", &self.url)
            .field("name", &self.name)
            .field("username", &self.username)
            .field("password", &redacted(&self.password))
            .field("auth_type", &self.auth_type)
            .field("client_id", &self.client_id)
            .field("client_secret", &redacted(&self.client_secret))
            .field("grant_type", &self.grant_type)
            .field("scope", &self.scope)
            .field("authorize_url", &self.authorize_url)
            .field("token_url", &self.token_url)
            .field("redirect_port", &self.redirect_port)
            .field("callback_path", &self.callback_path)
            .field("credential_ref", &redacted(&self.credential_ref))
            .finish()
    }
}

/// Injected seams. Production wires the OS keychain, reqwest and the loopback
/// browser flow; tests inject fakes.
#[derive(Clone)]
pub struct ClientDeps {
    pub transport: Arc<dyn HttpTransport>,
    pub clock: Arc<dyn Clock>,
    pub credential_store: InstanceCredentialStore,
    /// OAuth refresh tokens (`getRefreshToken`/`setRefreshToken`/`clearRefreshToken`).
    pub token_store: Arc<dyn SecretStore>,
    pub auth_flow: Arc<dyn AuthCodeFlow>,
    /// Token-endpoint POST; defaults to a no-redirect form POST over `transport`.
    pub token_poster: Option<Arc<dyn TokenPoster>>,
    pub os_user: String,
    /// Current value of [`TRUSTED_OAUTH_ORIGINS_ENV`], read at every check.
    pub trusted_origins: Arc<dyn Fn() -> Option<String> + Send + Sync>,
}

impl ClientDeps {
    pub fn env_trusted_origins() -> Arc<dyn Fn() -> Option<String> + Send + Sync> {
        Arc::new(|| std::env::var(TRUSTED_OAUTH_ORIGINS_ENV).ok())
    }

    /// Production seams: reqwest transport, system clock, the given secret store
    /// for credential refs and OAuth refresh tokens, the loopback browser sign-in.
    pub fn production(secrets: Arc<dyn SecretStore>) -> Result<Self, ClientError> {
        let transport = http::ReqwestTransport::new().map_err(|e| ClientError::plain(e.message))?;
        Ok(Self {
            transport: Arc::new(transport),
            clock: Arc::new(http::SystemClock),
            credential_store: InstanceCredentialStore::new(secrets.clone()),
            token_store: secrets,
            auth_flow: Arc::new(oauth_code::LoopbackAuthCodeFlow::new(Arc::new(
                oauth_code::SystemBrowserOpener,
            ))),
            token_poster: None,
            os_user: crate::token_store::os_user().unwrap_or_default(),
            trusted_origins: Self::env_trusted_origins(),
        })
    }
}

#[derive(Clone, Default)]
pub(crate) struct OAuthCache {
    pub token: Option<String>,
    pub refresh_token: Option<String>,
    pub expiry: Option<i64>,
}

impl fmt::Debug for OAuthCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OAuthCache")
            .field("token", &redacted(&self.token))
            .field("refresh_token", &redacted(&self.refresh_token))
            .field("expiry", &self.expiry)
            .finish()
    }
}

impl Drop for OAuthCache {
    fn drop(&mut self) {
        self.token.zeroize();
        self.refresh_token.zeroize();
    }
}

pub(crate) struct State {
    pub generation: u64,
    pub url: String,
    pub name: String,
    pub cfg: InstanceConfig,
    /// base64(`user:password`) for a legacy inline Basic password.
    pub basic_auth: Option<String>,
    pub oauth: Mutex<OAuthCache>,
    pub secrets: Mutex<HashMap<String, String>>,
    /// Authorization values sent in this generation (`Set` per generation in
    /// JS): deduplicated and never evicted while the generation lives, so a
    /// value that may still be valid always stays redacted. The set is
    /// dropped (and zeroized) with the generation on `set_instance`; within
    /// one generation it grows only with distinct tokens (one per refresh).
    pub request_values: Mutex<VecDeque<String>>,
    pub flights: Flights,
}

impl Drop for State {
    fn drop(&mut self) {
        // `InstanceConfig` stays plain data (struct-update construction); its
        // secrets are wiped with the generation that owns them.
        self.cfg.password.zeroize();
        self.cfg.client_secret.zeroize();
        self.basic_auth.zeroize();
        let secrets = self.secrets.get_mut().unwrap_or_else(|e| e.into_inner());
        for v in secrets.values_mut() {
            v.zeroize();
        }
        let values = self
            .request_values
            .get_mut()
            .unwrap_or_else(|e| e.into_inner());
        for v in values.iter_mut() {
            v.zeroize();
        }
    }
}

impl State {
    fn grant_type(&self) -> &str {
        self.cfg
            .grant_type
            .as_deref()
            .filter(|g| !g.is_empty())
            .unwrap_or(
                if self.cfg.username.as_deref().is_some_and(|u| !u.is_empty()) {
                    "password"
                } else {
                    "client_credentials"
                },
            )
    }

    fn oauth(&self) -> std::sync::MutexGuard<'_, OAuthCache> {
        self.oauth.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `collectCredentialValues`.
    pub(crate) fn redactor(&self) -> Redactor {
        let mut r = Redactor::new();
        let cache = self.oauth().clone();
        for v in [
            &self.cfg.password,
            &self.cfg.client_secret,
            &self.basic_auth,
            &cache.token,
            &cache.refresh_token,
        ]
        .into_iter()
        .flatten()
        {
            r.add(v);
        }
        if let (Some(user), Some(pw)) = (&self.cfg.username, &self.cfg.password) {
            let material = format!("{user}:{pw}");
            let encoded = STANDARD.encode(&material);
            r.add(&material);
            r.add(&encoded);
            r.add_authorization_variants("Basic", &encoded);
        }
        if let Some(b) = &self.basic_auth {
            r.add_authorization_variants("Basic", b);
        }
        if let Some(t) = &cache.token {
            r.add_authorization_variants("Bearer", t);
        }
        for v in self
            .secrets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
        {
            r.add(v);
        }
        for v in self
            .request_values
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
        {
            r.add_authorization_value(v);
        }
        r
    }

    fn note_request_value(&self, value: &str) {
        let mut values = self
            .request_values
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if values.iter().any(|v| v == value) {
            return;
        }
        // No eviction: the whole set goes with the generation (see field doc).
        values.push_back(value.to_owned());
    }
}

/// `normalizeClientInstanceUrl`.
pub fn normalize_client_instance_url(instance_url: &str) -> Result<String, ClientError> {
    if instance_url.is_empty() {
        return Err(ClientError::plain(
            "ServiceNow instance URL must be a non-empty string",
        ));
    }
    if instance_url.encode_utf16().count() > MAX_URL_LENGTH {
        return Err(ClientError::plain(format!(
            "ServiceNow instance URL must be at most {MAX_URL_LENGTH} characters"
        )));
    }
    let parsed = Url::parse(instance_url)
        .map_err(|_| ClientError::plain("ServiceNow instance URL is not a valid URL"))?;
    if parsed.scheme() != "https" && parsed.scheme() != "http" {
        return Err(ClientError::plain(
            "ServiceNow instance URL must use http or https",
        ));
    }
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || instance_url.contains('?')
        || instance_url.contains('#')
    {
        return Err(ClientError::plain(
            "ServiceNow instance URL must not include credentials, a query or a fragment",
        ));
    }
    Ok(trim_trailing_slashes(instance_url).to_owned())
}

/// `normalizePathname`: trailing slashes removed, `/` for the root.
fn normalize_pathname(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() { "/" } else { trimmed }
}

/// `requestBelongsToInstance`: resolves `request` (absolute, or a path
/// relative to the instance base) and returns the URL to send only when it
/// keeps the instance origin and stays under the base path. The fragment is
/// dropped, as axios does.
pub fn resolve_instance_request(instance_url: &str, request: &str) -> Option<String> {
    if request.is_empty() {
        return None;
    }
    let base = Url::parse(instance_url).ok()?;
    let base_path = normalize_pathname(base.path()).to_owned();
    let absolute = request.starts_with("//") || {
        let mut chars = request.chars();
        chars.next().is_some_and(|c| c.is_ascii_alphabetic())
            && request.split_once(':').is_some_and(|(scheme, _)| {
                scheme
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
            })
    };
    let mut resolved = if absolute {
        let resolved = base.join(request).ok()?;
        if resolved.origin() != base.origin() {
            return None;
        }
        resolved
    } else {
        let path_end = request.find(['?', '#']).unwrap_or(request.len());
        let (raw_path, suffix) = request.split_at(path_end);
        let relative = raw_path.trim_start_matches('/');
        let joined = if base_path == "/" {
            format!("/{relative}")
        } else {
            format!("{base_path}/{relative}")
        };
        let origin = base.origin().ascii_serialization();
        Url::parse(&format!("{origin}{joined}{suffix}")).ok()?
    };
    let path = normalize_pathname(resolved.path());
    let inside = base_path == "/"
        || path == base_path
        || path
            .strip_prefix(base_path.as_str())
            .is_some_and(|rest| rest.starts_with('/'));
    if !inside {
        return None;
    }
    resolved.set_fragment(None);
    Some(resolved.into())
}

/// One Table API path segment: `table` / `sys_id` values are percent-encoded
/// like JS `encodeURIComponent` (everything but `A-Za-z0-9-_.!~*'()`), and dot
/// segments are rejected, so they cannot add query parameters, a fragment, an
/// authority or `..` traversal.
pub fn path_segment(value: &str, field: &str) -> Result<String, ClientError> {
    if value.is_empty() || value == "." || value == ".." {
        return Err(ClientError::invalid_path_segment(field));
    }
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        // encodeURIComponent's unreserved set (6.2.0 parity). `/ ? # %` and space
        // stay encoded; whole dot segments were rejected above.
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    Ok(out)
}

/// `/api/now/table/{table}[/{sys_id}]` with both segments encoded.
pub fn table_path(table: &str, sys_id: Option<&str>) -> Result<String, ClientError> {
    let mut path = format!("/api/now/table/{}", path_segment(table, "table")?);
    if let Some(id) = sys_id {
        path.push('/');
        path.push_str(&path_segment(id, "sys_id")?);
    }
    Ok(path)
}

/// `oauthRefreshTokenAccount`: `identity-v1-<sha256 hex>` of the identity tuple.
pub fn oauth_refresh_token_account(
    url: &str,
    client_id: &str,
    authorize_url: Option<&str>,
    token_url: Option<&str>,
    os_user: &str,
) -> Result<String, ClientError> {
    let parsed = Url::parse(url).map_err(|_| ClientError::plain("Invalid URL"))?;
    let instance_url = format!(
        "{}{}",
        parsed.origin().ascii_serialization(),
        trim_trailing_slashes(parsed.path())
    );
    let endpoints = resolve_oauth_endpoints(&instance_url, authorize_url, token_url);
    let href = |u: &str| {
        Url::parse(u)
            .map(|p| p.to_string())
            .map_err(|_| ClientError::plain("Invalid URL"))
    };
    let tuple = serde_json::json!([
        "happy-platform-mcp/oauth-refresh-token",
        1,
        os_user,
        instance_url,
        client_id,
        href(&endpoints.authorize_url)?,
        href(&endpoints.token_url)?
    ]);
    let digest = Sha256::digest(tuple.to_string().as_bytes());
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!("{REFRESH_TOKEN_IDENTITY_PREFIX}{hex}"))
}

/// token-store `isValidTokenAccount`.
pub fn is_valid_token_account(account: &str) -> bool {
    (1..=200).contains(&account.len())
        && account
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'@' | b'.' | b'-'))
        && account != "."
        && !account.contains("..")
}

/// `legacyRefreshTokenAccount`.
pub fn legacy_refresh_token_account(instance_name: &str, os_user: &str) -> Option<String> {
    let account = format!("{os_user}@{instance_name}");
    (!instance_name.is_empty() && is_valid_token_account(&account)).then_some(account)
}

fn store_error_code(error: &SecretStoreError) -> &'static str {
    match error {
        SecretStoreError::Unavailable(_) => "KEYCHAIN_UNAVAILABLE",
        SecretStoreError::InvalidAccount => "INVALID_CREDENTIAL_REF",
        _ => "KEYCHAIN_OPERATION_FAILED",
    }
}

/// `clearInstanceRefreshTokens`.
pub async fn clear_instance_refresh_tokens(
    token_store: &dyn SecretStore,
    instance: &InstanceConfig,
    os_user: &str,
) -> Result<(), ClientError> {
    let account = oauth_refresh_token_account(
        &instance.url,
        instance.client_id.as_deref().unwrap_or(""),
        instance.authorize_url.as_deref(),
        instance.token_url.as_deref(),
        os_user,
    )?;
    token_store
        .delete(SERVICE_NAME, &account)
        .await
        .map_err(|e| ClientError::credential(store_error_code(&e)))?;
    if let Some(legacy) = instance
        .name
        .as_deref()
        .and_then(|n| legacy_refresh_token_account(n, os_user))
    {
        token_store
            .delete(SERVICE_NAME, &legacy)
            .await
            .map_err(|e| ClientError::credential(store_error_code(&e)))?;
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SecretKind {
    Password,
    ClientSecret,
}

/// `credentialRefForType`.
fn credential_ref_for_type(
    reference: Option<&Value>,
    kind: SecretKind,
    expects_object: bool,
) -> Option<String> {
    let reference = reference?;
    if expects_object != reference.is_object() {
        return None;
    }
    let candidate = if let Value::Object(map) = reference {
        if map.keys().any(|k| {
            !["password", "clientSecret", "passwordRef", "clientSecretRef"].contains(&k.as_str())
        }) {
            return None;
        }
        let pick = |a: &str, b: &str| match map.get(a) {
            Some(Value::Null) | None => map.get(b),
            other => other,
        };
        match kind {
            SecretKind::Password => pick("password", "passwordRef"),
            SecretKind::ClientSecret => pick("clientSecret", "clientSecretRef"),
        }?
    } else {
        reference
    };
    let parsed = parse_credential_ref(candidate.as_str()?).ok()?;
    let expected = match kind {
        SecretKind::Password => "password",
        SecretKind::ClientSecret => "client-secret",
    };
    (parsed.kind.as_str() == expected).then_some(parsed.reference)
}

fn validate_token_response(
    data: &Value,
) -> Result<(String, Option<String>, Option<f64>), ClientError> {
    let invalid = |m: &str| ClientError::auth(m, "OAUTH_TOKEN_RESPONSE_INVALID");
    let Value::Object(map) = data else {
        return Err(invalid("OAuth token endpoint returned an invalid response"));
    };
    let access = map
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| invalid("OAuth token endpoint response is missing a valid access token"))?;
    let refresh = match map.get("refresh_token") {
        None => None,
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.clone()),
        Some(_) => {
            return Err(invalid(
                "OAuth token endpoint response contains an invalid refresh token",
            ));
        }
    };
    let expires = match map.get("expires_in") {
        None => None,
        Some(Value::Number(n)) => {
            let v = n.as_f64().unwrap_or(f64::NAN);
            #[allow(clippy::cast_precision_loss)]
            let max = 9_007_199_254_740_991_f64 / 1000.0;
            if !v.is_finite() || v <= 0.0 || v > max {
                return Err(invalid(
                    "OAuth token endpoint response contains an invalid expiry",
                ));
            }
            Some(v)
        }
        Some(_) => {
            return Err(invalid(
                "OAuth token endpoint response contains an invalid expiry",
            ));
        }
    };
    Ok((access.to_owned(), refresh, expires))
}

#[allow(clippy::cast_possible_truncation)]
fn expiry_ms(now: i64, expires_in: Option<f64>) -> i64 {
    now + (expires_in.unwrap_or(1800.0) * 1000.0) as i64
}

/// Table API query parameters, sent in the 6.x order when non-empty.
#[derive(Clone, Debug, Default)]
pub struct RecordQuery {
    pub query: Option<String>,
    pub limit: Option<String>,
    pub fields: Option<String>,
    pub offset: Option<String>,
    /// Sort keys (see [`order_by_keys`]). The Table API has no sort parameter,
    /// so they are sent as `ORDERBY` conditions at the end of `sysparm_query`.
    pub order_by: Option<String>,
}

/// The sort keys of a Table API `order_by`, as `(field, descending)`:
/// comma-separated field names or dot-walks, each `-` prefixed for descending.
/// Anything else is refused, because the keys become encoded-query conditions
/// (`x^active=true` would rewrite the query). Field names are lowercase letters,
/// digits and `_`, so none can read as the `DESC` of `ORDERBYDESC`.
pub fn order_by_keys(order_by: &str) -> Result<Vec<(&str, bool)>, ClientError> {
    let name_byte = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_';
    order_by
        .split(',')
        .map(str::trim)
        .filter(|key| !key.is_empty())
        .map(|key| {
            let (field, descending) = match key.strip_prefix('-') {
                Some(rest) => (rest.trim_start(), true),
                None => (key, false),
            };
            let valid = field
                .split('.')
                .all(|name| !name.is_empty() && name.bytes().all(name_byte));
            if valid {
                Ok((field, descending))
            } else {
                Err(ClientError::plain(
                    "order_by must be comma-separated field names (lowercase letters, digits, \
                     '_', and '.' for dot-walking), each optionally prefixed with '-' for \
                     descending",
                ))
            }
        })
        .collect()
}

/// `query` without a trailing unpaired `^`, ready for `^<condition>` to be
/// appended (`^^` reads as a literal caret).
#[must_use]
pub fn trim_unpaired_caret(query: &str) -> &str {
    let carets = query.len() - query.trim_end_matches('^').len();
    &query[..query.len() - carets % 2]
}

/// `sysparm_query` for `query`: the caller's conditions, then one `ORDERBY` per
/// sort key, so an `ORDERBY` already in the query keeps precedence.
fn ordered_query(query: &RecordQuery) -> Result<Option<Cow<'_, str>>, ClientError> {
    let keys = order_by_keys(query.order_by.as_deref().unwrap_or_default())?;
    if keys.is_empty() {
        return Ok(query.query.as_deref().map(Cow::Borrowed));
    }
    let mut out = trim_unpaired_caret(query.query.as_deref().unwrap_or_default()).to_owned();
    for (field, descending) in keys {
        if !out.is_empty() {
            out.push('^');
        }
        out.push_str(if descending { "ORDERBYDESC" } else { "ORDERBY" });
        out.push_str(field);
    }
    Ok(Some(Cow::Owned(out)))
}

/// One Table API page. ServiceNow applies ACLs after it cuts a page, so `rows`
/// can hold fewer records than `sysparm_limit` although more follow.
#[derive(Clone, Debug)]
pub struct RecordPage {
    /// The response's `result`.
    pub rows: Value,
    /// `X-Total-Count`: the rows the query matches, hidden ones included.
    pub total: Option<u64>,
}

impl RecordPage {
    /// Whether a pager that asked for `limit` rows at `offset` has read the whole
    /// result. `X-Total-Count` decides when the response has it: a short or even
    /// empty page says nothing, because every row of a page can be hidden. Only
    /// without it does an empty page end the read. The next page starts at
    /// `offset + limit`.
    #[must_use]
    pub fn is_last(&self, offset: usize, limit: usize) -> bool {
        match self.total {
            Some(total) => total <= (offset + limit) as u64,
            None => self.rows.as_array().is_none_or(Vec::is_empty),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct RecordParams {
    pub fields: Option<String>,
    pub display_value: Option<String>,
    pub exclude_reference_link: Option<String>,
}

fn non_empty(v: Option<&String>) -> Option<&str> {
    v.map(String::as_str).filter(|s| !s.is_empty())
}

fn result_of(data: Value) -> Value {
    match data {
        Value::Object(mut m) => m.remove("result").unwrap_or(Value::Null),
        _ => Value::Null,
    }
}

/// `getRecords` path: Table API query parameters in the 6.x order.
fn records_path(table: &str, query: &RecordQuery) -> Result<String, ClientError> {
    let sysparm_query = ordered_query(query)?;
    let mut pairs: Vec<(&str, &str)> = Vec::new();
    for (name, value) in [
        ("sysparm_query", sysparm_query.as_deref()),
        ("sysparm_limit", query.limit.as_deref()),
        ("sysparm_fields", query.fields.as_deref()),
        ("sysparm_offset", query.offset.as_deref()),
    ] {
        if let Some(v) = value.filter(|v| !v.is_empty()) {
            pairs.push((name, v));
        }
    }
    Ok(format!(
        "{}?{}",
        table_path(table, None)?,
        form_encode(&pairs)
    ))
}

/// Aggregate API path counting the rows of `table` that match `query`.
fn stats_count_path(table: &str, query: Option<&str>) -> Result<String, ClientError> {
    let mut pairs: Vec<(&str, &str)> = vec![("sysparm_count", "true")];
    if let Some(q) = query.filter(|q| !q.is_empty()) {
        pairs.push(("sysparm_query", q));
    }
    Ok(format!(
        "/api/now/stats/{}?{}",
        path_segment(table, "table")?,
        form_encode(&pairs)
    ))
}

/// Aggregate API parameters (`GET /api/now/stats/{table}`). Every list is the
/// comma-separated text the API takes; empty ones are not sent.
#[derive(Clone, Debug, Default)]
pub struct AggregateQuery {
    pub query: Option<String>,
    pub count: bool,
    pub group_by: Option<String>,
    pub avg_fields: Option<String>,
    pub sum_fields: Option<String>,
    pub min_fields: Option<String>,
    pub max_fields: Option<String>,
    pub having: Option<String>,
    pub display_value: Option<String>,
    pub order_by: Option<String>,
}

/// Aggregate API path for `query` on `table`.
fn stats_path(table: &str, query: &AggregateQuery) -> Result<String, ClientError> {
    let mut pairs: Vec<(&str, &str)> = Vec::new();
    if query.count {
        pairs.push(("sysparm_count", "true"));
    }
    for (name, value) in [
        ("sysparm_query", &query.query),
        ("sysparm_group_by", &query.group_by),
        ("sysparm_avg_fields", &query.avg_fields),
        ("sysparm_sum_fields", &query.sum_fields),
        ("sysparm_min_fields", &query.min_fields),
        ("sysparm_max_fields", &query.max_fields),
        ("sysparm_having", &query.having),
        ("sysparm_display_value", &query.display_value),
        ("sysparm_order_by", &query.order_by),
    ] {
        if let Some(v) = non_empty(value.as_ref()) {
            pairs.push((name, v));
        }
    }
    Ok(format!(
        "/api/now/stats/{}?{}",
        path_segment(table, "table")?,
        form_encode(&pairs)
    ))
}

/// Row count of an Aggregate API answer (`result.stats.count`, a decimal string).
fn stats_count_of(data: &Value) -> Result<u64, ClientError> {
    let count = data.pointer("/result/stats/count");
    count
        .and_then(|c| match c {
            Value::String(s) => s.trim().parse::<u64>().ok(),
            other => other.as_u64(),
        })
        .ok_or_else(|| ClientError::plain("Aggregate API response carried no record count"))
}

/// `getRecord` path.
fn record_path(table: &str, sys_id: &str, params: &RecordParams) -> Result<String, ClientError> {
    let mut pairs: Vec<(&str, &str)> = Vec::new();
    for (name, value) in [
        ("sysparm_fields", &params.fields),
        ("sysparm_display_value", &params.display_value),
        (
            "sysparm_exclude_reference_link",
            &params.exclude_reference_link,
        ),
    ] {
        if let Some(v) = non_empty(value.as_ref()) {
            pairs.push((name, v));
        }
    }
    let qs = form_encode(&pairs);
    let base = table_path(table, Some(sys_id))?;
    Ok(if qs.is_empty() {
        base
    } else {
        format!("{base}?{qs}")
    })
}

pub(crate) struct Inner {
    deps: ClientDeps,
    current: RwLock<Arc<State>>,
    /// Live per-call progress routes, keyed by the call's sink, so every
    /// clone made for one call (e.g. two `client(ctx)` calls) shares one
    /// counter (review CO-1). Weak: a route ends with its call's clones.
    progress_routes: Mutex<Vec<(usize, std::sync::Weak<CallProgress>)>>,
}

/// Cheap to clone; clones share one instance state. A pinned clone
/// ([`PinnedClient::client`]) reads only its pinned generation: every method
/// runs on that instance and fails closed (stale) once the live generation moved.
#[derive(Clone)]
pub struct ServiceNowClient {
    inner: Arc<Inner>,
    pin: Option<Arc<State>>,
    /// Set only on a per-call clone ([`ServiceNowClient::with_progress`]).
    progress: Option<Arc<CallProgress>>,
    /// Set only on a per-call clone ([`ServiceNowClient::with_cancel`]).
    cancel: Option<CancellationToken>,
}

impl ServiceNowClient {
    pub fn new(config: InstanceConfig, deps: ClientDeps) -> Result<Self, ClientError> {
        let state = Self::build_state(1, config, "default")?;
        Ok(Self {
            inner: Arc::new(Inner {
                deps,
                current: RwLock::new(Arc::new(state)),
                progress_routes: Mutex::new(Vec::new()),
            }),
            pin: None,
            progress: None,
            cancel: None,
        })
    }

    fn build_state(
        generation: u64,
        config: InstanceConfig,
        previous_name: &str,
    ) -> Result<State, ClientError> {
        let url = normalize_client_instance_url(&config.url)?;
        let name = config
            .name
            .clone()
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| previous_name.to_owned());
        let basic_auth = (config.auth_type == AuthType::Basic)
            .then(|| {
                config.password.as_ref().map(|pw| {
                    STANDARD.encode(format!(
                        "{}:{pw}",
                        config.username.as_deref().unwrap_or("undefined")
                    ))
                })
            })
            .flatten();
        Ok(State {
            generation,
            url,
            name,
            cfg: config,
            basic_auth,
            oauth: Mutex::new(OAuthCache::default()),
            secrets: Mutex::new(HashMap::new()),
            request_values: Mutex::new(VecDeque::new()),
            flights: Flights::default(),
        })
    }

    /// `setInstance`: a new generation with fresh caches. Refused on a pinned
    /// clone: a pinned handle never re-points its instance.
    pub fn set_instance(&self, config: InstanceConfig) -> Result<(), ClientError> {
        if self.pin.is_some() {
            return Err(ClientError::plain(
                "Cannot change the instance of a pinned client",
            ));
        }
        let mut current = self
            .inner
            .current
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let state = Self::build_state(current.generation + 1, config, &current.name)?;
        *current = Arc::new(state);
        Ok(())
    }

    /// The live (current) generation's state, ignoring any pin.
    fn live(&self) -> Arc<State> {
        self.inner
            .current
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The state every request uses: the pin, else the live state.
    pub(crate) fn state(&self) -> Arc<State> {
        match &self.pin {
            Some(st) => st.clone(),
            None => self.live(),
        }
    }

    /// The live generation (also on a pinned clone).
    pub fn generation(&self) -> u64 {
        self.live().generation
    }

    /// A clone that runs every method on `st` only.
    pub(crate) fn pinned_to(&self, st: Arc<State>) -> Self {
        Self {
            inner: self.inner.clone(),
            pin: Some(st),
            progress: self.progress.clone(),
            cancel: self.cancel.clone(),
        }
    }

    /// A clone that reports progress to one call's sink. Clones made for the
    /// same sink (the same call) share one monotonic counter; other clones
    /// (other calls) are unaffected.
    pub fn with_progress(&self, sink: Arc<dyn hpm_types::context::ProgressSink>) -> Self {
        // The sink's data address identifies the call while any route to it
        // is alive (the route holds the sink, so the address cannot be reused).
        let key = Arc::as_ptr(&sink).cast::<()>() as usize;
        let route = {
            let mut routes = self
                .inner
                .progress_routes
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            routes.retain(|(_, w)| w.strong_count() > 0);
            match routes
                .iter()
                .find(|(k, _)| *k == key)
                .and_then(|(_, w)| w.upgrade())
            {
                Some(route) => route,
                None => {
                    let route = Arc::new(CallProgress {
                        sink,
                        last: Mutex::new(0.0),
                    });
                    routes.push((key, Arc::downgrade(&route)));
                    route
                }
            }
        };
        Self {
            progress: Some(route),
            ..self.clone()
        }
    }

    /// A clone bound to one call's cancellation token: once it fires, a
    /// request not yet sent is refused ([`ClientError::cancelled`], nothing
    /// leaves), one in flight is abandoned ([`ClientError::cancelled_after_send`],
    /// outcome unknown, never retried), and poll sleeps end at once.
    pub fn with_cancel(&self, token: CancellationToken) -> Self {
        Self {
            cancel: Some(token),
            ..self.clone()
        }
    }

    fn is_cancelled(&self) -> bool {
        self.cancel
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
    }

    /// A handle pinned to `generation` (`client.pinned(generation)`, W2-B L-C).
    /// Stale when `generation` is not the current one.
    pub fn pinned(&self, generation: u64) -> Result<PinnedClient, ClientError> {
        let st = self.live();
        if st.generation != generation {
            return Err(ClientError::stale());
        }
        Ok(PinnedClient::new(self, st))
    }

    /// Drops the cached access token of `generation` (after a 401). Returns
    /// false when the generation has moved.
    pub fn invalidate_access_token(&self, generation: u64) -> bool {
        let st = self.live();
        if st.generation != generation {
            return false;
        }
        let mut cache = st.oauth();
        cache.token = None;
        cache.expiry = None;
        true
    }

    pub(crate) fn assert_current(&self, st: &State) -> Result<(), ClientError> {
        if self.generation() == st.generation {
            Ok(())
        } else {
            Err(ClientError::stale())
        }
    }

    pub(crate) fn deps(&self) -> &ClientDeps {
        &self.inner.deps
    }

    /// 6.2.0 `notifyProgress`: routed to this call's sink only (none: dropped).
    /// `progress` is `current` when finite, else last + 1, and never decreases.
    pub async fn notify_progress(&self, message: &str, current: Option<u64>, total: Option<u64>) {
        let Some(p) = &self.progress else {
            return;
        };
        let progress = {
            let mut last = p.last.lock().unwrap_or_else(|e| e.into_inner());
            let mut next = current.map_or(*last + 1.0, |c| c as f64);
            if next <= *last {
                next = *last + 1.0;
            }
            *last = next;
            next
        };
        p.sink
            .emit(progress, total.map(|t| t as f64), Some(message.to_owned()))
            .await;
    }

    /// `getCurrentInstance`.
    pub fn current_instance(&self) -> Value {
        let st = self.state();
        serde_json::json!({"name": st.name, "url": st.url, "authType": st.cfg.auth_type.as_str()})
    }

    pub fn instance_url(&self) -> String {
        self.state().url.clone()
    }

    pub fn auth_type(&self) -> AuthType {
        self.state().cfg.auth_type
    }

    fn token_poster(&self) -> Arc<dyn TokenPoster> {
        self.inner
            .deps
            .token_poster
            .clone()
            .unwrap_or_else(|| Arc::new(HttpTokenPoster::new(self.inner.deps.transport.clone())))
    }

    // ---- credentials -------------------------------------------------------

    /// `_resolveCredential`.
    async fn resolve_credential(
        &self,
        st: &Arc<State>,
        kind: SecretKind,
    ) -> Result<String, ClientError> {
        self.assert_current(st)?;
        let legacy = match kind {
            SecretKind::Password => &st.cfg.password,
            SecretKind::ClientSecret => &st.cfg.client_secret,
        };
        if let Some(value) = legacy {
            return Ok(value.clone());
        }
        let grant = st.grant_type();
        let oauth_password = st.cfg.auth_type == AuthType::OAuth && grant == "password";
        let reference = st.cfg.credential_ref.as_ref();
        let shape_ok = if oauth_password {
            credential_ref_for_type(reference, SecretKind::Password, true).is_some()
                && credential_ref_for_type(reference, SecretKind::ClientSecret, true).is_some()
        } else {
            let k = if st.cfg.auth_type == AuthType::Basic {
                SecretKind::Password
            } else {
                SecretKind::ClientSecret
            };
            credential_ref_for_type(reference, k, false).is_some()
        };
        if !shape_ok {
            return Err(ClientError::credential("CREDENTIAL_NOT_FOUND"));
        }
        let Some(cref) = credential_ref_for_type(reference, kind, oauth_password) else {
            return Err(ClientError::credential("CREDENTIAL_NOT_FOUND"));
        };
        let key = format!(
            "{}:{cref}",
            if kind == SecretKind::Password {
                "password"
            } else {
                "clientSecret"
            }
        );
        if let Some(v) = st
            .secrets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
        {
            return Ok(v.clone());
        }
        let store = self.inner.deps.credential_store.clone();
        let st2 = st.clone();
        let flight_key = format!("cred:{key}");
        st.flights
            .run(&flight_key, || async move {
                // Owner rule: a saved secret is only ever sent to the origin it
                // was stored for. The binding is written with the secret by the
                // CLI; the request path never binds, so an unbound secret is
                // refused until `instance credential bind`. The binding is the
                // instance origin for every secret, the OAuth `client_secret`
                // included: that one is sent to `tokenUrl`, whose origin is
                // governed separately by the operator's trusted-origins
                // allow-list (`TRUSTED_OAUTH_ORIGINS_ENV`), not by this binding.
                let origin = url::Url::parse(&st2.url)
                    .map(|u| oauth_policy::origin_of(&u))
                    .map_err(|_| ClientError::credential("KEYCHAIN_OPERATION_FAILED"))?;
                let result = store.get_secret_for_origin(&cref, &origin).await;
                self.assert_current(&st2)?;
                let value = result.map_err(|e| match e {
                    CredentialStoreError::OriginUnbound(_)
                    | CredentialStoreError::OriginMismatch(_) => {
                        ClientError::new("CredentialResolutionError", e.to_string(), Some(e.code()))
                    }
                    e => ClientError::credential(e.code()),
                })?;
                let value = value.expose().to_owned();
                if value.is_empty() {
                    return Err(ClientError::credential("CREDENTIAL_NOT_FOUND"));
                }
                self.assert_current(&st2)?;
                st2.secrets
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(key, value.clone());
                Ok(value)
            })
            .await
    }

    /// `getAuthHeader` for the current generation.
    pub async fn auth_header(&self) -> Result<String, ClientError> {
        let st = self.state();
        self.auth_header_for(&st).await
    }

    /// The Authorization value for an already prepared generation, without
    /// any token request, refresh or browser sign-in (RFC §4: `authorize`
    /// never prompts). `Ok(None)` when the prepared OAuth token is gone or
    /// the generation moved; the caller fails closed with `GenerationMoved`.
    pub async fn prepared_auth_header(
        &self,
        generation: u64,
    ) -> Result<Option<String>, ClientError> {
        let st = self.state();
        if st.generation != generation {
            return Ok(None);
        }
        if st.cfg.auth_type == AuthType::OAuth {
            return Ok(self.cached_token(&st).map(|t| format!("Bearer {t}")));
        }
        let header = self.auth_header_for(&st).await?;
        Ok((self.generation() == generation).then_some(header))
    }

    pub(crate) async fn auth_header_for(&self, st: &Arc<State>) -> Result<String, ClientError> {
        self.assert_current(st)?;
        if st.cfg.auth_type == AuthType::OAuth {
            let token = self.oauth_token(st).await?;
            self.assert_current(st)?;
            return Ok(format!("Bearer {token}"));
        }
        if let Some(b) = &st.basic_auth {
            return Ok(format!("Basic {b}"));
        }
        let password = self.resolve_credential(st, SecretKind::Password).await?;
        self.assert_current(st)?;
        Ok(format!(
            "Basic {}",
            STANDARD.encode(format!(
                "{}:{password}",
                st.cfg.username.as_deref().unwrap_or("undefined")
            ))
        ))
    }

    // ---- OAuth -------------------------------------------------------------

    fn cached_token(&self, st: &State) -> Option<String> {
        let cache = st.oauth();
        match (&cache.token, cache.expiry) {
            (Some(t), Some(exp))
                if !t.is_empty() && self.inner.deps.clock.now_ms() < exp - 30_000 =>
            {
                Some(t.clone())
            }
            _ => None,
        }
    }

    /// `_getOAuthToken`.
    pub(crate) async fn oauth_token(&self, st: &Arc<State>) -> Result<String, ClientError> {
        self.assert_current(st)?;
        if let Some(t) = self.cached_token(st) {
            return Ok(t);
        }
        // The shared flight (token POST, refresh, or browser sign-in) runs on
        // a cancel-free client in its own task, so a cancelled call stops
        // waiting at once without failing the other callers sharing it; the
        // token it fetches still lands in the cache. Nothing of the call's
        // own request has left yet, so a cancel here is "not sent".
        let flight = {
            let client = Self {
                cancel: None,
                ..self.clone()
            };
            let st = Arc::clone(st);
            async move {
                st.flights
                    .run("oauth-token", || client.request_oauth_token(&st))
                    .await
            }
        };
        let token = match &self.cancel {
            None => flight.await?,
            Some(cancel) => {
                let task = tokio::spawn(flight);
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => return Err(ClientError::cancelled()),
                    joined = task => joined
                        .map_err(|_| ClientError::plain("Request was cancelled"))??,
                }
            }
        };
        self.assert_current(st)?;
        Ok(token)
    }

    fn approved_endpoint(&self, st: &State, field: &'static str) -> Result<String, ClientError> {
        let endpoints = resolve_oauth_endpoints(
            &st.url,
            st.cfg.authorize_url.as_deref(),
            st.cfg.token_url.as_deref(),
        );
        let endpoint = if field == "authorizeUrl" {
            endpoints.authorize_url
        } else {
            endpoints.token_url
        };
        let trusted = (self.inner.deps.trusted_origins)();
        assert_approved_oauth_endpoint(&endpoint, &st.url, field, trusted.as_deref())
    }

    fn safe_auth(&self, st: &State, raw: RawError, default_code: Option<&str>) -> ClientError {
        let mut safe = raw.into_safe_auth(st.redactor());
        if safe.code.is_none() {
            safe.code = default_code.map(str::to_owned);
        }
        safe
    }

    async fn request_oauth_token(&self, st: &Arc<State>) -> Result<String, ClientError> {
        if st.cfg.grant_type.as_deref() == Some("authorization_code") {
            return self.authorization_code_token(st).await;
        }
        self.assert_current(st)?;
        self.approved_endpoint(st, "tokenUrl")?;
        let client_secret = self
            .resolve_credential(st, SecretKind::ClientSecret)
            .await?;
        self.assert_current(st)?;
        let client_id = st.cfg.client_id.clone().unwrap_or_default();
        let poster = self.token_poster();

        let refresh = st.oauth().refresh_token.clone();
        if let Some(refresh) = refresh {
            let url = self.approved_endpoint(st, "tokenUrl")?;
            let params = vec![
                ("grant_type".to_owned(), "refresh_token".to_owned()),
                ("client_id".to_owned(), client_id.clone()),
                ("client_secret".to_owned(), client_secret.clone()),
                ("refresh_token".to_owned(), refresh),
            ];
            let result = poster.post(&url, params).await;
            self.assert_current(st)?;
            match result {
                Ok(data) => {
                    return self.handle_token_response(st, &data).map_err(|e| {
                        self.safe_auth(
                            st,
                            RawError::from_client(&e),
                            Some("OAUTH_REFRESH_REQUEST_FAILED"),
                        )
                    });
                }
                Err(raw) if !raw.is_explicit_invalid_grant() => {
                    return Err(self.safe_auth(st, raw, Some("OAUTH_REFRESH_REQUEST_FAILED")));
                }
                Err(_) => {
                    eprintln!(
                        "OAuth refresh token rejected; requesting the configured primary grant"
                    );
                    st.oauth().refresh_token = None;
                }
            }
        }

        let grant = st.grant_type().to_owned();
        let mut params = vec![
            ("grant_type".to_owned(), grant.clone()),
            ("client_id".to_owned(), client_id),
            ("client_secret".to_owned(), client_secret),
        ];
        if grant == "password" {
            params.push((
                "username".to_owned(),
                st.cfg
                    .username
                    .clone()
                    .unwrap_or_else(|| "undefined".to_owned()),
            ));
            let password = self.resolve_credential(st, SecretKind::Password).await?;
            params.push(("password".to_owned(), password));
        }
        if let Some(scope) = st.cfg.scope.as_deref().filter(|s| !s.is_empty()) {
            params.push(("scope".to_owned(), scope.to_owned()));
        }
        self.assert_current(st)?;
        let url = self.approved_endpoint(st, "tokenUrl")?;
        let result = poster.post(&url, params).await;
        self.assert_current(st)?;
        match result {
            Ok(data) => self.handle_token_response(st, &data).map_err(|e| {
                self.safe_auth(
                    st,
                    RawError::from_client(&e),
                    Some("OAUTH_TOKEN_REQUEST_FAILED"),
                )
            }),
            Err(raw) => Err(self.safe_auth(st, raw, Some("OAUTH_TOKEN_REQUEST_FAILED"))),
        }
    }

    /// `_handleTokenResponse`.
    fn handle_token_response(&self, st: &State, data: &Value) -> Result<String, ClientError> {
        self.assert_current(st)?;
        let (access, refresh, expires) = validate_token_response(data)?;
        let mut cache = st.oauth();
        cache.token = Some(access.clone());
        if refresh.is_some() {
            cache.refresh_token = refresh;
        }
        cache.expiry = Some(expiry_ms(self.inner.deps.clock.now_ms(), expires));
        Ok(access)
    }

    async fn token_store_get(&self, account: &str) -> Result<Option<String>, ClientError> {
        self.inner
            .deps
            .token_store
            .get(SERVICE_NAME, account)
            .await
            .map(|v| v.map(|s| s.expose().to_owned()))
            .map_err(|e| ClientError::credential(store_error_code(&e)))
    }

    async fn token_store_clear(&self, account: &str) -> Result<(), ClientError> {
        self.inner
            .deps
            .token_store
            .delete(SERVICE_NAME, account)
            .await
            .map(|_| ())
            .map_err(|e| ClientError::credential(store_error_code(&e)))
    }

    /// `_getAuthorizationCodeToken`.
    async fn authorization_code_token(&self, st: &Arc<State>) -> Result<String, ClientError> {
        self.assert_current(st)?;
        if let Some(t) = self.cached_token(st) {
            return Ok(t);
        }
        let authorize_url = self.approved_endpoint(st, "authorizeUrl")?;
        let token_url = self.approved_endpoint(st, "tokenUrl")?;
        let client_id = st.cfg.client_id.clone().unwrap_or_default();
        let os_user = self.inner.deps.os_user.clone();
        let account = oauth_refresh_token_account(
            &st.url,
            &client_id,
            Some(&authorize_url),
            Some(&token_url),
            &os_user,
        )?;
        let legacy = legacy_refresh_token_account(&st.name, &os_user);

        if st.oauth().refresh_token.is_none() {
            let stored = self.token_store_get(&account).await;
            self.assert_current(st)?;
            st.oauth().refresh_token = stored?;
        }

        let refresh = st.oauth().refresh_token.clone();
        if let Some(refresh) = refresh {
            let mut params = vec![
                ("grant_type".to_owned(), "refresh_token".to_owned()),
                ("client_id".to_owned(), client_id.clone()),
                ("refresh_token".to_owned(), refresh),
            ];
            if let Some(secret) = st.cfg.client_secret.as_deref().filter(|s| !s.is_empty()) {
                params.push(("client_secret".to_owned(), secret.to_owned()));
            }
            self.assert_current(st)?;
            let url = self.approved_endpoint(st, "tokenUrl")?;
            let result = self.token_poster().post(&url, params).await;
            self.assert_current(st)?;
            match result {
                Ok(data) => {
                    return match self.accept_auth_code_tokens(st, &data, &account).await {
                        Ok(t) => Ok(t),
                        Err(e) if e.is_stale() || e.name == "CredentialResolutionError" => Err(e),
                        Err(e) => Err(self.safe_auth(st, RawError::from_client(&e), None)),
                    };
                }
                Err(raw) => {
                    if !matches!(raw.status, Some(400 | 401)) || !raw.is_explicit_invalid_grant() {
                        return Err(self.safe_auth(st, raw, None));
                    }
                    eprintln!(
                        "OAuth refresh token rejected; re-authenticating via browser sign-in"
                    );
                    st.oauth().refresh_token = None;
                    let cleared = self.token_store_clear(&account).await;
                    self.assert_current(st)?;
                    cleared?;
                }
            }
        }

        let mut flow = AuthCodeFlowConfig::new(&authorize_url, &token_url, &client_id);
        flow.client_secret = st.cfg.client_secret.clone();
        flow.scope = st.cfg.scope.clone();
        if let Some(port) = st.cfg.redirect_port {
            flow.redirect_port = port;
        }
        if let Some(path) = st.cfg.callback_path.clone().filter(|p| !p.is_empty()) {
            flow.callback_path = path;
        }
        let approved: Arc<dyn TokenPoster> = Arc::new(ApprovedExchange {
            client: self.clone(),
            state: st.clone(),
            token_url: token_url.clone(),
            inner: self.token_poster(),
        });
        self.assert_current(st)?;
        let result = self.inner.deps.auth_flow.run(flow, approved).await;
        self.assert_current(st)?;
        let data = match result {
            Ok(data) => data,
            Err(raw) if raw.code.as_deref() == Some(error::STALE_INSTANCE_CODE) => {
                return Err(ClientError::stale());
            }
            Err(raw) => return Err(self.safe_auth(st, raw, None)),
        };
        let token = match self.accept_auth_code_tokens(st, &data, &account).await {
            Ok(t) => t,
            Err(e) if e.is_stale() || e.name == "CredentialResolutionError" => return Err(e),
            Err(e) => return Err(self.safe_auth(st, RawError::from_client(&e), None)),
        };
        if let Some(legacy) = legacy
            && self.token_store_clear(&legacy).await.is_err()
        {
            eprintln!(
                "Could not remove a legacy name-keyed OAuth refresh token entry; remove it from the token store manually"
            );
        }
        Ok(token)
    }

    /// `_acceptAuthCodeTokens`: persist a changed refresh token before
    /// publishing any response-derived cache state.
    async fn accept_auth_code_tokens(
        &self,
        st: &Arc<State>,
        data: &Value,
        account: &str,
    ) -> Result<String, ClientError> {
        self.assert_current(st)?;
        let (access, refresh, expires) = validate_token_response(data)?;
        let previous = st.oauth().clone();
        if let Some(refresh) = &refresh {
            let persisted: Result<(), ClientError> = async {
                let stored = self.token_store_get(account).await;
                self.assert_current(st)?;
                if stored?.as_deref() != Some(refresh.as_str()) {
                    let set = self
                        .inner
                        .deps
                        .token_store
                        .set(
                            SERVICE_NAME,
                            account,
                            hpm_types::credential::Secret::new(refresh.clone()),
                        )
                        .await;
                    self.assert_current(st)?;
                    set.map_err(|e| ClientError::credential(store_error_code(&e)))?;
                }
                Ok(())
            }
            .await;
            if let Err(error) = persisted {
                if error.is_stale() {
                    return Err(error);
                }
                self.assert_current(st)?;
                let still_valid = matches!(
                    (&previous.token, previous.expiry),
                    (Some(t), Some(exp)) if !t.is_empty() && self.inner.deps.clock.now_ms() < exp - 30_000
                );
                *st.oauth() = if still_valid {
                    previous
                } else {
                    OAuthCache::default()
                };
                return Err(error);
            }
        }
        self.assert_current(st)?;
        let mut cache = st.oauth();
        cache.token = Some(access.clone());
        if refresh.is_some() {
            cache.refresh_token = refresh;
        }
        cache.expiry = Some(expiry_ms(self.inner.deps.clock.now_ms(), expires));
        Ok(access)
    }

    // ---- REST ---------------------------------------------------------------

    pub(crate) fn sanitize(&self, st: &State, raw: RawError) -> ClientError {
        raw.into_safe_servicenow(st.redactor())
    }

    /// One Table/REST API call against the current generation, with OAuth
    /// refresh-and-retry-once on 401. Returns the parsed body.
    pub async fn rest(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, ClientError> {
        Ok(self.rest_with_status(method, path, body).await?.1)
    }

    /// [`Self::rest`] that also returns the 2xx status code.
    pub async fn rest_with_status(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<(u16, Value), ClientError> {
        self.rest_in(&self.state(), method, path, body).await
    }

    /// [`Self::rest_with_status`] against the generation `st`: fails closed
    /// (stale) before any credential is built when `st` is no longer current,
    /// and after every await point (see [`PinnedClient`]).
    pub(crate) async fn rest_in(
        &self,
        st: &Arc<State>,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<(u16, Value), ClientError> {
        let response = self.respond_in(st, method, path, body).await?;
        Ok((response.status, response.data()))
    }

    /// [`Self::rest_in`] returning the whole 2xx response, headers included.
    pub(crate) async fn respond_in(
        &self,
        st: &Arc<State>,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<HttpResponse, ClientError> {
        let st = st.clone();
        self.assert_current(&st)?;
        // `requestBelongsToInstance`: checked before any credential is built.
        let url = resolve_instance_request(&st.url, path).ok_or_else(ClientError::stale)?;
        let header = self.auth_header_for(&st).await?;
        self.assert_current(&st)?;
        st.note_request_value(&header);
        let build = |auth: &str| {
            let mut req = HttpRequest::new(method, url.clone());
            req.set_header("Accept", "application/json");
            req.set_header("Content-Type", "application/json");
            req.set_header("User-Agent", REST_USER_AGENT);
            req.set_header("Authorization", auth);
            req.body = body.map(|b| b.to_string().into_bytes());
            req
        };
        let mut response = self.send(&st, build(&header)).await?;
        if response.status == 401 && st.cfg.auth_type == AuthType::OAuth {
            {
                let mut cache = st.oauth();
                cache.token = None;
                cache.expiry = None;
            }
            let token = self.oauth_token(&st).await?;
            self.assert_current(&st)?;
            let retry = format!("Bearer {token}");
            st.note_request_value(&retry);
            response = self.send(&st, build(&retry)).await?;
        }
        if (200..300).contains(&response.status) {
            Ok(response)
        } else {
            Err(self.sanitize(&st, RawError::http(response.status, response.data())))
        }
    }

    pub(crate) async fn send(
        &self,
        st: &State,
        request: HttpRequest,
    ) -> Result<HttpResponse, ClientError> {
        if self.is_cancelled() {
            return Err(ClientError::cancelled());
        }
        let sending = self.inner.deps.transport.send(request);
        let result = match &self.cancel {
            Some(token) => tokio::select! {
                biased;
                // The request may already have left: outcome unknown, no retry.
                () = token.cancelled() => return Err(ClientError::cancelled_after_send()),
                r = sending => r,
            },
            None => sending.await,
        };
        // The request already left: a moved generation now means "outcome
        // unknown", not "never sent".
        if self.assert_current(st).is_err() {
            return Err(ClientError::stale_after_send());
        }
        result.map_err(|e| self.sanitize(st, RawError::from_transport(e)))
    }

    /// `getRecords`.
    pub async fn get_records(
        &self,
        table: &str,
        query: &RecordQuery,
    ) -> Result<Value, ClientError> {
        let path = records_path(table, query)?;
        Ok(result_of(self.rest(Method::Get, &path, None).await?))
    }

    /// `getRecord`.
    pub async fn get_record(
        &self,
        table: &str,
        sys_id: &str,
        params: &RecordParams,
    ) -> Result<Value, ClientError> {
        let path = record_path(table, sys_id, params)?;
        Ok(result_of(self.rest(Method::Get, &path, None).await?))
    }

    pub async fn create_record(&self, table: &str, data: &Value) -> Result<Value, ClientError> {
        Ok(result_of(
            self.rest(Method::Post, &table_path(table, None)?, Some(data))
                .await?,
        ))
    }

    pub async fn update_record(
        &self,
        table: &str,
        sys_id: &str,
        data: &Value,
    ) -> Result<Value, ClientError> {
        Ok(result_of(
            self.rest(Method::Put, &table_path(table, Some(sys_id))?, Some(data))
                .await?,
        ))
    }

    pub async fn delete_record(&self, table: &str, sys_id: &str) -> Result<Value, ClientError> {
        self.rest(Method::Delete, &table_path(table, Some(sys_id))?, None)
            .await?;
        Ok(serde_json::json!({"success": true}))
    }

    /// Poll back-off; ends early when the call is cancelled, so the next
    /// request is refused at once.
    pub(crate) async fn sleep_ms(&self, ms: u64) {
        let sleep = self.inner.deps.clock.sleep(ms);
        match &self.cancel {
            Some(token) => {
                tokio::select! {
                    () = token.cancelled() => {}
                    () = sleep => {}
                }
            }
            None => sleep.await,
        }
    }

    pub(crate) fn now_ms(&self) -> i64 {
        self.inner.deps.clock.now_ms()
    }
}

/// The code exchange re-checks generation and endpoint approval right before
/// posting (`approvedExchange`).
struct ApprovedExchange {
    client: ServiceNowClient,
    state: Arc<State>,
    token_url: String,
    inner: Arc<dyn TokenPoster>,
}

impl TokenPoster for ApprovedExchange {
    fn post<'a>(
        &'a self,
        url: &'a str,
        params: Vec<(String, String)>,
    ) -> BoxFut<'a, Result<Value, RawError>> {
        Box::pin(async move {
            if self.client.assert_current(&self.state).is_err() {
                return Err(RawError::from_client(&ClientError::stale()));
            }
            let current = self.client.approved_endpoint(&self.state, "tokenUrl").ok();
            if url != self.token_url || current.as_deref() != Some(self.token_url.as_str()) {
                return Err(RawError::from_client(&ClientError::auth(
                    "OAuth token endpoint changed during sign-in",
                    "OAUTH_ENDPOINT_NOT_APPROVED",
                )));
            }
            self.inner.post(&self.token_url, params).await
        })
    }
}

/// Request timeout helper for UI sessions.
pub(crate) const UI_TIMEOUT: Duration = Duration::from_millis(30_000);

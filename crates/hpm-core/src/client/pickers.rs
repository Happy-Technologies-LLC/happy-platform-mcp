//! Update-set and application pickers through `/api/now/ui/concoursepicker/*`
//! in one cookie session (ports `_openUiPickerSession`, `setCurrentUpdateSet`,
//! `getCurrentUpdateSet`, `setCurrentApplication`).

use std::sync::Arc;

use serde_json::{Value, json};
use zeroize::Zeroizing;

use super::error::{ClientError, RawError};
use super::http::{HttpRequest, Method, format_iso};
use super::scripts::{logout_request, spawn_logout};
use super::{RecordParams, RecordQuery, ServiceNowClient, State, UI_USER_AGENT};

/// The user preference the application picker itself writes (#103).
const PREFERENCE_TABLE: &str = "sys_user_preference";
const PREFERENCE_NAME: &str = "apps.current_app";
const UPDATE_SET_PICKER: &str = "/api/now/ui/concoursepicker/updateset";
const APPLICATION_PICKER: &str = "/api/now/ui/concoursepicker/application";

/// The session user's current update set and application scope (sys_ids;
/// `global` for the Global scope).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionContext {
    pub update_set_id: String,
    pub update_set_name: Option<String>,
    pub application_id: String,
}

/// What a failed `set_current_update_set` did to the current update set
/// (review TF-10, P3 decision 12): decided by the phase that failed, never by
/// the error's code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickerChange {
    /// Failed before the picker `PUT` was sent: certainly unchanged.
    NotSent,
    /// The instance definitely did not apply it: the `PUT` got a non-408 4xx.
    Refused,
    /// The `PUT` got a 2xx, but the verification read named a different
    /// current update set. The change may have landed and been superseded by
    /// a concurrent change (the current set is a per-user preference), so the
    /// outcome is unknown; re-applying it is idempotent (review L-6).
    NotCurrent,
    /// The `PUT` was sent and may have landed (its 408/5xx/transport error,
    /// or any failure of the verification read).
    Unknown,
}

pub(super) fn put_failure(e: &ClientError) -> PickerChange {
    if (e.is_stale() && !e.is_stale_after_send())
        || e.code.as_deref() == Some(super::error::CANCELLED_BEFORE_SEND_CODE)
    {
        return PickerChange::NotSent;
    }
    match e.status {
        Some(s) if (400..500).contains(&s) && s != 408 => PickerChange::Refused,
        _ => PickerChange::Unknown,
    }
}

/// `isSysId` (bulk-limits): 32 lowercase hex characters.
pub fn is_sys_id(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(crate) struct PickerSession {
    client: ServiceNowClient,
    state: Arc<State>,
    pub auth_header: String,
    /// The UI session cookie (`JSESSIONID`, `glide_session_store`): zeroized
    /// on drop like the processor's `CookieJar` (review CR-9).
    cookie: Zeroizing<String>,
    /// Set once `/logout.do` was sent (RFC §4 per-operation UI logout).
    ended: bool,
}

impl Drop for PickerSession {
    fn drop(&mut self) {
        if !self.ended {
            spawn_logout(&self.client, self.logout());
        }
    }
}

impl PickerSession {
    fn logout(&self) -> HttpRequest {
        let mut req = logout_request(&self.state.url, &self.auth_header);
        if !self.cookie.is_empty() {
            req.set_header("Cookie", self.cookie.as_str());
        }
        req
    }

    /// Ends the UI session (`GET /logout.do`); failures are ignored. Sent on
    /// the raw transport, like the `Drop` fallback, so a cancelled call still
    /// logs out (RFC §4); marked ended only once the send was made.
    pub async fn end(mut self) {
        let _ = self.client.deps().transport.send(self.logout()).await;
        self.ended = true;
    }

    fn request(&self, method: Method, path: &str) -> HttpRequest {
        let mut req = HttpRequest::new(method, format!("{}{path}", self.state.url));
        req.set_header("Authorization", self.auth_header.clone());
        req.set_header("Content-Type", "application/json");
        req.set_header("Accept", "application/json");
        req.set_header("User-Agent", UI_USER_AGENT);
        if !self.cookie.is_empty() {
            req.set_header("Cookie", self.cookie.as_str());
        }
        req.max_redirects = 5;
        req
    }

    fn fail(&self, raw: RawError) -> ClientError {
        let mut redactor = self.state.redactor();
        redactor.add_authorization_value(&self.auth_header);
        raw.into_safe_servicenow(redactor)
    }

    /// Fails closed (stale) before sending when the generation has moved, so
    /// no request goes to the old host with the old credential (review CO-8).
    async fn exchange(&self, req: HttpRequest) -> Result<Value, ClientError> {
        self.client.assert_current(&self.state)?;
        let response = self.client.send(&self.state, req).await?;
        if (200..300).contains(&response.status) {
            Ok(response.data())
        } else {
            Err(self.fail(RawError::http(response.status, response.data())))
        }
    }

    pub async fn get(&self, path: &str) -> Result<Value, ClientError> {
        self.exchange(self.request(Method::Get, path)).await
    }

    pub async fn put(&self, path: &str, body: &Value) -> Result<Value, ClientError> {
        let mut req = self.request(Method::Put, path);
        req.body = Some(body.to_string().into_bytes());
        self.exchange(req).await
    }
}

fn str_at<'a>(v: &'a Value, path: &[&str]) -> Option<&'a str> {
    path.iter().try_fold(v, |acc, k| acc.get(k))?.as_str()
}

/// Ends a parked picker session in line (see `open_ui_picker_session`).
async fn end_slot(slot: Option<PickerSession>) {
    if let Some(session) = slot {
        session.end().await;
    }
}

impl ServiceNowClient {
    /// `_openUiPickerSession`: landing-page cookie, then reuse it. The session
    /// is parked in `slot` before its first request, so the operation that
    /// owns the slot ends it in line ([`end_slot`]) as its last request, on
    /// success and failure alike; `Drop` only covers cancellation.
    pub(crate) async fn open_ui_picker_session<'s>(
        &self,
        slot: &'s mut Option<PickerSession>,
    ) -> Result<&'s PickerSession, ClientError> {
        let state = self.state();
        let auth_header = self.auth_header_for(&state).await?;
        let session = slot.insert(PickerSession {
            client: self.clone(),
            state,
            auth_header,
            cookie: Zeroizing::new(String::new()),
            ended: false,
        });
        let mut landing = session.request(Method::Get, "/");
        landing.set_header("Accept", "text/html");
        self.assert_current(&session.state)?;
        let response = self.deps().transport.send(landing).await;
        // Captured before the generation and status checks so the logout can
        // end a session the landing page opened even when it answered non-2xx
        // (review L-2) or the generation moved while it was in flight (CR-1).
        if let Ok(response) = &response {
            session.cookie = Zeroizing::new(
                response
                    .header_all("set-cookie")
                    .map(|e| e.split(';').next().unwrap_or(""))
                    .filter(|p| !p.is_empty())
                    .collect::<Vec<_>>()
                    .join("; "),
            );
        }
        if self.assert_current(&session.state).is_err() {
            return Err(ClientError::stale_after_send());
        }
        let response =
            response.map_err(|e| self.sanitize(&session.state, RawError::from_transport(e)))?;
        if !(200..300).contains(&response.status) {
            return Err(session.fail(RawError::http(response.status, response.data())));
        }
        Ok(&*session)
    }

    /// `setCurrentUpdateSet`.
    pub async fn set_current_update_set(&self, sys_id: &str) -> Result<Value, ClientError> {
        self.set_current_update_set_or(sys_id, |e, _| async { e })
            .await
    }

    /// [`Self::set_current_update_set`], running `on_failure` while the UI
    /// session is still open, so the session's `/logout.do` is the
    /// operation's last request (after e.g. the tool's fix-script lookup).
    /// `on_failure` also gets what the failure means for the change.
    pub async fn set_current_update_set_or<T, F, Fut>(
        &self,
        sys_id: &str,
        on_failure: F,
    ) -> Result<Value, T>
    where
        F: FnOnce(ClientError, PickerChange) -> Fut,
        Fut: Future<Output = T>,
    {
        let mut slot = None;
        let result = match self.set_current_update_set_in(sys_id, &mut slot).await {
            Ok(v) => Ok(v),
            Err(failure) => {
                let (e, change) = *failure;
                Err(on_failure(e, change).await)
            }
        };
        end_slot(slot).await;
        result
    }

    async fn set_current_update_set_in(
        &self,
        sys_id: &str,
        slot: &mut Option<PickerSession>,
    ) -> Result<Value, Box<(ClientError, PickerChange)>> {
        let not_sent = |e| Box::new((e, PickerChange::NotSent));
        if !is_sys_id(sys_id) {
            return Err(not_sent(ClientError::plain(
                "update_set_sys_id must be a 32-character lowercase hexadecimal sys_id",
            )));
        }
        let update_set = self
            .get_record("sys_update_set", sys_id, &RecordParams::default())
            .await
            .map_err(not_sent)?;
        let session = self.open_ui_picker_session(slot).await.map_err(not_sent)?;
        let previous = session.get(UPDATE_SET_PICKER).await.map_err(not_sent)?;
        let previous = previous
            .pointer("/result/current")
            .filter(|v| !v.is_null())
            .cloned();
        let name = update_set.get("name").cloned().unwrap_or(Value::Null);
        let response = session
            .put(UPDATE_SET_PICKER, &json!({"name": name, "sysId": sys_id}))
            .await
            .map_err(|e| {
                let change = put_failure(&e);
                Box::new((e, change))
            })?;
        self.sleep_ms(500).await;
        let current = session.get(UPDATE_SET_PICKER).await.map_err(|mut e| {
            // The PUT was already sent: this read's connect failure says
            // nothing about it.
            e.pre_send = false;
            Box::new((e, PickerChange::Unknown))
        })?;
        let current_id =
            str_at(&current, &["result", "current", "sysId"]).filter(|s| !s.is_empty());
        if current_id != Some(sys_id) {
            // A named other set: offer the fix script; no answer: unknown.
            let reported = current
                .pointer("/result/current/name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            let (change, current) = match (current_id, reported) {
                (Some(id), Some(name)) => (PickerChange::NotCurrent, format!("'{name}' ({id})")),
                (Some(id), None) => (PickerChange::NotCurrent, id.to_owned()),
                (None, _) => (PickerChange::Unknown, "unknown".to_owned()),
            };
            return Err(Box::new((
                ClientError::plain(format!(
                    "Update set verification failed: the instance reports the current update set is {current}, expected {sys_id}"
                )),
                change,
            )));
        }
        let prev = previous.map_or(Value::Null, |p| {
            json!({
                "name": p.get("name").filter(|v| truthy(v)).cloned().unwrap_or(Value::Null),
                "sys_id": p.get("sysId").filter(|v| truthy(v)).cloned().unwrap_or(Value::Null),
            })
        });
        Ok(json!({
            "success": true,
            "update_set": name,
            "sys_id": sys_id,
            "method": "ui_api",
            "verified": true,
            "previous_update_set": prev,
            "response": response,
        }))
    }

    /// `getCurrentUpdateSet`.
    pub async fn get_current_update_set(&self) -> Result<Value, ClientError> {
        let mut slot = None;
        let data = match self.open_ui_picker_session(&mut slot).await {
            Ok(session) => session.get(UPDATE_SET_PICKER).await,
            Err(e) => Err(e),
        };
        end_slot(slot).await;
        let data = data?;
        let current = data
            .pointer("/result/current")
            .cloned()
            .unwrap_or(Value::Null);
        let Some(sys_id) = current.get("sysId").filter(|v| truthy(v)).cloned() else {
            return Err(ClientError::plain(
                "Current update set was not returned by the ServiceNow update-set picker",
            ));
        };
        let name = current
            .get("name")
            .filter(|v| truthy(v))
            .cloned()
            .unwrap_or(Value::Null);
        Ok(json!({"result": {"name": name, "value": sys_id, "sys_id": sys_id}}))
    }

    /// The session user's current update set and application scope, from one
    /// picker session (the two REST writes of a tool call land in them).
    pub async fn get_session_context(&self) -> Result<SessionContext, ClientError> {
        let mut slot = None;
        let data = match self.open_ui_picker_session(&mut slot).await {
            Ok(session) => {
                let update_set = session.get(UPDATE_SET_PICKER).await;
                match update_set {
                    Ok(update_set) => session
                        .get(APPLICATION_PICKER)
                        .await
                        .map(|application| (update_set, application)),
                    Err(e) => Err(e),
                }
            }
            Err(e) => Err(e),
        };
        end_slot(slot).await;
        let (update_set, application) = data?;
        let current = update_set
            .pointer("/result/current")
            .cloned()
            .unwrap_or(Value::Null);
        let Some(update_set_id) = str_at(&current, &["sysId"]).filter(|s| !s.is_empty()) else {
            return Err(ClientError::plain(
                "Current update set was not returned by the ServiceNow update-set picker",
            ));
        };
        let application_id = application
            .pointer("/result/current")
            .and_then(|c| {
                c.as_str()
                    .or_else(|| c.get("sysId").and_then(Value::as_str))
            })
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                ClientError::plain(
                    "Current application was not returned by the ServiceNow application picker",
                )
            })?;
        Ok(SessionContext {
            update_set_id: update_set_id.to_owned(),
            update_set_name: str_at(&current, &["name"])
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            application_id: application_id.to_owned(),
        })
    }

    pub async fn list_update_sets(&self, query: &RecordQuery) -> Result<Value, ClientError> {
        self.get_records("sys_update_set", query).await
    }

    /// Persists the current application as the user preference
    /// `apps.current_app` (`sys_user_preference` of the session user), so a later
    /// session starts in it; the picker call alone is session-only (#103). The
    /// preference is updated if it exists, inserted otherwise, then the same row
    /// (by sys_id) is read back. If several rows exist, the most recently updated
    /// one is the one that is changed. Returns what was written, or why it could
    /// not be written or confirmed.
    async fn persist_current_application(&self, app_sys_id: &str) -> Result<Value, ClientError> {
        let current_user = self
            .rest(Method::Get, "/api/now/ui/user/current_user", None)
            .await?;
        let user = current_user
            .pointer("/result/user_sys_id")
            .and_then(Value::as_str)
            .filter(|u| is_sys_id(u))
            .ok_or_else(|| {
                ClientError::plain("the current user's sys_id was not returned by the UI API")
            })?
            .to_owned();
        let query = RecordQuery {
            query: Some(format!(
                "name={PREFERENCE_NAME}^user={user}^ORDERBYDESCsys_updated_on"
            )),
            limit: Some("1".to_owned()),
            fields: Some("sys_id,value".to_owned()),
            ..RecordQuery::default()
        };
        let existing = self.get_records(PREFERENCE_TABLE, &query).await?;
        let existing_id = existing
            .as_array()
            .and_then(|rows| rows.first())
            .and_then(|row| row.get("sys_id"))
            .and_then(Value::as_str)
            .filter(|id| is_sys_id(id))
            .map(str::to_owned);
        let (row_id, action) = if let Some(id) = existing_id {
            self.update_record(PREFERENCE_TABLE, &id, &json!({"value": app_sys_id}))
                .await?;
            (id, "updated")
        } else {
            let created = self
                .create_record(
                    PREFERENCE_TABLE,
                    &json!({"name": PREFERENCE_NAME, "user": user, "value": app_sys_id, "type": "string"}),
                )
                .await?;
            let id = created
                .get("sys_id")
                .and_then(Value::as_str)
                .filter(|id| is_sys_id(id))
                .ok_or_else(|| {
                    ClientError::plain(
                        "the preference was created but ServiceNow returned no sys_id to read it back",
                    )
                })?
                .to_owned();
            (id, "created")
        };
        let read_back = self
            .get_record(
                PREFERENCE_TABLE,
                &row_id,
                &RecordParams {
                    fields: Some("sys_id,value".to_owned()),
                    ..RecordParams::default()
                },
            )
            .await?;
        let stored = read_back.get("value").and_then(Value::as_str);
        if stored != Some(app_sys_id) {
            return Err(ClientError::plain(format!(
                "{PREFERENCE_NAME} reads back as {} after the write, expected {app_sys_id}",
                stored.filter(|s| !s.is_empty()).unwrap_or("empty")
            )));
        }
        Ok(json!({
            "name": PREFERENCE_NAME,
            "table": PREFERENCE_TABLE,
            "user": user,
            "sys_id": row_id,
            "value": app_sys_id,
            "action": action,
        }))
    }

    /// `setCurrentApplication`. Failures are reduced to a redacted summary.
    pub async fn set_current_application(&self, app_sys_id: &str) -> Result<Value, ClientError> {
        let start = self.now_ms();
        let mut auth_header: Option<String> = None;
        let mut slot = None;
        let result = self
            .set_current_application_inner(app_sys_id, start, &mut auth_header, &mut slot)
            .await;
        end_slot(slot).await;
        match result {
            Ok(v) => Ok(v),
            Err(error) => {
                let state = self.state();
                let mut redactor = state.redactor();
                if let Some(h) = &auth_header {
                    redactor.add_authorization_value(h);
                }
                let summary_message = redactor.redact(&error.message);
                let status = error.status;
                let message = match status {
                    Some(401) => "Authentication failed. Please check your credentials.".to_owned(),
                    Some(403) => "Access denied. Please verify:\n1. You have admin or developer role\n2. You have access to the application\n3. The application is active".to_owned(),
                    Some(404) => format!("Application not found with sys_id: {app_sys_id}"),
                    Some(s) if s >= 500 => format!("ServiceNow server error ({s}). Please try again later."),
                    _ => summary_message,
                };
                eprintln!("Failed to set current application: {message}");
                let mut safe =
                    ClientError::plain(format!("Failed to set current application: {message}"));
                safe.code = error.code;
                safe.status = status;
                Err(safe)
            }
        }
    }

    async fn set_current_application_inner(
        &self,
        app_sys_id: &str,
        start: i64,
        auth_header: &mut Option<String>,
        slot: &mut Option<PickerSession>,
    ) -> Result<Value, ClientError> {
        if app_sys_id.is_empty() {
            return Err(ClientError::plain("app_sys_id is required"));
        }
        let is_global = app_sys_id == "global";
        if !is_global && !is_sys_id(app_sys_id) {
            return Err(ClientError::plain(format!(
                "Invalid sys_id format: {app_sys_id}. Must be \"global\" or a 32-character lowercase hexadecimal sys_id."
            )));
        }
        let table = if is_global { "sys_scope" } else { "sys_app" };
        let app = match self
            .get_record(table, app_sys_id, &RecordParams::default())
            .await
        {
            Ok(app) => app,
            Err(e) if e.status == Some(404) => {
                return Err(ClientError::plain(format!(
                    "Application not found with sys_id: {app_sys_id}. Please verify the sys_id is correct."
                )));
            }
            Err(e) => return Err(e),
        };
        let session = self.open_ui_picker_session(slot).await?;
        *auth_header = Some(session.auth_header.clone());

        let previous_scope = match session.get(APPLICATION_PICKER).await {
            Ok(previous) => {
                let result = previous.get("result").cloned().unwrap_or(Value::Null);
                match result.get("current").filter(|v| truthy(v)) {
                    Some(current) => {
                        let name = result
                            .get("list")
                            .and_then(Value::as_array)
                            .and_then(|list| {
                                list.iter().find(|c| {
                                    let id = c
                                        .get("sysId")
                                        .filter(|v| truthy(v))
                                        .or_else(|| c.get("sys_id"));
                                    id == Some(current)
                                })
                            })
                            .and_then(|e| e.get("name"))
                            .filter(|v| truthy(v))
                            .cloned()
                            .unwrap_or(Value::Null);
                        json!({"sys_id": current, "name": name})
                    }
                    None => Value::Null,
                }
            }
            Err(e) => {
                eprintln!("Could not retrieve previous scope: {}", e.message);
                Value::Null
            }
        };

        let response = session
            .put(APPLICATION_PICKER, &json!({"app_id": app_sys_id}))
            .await?;
        self.sleep_ms(500).await;
        let verification = session.get(APPLICATION_PICKER).await;
        let (verified, verification_error) = match verification {
            Ok(v) => {
                let current = str_at(&v, &["result", "current"]);
                if current == Some(app_sys_id) {
                    (true, None)
                } else {
                    (
                        false,
                        Some(format!(
                            "Verification failed: Current app is {}, expected {app_sys_id}",
                            current.filter(|s| !s.is_empty()).unwrap_or("unknown")
                        )),
                    )
                }
            }
            Err(e) => (
                false,
                Some(format!("Verification query failed: {}", e.message)),
            ),
        };
        // The picker PUT is session-only; persist the scope for later sessions
        // (#103) only once the session itself shows it, and count a failed
        // write or read-back as an unverified change.
        let (persisted, persistence, persistence_error) = if verified {
            match self.persist_current_application(app_sys_id).await {
                Ok(mut p) => {
                    p["persisted"] = json!(true);
                    (true, p, None)
                }
                Err(e) => {
                    let message = format!(
                        "Could not persist the scope as the user preference {PREFERENCE_NAME}: {}",
                        e.message
                    );
                    (
                        false,
                        json!({"persisted": false, "name": PREFERENCE_NAME, "error": message}),
                        Some(message),
                    )
                }
            }
        } else {
            (
                false,
                json!({
                    "persisted": false,
                    "name": PREFERENCE_NAME,
                    "reason": "not attempted: the picker change was not verified",
                }),
                None,
            )
        };
        let verified = verified && persisted;
        let verification_error = verification_error.or(persistence_error);
        let now = self.now_ms();
        let mut warnings = Vec::new();
        if !verified {
            warnings.push("Could not verify scope change - please check ServiceNow UI".to_owned());
        }
        if let Some(e) = &verification_error {
            warnings.push(e.clone());
        }
        let scope = app
            .get("scope")
            .filter(|v| truthy(v))
            .cloned()
            .unwrap_or_else(|| json!("global"));
        Ok(json!({
            "success": true,
            "application": app.get("name").cloned().unwrap_or(Value::Null),
            "scope": scope,
            "sys_id": app_sys_id,
            "previous_scope": previous_scope,
            "verified": verified,
            "verification_error": verification_error,
            "persistence": persistence,
            "timestamp": format_iso(now),
            "execution_time_ms": now - start,
            "method": "ui_api+user_preference",
            "endpoint": APPLICATION_PICKER,
            "response": response,
            "warnings": warnings,
        }))
    }
}

/// JS truthiness for JSON values.
pub(crate) fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

//! Legacy HTTP+SSE adapter (MCP `2024-11-05` transport) on `/mcp`, porting the
//! session limits of 6.2.0 `src/http-server.js` `createHttpApp`.
//!
//! - `GET /mcp` opens a session; the first event is `endpoint` = `/mcp?sessionId=<id>`.
//! - `POST /mcp?sessionId=<id>` forwards one JSON-RPC message and answers `202`.
//! - Pending sessions (opened, not initialized) and live sessions are capped; idle,
//!   lifetime and setup timers close sessions; per-session and global POST queues
//!   and outstanding-request caps bound work. `notifications/cancelled` reaches
//!   rmcp, which cancels the handler (C7, review F3), and the late response is
//!   discarded; a stream disconnect alone does not cancel (see `handler.rs`).

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use axum::body::Bytes;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use hpm_types::context::{Principal, VerifiedHttpIdentity};
use rmcp::ServiceExt;
use rmcp::model::ClientJsonRpcMessage;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, WriteHalf};
use tokio::sync::{Notify, Semaphore, mpsc};
use tokio_util::sync::{CancellationToken, WaitForCancellationFutureOwned};

use super::body_budget::{BodyPermit, is_short_method, refused_response};
use super::expiry::StreamDeadline;
use super::json_error;
use super::limits::{HttpLimits, StreamPermit};
use crate::handler::ChargeLookup;
use crate::handler::McpHandler;

/// 6.2.0 `keepaliveIntervalMs` default.
pub const DEFAULT_KEEPALIVE: Duration = Duration::from_millis(15_000);
pub(crate) const SESSION_REFUSED: &str = "Invalid or missing session ID";
/// rmcp's stream transport drops longer lines silently, which would strand the
/// request's outstanding slot.
const MAX_LINE_BYTES: usize = 16 * 1024 * 1024;

/// FIFO admission with a bounded wait queue (6.2.0 `createSlotQueue`).
pub(crate) struct SlotQueue {
    slots: Arc<Semaphore>,
    waiting: AtomicUsize,
    max_waiting: usize,
}

pub(crate) enum Acquire {
    Granted(tokio::sync::OwnedSemaphorePermit),
    /// Queue full: the caller answers 429.
    Full,
    /// The queue was closed while waiting.
    Closed,
}

impl SlotQueue {
    pub(crate) fn new(max_active: usize, max_waiting: usize) -> Self {
        Self {
            slots: Arc::new(Semaphore::new(max_active)),
            waiting: AtomicUsize::new(0),
            max_waiting,
        }
    }

    pub(crate) async fn acquire(&self) -> Acquire {
        match self.slots.clone().try_acquire_owned() {
            Ok(p) => return Acquire::Granted(p),
            Err(tokio::sync::TryAcquireError::Closed) => return Acquire::Closed,
            Err(tokio::sync::TryAcquireError::NoPermits) => {}
        }
        if self
            .waiting
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |w| {
                (w < self.max_waiting).then_some(w + 1)
            })
            .is_err()
        {
            return Acquire::Full;
        }
        let r = self.slots.clone().acquire_owned().await;
        self.waiting.fetch_sub(1, Ordering::AcqRel);
        r.map_or(Acquire::Closed, Acquire::Granted)
    }

    pub(crate) fn close(&self) {
        self.slots.close();
    }
}

fn is_json_rpc_id(id: &Value) -> bool {
    id.is_string() || id.as_f64().is_some_and(f64::is_finite)
}

/// `${typeof id}:${id}`.
pub(crate) fn request_id_key(id: &Value) -> String {
    match id {
        Value::String(s) => format!("string:{s}"),
        n => format!("number:{n}"),
    }
}

pub(crate) fn json_rpc_request_key(m: &Value) -> Option<String> {
    let o = m.as_object()?;
    let id = o.get("id")?;
    (o.get("method").is_some_and(Value::is_string) && is_json_rpc_id(id))
        .then(|| request_id_key(id))
}

pub(crate) fn json_rpc_response_key(m: &Value) -> Option<String> {
    let o = m.as_object()?;
    let id = o.get("id")?;
    (!o.contains_key("method")
        && is_json_rpc_id(id)
        && (o.contains_key("result") || o.contains_key("error")))
    .then(|| request_id_key(id))
}

pub(crate) fn cancelled_request_key(m: &Value) -> Option<String> {
    let o = m.as_object()?;
    if o.get("method").and_then(Value::as_str) != Some("notifications/cancelled")
        || o.contains_key("id")
    {
        return None;
    }
    let id = o.get("params")?.get("requestId")?;
    is_json_rpc_id(id).then(|| request_id_key(id))
}

#[derive(Default)]
struct Outstanding {
    /// Each outstanding request, with its byte charge (see `BodyPermit::retain`)
    /// until its tool handler takes it. The handler holds the charge for as long
    /// as the call runs, so a call that is still running after the session closed
    /// stays charged. What nobody took is returned by `finish`, once the engine
    /// can start no more calls (not at `close`: a request the engine has read but
    /// not yet started would otherwise lose its charge just before it runs).
    keys: HashMap<String, Option<BodyPermit>>,
    /// Charges of requests that were cancelled before their handler took the
    /// charge. rmcp cancels the request but its handler still starts and runs (a
    /// tool stops itself when it sees the cancel), so the charge must outlive the
    /// cancel: the handler takes it from here, and `finish` returns what is left.
    /// Only charges of requests that may run long are kept, at most one session's
    /// outstanding cap of them; any other is returned at the cancel.
    orphans: HashMap<String, BodyPermit>,
    /// Set by `close` under the same lock: no key is reserved after the session's
    /// accounting was released, and the entries left in `keys` no longer count
    /// against the process-wide outstanding limit.
    closed: bool,
}

impl Outstanding {
    /// The handler's side of the charge: a cancelled request's charge first (its
    /// handler started before any request that reuses the id), else the one the
    /// request still holds in `keys`.
    fn take_charge(&mut self, key: &str) -> Option<BodyPermit> {
        self.orphans
            .remove(key)
            .or_else(|| self.keys.get_mut(key).and_then(Option::take))
    }

    /// Removes request `key`; returns the charge left to drop and whether the
    /// entry counted against the process-wide limit. On a cancel (`cancelled`) the
    /// charge of a request that may run long, which no handler took yet, moves to
    /// `orphans` (at most `orphan_cap` of them) instead of being returned.
    fn remove(
        &mut self,
        key: &str,
        cancelled: bool,
        orphan_cap: usize,
    ) -> Option<(Option<BodyPermit>, bool)> {
        let mut entry = self.keys.remove(key)?;
        if cancelled
            && !self.closed
            && self.orphans.len() < orphan_cap
            && entry.as_ref().is_some_and(BodyPermit::may_run_long)
            && let Some(charge) = entry.take()
        {
            self.orphans.insert(key.to_owned(), charge);
        }
        // After `close` the entry no longer counts against the limit.
        Some((entry, !self.closed))
    }
}

struct Session {
    id: String,
    /// Plan §5.3 rule 5: every POST must come from the opening principal.
    principal: Principal,
    writer: tokio::sync::Mutex<WriteHalf<tokio::io::DuplexStream>>,
    posts: SlotQueue,
    outstanding: Mutex<Outstanding>,
    cancelled: Mutex<HashSet<String>>,
    initialized: AtomicBool,
    closed: CancellationToken,
    activity: Notify,
    /// T-K02: the stream (and with it this session) ends at the credential expiry.
    deadline: StreamDeadline,
    /// PS-7: the admission slot, released when the session closes.
    permit: Mutex<Option<StreamPermit>>,
}

/// Process-wide request accounting shared by the SSE and Streamable paths.
pub(crate) struct GlobalLimits {
    pub(crate) post_slots: SlotQueue,
    outstanding: AtomicUsize,
    max_outstanding: usize,
}

impl GlobalLimits {
    pub(crate) fn new(limits: &HttpLimits) -> Self {
        Self {
            post_slots: SlotQueue::new(limits.max_concurrent_posts, limits.max_active_sessions),
            outstanding: AtomicUsize::new(0),
            max_outstanding: limits.max_outstanding_requests,
        }
    }

    /// Atomically reserves one outstanding request; `false` at the cap.
    pub(crate) fn reserve(&self) -> bool {
        self.outstanding
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < self.max_outstanding).then_some(n + 1)
            })
            .is_ok()
    }

    pub(crate) fn release(&self, n: usize) {
        self.outstanding.fetch_sub(n, Ordering::AcqRel);
    }
}

/// All legacy SSE sessions of one listener.
pub struct SseSessions {
    handler: McpHandler,
    limits: HttpLimits,
    keepalive: Duration,
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    global: Arc<GlobalLimits>,
    /// Live Streamable HTTP sessions, counted against the same session cap.
    other_sessions: Arc<AtomicUsize>,
    shutting_down: AtomicBool,
}

impl SseSessions {
    pub(crate) fn new(
        handler: McpHandler,
        limits: HttpLimits,
        keepalive: Duration,
        global: Arc<GlobalLimits>,
        other_sessions: Arc<AtomicUsize>,
    ) -> Arc<Self> {
        Arc::new(Self {
            handler,
            limits,
            keepalive,
            sessions: Mutex::new(HashMap::new()),
            global,
            other_sessions,
            shutting_down: AtomicBool::new(false),
        })
    }

    pub fn session_count(&self) -> usize {
        self.sessions.lock().map_or(0, |s| s.len())
    }

    pub(crate) fn is_shutting_down(&self) -> bool {
        self.shutting_down.load(Ordering::Acquire)
    }

    fn get(&self, id: &str) -> Option<Arc<Session>> {
        let s = self.sessions.lock().ok()?.get(id).cloned()?;
        (!s.closed.is_cancelled()).then_some(s)
    }

    /// Closes one session and releases its accounting; idempotent.
    fn close(&self, session: &Session) {
        if let Ok(mut s) = self.sessions.lock() {
            s.remove(&session.id);
        }
        session.closed.cancel();
        // Exactly when the session ends (LIM-S-06).
        drop(session.permit.lock().ok().and_then(|mut p| p.take()));
        session.posts.close();
        // The outstanding requests stop counting against the process-wide limit.
        // Their byte charges stay: a handler that is running owns its charge, and
        // `finish` returns the rest once the engine has stopped.
        let n = session.outstanding.lock().map_or(0, |mut o| {
            // Once: `close` runs again from the session task and the stream drop.
            if std::mem::replace(&mut o.closed, true) {
                0
            } else {
                o.keys.len()
            }
        });
        self.global.release(n);
        if let Ok(mut c) = session.cancelled.lock() {
            c.clear();
        }
    }

    /// The handler's side of the charge: takes the byte charge of request `key`.
    fn take_charge(session: &Session, key: &str) -> Option<BodyPermit> {
        session
            .outstanding
            .lock()
            .ok()
            .and_then(|mut o| o.take_charge(key))
    }

    /// Returns the byte charges of requests no handler took, once the session's
    /// engine has stopped and can start no more calls.
    fn finish(session: &Session) {
        let left = session.outstanding.lock().map_or_else(
            |_| (HashMap::new(), HashMap::new()),
            |mut o| (std::mem::take(&mut o.keys), std::mem::take(&mut o.orphans)),
        );
        drop(left);
    }

    fn release_outstanding(&self, session: &Session, key: &str) {
        self.release_key(session, key, false);
    }

    /// The request was cancelled: its slot in the outstanding counts is returned,
    /// but a charge its handler has not taken yet stays (see `Outstanding::orphans`).
    fn cancel_outstanding(&self, session: &Session, key: &str) {
        self.release_key(session, key, true);
    }

    fn release_key(&self, session: &Session, key: &str, cancelled: bool) {
        let removed = session.outstanding.lock().ok().and_then(|mut o| {
            o.remove(
                key,
                cancelled,
                self.limits.max_outstanding_requests_per_session,
            )
        });
        if let Some((charge, counted)) = removed {
            if counted {
                self.global.release(1);
            }
            drop(charge);
        }
    }

    /// Stops admitting sessions and closes every live one (6.2.0 `closeAllSessions`).
    pub fn close_all(&self) {
        // Set under the map lock so a concurrent `open` either sees it or is closed here.
        let all: Vec<Arc<Session>> = self
            .sessions
            .lock()
            .map(|s| {
                self.shutting_down.store(true, Ordering::Release);
                s.values().cloned().collect()
            })
            .unwrap_or_default();
        self.shutting_down.store(true, Ordering::Release);
        self.global.post_slots.close();
        for s in all {
            self.close(&s);
        }
    }

    /// `GET /mcp` with `Accept: text/event-stream`.
    pub fn open(self: &Arc<Self>, identity: VerifiedHttpIdentity) -> Response {
        self.open_with(identity, None)
    }

    /// [`SseSessions::open`] with the session's admission permit, kept until the
    /// session is closed and dropped on every refusal path.
    pub(crate) fn open_with(
        self: &Arc<Self>,
        identity: VerifiedHttpIdentity,
        permit: Option<StreamPermit>,
    ) -> Response {
        if self.is_shutting_down() {
            return json_error(StatusCode::SERVICE_UNAVAILABLE, "Server is shutting down");
        }
        let id = uuid::Uuid::new_v4().to_string();
        let (server_end, adapter_end) = tokio::io::duplex(1 << 16);
        let (adapter_r, adapter_w) = tokio::io::split(adapter_end);
        let session = Arc::new(Session {
            id: id.clone(),
            principal: identity.principal.clone(),
            writer: tokio::sync::Mutex::new(adapter_w),
            posts: SlotQueue::new(1, self.limits.max_queued_posts_per_session),
            outstanding: Mutex::new(Outstanding::default()),
            cancelled: Mutex::new(HashSet::new()),
            initialized: AtomicBool::new(false),
            closed: CancellationToken::new(),
            activity: Notify::new(),
            deadline: StreamDeadline::new(&identity),
            permit: Mutex::new(permit),
        });
        {
            let Ok(mut map) = self.sessions.lock() else {
                return json_error(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error");
            };
            if self.is_shutting_down() {
                return json_error(StatusCode::SERVICE_UNAVAILABLE, "Server is shutting down");
            }
            let pending = map
                .values()
                .filter(|s| !s.initialized.load(Ordering::Acquire))
                .count();
            let live = map.len() + self.other_sessions.load(Ordering::Acquire);
            if pending >= self.limits.max_pending_sessions
                || live >= self.limits.max_active_sessions
            {
                let mut r = json_error(StatusCode::TOO_MANY_REQUESTS, "Too many SSE sessions");
                r.headers_mut()
                    .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
                return r;
            }
            map.insert(id.clone(), session.clone());
        }

        // Session lifecycle: setup (initialize) deadline, then idle and lifetime.
        let charges: ChargeLookup = {
            // Weak: the handler lives as long as rmcp's service, which this
            // session owns through its writer.
            let session = Arc::downgrade(&session);
            Arc::new(move |key: &str| {
                session
                    .upgrade()
                    .and_then(|s| SseSessions::take_charge(&s, key))
            })
        };
        let handler = self
            .handler
            .for_session(identity, session.closed.clone(), charges);
        let sessions = self.clone();
        let s = session.clone();
        tokio::spawn(async move {
            let limits = &sessions.limits;
            let lifetime = tokio::time::sleep(limits.session_max_lifetime);
            tokio::pin!(lifetime);
            let expired = s.deadline.expired();
            tokio::pin!(expired);
            let running = tokio::select! {
                r = handler.serve(server_end) => r.ok(),
                () = tokio::time::sleep(limits.session_setup_timeout) => None,
                () = &mut expired => None,
                () = s.closed.cancelled() => None,
            };
            if let Some(running) = running {
                s.initialized.store(true, Ordering::Release);
                loop {
                    tokio::select! {
                        () = s.activity.notified() => {}
                        () = tokio::time::sleep(limits.session_idle_timeout) => break,
                        () = &mut lifetime => break,
                        () = &mut expired => break,
                        () = s.closed.cancelled() => break,
                    }
                }
                // Close first, so in-flight calls see teardown (not a cancel)
                // when rmcp cancels their request tokens (review L4).
                sessions.close(&s);
                let _ = running.cancel().await;
            }
            sessions.close(&s);
            Self::finish(&s);
        });

        // Server → client: one `message` event per JSON-RPC line.
        let (tx, rx) = mpsc::channel::<Event>(64);
        let endpoint = Event::default()
            .event("endpoint")
            .data(format!("/mcp?sessionId={id}"));
        let _ = tx.try_send(endpoint);
        let sessions = self.clone();
        let s = session.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(adapter_r).lines();
            loop {
                let line = tokio::select! {
                    l = lines.next_line() => l,
                    () = s.closed.cancelled() => break,
                };
                let Ok(Some(line)) = line else { break };
                s.activity.notify_one();
                if let Some(key) = serde_json::from_str::<Value>(&line)
                    .ok()
                    .as_ref()
                    .and_then(json_rpc_response_key)
                {
                    sessions.release_outstanding(&s, &key);
                    if s.cancelled.lock().is_ok_and(|mut c| c.remove(&key)) {
                        continue;
                    }
                }
                // A client that stops reading must not keep the session alive.
                let event = Event::default().event("message").data(line);
                tokio::select! {
                    r = tx.send(event) => if r.is_err() { break },
                    () = s.closed.cancelled() => break,
                }
            }
            sessions.close(&s);
        });

        let stream = EventStream {
            rx,
            closed: Box::pin(session.closed.clone().cancelled_owned()),
            _guard: CloseOnDrop {
                sessions: self.clone(),
                session,
            },
        };
        let mut r = Sse::new(stream)
            .keep_alive(KeepAlive::new().interval(self.keepalive).text("keepalive"))
            .into_response();
        let h = r.headers_mut();
        h.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-cache, no-transform"),
        );
        h.insert("x-accel-buffering", HeaderValue::from_static("no"));
        r
    }

    /// `POST /mcp?sessionId=<id>`. `body` is the raw request body and `permit` its
    /// admission (held while the request waits for its turn; a request that stays
    /// outstanding keeps a byte charge until it ends); `identity` is the verified
    /// identity of this request.
    pub(crate) async fn post(
        &self,
        session_id: &str,
        identity: &VerifiedHttpIdentity,
        headers: &HeaderMap,
        body: Bytes,
        permit: BodyPermit,
    ) -> Response {
        let Some(session) = self.get(session_id) else {
            // Recorded deviation (plan §5.3 rule 7): 404, 6.2.0 answered 400.
            return json_error(StatusCode::NOT_FOUND, SESSION_REFUSED);
        };
        // Rule 5: indistinguishable from an unknown session for another principal.
        if session.principal != identity.principal {
            return json_error(StatusCode::NOT_FOUND, SESSION_REFUSED);
        }
        session.deadline.refresh(identity);
        let is_json = headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(';').next())
            .is_some_and(|m| m.trim().eq_ignore_ascii_case("application/json"));
        if !is_json {
            return json_error(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "Content-Type must be application/json",
            );
        }
        let _turn = match session.posts.acquire().await {
            Acquire::Granted(p) => p,
            Acquire::Full => {
                return json_error(
                    StatusCode::TOO_MANY_REQUESTS,
                    "Too many queued requests for this session",
                );
            }
            Acquire::Closed => return json_error(StatusCode::NOT_FOUND, SESSION_REFUSED),
        };
        let _global = match self.global.post_slots.acquire().await {
            Acquire::Granted(p) => p,
            Acquire::Full => {
                return json_error(
                    StatusCode::TOO_MANY_REQUESTS,
                    "Too many concurrent requests",
                );
            }
            Acquire::Closed => return json_error(StatusCode::NOT_FOUND, SESSION_REFUSED),
        };
        if session.closed.is_cancelled() {
            return json_error(StatusCode::NOT_FOUND, SESSION_REFUSED);
        }
        session.activity.notify_one();
        let Ok(message) = serde_json::from_slice::<Value>(&body) else {
            return json_error(StatusCode::BAD_REQUEST, "Invalid JSON body");
        };
        // C11 (review L5): same JSON-RPC rejection as Streamable HTTP and stdio.
        if message.is_array() {
            return (
                StatusCode::BAD_REQUEST,
                axum::Json(serde_json::json!({"jsonrpc": "2.0", "id": null, "error": {
                    "code": -32600, "message": "Batch requests are not supported"}})),
            )
                .into_response();
        }
        self.dispatch(&session, message, permit).await
    }

    async fn dispatch(
        &self,
        session: &Session,
        message: Value,
        mut permit: BodyPermit,
    ) -> Response {
        // The message is consumed by a function that cannot await, so the `Value`
        // (many times the size of its text) cannot be alive while the writer lock
        // is awaited below.
        let Prepared {
            line,
            cancelled,
            request_key,
            may_run_long,
        } = match prepare(message) {
            Ok(p) => p,
            Err(refusal) => return *refusal,
        };
        // F3/C7: the notification reaches rmcp, which cancels the handler and drops
        // its response, so the slot is released now. A response rmcp sent before
        // it saw the cancel is discarded via `cancelled`; that set is bounded and
        // forgets an id once the client reuses it.
        if let Some(key) = cancelled
            && session
                .outstanding
                .lock()
                .is_ok_and(|o| o.keys.contains_key(&key))
        {
            if let Ok(mut c) = session.cancelled.lock() {
                if c.len() >= self.limits.max_outstanding_requests_per_session {
                    c.clear();
                }
                c.insert(key.clone());
            }
            self.cancel_outstanding(session, &key);
        }
        if let Some(key) = &request_key {
            let Ok(mut o) = session.outstanding.lock() else {
                return json_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Failed to process message",
                );
            };
            if o.closed {
                return json_error(StatusCode::NOT_FOUND, SESSION_REFUSED);
            }
            if o.keys.contains_key(key) {
                return json_error(StatusCode::BAD_REQUEST, "Duplicate request id");
            }
            if o.keys.len() >= self.limits.max_outstanding_requests_per_session {
                return json_error(
                    StatusCode::TOO_MANY_REQUESTS,
                    "Too many outstanding requests",
                );
            }
            // The request keeps its arguments in memory until its response or
            // cancel: charge them to the principal's share and the budget. The
            // count slot of `permit` is returned when this call ends.
            permit.may_run_long = may_run_long;
            let charge = match permit.retain() {
                Ok(c) => c,
                Err(why) => return refused_response(why),
            };
            if !self.global.reserve() {
                return json_error(
                    StatusCode::TOO_MANY_REQUESTS,
                    "Too many outstanding requests",
                );
            }
            o.keys.insert(key.clone(), Some(charge));
            if let Ok(mut c) = session.cancelled.lock() {
                c.remove(key);
            }
        }
        if session.writer.lock().await.write_all(&line).await.is_err() {
            if let Some(key) = &request_key {
                self.release_outstanding(session, key);
            }
            return json_error(StatusCode::NOT_FOUND, SESSION_REFUSED);
        }
        (StatusCode::ACCEPTED, "Accepted").into_response()
    }
}

/// What `dispatch` needs from a message once it is validated.
struct Prepared {
    /// The message as one newline-terminated JSON line.
    line: Vec<u8>,
    /// The request a `notifications/cancelled` message cancels.
    cancelled: Option<String>,
    /// The key of the request the message is, if it is one.
    request_key: Option<String>,
    /// Whether the request may run for long (every method but the short ones).
    may_run_long: bool,
}

/// Validates `message` and extracts what the dispatch needs, consuming it. A
/// refusal is the response to send. Synchronous on purpose: the `Value` is dropped
/// here, before the caller can wait for anything.
fn prepare(message: Value) -> Result<Prepared, Box<Response>> {
    // Only messages rmcp will accept may reserve a slot: rmcp answers malformed
    // ones without their id, which would never release it (review M3).
    if serde_json::from_value::<ClientJsonRpcMessage>(message.clone()).is_err() {
        return Err(Box::new(json_error(
            StatusCode::BAD_REQUEST,
            "Invalid message",
        )));
    }
    let mut line = message.to_string().into_bytes();
    if line.len() >= MAX_LINE_BYTES {
        return Err(Box::new(json_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Request body too large",
        )));
    }
    line.push(b'\n');
    Ok(Prepared {
        line,
        cancelled: cancelled_request_key(&message),
        request_key: json_rpc_request_key(&message),
        may_run_long: !is_short_method(message.get("method").and_then(Value::as_str)),
    })
}

/// Closes the session when the client drops the event stream.
struct CloseOnDrop {
    sessions: Arc<SseSessions>,
    session: Arc<Session>,
}

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        self.sessions.close(&self.session);
    }
}

struct EventStream {
    rx: mpsc::Receiver<Event>,
    /// Ends the response when the session closes, even with events still queued.
    closed: Pin<Box<WaitForCancellationFutureOwned>>,
    _guard: CloseOnDrop,
}

impl futures_core::Stream for EventStream {
    type Item = Result<Event, Infallible>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.closed.as_mut().poll(cx).is_ready() {
            return Poll::Ready(None);
        }
        self.rx.poll_recv(cx).map(|e| e.map(Ok))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // http-server.test.js outstanding-id bookkeeping ('typeof:id' keys)
    #[test]
    fn json_rpc_keys() {
        assert_eq!(
            json_rpc_request_key(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list"})),
            Some("number:1".into())
        );
        assert_eq!(
            json_rpc_request_key(&json!({"id":"1","method":"x"})),
            Some("string:1".into())
        );
        assert_eq!(json_rpc_request_key(&json!({"id":null,"method":"x"})), None);
        assert_eq!(
            json_rpc_request_key(&json!({"method":"notifications/x"})),
            None
        );
        assert_eq!(json_rpc_request_key(&json!([{"id":1,"method":"x"}])), None);
        assert_eq!(
            json_rpc_response_key(&json!({"id":1,"result":{}})),
            Some("number:1".into())
        );
        assert_eq!(json_rpc_response_key(&json!({"id":1})), None);
        assert_eq!(
            json_rpc_response_key(&json!({"id":1,"method":"x","result":{}})),
            None
        );
        assert_eq!(
            cancelled_request_key(
                &json!({"method":"notifications/cancelled","params":{"requestId":"a"}})
            ),
            Some("string:a".into())
        );
        assert_eq!(
            cancelled_request_key(
                &json!({"id":2,"method":"notifications/cancelled","params":{"requestId":1}})
            ),
            None
        );
    }

    // A cancel that overtakes the handler leaves its charge in place: the handler
    // still starts and takes it, and the slot is free only when the handler ends.
    // (A request that ends with its response needs none.)
    #[test]
    fn a_cancel_before_the_handler_takes_its_charge_keeps_it() {
        use crate::transport::body_budget::BodyBudget;
        let limits = HttpLimits {
            max_outstanding_requests_per_session: 1,
            ..HttpLimits::default()
        };
        let budget = BodyBudget::new(&limits);
        let who = Principal::Federated {
            org: "acme".into(),
            iss: "https://idp.example".into(),
            sub: "alice".into(),
        };
        let charge = |runs_long: bool| {
            let mut p = budget.try_admit(&who, 100).expect("admit");
            p.may_run_long = runs_long;
            p.retain().expect("charge")
        };
        let mut o = Outstanding::default();
        o.keys.insert("number:1".into(), Some(charge(true)));
        // The cancel arrives first: the key is gone, the charge stays.
        let (left, counted) = o.remove("number:1", true, 1).expect("known key");
        assert!(left.is_none() && counted);
        // The principal's one slot is still taken.
        assert!(
            budget
                .try_admit(&who, 100)
                .expect("admit")
                .retain()
                .is_err()
        );
        // The handler starts and takes it; the slot frees when the handler ends.
        let held = o.take_charge("number:1").expect("orphaned charge");
        assert!(o.take_charge("number:1").is_none());
        assert!(
            budget
                .try_admit(&who, 100)
                .expect("admit")
                .retain()
                .is_err()
        );
        drop(held);
        let again = budget.try_admit(&who, 100).expect("admit").retain();
        assert!(again.is_ok());
        drop(again);
        // A request that ends with its response is not kept, nor is a charge past
        // the cap, nor one of a session that closed.
        o.keys.insert("number:2".into(), Some(charge(false)));
        let (left, _) = o.remove("number:2", true, 1).expect("known key");
        assert!(left.is_some() && o.orphans.is_empty());
        drop(left);
        o.keys.insert("number:3".into(), Some(charge(true)));
        o.orphans.insert("number:9".into(), charge(false));
        let (left, _) = o.remove("number:3", true, 1).expect("known key");
        assert!(left.is_some());
        drop(left);
        o.orphans.clear();
        o.closed = true;
        o.keys.insert("number:4".into(), Some(charge(true)));
        let (left, counted) = o.remove("number:4", true, 1).expect("known key");
        assert!(left.is_some() && !counted);
    }

    // createSlotQueue: one active, bounded waiters, close wakes waiters with false
    #[tokio::test]
    async fn slot_queue() {
        let q = Arc::new(SlotQueue::new(1, 1));
        let Acquire::Granted(first) = q.acquire().await else {
            panic!("first slot")
        };
        let q2 = q.clone();
        let waiter = tokio::spawn(async move { matches!(q2.acquire().await, Acquire::Granted(_)) });
        tokio::task::yield_now().await;
        while q.waiting.load(Ordering::Acquire) == 0 {
            tokio::task::yield_now().await;
        }
        assert!(matches!(q.acquire().await, Acquire::Full));
        drop(first);
        assert!(waiter.await.expect("join"));
        let Acquire::Granted(_held) = q.acquire().await else {
            panic!("released slot")
        };
        let q3 = q.clone();
        let closed = tokio::spawn(async move { matches!(q3.acquire().await, Acquire::Closed) });
        while q.waiting.load(Ordering::Acquire) == 0 {
            tokio::task::yield_now().await;
        }
        q.close();
        assert!(closed.await.expect("join"));
    }
}

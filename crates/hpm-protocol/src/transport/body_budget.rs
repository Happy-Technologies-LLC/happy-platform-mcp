//! Admission for POST bodies, decided before a single body byte is read.
//!
//! A POST body is buffered whole (the JSON-RPC message is parsed and handed to
//! rmcp as one `Bytes`), so memory is spent per in-flight body. Three bounds
//! apply, all checked after authentication and before the read starts:
//!
//! - a per-principal cap on in-flight bodies and on their reserved bytes, so one
//!   principal cannot take the whole budget;
//! - a global budget of in-flight body bytes, charged the declared
//!   `Content-Length` (or `max_json_bytes` when the length is not declared);
//! - a body-read deadline measured from the start of the read, much shorter than
//!   `request_timeout`, so a stalled or slow-drip body gives its memory back.
//!
//! A body that is read is then scanned for its structural token count (see
//! [`exceeds_json_nodes`]): the parsed `Value` is many times the size of its text
//! (36-90x for the densest shapes), and the count bounds that.
//!
//! A request that is outstanding (a JSON-RPC call whose response has not been sent)
//! keeps its arguments in memory until it ends, long after the body was handed to
//! the MCP engine and its count slot was returned. It is charged to the same
//! per-principal share and global budget for that time (see
//! [`BodyPermit::retain`]): an estimate of the memory it holds, taken from the
//! body's size and structural token count. The charge lives as long as the memory
//! does: the transport holds it until the tool handler takes it (a [`RequestCharge`]
//! for Streamable HTTP, the session's outstanding map for legacy SSE), and the
//! handler holds it until its call ends, whatever ends it (a response, a cancel, a
//! panic, a session that closed while the call still ran). A call that does not fit
//! is refused like a body that does not fit.
//!
//! A request whose charge is at most [`SMALL_CHARGE`] is not subject to the byte
//! share (it is still counted in it), so a principal that holds its whole share
//! with large calls can still ping and list tools. Whether it can run for long is
//! decided by its method: only the methods of [`is_short_method`] are known to end
//! with their response. Every other request takes a small-call slot, held for as
//! long as its handler runs (a tool, a resource read, or any handler an embedder
//! adds can run for minutes): the principal may run at most
//! `max_outstanding_requests_per_session` of them (`429`), and the process at most
//! the derived process cap (`503`). The process cap is derived from the
//! existing limits so that it takes at least as many principals to fill it as it
//! takes to fill the byte budget: `max(max_outstanding_requests,
//! (max_inflight_body_bytes / principal share) x max_outstanding_requests_per_session)`,
//! which is 128 at the defaults (8 principals x 16). It bounds the memory of
//! running small requests to that many times [`SMALL_CHARGE`] (8 MiB at the
//! defaults, plus the fixed cost of a running task), however many sessions are
//! opened and abandoned.
//!
//! A refusal is immediate: nothing queues while holding memory.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;
use hpm_types::context::Principal;
use tokio::sync::Semaphore;

use super::json_error;
use super::limits::HttpLimits;

/// Why a body was not admitted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refused {
    /// The principal already has its cap of bodies in flight.
    Principal,
    /// The global byte budget has no room for this body.
    Global,
}

/// The global byte budget and the per-principal counts. One per listener.
pub(crate) struct BodyBudget {
    bytes: Semaphore,
    total: usize,
    per_principal: usize,
    /// Reserved bytes one principal may hold: `max(max_json_bytes, total / 8)`, so
    /// at least eight principals are needed to take the whole budget.
    per_principal_bytes: usize,
    /// Slots for running small requests, all principals together.
    small: Semaphore,
    /// Small-request slots one principal may hold.
    small_per_principal: usize,
    open: Mutex<HashMap<Principal, Held>>,
}

/// What one principal has in flight.
#[derive(Clone, Copy, Default)]
struct Held {
    /// Bodies being read.
    bodies: usize,
    /// Bytes reserved by the bodies being read.
    bytes: usize,
    /// Bytes charged to outstanding requests. Counted apart from `bytes`, so a
    /// principal whose calls are all outstanding can still send a small message
    /// (a cancel, a ping): each kind is capped at the principal's share.
    retained: usize,
    /// Small-request slots held (running requests charged at most
    /// [`SMALL_CHARGE`]).
    small: usize,
}

/// Bytes of memory a request is assumed to hold per byte of its body while it is
/// outstanding: the buffer, the engine's parse, the handler's arguments and the
/// copy the dispatcher keeps for its audit record.
const COPIES_PER_BODY_BYTE: usize = 4;
/// A request charged this many bytes or fewer is not refused for lack of share:
/// it is counted in the principal's share (so large calls see it) but takes no
/// bytes of the global budget. It takes a small-request slot instead, for as long
/// as it is outstanding: at most `max_outstanding_requests_per_session` (16 by
/// default) per principal and the derived process cap in all (see the module
/// docs: 128 at the defaults), so the memory of running small requests is bounded
/// by 128 x this size (8 MiB) plus the fixed cost of each running call.
const SMALL_CHARGE: usize = 64 * 1024;
/// Bytes assumed per structural token, all copies together: a parsed `Value`
/// costs tens of bytes for each element or member whatever the text length.
/// Measured on a debug build holding 20 calls of 98,000 nested `[0]` elements:
/// about 430 bytes of resident memory per token.
const BYTES_PER_NODE: usize = 448;

/// The estimated memory held by an outstanding request of `len` body bytes and
/// `nodes` structural tokens.
fn retained_cost(len: usize, nodes: usize) -> usize {
    len.saturating_mul(COPIES_PER_BODY_BYTE)
        .saturating_add(nodes.saturating_mul(BYTES_PER_NODE))
}

/// Whether a request of this method is known to end with its response, whatever
/// the embedder adds: such a request needs no small-call slot. The list is
/// explicit, so a method it does not name (including `tools/call`,
/// `resources/read`, `prompts/get` and anything an embedder's handler serves) takes
/// a slot for as long as it runs.
///
/// - `ping`, `initialize`, `server/discover`: answered by the engine or from static
///   data, without awaiting anything.
/// - `tools/list`, `resources/list`, `skills/list`, `skills/get`: a per-caller
///   filter over the registry; they do not run the tools or read the resources.
/// - `prompts/list`, `resources/templates/list`: no prompts or templates exist;
///   the answer is a constant.
/// - `subscriptions/listen`: lives as long as the stream does, by design. Its
///   count is bounded by the per-principal stream admission (and by
///   `max_outstanding_requests`), and it holds no arguments.
pub(crate) fn is_short_method(method: Option<&str>) -> bool {
    matches!(
        method,
        Some(
            "ping"
                | "initialize"
                | "server/discover"
                | "tools/list"
                | "resources/list"
                | "skills/list"
                | "skills/get"
                | "prompts/list"
                | "resources/templates/list"
                | "subscriptions/listen"
        )
    )
}

/// Holds a share of the budget; dropping it returns the bytes and the
/// principal's slot. A permit starts as one body in flight (a count slot and its
/// reservation); [`BodyPermit::retain`] splits off the part an outstanding request
/// keeps.
#[must_use = "dropping the permit releases its share of the budget"]
pub(crate) struct BodyPermit {
    budget: Arc<BodyBudget>,
    principal: Principal,
    /// Count slots held: 1 for a body being read, 0 for a retained charge.
    bodies: usize,
    /// Bytes counted against the principal's share.
    bytes: usize,
    /// Bytes taken from the global budget: `bytes`, except for a small retained
    /// charge, which does not touch it.
    permits: usize,
    /// Small-request slots held: 1 for a small retained charge, else 0.
    small: usize,
    /// Whether `bytes` is the charge of an outstanding request rather than the
    /// reservation of a body being read.
    retained: bool,
    /// What the request will hold once it is outstanding, from its body.
    cost: usize,
    /// Whether the request may run for long, so a small one takes a small-request
    /// slot: every method but [`is_short_method`]'s. Set by the caller.
    pub(crate) may_run_long: bool,
}

impl Drop for BodyPermit {
    fn drop(&mut self) {
        // The map holds plain counters that are updated in one step, so a lock
        // poisoned by a panic elsewhere is still consistent: recover it rather
        // than leak this share.
        let mut open = self
            .budget
            .open
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(h) = open.get_mut(&self.principal) {
            h.bodies -= self.bodies;
            h.small -= self.small;
            if self.retained {
                h.retained -= self.bytes;
            } else {
                h.bytes -= self.bytes;
            }
            if h.bodies == 0 && h.bytes == 0 && h.retained == 0 && h.small == 0 {
                open.remove(&self.principal);
            }
        }
        self.budget.bytes.add_permits(self.permits);
        self.budget.small.add_permits(self.small);
    }
}

impl BodyPermit {
    /// Whether the request this charge belongs to may run for long: a slot holder.
    pub(crate) fn may_run_long(&self) -> bool {
        self.may_run_long
    }

    /// Turns this body's reservation into the charge of an outstanding request:
    /// the reservation is returned and the returned permit holds the request's
    /// estimated memory (no count slot), to be kept until the request ends. The
    /// charge is capped at the principal's share and the whole budget, so a
    /// request that is too large for them alone is still admitted when nothing
    /// else of the principal's is outstanding; the share limits the principal's
    /// outstanding requests, as it limits its bodies being read. A charge of
    /// [`SMALL_CHARGE`] or less takes a small-request slot instead of bytes of the
    /// global budget, and is refused when the principal or the process has none
    /// free. When it does not fit, nothing changes and `self` still holds its
    /// reservation.
    pub(crate) fn retain(&mut self) -> Result<BodyPermit, Refused> {
        let budget = &self.budget;
        let charge = self.cost.min(budget.per_principal_bytes).min(budget.total);
        let small = charge <= SMALL_CHARGE;
        let mut open = budget.open.lock().unwrap_or_else(PoisonError::into_inner);
        let held = open.get(&self.principal).copied().unwrap_or_default();
        if small {
            if self.may_run_long && held.small >= budget.small_per_principal {
                return Err(Refused::Principal);
            }
        } else if held.retained + charge > budget.per_principal_bytes {
            return Err(Refused::Principal);
        }
        let permits = if small { 0 } else { charge };
        // A small charge acquires nothing from the byte budget, so this slot is the
        // only thing that can still fail, and it is taken before anything changes.
        let slot = small && self.may_run_long;
        if slot && budget.small.try_acquire().map(|p| p.forget()).is_err() {
            return Err(Refused::Global);
        }
        if permits > self.permits {
            // Fails closed: a charge is returned in full when it ends, so it must
            // be taken in full.
            let more = u32::try_from(permits - self.permits).map_err(|_| Refused::Global)?;
            budget
                .bytes
                .try_acquire_many(more)
                .map_err(|_| Refused::Global)?
                .forget();
        } else {
            budget.bytes.add_permits(self.permits - permits);
        }
        let h = open.entry(self.principal.clone()).or_default();
        h.bytes -= self.bytes;
        h.retained += charge;
        h.small += usize::from(slot);
        self.bytes = 0;
        self.permits = 0;
        Ok(BodyPermit {
            budget: budget.clone(),
            principal: self.principal.clone(),
            bodies: 0,
            bytes: charge,
            permits,
            small: usize::from(slot),
            retained: true,
            cost: 0,
            may_run_long: self.may_run_long,
        })
    }
}

/// The byte charge of a Streamable HTTP request, carried to its tool handler in
/// the request's extensions. The handler takes the permit and holds it until its
/// call ends; whatever it leaves is released when the transport's response ends
/// and the engine drops the request.
#[derive(Clone)]
pub(crate) struct RequestCharge(Arc<Mutex<Option<BodyPermit>>>);

impl RequestCharge {
    pub(crate) fn new(permit: BodyPermit) -> Self {
        Self(Arc::new(Mutex::new(Some(permit))))
    }

    /// Takes the permit, once; `None` when it was taken already.
    pub(crate) fn take(&self) -> Option<BodyPermit> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}

impl BodyBudget {
    pub(crate) fn new(limits: &HttpLimits) -> Arc<Self> {
        // The budget is counted in `u32` units (`Semaphore::acquire_many`), so no
        // charge, which never exceeds it, can fail to convert and be returned in a
        // different amount than it was taken.
        let total = limits
            .max_inflight_body_bytes
            .min(Semaphore::MAX_PERMITS)
            .min(u32::MAX as usize);
        let per_principal_bytes = limits.max_json_bytes.max(total / 8);
        // Slots for running small requests: as many principals as the byte budget
        // takes to fill, each with its own cap, but never fewer than the
        // configured process-wide count of outstanding requests.
        let small_total = (total / per_principal_bytes.max(1))
            .saturating_mul(limits.max_outstanding_requests_per_session)
            .max(limits.max_outstanding_requests)
            .min(Semaphore::MAX_PERMITS);
        Arc::new(Self {
            bytes: Semaphore::new(total),
            total,
            per_principal: limits.max_inflight_bodies_per_principal,
            per_principal_bytes,
            small: Semaphore::new(small_total),
            small_per_principal: limits.max_outstanding_requests_per_session,
            open: Mutex::new(HashMap::new()),
        })
    }

    /// Reserves `charge` bytes and one slot for `principal`, or refuses at once.
    /// A charge above the whole budget is clamped to it, so a budget set below
    /// `max_json_bytes` still admits a body, one at a time.
    pub(crate) fn try_admit(
        self: &Arc<Self>,
        principal: &Principal,
        charge: usize,
    ) -> Result<BodyPermit, Refused> {
        let charge = charge.min(self.total);
        let permits = u32::try_from(charge).map_err(|_| Refused::Global)?;
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        let held = open.get(principal).copied().unwrap_or_default();
        if held.bodies >= self.per_principal || held.bytes + charge > self.per_principal_bytes {
            return Err(Refused::Principal);
        }
        self.bytes
            .try_acquire_many(permits)
            .map_err(|_| Refused::Global)?
            .forget();
        let h = open.entry(principal.clone()).or_default();
        h.bodies += 1;
        h.bytes += charge;
        Ok(BodyPermit {
            budget: self.clone(),
            principal: principal.clone(),
            bodies: 1,
            bytes: charge,
            permits: charge,
            small: 0,
            retained: false,
            cost: 0,
            may_run_long: true,
        })
    }

    /// Bytes not currently reserved.
    #[cfg(test)]
    fn available(&self) -> usize {
        self.bytes.available_permits()
    }

    /// In-flight bodies of `principal`.
    #[cfg(test)]
    fn in_flight(&self, principal: &Principal) -> usize {
        self.open
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(principal)
            .map_or(0, |h| h.bodies)
    }

    /// Bytes held by `principal`: bodies being read plus outstanding requests.
    #[cfg(test)]
    fn held_bytes(&self, principal: &Principal) -> usize {
        self.open
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(principal)
            .map_or(0, |h| h.bytes + h.retained)
    }
}

/// The declared body length, when the header is a single plain number.
fn declared_length(headers: &HeaderMap) -> Option<usize> {
    let mut values = headers.get_all(header::CONTENT_LENGTH).iter();
    let (Some(v), None) = (values.next(), values.next()) else {
        return None;
    };
    v.to_str().ok()?.trim().parse().ok()
}

/// The number of structural JSON tokens (`[`, `{`, `,`, `:`) outside strings in
/// `body`, or `None` when there are more than `max`. Every parsed value costs at
/// least one of them, so the count bounds the size of the parsed tree (and of any
/// other parse of the same text) to a small multiple of `max`, whatever the shape
/// of the body. A string is skipped whole, honouring backslash escapes, so its
/// content is never counted. Text that is not valid JSON may count either way: the
/// parser refuses it afterwards.
pub(crate) fn json_node_count(body: &[u8], max: usize) -> Option<usize> {
    let mut nodes = 0usize;
    let mut in_string = false;
    let mut bytes = body.iter();
    while let Some(&c) = bytes.next() {
        if in_string {
            match c {
                b'\\' => {
                    bytes.next();
                }
                b'"' => in_string = false,
                _ => {}
            }
        } else {
            match c {
                b'"' => in_string = true,
                b'[' | b'{' | b',' | b':' => {
                    nodes += 1;
                    if nodes > max {
                        return None;
                    }
                }
                _ => {}
            }
        }
    }
    Some(nodes)
}

fn refusal(status: StatusCode, msg: &str) -> Response {
    let mut r = json_error(status, msg);
    r.headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
    r
}

/// The response to a refusal: `429` when the principal is over its own cap, `503`
/// when the listener as a whole has no room.
pub(crate) fn refused_response(why: Refused) -> Response {
    match why {
        Refused::Principal => principal_refused(),
        Refused::Global => global_refused(),
    }
}

/// `429`: this principal is over its own cap, so it is the one to slow down (the
/// same answer as the per-principal session and stream admission).
fn principal_refused() -> Response {
    refusal(
        StatusCode::TOO_MANY_REQUESTS,
        "Too many requests in flight for this principal",
    )
}

/// `503`: the listener as a whole has no room for another body. No single client
/// is at fault, and a load balancer reads 503 with `Retry-After` as "try another
/// replica or retry shortly".
fn global_refused() -> Response {
    refusal(
        StatusCode::SERVICE_UNAVAILABLE,
        "Server is busy receiving other requests",
    )
}

/// Admits the body of one POST, reads it under the read deadline and returns the
/// bytes with the permit that must be held for as long as they are; the permit
/// also knows what the request will hold if it becomes outstanding (see
/// [`BodyPermit::retain`]). The body is
/// not polled until it is admitted. A body with more than `max_json_nodes`
/// structural tokens is refused `413` after the read. Every error is the response
/// to send.
pub(crate) async fn read_body(
    budget: &Arc<BodyBudget>,
    limits: &HttpLimits,
    principal: &Principal,
    headers: &HeaderMap,
    body: Body,
) -> Result<(Bytes, BodyPermit), Box<Response>> {
    let declared = declared_length(headers);
    // A declared length over the cap is refused without admission or a read.
    if declared.is_some_and(|n| n > limits.max_json_bytes) {
        return Err(Box::new(json_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Request body too large",
        )));
    }
    let charge = declared.unwrap_or(limits.max_json_bytes);
    let mut permit = budget
        .try_admit(principal, charge)
        .map_err(refused_response)?;
    // The reservation is the declared length, so the read may not exceed it.
    let read = axum::body::to_bytes(body, declared.unwrap_or(limits.max_json_bytes));
    let deadline: Duration = limits.body_read_timeout.min(limits.request_timeout);
    match tokio::time::timeout(deadline, read).await {
        Err(_) => Err(Box::new(json_error(
            StatusCode::REQUEST_TIMEOUT,
            "Request timeout",
        ))),
        Ok(Err(_)) => Err(Box::new(json_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Request body too large",
        ))),
        Ok(Ok(bytes)) => {
            let Some(nodes) = json_node_count(&bytes, limits.max_json_nodes) else {
                return Err(Box::new(json_error(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "Request body too complex",
                )));
            };
            permit.cost = retained_cost(bytes.len(), nodes);
            Ok((bytes, permit))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;
    use std::pin::Pin;
    use std::task::{Context, Poll};

    use futures_core::Stream;
    use hpm_types::context::Principal;
    use tokio::sync::mpsc;

    use super::*;

    fn exceeds_json_nodes(body: &[u8], max: usize) -> bool {
        json_node_count(body, max).is_none()
    }

    /// A body fed by hand: nothing arrives until the test sends a chunk, and it
    /// ends when the sender is dropped.
    struct Chunks(mpsc::Receiver<Bytes>);

    impl Stream for Chunks {
        type Item = Result<Bytes, Infallible>;
        fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            self.0.poll_recv(cx).map(|o| o.map(Ok))
        }
    }

    fn chunked(rx: mpsc::Receiver<Bytes>) -> Body {
        Body::from_stream(Chunks(rx))
    }

    fn alice() -> Principal {
        Principal::Federated {
            org: "acme".into(),
            iss: "https://idp.example".into(),
            sub: "alice".into(),
        }
    }

    fn bob() -> Principal {
        Principal::Federated {
            org: "acme".into(),
            iss: "https://idp.example".into(),
            sub: "bob".into(),
        }
    }

    fn limits(total: usize, per_principal: usize) -> HttpLimits {
        HttpLimits {
            max_json_bytes: 1024,
            max_inflight_body_bytes: total,
            max_inflight_bodies_per_principal: per_principal,
            ..HttpLimits::default()
        }
    }

    fn length(n: usize) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(header::CONTENT_LENGTH, HeaderValue::from(n));
        h
    }

    fn status(r: Result<(Bytes, BodyPermit), Box<Response>>) -> StatusCode {
        match r {
            Ok(_) => StatusCode::OK,
            Err(r) => r.status(),
        }
    }

    fn retry_after(r: &Response) -> Option<&str> {
        r.headers()
            .get(header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
    }

    /// Admits one body of `n` declared bytes whose read is left pending: the
    /// returned sender keeps the body open, the join handle holds the permit.
    fn hold(
        budget: &Arc<BodyBudget>,
        limits: &HttpLimits,
        who: &Principal,
        n: usize,
    ) -> (mpsc::Sender<Bytes>, tokio::task::JoinHandle<StatusCode>) {
        let (tx, rx) = mpsc::channel(4);
        let (budget, limits, who) = (budget.clone(), limits.clone(), who.clone());
        let task = tokio::spawn(async move {
            let r = read_body(&budget, &limits, &who, &length(n), chunked(rx)).await;
            status(r)
        });
        (tx, task)
    }

    /// Waits until a held read has been admitted (its reservation is visible).
    async fn admitted(budget: &Arc<BodyBudget>, who: &Principal, count: usize) {
        while budget.in_flight(who) < count {
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test]
    async fn per_principal_cap_refuses_the_next_body_and_spares_others() {
        let l = limits(1 << 20, 2);
        let budget = BodyBudget::new(&l);
        let (_t1, h1) = hold(&budget, &l, &alice(), 10);
        let (_t2, h2) = hold(&budget, &l, &alice(), 10);
        admitted(&budget, &alice(), 2).await;

        let body = chunked(mpsc::channel(1).1);
        let Err(refused) = read_body(&budget, &l, &alice(), &length(10), body).await else {
            panic!("third body admitted past the per-principal cap");
        };
        assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(retry_after(&refused), Some("1"));
        // Another principal is unaffected by alice's cap.
        let ok = read_body(&budget, &l, &bob(), &length(2), Body::from("{}")).await;
        assert_eq!(status(ok), StatusCode::OK);
        drop((h1, h2));
    }

    #[tokio::test]
    async fn per_principal_slot_is_released_when_the_body_ends() {
        let l = limits(1 << 20, 1);
        let budget = BodyBudget::new(&l);
        let (tx, held) = hold(&budget, &l, &alice(), 4);
        admitted(&budget, &alice(), 1).await;
        let again = read_body(&budget, &l, &alice(), &length(2), Body::from("{}")).await;
        assert_eq!(status(again), StatusCode::TOO_MANY_REQUESTS);
        tx.send(Bytes::from_static(b"{\"a\"")).await.expect("send");
        drop(tx);
        assert_eq!(held.await.expect("join"), StatusCode::OK);
        // The read returned and dropped its permit: nothing is held any more.
        assert_eq!(budget.in_flight(&alice()), 0);
        let again = read_body(&budget, &l, &alice(), &length(2), Body::from("{}")).await;
        assert_eq!(status(again), StatusCode::OK);
    }

    #[tokio::test]
    async fn global_budget_refuses_when_exhausted_and_recovers() {
        let l = limits(100, 8);
        let budget = BodyBudget::new(&l);
        let (_t1, h1) = hold(&budget, &l, &alice(), 60);
        let (_t2, h2) = hold(&budget, &l, &bob(), 40);
        admitted(&budget, &alice(), 1).await;
        admitted(&budget, &bob(), 1).await;
        assert_eq!(budget.available(), 0);

        // Exhausted: even one more byte is refused, for any principal.
        let carol = Principal::LocalOperator;
        let Err(refused) = read_body(&budget, &l, &carol, &length(1), Body::from("x")).await else {
            panic!("admitted past the global budget");
        };
        assert_eq!(refused.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(retry_after(&refused), Some("1"));

        // Releasing the 60-byte body makes room for 60 and not for 61.
        h1.abort();
        let _ = h1.await;
        assert_eq!(budget.available(), 60);
        let over = read_body(&budget, &l, &carol, &length(61), Body::from(vec![b'x'; 61])).await;
        assert_eq!(status(over), StatusCode::SERVICE_UNAVAILABLE);
        let fits = read_body(&budget, &l, &carol, &length(60), Body::from(vec![b'x'; 60])).await;
        assert_eq!(status(fits), StatusCode::OK);
        drop(h2);
    }

    #[tokio::test]
    async fn undeclared_length_is_charged_the_json_cap() {
        let l = limits(1024 + 10, 8);
        let budget = BodyBudget::new(&l);
        // No Content-Length: reserves max_json_bytes (1024).
        let (tx, held) = {
            let (tx, rx) = mpsc::channel(4);
            let (b, l2) = (budget.clone(), l.clone());
            let task = tokio::spawn(async move {
                status(read_body(&b, &l2, &alice(), &HeaderMap::new(), chunked(rx)).await)
            });
            (tx, task)
        };
        admitted(&budget, &alice(), 1).await;
        assert_eq!(budget.available(), 10);
        let second = read_body(&budget, &l, &bob(), &HeaderMap::new(), Body::from("{}")).await;
        assert_eq!(status(second), StatusCode::SERVICE_UNAVAILABLE);
        drop(tx);
        let _ = held.await;
        assert_eq!(budget.available(), 1024 + 10);
    }

    #[tokio::test]
    async fn a_failed_read_releases_its_reservation() {
        let l = limits(100, 8);
        let budget = BodyBudget::new(&l);
        // Declares 2 bytes, sends 5: refused as too large, permit returned.
        let r = read_body(&budget, &l, &alice(), &length(2), Body::from("12345")).await;
        assert_eq!(status(r), StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!((budget.available(), budget.in_flight(&alice())), (100, 0));
        // Over max_json_bytes by declaration: refused without reserving anything.
        let r = read_body(&budget, &l, &alice(), &length(2048), Body::empty()).await;
        assert_eq!(status(r), StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!((budget.available(), budget.in_flight(&alice())), (100, 0));
    }

    #[tokio::test]
    async fn a_budget_below_the_json_cap_still_admits_one_body() {
        let l = limits(16, 8);
        let budget = BodyBudget::new(&l);
        let r = read_body(
            &budget,
            &l,
            &alice(),
            &length(500),
            Body::from(vec![b'x'; 500]),
        )
        .await;
        assert_eq!(status(r), StatusCode::OK);
    }

    #[tokio::test(start_paused = true)]
    async fn stalled_body_times_out_and_releases_the_budget() {
        let l = HttpLimits {
            body_read_timeout: Duration::from_secs(30),
            request_timeout: Duration::from_secs(300),
            ..limits(100, 8)
        };
        let budget = BodyBudget::new(&l);
        // One chunk arrives, then the sender stalls without closing the body.
        let (tx, rx) = mpsc::channel(4);
        tx.send(Bytes::from_static(b"{\"a\":")).await.expect("send");
        let start = tokio::time::Instant::now();
        let r = read_body(&budget, &l, &alice(), &length(50), chunked(rx)).await;
        let Err(resp) = r else {
            panic!("a stalled body was accepted");
        };
        assert_eq!(resp.status(), StatusCode::REQUEST_TIMEOUT);
        // Paused time advances only to the nearest timer: the 30 s read deadline,
        // not the 300 s request timeout, ended the read.
        assert_eq!(start.elapsed(), Duration::from_secs(30));
        assert_eq!((budget.available(), budget.in_flight(&alice())), (100, 0));
        drop(tx);
    }

    #[tokio::test(start_paused = true)]
    async fn the_deadline_is_the_shorter_of_the_two_timeouts() {
        let l = HttpLimits {
            body_read_timeout: Duration::from_secs(30),
            request_timeout: Duration::from_secs(5),
            ..limits(100, 8)
        };
        let budget = BodyBudget::new(&l);
        let (tx, rx) = mpsc::channel::<Bytes>(1);
        let start = tokio::time::Instant::now();
        let r = read_body(&budget, &l, &alice(), &length(10), chunked(rx)).await;
        assert_eq!(status(r), StatusCode::REQUEST_TIMEOUT);
        assert_eq!(start.elapsed(), Duration::from_secs(5));
        drop(tx);
    }

    #[test]
    fn json_node_scan_counts_structure_and_not_string_content() {
        // [ , : { are structure; the commas, colons and brackets inside strings
        // (and behind escaped quotes) are not.
        assert!(!exceeds_json_nodes(br#"{"a":"[[[,,,:::{{{"}"#, 2));
        assert!(!exceeds_json_nodes(br#"["a\"b,c,d,[[[","e\\"]"#, 2));
        // ...but they count outside strings: `{`, `:`, `[`, `,` = 4.
        assert!(!exceeds_json_nodes(br#"{"a":[1,2]}"#, 5));
        assert!(exceeds_json_nodes(br#"{"a":[1,2]}"#, 3));
        // A string ending in an escaped backslash ends there: the comma after it counts.
        assert!(exceeds_json_nodes(br#"["x\\",1]"#, 1));
        assert!(!exceeds_json_nodes(b"", 0));
    }

    #[test]
    fn json_node_scan_nesting_is_exact_at_the_limit() {
        // Depth n costs n `[`.
        let nested = |n: usize| format!("{}{}", "[".repeat(n), "]".repeat(n));
        assert!(!exceeds_json_nodes(nested(100).as_bytes(), 100));
        assert!(exceeds_json_nodes(nested(101).as_bytes(), 100));
        // Flat arrays: n elements cost n - 1 commas plus the opening bracket.
        let flat = |n: usize| format!("[{}]", vec!["0"; n].join(","));
        assert!(!exceeds_json_nodes(flat(100).as_bytes(), 100));
        assert!(exceeds_json_nodes(flat(101).as_bytes(), 100));
    }

    #[tokio::test]
    async fn a_body_over_the_node_limit_is_refused_after_the_read() {
        let l = HttpLimits {
            max_json_nodes: 10,
            ..limits(1 << 20, 8)
        };
        let budget = BodyBudget::new(&l);
        let ok = "[".repeat(10) + &"]".repeat(10);
        let r = read_body(&budget, &l, &alice(), &length(ok.len()), Body::from(ok)).await;
        assert_eq!(status(r), StatusCode::OK);
        let over = "[".repeat(11) + &"]".repeat(11);
        let r = read_body(&budget, &l, &alice(), &length(over.len()), Body::from(over)).await;
        assert_eq!(status(r), StatusCode::PAYLOAD_TOO_LARGE);
        // The refused body gave its reservation back.
        assert_eq!(
            (budget.available(), budget.in_flight(&alice())),
            (1 << 20, 0)
        );
    }

    #[tokio::test]
    async fn per_principal_bytes_are_capped_so_many_principals_are_needed() {
        // Budget 800, json cap 100: one principal may reserve max(100, 800 / 8) = 100.
        let l = HttpLimits {
            max_json_bytes: 100,
            ..limits(800, 8)
        };
        let budget = BodyBudget::new(&l);
        let (_t1, h1) = hold(&budget, &l, &alice(), 60);
        admitted(&budget, &alice(), 1).await;
        // 60 + 60 > 100: refused as alice's own doing (429), though the budget has room.
        let body = chunked(mpsc::channel(1).1);
        let Err(refused) = read_body(&budget, &l, &alice(), &length(60), body).await else {
            panic!("admitted past the per-principal byte cap");
        };
        assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(retry_after(&refused), Some("1"));
        // 60 + 40 = 100 fits exactly, and others are unaffected.
        let (_t2, h2) = hold(&budget, &l, &alice(), 40);
        admitted(&budget, &alice(), 2).await;
        let ok = read_body(&budget, &l, &bob(), &length(2), Body::from("{}")).await;
        assert_eq!(status(ok), StatusCode::OK);
        // Releasing alice's bytes lets her reserve again.
        h1.abort();
        let _ = h1.await;
        let again = read_body(
            &budget,
            &l,
            &alice(),
            &length(60),
            Body::from(vec![b'x'; 60]),
        )
        .await;
        assert_eq!(status(again), StatusCode::OK);
        drop(h2);
    }

    #[tokio::test]
    async fn eight_principals_are_needed_to_exhaust_the_budget() {
        // Budget 800 / 8 = 100 per principal; json cap 100.
        let l = HttpLimits {
            max_json_bytes: 100,
            ..limits(800, 8)
        };
        let budget = BodyBudget::new(&l);
        let mut held = Vec::new();
        for i in 0..8 {
            let who = Principal::Federated {
                org: "acme".into(),
                iss: "https://idp.example".into(),
                sub: format!("u{i}"),
            };
            held.push(hold(&budget, &l, &who, 100));
            admitted(&budget, &who, 1).await;
        }
        assert_eq!(budget.available(), 0);
        let r = read_body(&budget, &l, &alice(), &length(1), Body::from("x")).await;
        assert_eq!(status(r), StatusCode::SERVICE_UNAVAILABLE);
    }

    /// A permit for a body of `declared` bytes that will hold `cost` once outstanding.
    fn admitted_with_cost(
        budget: &Arc<BodyBudget>,
        who: &Principal,
        declared: usize,
        cost: usize,
    ) -> BodyPermit {
        let mut p = budget.try_admit(who, declared).expect("admit");
        p.cost = cost;
        p
    }

    /// A unit above `SMALL_CHARGE`, so a charge of one or more units is subject to
    /// the share and the budget.
    const U: usize = 2 * SMALL_CHARGE;

    #[test]
    fn retain_swaps_the_reservation_for_the_request_charge() {
        let l = limits(100 * U, 8);
        let budget = BodyBudget::new(&l);
        let mut body = admitted_with_cost(&budget, &alice(), U, 4 * U);
        assert_eq!(
            (budget.available(), budget.held_bytes(&alice())),
            (99 * U, U)
        );
        let charge = body.retain().expect("retain");
        // The reservation went back; the charge replaced it.
        assert_eq!(
            (budget.available(), budget.held_bytes(&alice())),
            (96 * U, 4 * U)
        );
        assert_eq!(budget.in_flight(&alice()), 1);
        // The body's count slot is returned when the body is, the bytes stay charged.
        drop(body);
        assert_eq!(budget.in_flight(&alice()), 0);
        assert_eq!(
            (budget.available(), budget.held_bytes(&alice())),
            (96 * U, 4 * U)
        );
        // A cost below the reservation returns the difference.
        let mut small = admitted_with_cost(&budget, &bob(), 3 * U, U);
        let small_charge = small.retain().expect("retain");
        assert_eq!(budget.held_bytes(&bob()), U);
        drop((small, small_charge));
        drop(charge);
        assert_eq!(
            (budget.available(), budget.held_bytes(&alice())),
            (100 * U, 0)
        );
        assert_eq!(budget.held_bytes(&bob()), 0);
    }

    #[test]
    fn outstanding_charges_are_capped_per_principal_and_come_back() {
        // A principal's share is max(max_json_bytes, total / 8) = 10 U.
        let l = HttpLimits {
            max_json_bytes: 10 * U,
            ..limits(80 * U, 8)
        };
        let budget = BodyBudget::new(&l);
        let mut first = admitted_with_cost(&budget, &alice(), U, 6 * U);
        let first_charge = first.retain().expect("first fits");
        let mut second = admitted_with_cost(&budget, &alice(), U, 6 * U);
        // 6 + 6 > 10: refused as alice's own doing, and nothing changed.
        assert_eq!(second.retain().err(), Some(Refused::Principal));
        assert_eq!(budget.held_bytes(&alice()), 7 * U);
        // Another principal has its own share.
        let mut other = admitted_with_cost(&budget, &bob(), U, 6 * U);
        let other_charge = other.retain().expect("bob fits");
        // The first charge ends: the second now fits.
        drop(first_charge);
        let second_charge = second.retain().expect("fits after the first ended");
        assert_eq!(budget.held_bytes(&alice()), 6 * U);
        drop((second_charge, other_charge));
        drop((first, second, other));
        assert_eq!(budget.available(), 80 * U);
    }

    #[test]
    fn outstanding_charges_are_taken_from_the_global_budget() {
        let l = HttpLimits {
            max_json_bytes: 10 * U,
            ..limits(10 * U, 8)
        };
        let budget = BodyBudget::new(&l);
        let mut a = admitted_with_cost(&budget, &alice(), U, 9 * U);
        let a_charge = a.retain().expect("alice fits");
        assert_eq!(budget.available(), U);
        let mut b = admitted_with_cost(&budget, &bob(), U / 2, 6 * U);
        // Bob is within his share, but the budget has no room: 503 for the listener.
        assert_eq!(b.retain().err(), Some(Refused::Global));
        assert_eq!(budget.available(), U / 2);
        drop(a_charge);
        assert!(b.retain().is_ok());
    }

    #[test]
    fn a_charge_above_the_share_is_clamped_so_one_request_is_still_admitted() {
        let l = HttpLimits {
            max_json_bytes: 2 * U,
            ..limits(16 * U, 8)
        };
        let budget = BodyBudget::new(&l);
        let mut big = admitted_with_cost(&budget, &alice(), 10, 50 * U);
        let charge = big.retain().expect("clamped to the share");
        assert_eq!(budget.held_bytes(&alice()), 2 * U);
        // ...and it takes the whole share: a second large request waits for it,
        // while a small message is still read.
        let mut next = admitted_with_cost(&budget, &alice(), 10, 50 * U);
        assert_eq!(next.retain().err(), Some(Refused::Principal));
        let small = budget
            .try_admit(&alice(), 10)
            .expect("a small message is read");
        drop(small);
        drop(charge);
        assert!(next.retain().is_ok());
        drop(big);
    }

    fn principal(sub: &str) -> Principal {
        Principal::Federated {
            org: "acme".into(),
            iss: "https://idp.example".into(),
            sub: sub.into(),
        }
    }

    #[test]
    fn a_small_request_ignores_the_share_but_takes_a_slot() {
        // A share of 2 U, all of it held by one large request; two small slots
        // per principal.
        let l = HttpLimits {
            max_json_bytes: 2 * U,
            max_outstanding_requests_per_session: 2,
            max_outstanding_requests: 3,
            ..limits(4 * U, 8)
        };
        let budget = BodyBudget::new(&l);
        // 4 U of budget / 2 U of share = 2 principals x 2 slots = 4 slots.
        assert_eq!(budget.small.available_permits(), 4);
        let mut big = admitted_with_cost(&budget, &alice(), 10, 50 * U);
        let big_charge = big.retain().expect("clamped to the share");
        assert_eq!(budget.available(), 2 * U);
        // A request of at most SMALL_CHARGE passes: it is counted for the
        // principal but takes nothing from the global byte budget.
        let mut ping = admitted_with_cost(&budget, &alice(), 10, 300);
        ping.may_run_long = false;
        let ping_charge = ping.retain().expect("small request admitted");
        assert_eq!(budget.held_bytes(&alice()), 2 * U + 300);
        assert_eq!(budget.available(), 2 * U);
        // A request that is known to be short takes no slot at all.
        assert_eq!(budget.small.available_permits(), 4);
        // ...even when the global byte budget is empty.
        let rest = budget.try_admit(&bob(), 2 * U).expect("bob takes the rest");
        assert_eq!(budget.available(), 0);
        // Any other request takes one, whatever its method.
        let mut again = admitted_with_cost(&budget, &alice(), 0, SMALL_CHARGE);
        let again_charge = again.retain().expect("first slot");
        let mut call = admitted_with_cost(&budget, &alice(), 0, 5);
        let call_charge = call.retain().expect("second slot");
        assert_eq!(budget.small.available_permits(), 2);
        // Alice is at her cap of two small slots: the third is refused 429 and
        // changes nothing (the reservation is still held, once)...
        let mut third = admitted_with_cost(&budget, &alice(), 0, 5);
        assert_eq!(third.retain().err(), Some(Refused::Principal));
        // ...but a short request is still served.
        let mut ping2 = admitted_with_cost(&budget, &alice(), 0, 5);
        ping2.may_run_long = false;
        let ping2_charge = ping2.retain().expect("a ping needs no slot");
        // One byte more than SMALL_CHARGE is a large request.
        let mut over = admitted_with_cost(&budget, &alice(), 0, SMALL_CHARGE + 1);
        assert_eq!(over.retain().err(), Some(Refused::Principal));
        drop((
            big_charge,
            ping_charge,
            again_charge,
            call_charge,
            ping,
            again,
        ));
        drop((big, rest, third, over, ping2, ping2_charge, call));
        assert_eq!(budget.available(), 4 * U);
        assert_eq!(budget.held_bytes(&alice()), 0);
        assert_eq!(budget.small.available_permits(), 4);
    }

    // A charge is returned in the amount it was taken: with a budget above
    // `u32::MAX` bytes, a charge above it used to be taken clamped and returned in
    // full, so the budget grew past its size.
    #[test]
    fn a_charge_above_u32_max_does_not_grow_the_budget() {
        const GIB: usize = 1 << 30;
        let l = HttpLimits {
            max_inflight_body_bytes: 64 * GIB,
            max_json_bytes: 8 * 1024 * 1024,
            ..HttpLimits::default()
        };
        let budget = BodyBudget::new(&l);
        let initial = budget.available();
        let who = alice();
        let mut body = budget.try_admit(&who, 8 * 1024 * 1024).expect("admit");
        body.cost = 6 * GIB;
        let retained = body.retain();
        drop(retained);
        drop(body);
        assert_eq!(budget.available(), initial, "the budget changed size");
        assert!(initial <= u32::MAX as usize);
        // The same through the reservation of a body.
        let huge = budget.try_admit(&who, 6 * GIB);
        drop(huge);
        assert_eq!(budget.available(), initial, "the budget changed size");
    }

    #[test]
    fn the_short_methods_are_an_explicit_list() {
        for m in [
            "ping",
            "initialize",
            "server/discover",
            "tools/list",
            "resources/list",
            "skills/list",
            "skills/get",
            "prompts/list",
            "resources/templates/list",
            "subscriptions/listen",
        ] {
            assert!(is_short_method(Some(m)), "{m}");
        }
        // Everything else may run long: handlers an embedder adds included.
        for m in [
            "tools/call",
            "resources/read",
            "prompts/get",
            "completion/complete",
            "logging/setLevel",
            "resources/subscribe",
            "x/custom",
            "",
        ] {
            assert!(!is_short_method(Some(m)), "{m}");
        }
        assert!(!is_short_method(None));
    }

    #[test]
    fn the_process_cap_is_derived_from_the_existing_limits() {
        // Defaults: 256 MiB of budget / 32 MiB of share = 8 principals x 16 slots.
        let budget = BodyBudget::new(&HttpLimits::default());
        assert_eq!(budget.small.available_permits(), 128);
        // A configured process-wide count above the derived one still applies.
        let l = HttpLimits {
            max_outstanding_requests: 500,
            ..HttpLimits::default()
        };
        assert_eq!(BodyBudget::new(&l).small.available_permits(), 500);
    }

    #[test]
    fn four_principals_at_their_cap_leave_room_for_a_fifth() {
        let budget = BodyBudget::new(&HttpLimits::default());
        let mut held = Vec::new();
        for who in ["a", "b", "c", "d"] {
            for _ in 0..16 {
                let mut body = admitted_with_cost(&budget, &principal(who), 0, 100);
                held.push(body.retain().expect("slot"));
            }
        }
        // 64 slots are taken, as many as the old process-wide cap.
        assert_eq!(budget.small.available_permits(), 64);
        let mut fifth = admitted_with_cost(&budget, &principal("e"), 0, 100);
        assert!(fifth.retain().is_ok(), "the fifth principal is locked out");
        drop(held);
        drop(fifth);
        assert_eq!(budget.small.available_permits(), 128);
    }

    #[test]
    fn small_requests_of_many_principals_stop_at_the_global_cap() {
        let budget = BodyBudget::new(&HttpLimits::default());
        let mut held = Vec::new();
        // Eight principals, as many as fill the byte budget, fill the slots.
        for n in 0..8 {
            let who = principal(&format!("p{n}"));
            for _ in 0..16 {
                let mut body = admitted_with_cost(&budget, &who, 0, 100);
                held.push(body.retain().expect("slot"));
            }
        }
        assert_eq!(budget.small.available_permits(), 0);
        // A ninth is under its own cap, but the process has no slot left: 503.
        let carol = principal("ninth");
        let mut body = admitted_with_cost(&budget, &carol, 0, 100);
        assert_eq!(body.retain().err(), Some(Refused::Global));
        // A slot freed by a finished call is usable at once, by anyone.
        drop(held.remove(0));
        assert!(body.retain().is_ok());
        drop(held);
        drop(body);
        assert_eq!(budget.small.available_permits(), 128);
    }

    #[test]
    fn a_request_charge_is_taken_once() {
        let l = limits(10 * U, 8);
        let budget = BodyBudget::new(&l);
        let mut body = admitted_with_cost(&budget, &alice(), U, U);
        let slot = RequestCharge::new(body.retain().expect("retain"));
        let copy = slot.clone();
        let taken = copy.take().expect("first take");
        assert!(slot.take().is_none());
        // Dropping the slots leaves the taken permit holding the charge.
        drop((slot, copy));
        assert_eq!(budget.held_bytes(&alice()), U);
        drop(taken);
        drop(body);
        assert_eq!(budget.held_bytes(&alice()), 0);
        assert_eq!(budget.available(), 10 * U);
    }

    #[tokio::test]
    async fn a_read_body_knows_what_it_will_hold() {
        let l = limits(1 << 20, 8);
        let budget = BodyBudget::new(&l);
        let text = r#"{"a":[1,2]}"#;
        let (bytes, permit) =
            read_body(&budget, &l, &alice(), &length(text.len()), Body::from(text))
                .await
                .expect("read");
        // `{`, `:`, `[` and `,`: four structural tokens.
        assert_eq!(
            permit.cost,
            bytes.len() * COPIES_PER_BODY_BYTE + 4 * BYTES_PER_NODE
        );
        assert_eq!(retained_cost(usize::MAX, usize::MAX), usize::MAX);
    }

    #[test]
    fn a_poisoned_lock_neither_refuses_nor_leaks() {
        let l = limits(1000, 8);
        let budget = BodyBudget::new(&l);
        let permit = budget.try_admit(&alice(), 10).expect("admit");
        let b = budget.clone();
        let _ = std::thread::spawn(move || {
            let _held = b.open.lock().expect("lock");
            panic!("poison the lock");
        })
        .join();
        assert!(budget.open.is_poisoned());
        // Admission still works, and dropping the permit still returns its share.
        let second = budget
            .try_admit(&alice(), 10)
            .expect("admit while poisoned");
        assert_eq!(budget.in_flight(&alice()), 2);
        drop((permit, second));
        assert_eq!((budget.available(), budget.in_flight(&alice())), (1000, 0));
    }
}

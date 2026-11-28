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
//! A refusal is immediate: nothing queues while holding memory.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;
use hpm_types::context::Principal;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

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
    bytes: Arc<Semaphore>,
    total: usize,
    per_principal: usize,
    /// Reserved bytes one principal may hold: `max(max_json_bytes, total / 8)`, so
    /// at least eight principals are needed to take the whole budget.
    per_principal_bytes: usize,
    open: Mutex<HashMap<Principal, Held>>,
}

/// What one principal has in flight.
#[derive(Clone, Copy, Default)]
struct Held {
    bodies: usize,
    bytes: usize,
}

/// Holds a body's share of the budget; dropping it returns the bytes and the
/// principal's slot.
#[must_use = "dropping the permit releases the body's share of the budget"]
pub(crate) struct BodyPermit {
    _bytes: OwnedSemaphorePermit,
    budget: Arc<BodyBudget>,
    principal: Principal,
    charge: usize,
}

impl Drop for BodyPermit {
    fn drop(&mut self) {
        // The map holds plain counters that are updated in one step, so a lock
        // poisoned by a panic elsewhere is still consistent: recover it rather
        // than leak this body's share.
        let mut open = self
            .budget
            .open
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(h) = open.get_mut(&self.principal) {
            h.bodies -= 1;
            h.bytes -= self.charge;
            if h.bodies == 0 {
                open.remove(&self.principal);
            }
        }
    }
}

impl BodyBudget {
    pub(crate) fn new(limits: &HttpLimits) -> Arc<Self> {
        let total = limits.max_inflight_body_bytes.min(Semaphore::MAX_PERMITS);
        Arc::new(Self {
            bytes: Arc::new(Semaphore::new(total)),
            total,
            per_principal: limits.max_inflight_bodies_per_principal,
            per_principal_bytes: limits.max_json_bytes.max(total / 8),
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
        let permits = u32::try_from(charge).unwrap_or(u32::MAX);
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        let held = open.get(principal).copied().unwrap_or_default();
        if held.bodies >= self.per_principal || held.bytes + charge > self.per_principal_bytes {
            return Err(Refused::Principal);
        }
        let bytes = self
            .bytes
            .clone()
            .try_acquire_many_owned(permits)
            .map_err(|_| Refused::Global)?;
        let h = open.entry(principal.clone()).or_default();
        h.bodies += 1;
        h.bytes += charge;
        Ok(BodyPermit {
            _bytes: bytes,
            budget: self.clone(),
            principal: principal.clone(),
            charge,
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
}

/// The declared body length, when the header is a single plain number.
fn declared_length(headers: &HeaderMap) -> Option<usize> {
    let mut values = headers.get_all(header::CONTENT_LENGTH).iter();
    let (Some(v), None) = (values.next(), values.next()) else {
        return None;
    };
    v.to_str().ok()?.trim().parse().ok()
}

/// Whether `body` holds more than `max` structural JSON tokens (`[`, `{`, `,`,
/// `:`) outside strings. Every parsed value costs at least one of them, so the
/// count bounds the size of the parsed tree (and of any other parse of the same
/// text) to a small multiple of `max`, whatever the shape of the body. A string
/// is skipped whole, honouring backslash escapes, so its content is never counted. Text that
/// is not valid JSON may count either way: the parser refuses it afterwards.
pub(crate) fn exceeds_json_nodes(body: &[u8], max: usize) -> bool {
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
                        return true;
                    }
                }
                _ => {}
            }
        }
    }
    false
}

fn refusal(status: StatusCode, msg: &str) -> Response {
    let mut r = json_error(status, msg);
    r.headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
    r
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
/// bytes with the permit that must be held for as long as they are. The body is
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
    let permit = budget
        .try_admit(principal, charge)
        .map_err(|why| match why {
            Refused::Principal => principal_refused(),
            Refused::Global => global_refused(),
        })?;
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
        Ok(Ok(bytes)) if exceeds_json_nodes(&bytes, limits.max_json_nodes) => Err(Box::new(
            json_error(StatusCode::PAYLOAD_TOO_LARGE, "Request body too complex"),
        )),
        Ok(Ok(bytes)) => Ok((bytes, permit)),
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

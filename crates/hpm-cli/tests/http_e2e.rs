//! End-to-end HTTP transport tests (ports of the server-level cases in 6.2.0
//! `tests/http-server.test.js`). They live in the composition root because only it
//! may build a `TrustedRoot`. Every server binds 127.0.0.1:0; no network beyond
//! loopback.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use hpm_protocol::McpHandler;
use hpm_protocol::transport::limits::{HttpLimits, HttpSecurity};
use hpm_protocol::transport::{HttpApp, HttpConfig, InstancesFn};
use hpm_tools::dispatcher::{Dispatcher, RequiredPropertiesValidator, Services};
use hpm_tools::registration::ToolRegistry;
use hpm_tools::single_user::{
    AllowAll, LocalOnlyCredentials, PassThrough, StderrAudit, UnloadedClassification,
};
use hpm_types::BoxFut;
use hpm_types::context::{AdmissionKey, DeploymentMode, RequestContext, TrustedRoot};
use hpm_types::credential::CredentialNeed;
use hpm_types::operation::{Action, Operation, OperationSet, ScriptOperandGuard, Subject};
use hpm_types::tool::{
    HandlerCompletion, NormalizeInput, OutputClass, ResourceDescriptor, ResourceHandler,
    ResultBody, ToolDescriptor, ToolError, ToolHandler,
};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, Semaphore};

const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const SLOW_TOOL: &str = "SN-Query-Table";
const LEGACY: &str = "2024-11-05";

static KEY: LazyLock<AdmissionKey> =
    LazyLock::new(|| AdmissionKey::mint().expect("first mint in this process"));

/// Blocks until the test adds a permit, so a call can be held in flight; counts
/// the calls that reached the handler.
struct Gate(Arc<Semaphore>, Arc<AtomicUsize>);
impl ToolHandler for Gate {
    fn call<'a>(&'a self, ctx: &'a RequestContext, args: Value) -> BoxFut<'a, HandlerCompletion> {
        Box::pin(async move {
            self.1.fetch_add(1, Ordering::SeqCst);
            assert!(args.get("panic").is_none(), "handler panic (test)");
            // `"cancel": true` makes the call stop when it is cancelled; the
            // default keeps waiting, as a tool in the middle of an operation does.
            let stops = args.get("cancel").is_some();
            tokio::select! {
                p = self.0.acquire() => {
                    if let Ok(p) = p {
                        p.forget();
                    }
                }
                () = ctx.cancel().cancelled(), if stops => {}
            }
            HandlerCompletion::not_a_mutation(Ok(ResultBody::Json(args)))
        })
    }
}

const GATE_RESOURCE: &str = "servicenow://gate";

/// A resource whose read is held by the same gate as the tool, and counted in the
/// same counter.
struct GateResource(Arc<Semaphore>, Arc<AtomicUsize>);
impl ResourceHandler for GateResource {
    fn read<'a>(&'a self, _: &'a RequestContext) -> BoxFut<'a, Result<Value, ToolError>> {
        Box::pin(async move {
            self.1.fetch_add(1, Ordering::SeqCst);
            if let Ok(p) = self.0.acquire().await {
                p.forget();
            }
            Ok(json!({"gate": true}))
        })
    }
}

fn normalize(_: &Value, _: &NormalizeInput<'_>) -> Result<OperationSet, ToolError> {
    Ok(OperationSet(vec![Operation::new(
        Subject::Tool(SLOW_TOOL),
        Action::Read,
    )]))
}

fn render(body: &ResultBody) -> String {
    match body {
        ResultBody::Json(v) => v.to_string(),
        other => format!("{other:?}"),
    }
}

fn dispatcher(gate: Arc<Semaphore>, entered: Arc<AtomicUsize>) -> Arc<Dispatcher> {
    let mut registry = ToolRegistry::new().expect("registry");
    registry
        .register_tool(
            ToolDescriptor::new(
                SLOW_TOOL,
                "held until released",
                r#"{"type":"object","properties":{}}"#,
                normalize,
                Arc::new(Gate(gate.clone(), entered.clone())),
                render,
            )
            .output(OutputClass::Records)
            .credentials(CredentialNeed::None),
        )
        .expect("register");
    registry
        .register_resource(ResourceDescriptor::new(
            GATE_RESOURCE,
            "gate",
            "held until released",
            "application/json",
            OutputClass::Records,
            Arc::new(GateResource(gate, entered)),
        ))
        .expect("register resource");
    let services = Services {
        validator: Arc::new(RequiredPropertiesValidator),
        classification: Arc::new(UnloadedClassification),
        policy: Arc::new(AllowAll),
        protector: Arc::new(PassThrough),
        credentials: Arc::new(LocalOnlyCredentials),
        audit: Arc::new(StderrAudit),
        script_guard: ScriptOperandGuard {
            shared_account: false,
        },
        usage: None,
    };
    Arc::new(Dispatcher::new(registry, services, *KEY))
}

struct Server {
    addr: SocketAddr,
    app: HttpApp,
    gate: Arc<Semaphore>,
    /// Tool calls that have reached the handler (and wait on `gate`).
    entered: Arc<AtomicUsize>,
    /// Resolves the `serve` shutdown future.
    stop: Arc<Notify>,
    serving: tokio::task::JoinHandle<()>,
}

async fn start(limits: HttpLimits) -> Server {
    start_with(limits, &[]).await
}

async fn start_with(limits: HttpLimits, origins: &[&str]) -> Server {
    start_full(limits, origins, Duration::from_secs(10)).await
}

/// An `/instances` provider answering `result` on every request.
fn listing(result: Result<Value, ()>) -> InstancesFn {
    Arc::new(move || {
        let result = result.clone();
        Box::pin(async move { result })
    })
}

async fn start_full(limits: HttpLimits, origins: &[&str], grace: Duration) -> Server {
    let instances = listing(Ok(json!([{"name": "dev", "default": true}])));
    start_app(limits, origins, grace, instances).await
}

async fn start_app(
    limits: HttpLimits,
    origins: &[&str],
    grace: Duration,
    instances: InstancesFn,
) -> Server {
    let gate = Arc::new(Semaphore::new(0));
    let entered = Arc::new(AtomicUsize::new(0));
    let d = dispatcher(gate.clone(), entered.clone());
    let origins: Vec<String> = origins.iter().map(|s| s.to_string()).collect();
    let security = HttpSecurity::new(TOKEN, &[], &origins).expect("security");
    let mut config = HttpConfig::new(
        security,
        Arc::new(|| json!({"status": "healthy", "instance_name": "dev"})),
        instances,
    );
    config.limits = limits;
    config.keepalive = Duration::from_millis(100);
    config.shutdown_grace = grace;
    let app = HttpApp::new(
        McpHandler::new(
            TrustedRoot::streamable_http(DeploymentMode::SingleUser),
            d.clone(),
        ),
        McpHandler::new(TrustedRoot::legacy_sse(DeploymentMode::SingleUser), d),
        config,
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let serving = app.clone();
    let stop = Arc::new(Notify::new());
    let stopped = stop.clone().notified_owned();
    let serving = tokio::spawn(async move {
        let _ = serving.serve(listener, stopped).await;
    });
    Server {
        addr,
        app,
        gate,
        entered,
        stop,
        serving,
    }
}

struct Reply {
    status: u16,
    head: String,
    body: String,
}

impl Reply {
    fn header(&self, name: &str) -> Option<String> {
        self.head.lines().find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case(name).then(|| v.trim().to_string())
        })
    }
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or(Value::Null)
    }
}

fn parse(raw: &[u8]) -> Reply {
    let text = String::from_utf8_lossy(raw).to_string();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = head
        .split(' ')
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let body = if head
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        dechunk(body)
    } else {
        body.to_string()
    };
    Reply {
        status,
        head: head.to_string(),
        body,
    }
}

fn dechunk(mut s: &str) -> String {
    let mut out = String::new();
    while let Some((size, rest)) = s.split_once("\r\n") {
        let Ok(n) = usize::from_str_radix(size.trim(), 16) else {
            break;
        };
        if n == 0 || rest.len() < n {
            break;
        }
        out.push_str(&rest[..n]);
        s = rest[n..].trim_start_matches("\r\n");
    }
    out
}

fn request_bytes(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> Vec<u8> {
    let mut req = format!("{method} {path} HTTP/1.1\r\nConnection: close\r\n");
    if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("host")) {
        req.push_str(&format!("Host: 127.0.0.1:{}\r\n", addr.port()));
    }
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
    let mut bytes = req.into_bytes();
    bytes.extend_from_slice(body);
    bytes
}

async fn send(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> Reply {
    let mut s = TcpStream::connect(addr).await.expect("connect");
    s.write_all(&request_bytes(addr, method, path, headers, body))
        .await
        .expect("write");
    let mut raw = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), s.read_to_end(&mut raw))
        .await
        .expect("reply in time")
        .expect("read");
    parse(&raw)
}

fn bearer() -> String {
    format!("Bearer {TOKEN}")
}

async fn authed(
    addr: SocketAddr,
    method: &str,
    path: &str,
    extra: &[(&str, &str)],
    body: &[u8],
) -> Reply {
    let auth = bearer();
    let mut h = vec![("Authorization", auth.as_str())];
    h.extend_from_slice(extra);
    send(addr, method, path, &h, body).await
}

async fn post_message(addr: SocketAddr, session: &str, msg: &Value) -> Reply {
    authed(
        addr,
        "POST",
        &format!("/mcp?sessionId={session}"),
        &[("Content-Type", "application/json")],
        msg.to_string().as_bytes(),
    )
    .await
}

/// An open legacy SSE stream.
struct SseStream {
    stream: TcpStream,
    buf: String,
}

impl SseStream {
    async fn open(addr: SocketAddr) -> Result<Self, Reply> {
        let mut stream = TcpStream::connect(addr).await.expect("connect");
        let auth = bearer();
        let req = request_bytes(
            addr,
            "GET",
            "/mcp",
            &[
                ("Authorization", auth.as_str()),
                ("Accept", "text/event-stream"),
            ],
            b"",
        );
        stream.write_all(&req).await.expect("write");
        let mut s = Self {
            stream,
            buf: String::new(),
        };
        if !s.read_until("\r\n\r\n").await {
            return Err(parse(s.buf.as_bytes()));
        }
        if !s.buf.starts_with("HTTP/1.1 200") {
            let mut rest = Vec::new();
            let _ =
                tokio::time::timeout(Duration::from_secs(5), s.stream.read_to_end(&mut rest)).await;
            let mut raw = s.buf.into_bytes();
            raw.extend(rest);
            return Err(parse(&raw));
        }
        Ok(s)
    }

    /// Reads until `needle` appears; `false` on EOF or timeout.
    async fn read_until(&mut self, needle: &str) -> bool {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let mut chunk = [0u8; 8192];
        while !self.buf.contains(needle) {
            match tokio::time::timeout_at(deadline, self.stream.read(&mut chunk)).await {
                Ok(Ok(n)) if n > 0 => self.buf.push_str(&String::from_utf8_lossy(&chunk[..n])),
                _ => return false,
            }
        }
        true
    }

    async fn session_id(&mut self) -> String {
        assert!(self.read_until("event: endpoint").await);
        assert!(self.read_until("sessionId=").await);
        let start = self.buf.find("sessionId=").expect("id") + "sessionId=".len();
        while !self.buf[start..].contains('\n') {
            assert!(self.read_until("\n").await);
        }
        self.buf[start..]
            .split(['\r', '\n'])
            .next()
            .expect("id")
            .to_string()
    }

    /// Waits for the JSON-RPC message with `id` on the stream.
    async fn response(&mut self, id: &Value) -> Value {
        let needle = format!("\"id\":{id}");
        assert!(
            self.read_until(&needle).await,
            "no response for {id}: {}",
            self.buf
        );
        // The id comes early in the message: wait for the end of its line.
        let at = self.buf.find(&needle).expect("needle");
        let mut chunk = [0u8; 8192];
        while !self.buf[at..].contains('\n') {
            let n = tokio::time::timeout(Duration::from_secs(10), self.stream.read(&mut chunk))
                .await
                .expect("read timeout")
                .expect("read");
            assert!(n > 0, "stream ended inside a message");
            self.buf.push_str(&String::from_utf8_lossy(&chunk[..n]));
        }
        let line = self
            .buf
            .lines()
            .find(|l| l.starts_with("data: ") && l.contains(&needle))
            .expect("data line")
            .to_string();
        serde_json::from_str(&line["data: ".len()..]).expect("json")
    }

    /// `true` when the server ended the stream (EOF or chunked terminator).
    async fn ended(&mut self) -> bool {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let mut chunk = [0u8; 4096];
        loop {
            match tokio::time::timeout_at(deadline, self.stream.read(&mut chunk)).await {
                Ok(Ok(0)) | Ok(Err(_)) => return true,
                Ok(Ok(n)) => {
                    self.buf.push_str(&String::from_utf8_lossy(&chunk[..n]));
                    if self.buf.ends_with("0\r\n\r\n") {
                        return true;
                    }
                }
                Err(_) => return false,
            }
        }
    }
}

async fn initialized_session(addr: SocketAddr) -> (SseStream, String) {
    let mut sse = SseStream::open(addr).await.ok().expect("open");
    let sid = sse.session_id().await;
    let init = json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{
        "protocolVersion": LEGACY, "capabilities": {}, "clientInfo": {"name":"e2e","version":"1"}}});
    assert_eq!(post_message(addr, &sid, &init).await.status, 202);
    let r = sse.response(&json!(0)).await;
    assert_eq!(r["result"]["serverInfo"]["name"], "happy-platform-mcp");
    let note = json!({"jsonrpc":"2.0","method":"notifications/initialized"});
    assert_eq!(post_message(addr, &sid, &note).await.status, 202);
    (sse, sid)
}

// 'rejects unauthenticated requests before routing', 'rejects %s credentials'
#[tokio::test]
async fn front_guard_rejects_unauthenticated_and_foreign_requests() {
    let s = start_with(HttpLimits::default(), &["https://console.example.com"]).await;
    let r = send(s.addr, "GET", "/health", &[], b"").await;
    assert_eq!(r.status, 401);
    assert_eq!(r.header("www-authenticate").as_deref(), Some("Bearer"));
    assert_eq!(r.json(), json!({"error": "Unauthorized"}));
    let auth = bearer();
    let r = send(
        s.addr,
        "GET",
        "/health",
        &[("Authorization", &auth), ("Host", "evil.example")],
        b"",
    )
    .await;
    assert_eq!(
        (r.status, r.json()),
        (403, json!({"error": "Host not allowed"}))
    );
    let r = send(
        s.addr,
        "GET",
        "/health",
        &[("Authorization", &auth), ("Origin", "https://evil.example")],
        b"",
    )
    .await;
    assert_eq!(
        (r.status, r.json()),
        (403, json!({"error": "Origin not allowed"}))
    );
    let r = send(
        s.addr,
        "GET",
        "/health",
        &[
            ("Authorization", &auth),
            ("Origin", "https://console.example.com"),
        ],
        b"",
    )
    .await;
    assert_eq!(r.status, 200);
    // Host is checked before the bearer: a foreign Host never reaches token checks.
    let r = send(s.addr, "GET", "/health", &[("Host", "evil.example")], b"").await;
    assert_eq!(r.status, 403);
}

// 'rate-limits repeated authentication failures per peer'
#[tokio::test]
async fn repeated_auth_failures_are_rate_limited() {
    let limits = HttpLimits {
        auth_failure_limit: 2,
        ..HttpLimits::default()
    };
    let s = start(limits).await;
    let wrong = format!("Bearer {}", "f".repeat(64));
    for _ in 0..2 {
        let r = send(s.addr, "GET", "/health", &[("Authorization", &wrong)], b"").await;
        assert_eq!(r.status, 401);
    }
    let r = authed(s.addr, "GET", "/health", &[], b"").await;
    assert_eq!(
        r.status, 200,
        "a valid token is never refused by the limiter"
    );
    let r = send(s.addr, "GET", "/health", &[("Authorization", &wrong)], b"").await;
    assert_eq!(r.status, 429, "a further failed attempt is limited");
    assert_eq!(
        r.json(),
        json!({"error": "Too many failed authentication attempts"})
    );
    let retry: u64 = r
        .header("retry-after")
        .and_then(|v| v.parse().ok())
        .expect("retry-after");
    assert!((1..=60).contains(&retry));
    // A locked peer's token-less request still gets the ordinary 401 challenge.
    let r = send(s.addr, "GET", "/health", &[], b"").await;
    assert_eq!(r.status, 401);
    assert_eq!(r.header("www-authenticate").as_deref(), Some("Bearer"));
}

// F-LIM: requests without an Authorization header are not failures and never exhaust the budget.
#[tokio::test]
async fn tokenless_requests_do_not_consume_the_failure_budget() {
    let limits = HttpLimits {
        auth_failure_limit: 2,
        ..HttpLimits::default()
    };
    let s = start(limits).await;
    for _ in 0..10 {
        let r = send(s.addr, "GET", "/health", &[], b"").await;
        assert_eq!(r.status, 401);
    }
    let wrong = format!("Bearer {}", "f".repeat(64));
    for _ in 0..2 {
        let r = send(s.addr, "GET", "/health", &[("Authorization", &wrong)], b"").await;
        assert_eq!(r.status, 401);
    }
    let r = send(s.addr, "GET", "/health", &[("Authorization", &wrong)], b"").await;
    assert_eq!(r.status, 429);
}

// 'serves /health and /instances to authenticated callers'
#[tokio::test]
async fn health_and_instances() {
    let s = start(HttpLimits::default()).await;
    let r = authed(s.addr, "GET", "/health", &[], b"").await;
    assert_eq!(
        (r.status, r.json()["status"].clone()),
        (200, json!("healthy"))
    );
    let r = authed(s.addr, "GET", "/instances", &[], b"").await;
    assert_eq!(
        r.json(),
        json!({"instances": [{"name": "dev", "default": true}]})
    );
}

// 6.2.0 error boundary: a failed registry listing answers 500, never stale data.
#[tokio::test]
async fn instances_listing_failure_answers_500() {
    let s = start_app(
        HttpLimits::default(),
        &[],
        Duration::from_secs(10),
        listing(Err(())),
    )
    .await;
    let r = authed(s.addr, "GET", "/instances", &[], b"").await;
    assert_eq!(
        (r.status, r.json()),
        (500, json!({"error": "Internal server error"}))
    );
}

// 'opens an SSE session and serves MCP over it'
#[tokio::test]
async fn sse_session_round_trip() {
    let s = start(HttpLimits::default()).await;
    let (mut sse, sid) = initialized_session(s.addr).await;
    assert!(sse.buf.contains("cache-control: no-cache, no-transform"));
    let list = json!({"jsonrpc":"2.0","id":1,"method":"tools/list"});
    assert_eq!(post_message(s.addr, &sid, &list).await.status, 202);
    let r = sse.response(&json!(1)).await;
    assert_eq!(r["result"]["tools"][0]["name"], SLOW_TOOL);
    // Keepalive comments flow on idle streams.
    assert!(sse.read_until(": keepalive").await);
}

// 'refuses POSTs for unknown sessions', 'requires application/json', body errors
#[tokio::test]
async fn sse_post_errors() {
    let limits = HttpLimits {
        max_json_bytes: 256,
        ..HttpLimits::default()
    };
    let s = start(limits).await;
    let r = post_message(s.addr, "nope", &json!({"jsonrpc":"2.0","method":"x"})).await;
    // Recorded deviation: 404 (6.2.0 answered 400).
    assert_eq!(
        (r.status, r.json()),
        (404, json!({"error": "Invalid or missing session ID"}))
    );
    let (_sse, sid) = initialized_session(s.addr).await;
    let path = format!("/mcp?sessionId={sid}");
    let r = authed(
        s.addr,
        "POST",
        &path,
        &[("Content-Type", "text/plain")],
        b"{}",
    )
    .await;
    assert_eq!(r.status, 415);
    assert_eq!(
        r.json(),
        json!({"error": "Content-Type must be application/json"})
    );
    let big = format!("{{\"pad\":\"{}\"}}", "x".repeat(1024));
    let r = authed(
        s.addr,
        "POST",
        &path,
        &[("Content-Type", "application/json")],
        big.as_bytes(),
    )
    .await;
    assert_eq!(
        (r.status, r.json()),
        (413, json!({"error": "Request body too large"}))
    );
    let r = authed(
        s.addr,
        "POST",
        &path,
        &[("Content-Type", "application/json")],
        b"{not json",
    )
    .await;
    assert_eq!(
        (r.status, r.json()),
        (400, json!({"error": "Invalid JSON body"}))
    );
}

// 'caps live SSE sessions'
#[tokio::test]
async fn caps_live_sessions() {
    let limits = HttpLimits {
        max_active_sessions: 1,
        ..HttpLimits::default()
    };
    let s = start(limits).await;
    let _first = SseStream::open(s.addr).await.ok().expect("first");
    let Err(r) = SseStream::open(s.addr).await else {
        panic!("second session admitted")
    };
    assert_eq!(r.status, 429);
    assert_eq!(r.header("retry-after").as_deref(), Some("1"));
    assert_eq!(r.json(), json!({"error": "Too many SSE sessions"}));
}

// 'closes sessions that never finish setup'
#[tokio::test]
async fn setup_timeout_closes_pending_session() {
    let limits = HttpLimits {
        session_setup_timeout: Duration::from_millis(200),
        ..HttpLimits::default()
    };
    let s = start(limits).await;
    let mut sse = SseStream::open(s.addr).await.ok().expect("open");
    let _ = sse.session_id().await;
    assert!(sse.ended().await);
    assert_eq!(s.app.sse_session_count(), 0);
}

// 'closes idle sessions'
#[tokio::test]
async fn idle_timeout_closes_session() {
    let limits = HttpLimits {
        session_idle_timeout: Duration::from_millis(300),
        ..HttpLimits::default()
    };
    let s = start(limits).await;
    let (mut sse, sid) = initialized_session(s.addr).await;
    assert!(sse.ended().await);
    assert_eq!(s.app.sse_session_count(), 0);
    let r = post_message(
        s.addr,
        &sid,
        &json!({"jsonrpc":"2.0","id":9,"method":"tools/list"}),
    )
    .await;
    assert_eq!(r.status, 404);
}

// 'releases a session when the client disconnects'
#[tokio::test]
async fn disconnect_releases_session() {
    let s = start(HttpLimits::default()).await;
    let (sse, _sid) = initialized_session(s.addr).await;
    assert_eq!(s.app.sse_session_count(), 1);
    drop(sse);
    for _ in 0..100 {
        if s.app.sse_session_count() == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("session not released after disconnect");
}

fn call(id: u64) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":SLOW_TOOL,"arguments":{}}})
}

// 'rejects duplicate in-flight ids', 'caps outstanding requests per session'
#[tokio::test]
async fn outstanding_request_bookkeeping() {
    let limits = HttpLimits {
        max_outstanding_requests_per_session: 2,
        ..HttpLimits::default()
    };
    let s = start(limits).await;
    let (mut sse, sid) = initialized_session(s.addr).await;
    assert_eq!(post_message(s.addr, &sid, &call(1)).await.status, 202);
    let r = post_message(s.addr, &sid, &call(1)).await;
    assert_eq!(
        (r.status, r.json()),
        (400, json!({"error": "Duplicate request id"}))
    );
    assert_eq!(post_message(s.addr, &sid, &call(2)).await.status, 202);
    let r = post_message(s.addr, &sid, &call(3)).await;
    assert_eq!(
        (r.status, r.json()),
        (429, json!({"error": "Too many outstanding requests"}))
    );
    s.gate.add_permits(2);
    sse.response(&json!(1)).await;
    sse.response(&json!(2)).await;
    // Responses release their slots.
    assert_eq!(post_message(s.addr, &sid, &call(3)).await.status, 202);
    s.gate.add_permits(1);
    sse.response(&json!(3)).await;
}

// 'discards the late response of a cancelled request' (owner decision: no abort)
#[tokio::test]
async fn cancelled_request_response_is_discarded() {
    let s = start(HttpLimits::default()).await;
    let (mut sse, sid) = initialized_session(s.addr).await;
    assert_eq!(post_message(s.addr, &sid, &call(7)).await.status, 202);
    let cancel =
        json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":7}});
    let r = post_message(s.addr, &sid, &cancel).await;
    assert_eq!((r.status, r.body.as_str()), (202, "Accepted"));
    s.gate.add_permits(1);
    // A later request is answered while the cancelled one never is.
    let list = json!({"jsonrpc":"2.0","id":8,"method":"tools/list"});
    assert_eq!(post_message(s.addr, &sid, &list).await.status, 202);
    sse.response(&json!(8)).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        !sse.buf.contains("\"id\":7"),
        "cancelled response leaked: {}",
        sse.buf
    );
    // The cancelled id's slot was released when its response was dropped.
    assert_eq!(post_message(s.addr, &sid, &call(7)).await.status, 202);
}

// 'closeAllSessions ends live streams and refuses new sessions'
#[tokio::test]
async fn shutdown_closes_sessions_and_refuses_new_ones() {
    let s = start(HttpLimits::default()).await;
    let (mut sse, _sid) = initialized_session(s.addr).await;
    s.app.close_all_sessions();
    assert!(sse.ended().await);
    let Err(r) = SseStream::open(s.addr).await else {
        panic!("session admitted during shutdown")
    };
    assert_eq!(
        (r.status, r.json()),
        (503, json!({"error": "Server is shutting down"}))
    );
}

// Plan §5.3 rules 2 and 8 and the 405 for HEAD.
#[tokio::test]
async fn streamable_http_front_rules() {
    let s = start(HttpLimits::default()).await;
    let r = authed(s.addr, "HEAD", "/mcp", &[], b"").await;
    assert_eq!(r.status, 405);
    assert_eq!(r.header("allow").as_deref(), Some("GET, POST, DELETE"));
    let r = authed(
        s.addr,
        "POST",
        "/mcp",
        &[("Content-Type", "application/json")],
        b"{oops",
    )
    .await;
    assert_eq!(r.status, 400);
    assert_eq!(r.json()["error"]["code"], -32700);
    let body = json!({"jsonrpc":"2.0","id":4,"method":"tools/list"}).to_string();
    let r = authed(
        s.addr,
        "POST",
        "/mcp",
        &[
            ("Content-Type", "application/json"),
            ("MCP-Protocol-Version", "1999-01-01"),
        ],
        body.as_bytes(),
    )
    .await;
    assert_eq!(r.status, 400);
    assert_eq!(r.json()["error"]["code"], -32022);
    assert_eq!(r.json()["error"]["data"]["requested"], "1999-01-01");
    assert!(
        r.json()["error"]["data"]["supported"]
            .as_array()
            .is_some_and(|v| v.contains(&json!("2026-07-28"))),
        "{}",
        r.body
    );
    assert_eq!(r.json()["id"], 4);
    let r = authed(
        s.addr,
        "POST",
        "/mcp?sessionId=a",
        &[
            ("Content-Type", "application/json"),
            ("Mcp-Session-Id", "b"),
        ],
        body.as_bytes(),
    )
    .await;
    assert_eq!(r.status, 400);
}

const ACCEPT_BOTH: (&str, &str) = ("Accept", "application/json, text/event-stream");
const JSON_CT: (&str, &str) = ("Content-Type", "application/json");

/// The JSON-RPC message with `id` from a JSON or SSE response body.
fn rpc_reply(r: &Reply, id: u64) -> Value {
    let needle = format!("\"id\":{id}");
    r.body
        .lines()
        .filter_map(|l| l.strip_prefix("data: ").or_else(|| l.strip_prefix("data:")))
        .find(|l| l.contains(&needle))
        .and_then(|l| serde_json::from_str(l.trim()).ok())
        .unwrap_or_else(|| r.json())
}

fn assert_tool_round_trip(list: &Value, call: &Value) {
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert_eq!(names, [SLOW_TOOL], "{list}");
    assert_ne!(call["result"]["isError"], json!(true), "{call}");
    assert!(call["result"]["content"].is_array(), "{call}");
}

async fn streamable_initialize(addr: SocketAddr, version: &str) -> Reply {
    let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
        "protocolVersion": version, "capabilities": {}, "clientInfo": {"name":"e2e","version":"1"}}});
    authed(
        addr,
        "POST",
        "/mcp",
        &[JSON_CT, ACCEPT_BOTH],
        init.to_string().as_bytes(),
    )
    .await
}

// Review H1: initialize + tools/list + tools/call over a `2025-11-25` session.
#[tokio::test]
async fn streamable_session_2025_11_25() {
    const V: &str = "2025-11-25";
    let s = start(HttpLimits::default()).await;
    s.gate.add_permits(1);
    let r = streamable_initialize(s.addr, V).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let init = rpc_reply(&r, 1);
    assert_eq!(init["result"]["serverInfo"]["name"], "happy-platform-mcp");
    assert_eq!(init["result"]["protocolVersion"], V);
    let sid = r.header("mcp-session-id").expect("session id");
    let session = [
        JSON_CT,
        ACCEPT_BOTH,
        ("Mcp-Session-Id", sid.as_str()),
        ("MCP-Protocol-Version", V),
    ];
    let note = json!({"jsonrpc":"2.0","method":"notifications/initialized"});
    let r = authed(
        s.addr,
        "POST",
        "/mcp",
        &session,
        note.to_string().as_bytes(),
    )
    .await;
    assert_eq!(r.status, 202, "{}", r.body);
    let list = json!({"jsonrpc":"2.0","id":2,"method":"tools/list"});
    let r = authed(
        s.addr,
        "POST",
        "/mcp",
        &session,
        list.to_string().as_bytes(),
    )
    .await;
    let list = rpc_reply(&r, 2);
    let call = json!({"jsonrpc":"2.0","id":3,"method":"tools/call",
        "params":{"name":SLOW_TOOL,"arguments":{}}});
    let r = authed(
        s.addr,
        "POST",
        "/mcp",
        &session,
        call.to_string().as_bytes(),
    )
    .await;
    assert_tool_round_trip(&list, &rpc_reply(&r, 3));
    assert_eq!(s.app.streamable_session_count(), 1);
}

fn modern_meta() -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": {"name": "e2e", "version": "1"},
        "io.modelcontextprotocol/clientCapabilities": {}
    })
}

async fn modern(addr: SocketAddr, id: u64, method: &str, params: Value) -> Value {
    let r = modern_raw(addr, id, method, params).await;
    assert_eq!(r.status, 200, "{method}: {}", r.body);
    assert!(r.header("mcp-session-id").is_none(), "stateless");
    rpc_reply(&r, id)
}

/// A stateless `2026-07-28` POST, answered as the server sent it.
async fn modern_raw(addr: SocketAddr, id: u64, method: &str, mut params: Value) -> Reply {
    params["_meta"] = modern_meta();
    let body = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
    let name = params["name"]
        .as_str()
        .or_else(|| params["uri"].as_str())
        .map(str::to_string);
    let mut h = vec![
        JSON_CT,
        ACCEPT_BOTH,
        ("MCP-Protocol-Version", "2026-07-28"),
        ("Mcp-Method", method),
    ];
    if let Some(n) = &name {
        h.push(("Mcp-Name", n.as_str()));
    }
    authed(addr, "POST", "/mcp", &h, body.to_string().as_bytes()).await
}

// Review H1: the stateless `2026-07-28` path (server/discover, tools/list, tools/call).
#[tokio::test]
async fn streamable_stateless_2026_07_28() {
    let s = start(HttpLimits::default()).await;
    s.gate.add_permits(1);
    let discover = modern(s.addr, 1, "server/discover", json!({})).await;
    assert!(discover.get("result").is_some(), "{discover}");
    assert!(
        discover.to_string().contains("happy-platform-mcp"),
        "{discover}"
    );
    let list = modern(s.addr, 2, "tools/list", json!({})).await;
    let call = modern(
        s.addr,
        3,
        "tools/call",
        json!({"name": SLOW_TOOL, "arguments": {}}),
    )
    .await;
    assert_tool_round_trip(&list, &call);
    assert_eq!(s.app.streamable_session_count(), 0);
    // C9 / SEP-2575: `prompts` is not declared, so a modern prompts/list is an
    // unknown method rather than an empty list.
    let mut body = json!({"jsonrpc":"2.0","id":4,"method":"prompts/list","params":{}});
    body["params"]["_meta"] = modern_meta();
    let h = [
        JSON_CT,
        ACCEPT_BOTH,
        ("MCP-Protocol-Version", "2026-07-28"),
        ("Mcp-Method", "prompts/list"),
    ];
    let r = authed(s.addr, "POST", "/mcp", &h, body.to_string().as_bytes()).await;
    assert_eq!(rpc_reply(&r, 4)["error"]["code"], -32601, "{}", r.body);
}

// Review M2: Streamable sessions count against the shared live-session cap.
#[tokio::test]
async fn streamable_sessions_share_the_session_cap() {
    let limits = HttpLimits {
        max_active_sessions: 1,
        ..HttpLimits::default()
    };
    let s = start(limits).await;
    assert_eq!(
        streamable_initialize(s.addr, "2025-11-25").await.status,
        200
    );
    let r = streamable_initialize(s.addr, "2025-11-25").await;
    assert_eq!(
        (r.status, r.json()),
        (429, json!({"error": "Too many sessions"}))
    );
    let Err(r) = SseStream::open(s.addr).await else {
        panic!("SSE session admitted over the shared cap")
    };
    assert_eq!(r.status, 429);
}

// Review F2: an initialize whose `_meta` names 2026-07-28 still opens an rmcp
// session, so it is counted against the cap and bound like any other.
#[tokio::test]
async fn modern_meta_initialize_is_counted_and_bound() {
    let limits = HttpLimits {
        max_active_sessions: 1,
        ..HttpLimits::default()
    };
    let s = start(limits).await;
    let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
        "protocolVersion": "2025-11-25", "capabilities": {},
        "clientInfo": {"name":"e2e","version":"1"},
        "_meta": {"io.modelcontextprotocol/protocolVersion": "2026-07-28"}}});
    let first = authed(
        s.addr,
        "POST",
        "/mcp",
        &[JSON_CT, ACCEPT_BOTH],
        init.to_string().as_bytes(),
    )
    .await;
    assert_eq!(first.status, 200);
    if first.header("mcp-session-id").is_some() {
        assert_eq!(s.app.streamable_session_count(), 1);
    }
    let r = streamable_initialize(s.addr, "2025-11-25").await;
    assert_eq!(
        (r.status, r.json()),
        (429, json!({"error": "Too many sessions"}))
    );
}

// Review F2: a session id the adapter never bound is refused before rmcp.
#[tokio::test]
async fn unbound_session_id_is_refused() {
    let s = start(HttpLimits::default()).await;
    let list = json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}});
    let r = authed(
        s.addr,
        "POST",
        "/mcp",
        &[JSON_CT, ACCEPT_BOTH, ("Mcp-Session-Id", "never-bound")],
        list.to_string().as_bytes(),
    )
    .await;
    assert_eq!(r.status, 404);
    assert_eq!(r.json(), json!({"error": "Invalid or missing session ID"}));
}

// Review M3: messages rmcp would reject never reserve an outstanding slot.
#[tokio::test]
async fn invalid_messages_do_not_wedge_a_session() {
    let s = start(HttpLimits::default()).await;
    let (mut sse, sid) = initialized_session(s.addr).await;
    for id in 100..164 {
        let bad = json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":"bad"});
        let r = post_message(s.addr, &sid, &bad).await;
        assert_eq!(
            (r.status, r.json()),
            (400, json!({"error": "Invalid message"}))
        );
    }
    let list = json!({"jsonrpc":"2.0","id":9,"method":"tools/list"});
    assert_eq!(post_message(s.addr, &sid, &list).await.status, 202);
    sse.response(&json!(9)).await;
}

// Review M4: a client that never reads its stream cannot hang shutdown.
#[tokio::test]
async fn shutdown_finishes_with_a_non_reading_client() {
    let s = start_full(HttpLimits::default(), &[], Duration::from_secs(1)).await;
    let (sse, sid) = initialized_session(s.addr).await;
    s.gate.add_permits(10_000);
    let pad = "x".repeat(256 * 1024);
    for id in 1..200u64 {
        let msg = json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
            "params":{"name":SLOW_TOOL,"arguments":{"pad":pad}}});
        if post_message(s.addr, &sid, &msg).await.status == 429 {
            break;
        }
    }
    s.stop.notify_one();
    tokio::time::timeout(Duration::from_secs(5), s.serving)
        .await
        .expect("serve returned despite a stalled stream")
        .expect("join");
    assert_eq!(s.app.sse_session_count(), 0);
    drop(sse);
}

// Review M1: incomplete headers are cut off before authentication runs.
#[tokio::test]
async fn slow_headers_are_timed_out() {
    let limits = HttpLimits {
        headers_timeout: Duration::from_millis(300),
        ..HttpLimits::default()
    };
    let s = start(limits).await;
    let mut c = TcpStream::connect(s.addr).await.expect("connect");
    c.write_all(b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\n")
        .await
        .expect("write");
    let mut raw = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), c.read_to_end(&mut raw))
        .await
        .expect("connection closed by the header timeout")
        .expect("read");
    let text = String::from_utf8_lossy(&raw);
    assert!(raw.is_empty() || text.starts_with("HTTP/1.1 408"), "{text}");
}

// Review M1: a body that never arrives is answered 408.
#[tokio::test]
async fn slow_body_is_timed_out() {
    let limits = HttpLimits {
        request_timeout: Duration::from_millis(300),
        ..HttpLimits::default()
    };
    let s = start(limits).await;
    let mut c = TcpStream::connect(s.addr).await.expect("connect");
    let head = format!(
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: {}\r\n\
         Content-Type: application/json\r\nConnection: close\r\nContent-Length: 100\r\n\r\n{{",
        s.addr.port(),
        bearer()
    );
    c.write_all(head.as_bytes()).await.expect("write");
    let mut raw = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), c.read_to_end(&mut raw))
        .await
        .expect("reply in time")
        .expect("read");
    let r = parse(&raw);
    assert_eq!(
        (r.status, r.json()),
        (408, json!({"error": "Request timeout"}))
    );
}

/// The head of an authenticated `POST /mcp` that declares `declared` body bytes,
/// followed by the `sent` bytes of them (the rest never arrive unless written).
fn partial_post(addr: SocketAddr, auth: Option<&str>, declared: usize, sent: &[u8]) -> Vec<u8> {
    let mut head = format!(
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json\r\n\
         Content-Length: {declared}\r\n",
        addr.port(),
    );
    if let Some(a) = auth {
        head.push_str(&format!("Authorization: {a}\r\n"));
    }
    head.push_str("\r\n");
    let mut bytes = head.into_bytes();
    bytes.extend_from_slice(sent);
    bytes
}

/// An authenticated POST that declares `declared` bytes and sends one of them,
/// then stalls: its body read stays open (and its reservation held) until the
/// stream is dropped.
async fn stalled_post(addr: SocketAddr, declared: usize) -> TcpStream {
    let mut c = TcpStream::connect(addr).await.expect("connect");
    c.write_all(&partial_post(addr, Some(&bearer()), declared, b"{"))
        .await
        .expect("write");
    c
}

/// Sends only the head of an authenticated POST declaring `declared` bytes. An
/// answer means the request was refused without the body: an admitted request
/// waits for it. `None` when nothing came back within `wait`.
async fn head_only_post(addr: SocketAddr, declared: usize, wait: Duration) -> Option<Reply> {
    let mut c = TcpStream::connect(addr).await.expect("connect");
    c.write_all(&partial_post(addr, Some(&bearer()), declared, b""))
        .await
        .expect("write");
    let mut buf = vec![0u8; 4096];
    let n = tokio::time::timeout(wait, c.read(&mut buf))
        .await
        .ok()?
        .ok()?;
    Some(parse(&buf[..n]))
}

/// Re-sends a head-only POST until the server refuses it with `status` (the
/// holders were admitted by then), at most for 10 s.
async fn refused_with(addr: SocketAddr, declared: usize, status: u16) -> Reply {
    for _ in 0..40 {
        if let Some(r) = head_only_post(addr, declared, Duration::from_millis(250)).await
            && r.status == status
        {
            return r;
        }
    }
    panic!("a POST declaring {declared} bytes was never refused with {status}");
}

/// Re-sends a head-only POST until the server stops refusing it with `status`
/// (an admitted one waits for its body, so no answer counts as admitted).
async fn admitted_after_refusal(addr: SocketAddr, declared: usize, status: u16) {
    for _ in 0..40 {
        match head_only_post(addr, declared, Duration::from_millis(250)).await {
            Some(r) if r.status == status => {}
            _ => return,
        }
    }
    panic!("a POST declaring {declared} bytes is still refused with {status}");
}

// RT-mcp2-04: one principal cannot hold more than its cap of bodies in flight.
// The refused request answers from its head alone, before any body byte is read.
#[tokio::test]
async fn per_principal_body_cap_refuses_before_reading() {
    let limits = HttpLimits {
        max_inflight_bodies_per_principal: 2,
        ..HttpLimits::default()
    };
    let s = start(limits).await;
    let first = stalled_post(s.addr, 1000).await;
    let second = stalled_post(s.addr, 1000).await;
    let r = refused_with(s.addr, 1000, 429).await;
    assert_eq!(r.header("retry-after").as_deref(), Some("1"));
    assert_eq!(
        r.json(),
        json!({"error": "Too many requests in flight for this principal"})
    );
    // Ending a stalled body frees its slot.
    drop(first);
    admitted_after_refusal(s.addr, 1000, 429).await;
    drop(second);
}

// RT-mcp2-04 review M2: one principal may reserve only `max(maxJsonBytes, budget /
// 8)` bytes, whatever its body count; past it the next body is refused 429 from its
// head alone, and a body that ends frees the share. (The 503 of a full budget needs
// a second principal: see `protocol_seams`.)
#[tokio::test]
async fn per_principal_body_bytes_are_capped() {
    let limits = HttpLimits {
        max_json_bytes: 1024,
        max_inflight_body_bytes: 8 * 1024,
        ..HttpLimits::default()
    };
    let s = start(limits).await;
    // 8 KiB / 8 = 1 KiB = maxJsonBytes: one 1000-byte reservation leaves 24.
    let held = stalled_post(s.addr, 1000).await;
    let r = refused_with(s.addr, 100, 429).await;
    assert_eq!(r.header("retry-after").as_deref(), Some("1"));
    assert_eq!(
        r.json(),
        json!({"error": "Too many requests in flight for this principal"})
    );
    drop(held);
    admitted_after_refusal(s.addr, 100, 429).await;
}

// RT-mcp2-04: a stalled body is cut off by `body_read_timeout`, far inside the
// 300 s `request_timeout`, and answers 408.
#[tokio::test]
async fn stalled_body_is_cut_off_by_the_body_read_timeout() {
    let limits = HttpLimits {
        body_read_timeout: Duration::from_millis(300),
        ..HttpLimits::default()
    };
    assert!(limits.request_timeout >= Duration::from_secs(300));
    let s = start(limits).await;
    let mut c = TcpStream::connect(s.addr).await.expect("connect");
    let req = partial_post(s.addr, Some(&bearer()), 1000, b"{");
    c.write_all(&req).await.expect("write");
    let mut raw = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), c.read_to_end(&mut raw))
        .await
        .expect("answered long before request_timeout")
        .expect("read");
    let r = parse(&raw);
    assert_eq!(
        (r.status, r.json()),
        (408, json!({"error": "Request timeout"}))
    );
}

// RT-mcp2-04: nothing is read or reserved for a request that is not authenticated;
// it is refused 401 from its head alone, and so is a declared length over the cap.
#[tokio::test]
async fn unauthenticated_post_is_refused_without_a_body_read() {
    let s = start(HttpLimits::default()).await;
    let mut c = TcpStream::connect(s.addr).await.expect("connect");
    c.write_all(&partial_post(s.addr, None, 5_000_000, b"{"))
        .await
        .expect("write");
    let mut buf = vec![0u8; 4096];
    let n = tokio::time::timeout(Duration::from_secs(5), c.read(&mut buf))
        .await
        .expect("401 without waiting for the body")
        .expect("read");
    let r = parse(&buf[..n]);
    assert_eq!(
        (r.status, r.json()),
        (401, json!({"error": "Unauthorized"}))
    );
    // Authenticated, but declaring more than `max_json_bytes`: 413 from the head.
    let r = head_only_post(s.addr, 9 * 1024 * 1024, Duration::from_secs(5))
        .await
        .expect("413 without waiting for the body");
    assert_eq!(
        (r.status, r.json()),
        (413, json!({"error": "Request body too large"}))
    );
}

/// Waits until `n` tool calls are held in the handler.
async fn until_entered(s: &Server, n: usize) {
    for _ in 0..200 {
        if s.entered.load(Ordering::SeqCst) >= n {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("{n} calls never reached the handler");
}

/// A stateless `tools/call` that stays in the handler until the gate is opened.
fn held_call(addr: SocketAddr, id: u64) -> tokio::task::JoinHandle<Value> {
    tokio::spawn(async move {
        modern(
            addr,
            id,
            "tools/call",
            json!({"name": SLOW_TOOL, "arguments": {}}),
        )
        .await
    })
}

// RT-mcp2-04 review M1: a stateless POST's body permit goes with its body, when
// rmcp has read it, not when the tool call returns. Eight held calls leave the
// principal's eight slots free for the next request.
#[tokio::test]
async fn held_stateless_calls_do_not_hold_body_permits() {
    let limits = HttpLimits {
        max_inflight_bodies_per_principal: 8,
        max_concurrent_posts: 16,
        ..HttpLimits::default()
    };
    let s = start(limits).await;
    let calls: Vec<_> = (1..=8).map(|id| held_call(s.addr, id)).collect();
    until_entered(&s, 8).await;
    // A ninth POST from the same principal is served (200), not refused 429.
    let list = modern(s.addr, 100, "tools/list", json!({})).await;
    assert!(list["result"]["tools"].is_array(), "{list}");
    s.gate.add_permits(8);
    for c in calls {
        let v = c.await.expect("call task");
        assert_ne!(v["result"]["isError"], json!(true), "{v}");
    }
}

// RT-mcp2-04 review L1: the permit is held while the body waits for a POST slot,
// that is until it is handed to rmcp. One held call takes the only slot; a second
// call queues with its body buffered and keeps the principal's only body slot.
#[tokio::test]
async fn body_permit_is_held_until_handoff() {
    let limits = HttpLimits {
        max_inflight_bodies_per_principal: 1,
        max_concurrent_posts: 1,
        ..HttpLimits::default()
    };
    let s = start(limits).await;
    let first = held_call(s.addr, 1);
    until_entered(&s, 1).await;
    let queued = held_call(s.addr, 2);
    // Let the second call be admitted before probing, so the probe cannot take
    // the principal's only slot first.
    tokio::time::sleep(Duration::from_millis(300)).await;
    // Once the second call has been admitted, a third POST is refused for the
    // principal's cap, from its head alone.
    let r = refused_with(s.addr, 100, 429).await;
    assert_eq!(
        r.json(),
        json!({"error": "Too many requests in flight for this principal"})
    );
    s.gate.add_permits(2);
    for c in [first, queued] {
        let v = c.await.expect("call task");
        assert_ne!(v["result"]["isError"], json!(true), "{v}");
    }
    // Both calls are over: the permit is back.
    admitted_after_refusal(s.addr, 100, 429).await;
}

/// A `tools/call` whose arguments are `n` bytes of padding.
fn padded(id: u64, n: usize) -> Value {
    padded_with(id, n, json!({}))
}

/// [`padded`] with extra argument members.
fn padded_with(id: u64, n: usize, extra: Value) -> Value {
    let mut args = extra;
    args["pad"] = json!("x".repeat(n));
    json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
        "params":{"name":SLOW_TOOL,"arguments":args}})
}

/// A principal's share is 256 KiB (`maxJsonBytes`). A call with 40,000 bytes of
/// padding is charged about 160 KB while it is outstanding: one fits, two do not.
const BIG: usize = 40_000;

fn charge_limits() -> HttpLimits {
    HttpLimits {
        max_json_bytes: 256 * 1024,
        max_inflight_body_bytes: 2 * 1024 * 1024,
        ..HttpLimits::default()
    }
}

const PRINCIPAL_FULL: &str = "Too many requests in flight for this principal";

/// POSTs `msg` until it is accepted (202), for at most three seconds; true if it was.
async fn accepted_soon(s: &Server, sid: &str, msg: &Value) -> bool {
    for _ in 0..30 {
        if post_message(s.addr, sid, msg).await.status == 202 {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

// RT-mcp2-04 review B1: a call that stays outstanding keeps its arguments in
// memory after the 202, so it is charged to the principal's share until its
// handler ends. Past the share the next large call is refused 429, but small
// requests (a ping, a listing, a small call) always pass, and the end of the
// handler gives the charge back.
#[tokio::test]
async fn outstanding_request_bytes_are_capped_per_principal() {
    let s = start(charge_limits()).await;
    let (mut sse, sid) = initialized_session(s.addr).await;
    assert_eq!(
        post_message(s.addr, &sid, &padded(1, BIG)).await.status,
        202
    );
    until_entered(&s, 1).await;
    let r = post_message(s.addr, &sid, &padded(2, BIG)).await;
    assert_eq!(
        (r.status, r.json()),
        (429, json!({"error": PRINCIPAL_FULL}))
    );
    assert_eq!(r.header("retry-after").as_deref(), Some("1"));
    // The share is full of one large call; small requests still get through.
    let ping = json!({"jsonrpc":"2.0","id":10,"method":"ping"});
    assert_eq!(post_message(s.addr, &sid, &ping).await.status, 202);
    sse.response(&json!(10)).await;
    let list = json!({"jsonrpc":"2.0","id":11,"method":"tools/list"});
    assert_eq!(post_message(s.addr, &sid, &list).await.status, 202);
    sse.response(&json!(11)).await;
    assert_eq!(post_message(s.addr, &sid, &call(3)).await.status, 202);
    until_entered(&s, 2).await;
    // A second session of the same principal is refused as well.
    let (_other, other_sid) = initialized_session(s.addr).await;
    let r = post_message(s.addr, &other_sid, &padded(4, BIG)).await;
    assert_eq!(r.status, 429, "{}", r.body);
    s.gate.add_permits(2);
    sse.response(&json!(1)).await;
    sse.response(&json!(3)).await;
    // The handler of the large call ended: its charge is back.
    assert!(accepted_soon(&s, &sid, &padded(2, BIG)).await);
    s.gate.add_permits(1);
    sse.response(&json!(2)).await;
}

// B1: ordinary large calls are not locked out. Sixteen calls of 85 KiB of text (a
// charge of about 350 KB each, 5.5 MB together) are all admitted under the default
// 32 MiB share. A batch of 85 KiB made of many small records has thousands of
// structural tokens and is charged about 3 MiB, so about ten of those fit at once.
#[tokio::test]
async fn sixteen_large_calls_are_admitted() {
    let s = start(HttpLimits::default()).await;
    let (mut sse, sid) = initialized_session(s.addr).await;
    for id in 1..=16u64 {
        let batch = padded(id, 85 * 1024);
        assert_eq!(
            post_message(s.addr, &sid, &batch).await.status,
            202,
            "batch {id}"
        );
    }
    until_entered(&s, 16).await;
    s.gate.add_permits(16);
    for id in 1..=16u64 {
        sse.response(&json!(id)).await;
    }
}

// B1: a call that is cancelled and stops gives its charge back with the end of
// its handler.
#[tokio::test]
async fn cancelling_a_call_releases_its_byte_charge() {
    let s = start(charge_limits()).await;
    let (_sse, sid) = initialized_session(s.addr).await;
    let held = padded_with(1, BIG, json!({"cancel": true}));
    assert_eq!(post_message(s.addr, &sid, &held).await.status, 202);
    until_entered(&s, 1).await;
    let r = post_message(s.addr, &sid, &padded(2, BIG)).await;
    assert_eq!(r.status, 429, "{}", r.body);
    let cancel =
        json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":1}});
    assert_eq!(post_message(s.addr, &sid, &cancel).await.status, 202);
    assert!(accepted_soon(&s, &sid, &padded(2, BIG)).await);
}

// B1: the charge lives as long as the handler, not the session. A client that
// opens a session, starts a large call and closes the session leaves the call
// running; the call stays charged, so the loop is refused instead of piling up.
#[tokio::test]
async fn a_closed_session_does_not_release_a_running_call() {
    let s = start(charge_limits()).await;
    let (sse, sid) = initialized_session(s.addr).await;
    assert_eq!(
        post_message(s.addr, &sid, &padded(1, BIG)).await.status,
        202
    );
    until_entered(&s, 1).await;
    drop(sse);
    tokio::time::sleep(Duration::from_millis(300)).await;
    // The loop: session after session, each closed after its call.
    let mut admitted = 0;
    for i in 0..6u64 {
        let (sse, sid) = initialized_session(s.addr).await;
        if post_message(s.addr, &sid, &padded(i + 2, BIG)).await.status == 202 {
            admitted += 1;
        }
        drop(sse);
    }
    assert_eq!(admitted, 0, "calls piled up behind closed sessions");
    assert_eq!(s.entered.load(Ordering::SeqCst), 1);
    // The handler ends, and only then is the share free again.
    s.gate.add_permits(1);
    let (_sse, sid) = initialized_session(s.addr).await;
    assert!(accepted_soon(&s, &sid, &padded(20, BIG)).await);
}

// B1: the same loop as a client would run it, without waiting for the handler to
// start: the session is closed right after the 202, while the engine may not have
// started the call yet. The charge must still be held when the call starts.
#[tokio::test]
async fn closing_a_session_right_after_a_call_keeps_it_charged() {
    let s = start(charge_limits()).await;
    let mut admitted = 0;
    for i in 0..8u64 {
        let (sse, sid) = initialized_session(s.addr).await;
        if post_message(s.addr, &sid, &padded(i + 1, BIG)).await.status == 202 {
            admitted += 1;
        }
        drop(sse);
    }
    assert_eq!(admitted, 1, "calls piled up behind closed sessions");
    until_entered(&s, 1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(s.entered.load(Ordering::SeqCst), 1);
}

/// Limits with a principal cap of 4 running small calls and a process cap of 8.
fn small_cap_limits() -> HttpLimits {
    HttpLimits {
        max_outstanding_requests_per_session: 4,
        max_outstanding_requests: 8,
        ..charge_limits()
    }
}

// RT-mcp2-04 round 5: a small call (charge of 64 KiB or less) takes no share of
// bytes, but it takes a small-call slot for as long as its handler runs. Opening a
// session, starting a call and closing the session, over and over, runs out of
// the principal's slots (429) instead of piling up running handlers; the end of
// the handlers frees them.
#[tokio::test]
async fn a_loop_of_small_legacy_calls_is_bounded_per_principal() {
    let s = start(small_cap_limits()).await;
    let mut admitted = 0;
    let mut refused = 0;
    for i in 0..12u64 {
        let (sse, sid) = initialized_session(s.addr).await;
        let r = post_message(s.addr, &sid, &call(i + 1)).await;
        match r.status {
            202 => admitted += 1,
            429 => {
                assert_eq!(r.header("retry-after").as_deref(), Some("1"));
                refused += 1;
            }
            other => panic!("unexpected {other}: {}", r.body),
        }
        drop(sse);
    }
    assert_eq!((admitted, refused), (4, 8));
    until_entered(&s, 4).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(s.entered.load(Ordering::SeqCst), 4, "more handlers ran");
    // Requests that end with their response (initialize above, ping, a listing)
    // take no slot, so a principal at its cap can still open a session and ping.
    let (mut sse, sid) = initialized_session(s.addr).await;
    let ping = json!({"jsonrpc":"2.0","id":50,"method":"ping"});
    assert_eq!(post_message(s.addr, &sid, &ping).await.status, 202);
    sse.response(&json!(50)).await;
    // The handlers end, and the slots are free again.
    s.gate.add_permits(4);
    assert!(accepted_soon(&s, &sid, &call(99)).await);
}

// A cancelled `resources/read` that runs to its end gives its slot back there: the
// handler took the charge, so its end returns it (nothing is left behind until the
// session closes).
#[tokio::test]
async fn a_cancelled_resource_read_gives_its_slot_back() {
    let s = start(small_cap_limits()).await;
    let (_sse, sid) = initialized_session(s.addr).await;
    for id in 1..=8u64 {
        let read = json!({"jsonrpc":"2.0","id":id,"method":"resources/read","params":{"uri":GATE_RESOURCE}});
        assert!(accepted_soon(&s, &sid, &read).await, "read {id}: no slot");
        until_entered(&s, id as usize).await;
        let cancel =
            json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":id}});
        assert_eq!(post_message(s.addr, &sid, &cancel).await.status, 202);
        // The read keeps running after the cancel, as a tool does: its end, not
        // the cancel, returns the slot.
        s.gate.add_permits(1);
    }
}

// The same loop with `resources/read`: the handler of a resource read holds the
// charge for as long as it runs, so a session closed right after its read does not
// free the slot.
#[tokio::test]
async fn a_loop_of_legacy_resource_reads_is_bounded_per_principal() {
    let s = start(small_cap_limits()).await;
    let mut admitted = 0;
    for i in 0..12u64 {
        let (sse, sid) = initialized_session(s.addr).await;
        let read = json!({"jsonrpc":"2.0","id":i + 1,"method":"resources/read","params":{"uri":GATE_RESOURCE}});
        match post_message(s.addr, &sid, &read).await.status {
            202 => admitted += 1,
            429 => {}
            other => panic!("unexpected {other}"),
        }
        drop(sse);
    }
    assert_eq!(admitted, 4);
    until_entered(&s, 4).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(s.entered.load(Ordering::SeqCst), 4, "more handlers ran");
    s.gate.add_permits(4);
    let (_sse, sid) = initialized_session(s.addr).await;
    assert!(accepted_soon(&s, &sid, &call(99)).await);
}

// The same, for a client of the `2025-11-25` Streamable transport that posts a call
// and hangs up: the handler keeps running, so the slot stays taken.
#[tokio::test]
async fn small_streamable_calls_that_hang_up_are_bounded_per_principal() {
    hang_up_loop(call).await;
}

// And for `resources/read`, whose handler holds the charge like a tool's.
#[tokio::test]
async fn streamable_resource_reads_that_hang_up_are_bounded_per_principal() {
    hang_up_loop(|id| {
        json!({"jsonrpc":"2.0","id":id,"method":"resources/read","params":{"uri":GATE_RESOURCE}})
    })
    .await;
}

async fn hang_up_loop(call: fn(u64) -> Value) {
    const V: &str = "2025-11-25";
    let s = start(small_cap_limits()).await;
    let r = streamable_initialize(s.addr, V).await;
    let sid = r.header("mcp-session-id").expect("session id");
    let post = |addr: SocketAddr, sid: String, body: String| async move {
        let h = [
            JSON_CT,
            ACCEPT_BOTH,
            ("Mcp-Session-Id", sid.as_str()),
            ("MCP-Protocol-Version", V),
        ];
        authed(addr, "POST", "/mcp", &h, body.as_bytes()).await
    };
    let note = json!({"jsonrpc":"2.0","method":"notifications/initialized"});
    let r = post(s.addr, sid.clone(), note.to_string()).await;
    assert_eq!(r.status, 202, "{}", r.body);
    let mut statuses = Vec::new();
    for id in 1..=10u64 {
        let before = s.entered.load(Ordering::SeqCst);
        let pending = tokio::spawn(post(s.addr, sid.clone(), call(id).to_string()));
        // A refusal answers at once; an admitted call reaches its handler and stays
        // open there. Wait for one or the other, however slow the machine is.
        let mut held = false;
        for _ in 0..300 {
            if pending.is_finished() {
                break;
            }
            if s.entered.load(Ordering::SeqCst) > before {
                held = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        if held {
            pending.abort();
            let _ = pending.await;
            statuses.push(200);
        } else {
            assert!(
                pending.is_finished(),
                "call {id} neither refused nor started"
            );
            statuses.push(pending.await.expect("post task").status);
        }
    }
    assert_eq!(
        statuses.iter().filter(|c| **c == 200).count(),
        4,
        "{statuses:?}"
    );
    assert_eq!(
        statuses.iter().filter(|c| **c == 429).count(),
        6,
        "{statuses:?}"
    );
    until_entered(&s, 4).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(s.entered.load(Ordering::SeqCst), 4, "more handlers ran");
}

// Stateless `2026-07-28` calls take the same slots; a request that is not a call
// (a notification) takes none.
#[tokio::test]
async fn small_stateless_calls_are_bounded_per_principal() {
    let s = start(small_cap_limits()).await;
    let held: Vec<_> = (1..=4).map(|id| held_call(s.addr, id)).collect();
    until_entered(&s, 4).await;
    let over = modern_raw(
        s.addr,
        9,
        "tools/call",
        json!({"name": SLOW_TOOL, "arguments": {}}),
    )
    .await;
    assert_eq!(
        (over.status, over.json()),
        (429, json!({"error": PRINCIPAL_FULL}))
    );
    s.gate.add_permits(4);
    for h in held {
        h.await.expect("call task");
    }
    s.gate.add_permits(1);
    let mut ok = false;
    for _ in 0..30 {
        let r = modern_raw(
            s.addr,
            10,
            "tools/call",
            json!({"name": SLOW_TOOL, "arguments": {}}),
        )
        .await;
        if r.status == 200 {
            ok = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(ok, "the slots were never released");
}

// A `resources/read` runs a handler that can last as long as a tool, so it takes a
// slot like one: the principal's slots held by reads refuse the next request that
// is not a short method (429), and a listing is still served.
#[tokio::test]
async fn a_resource_read_takes_a_small_call_slot() {
    let s = start(small_cap_limits()).await;
    let held: Vec<_> = (1..=4)
        .map(|id| {
            let addr = s.addr;
            tokio::spawn(async move {
                modern(addr, id, "resources/read", json!({"uri": GATE_RESOURCE})).await
            })
        })
        .collect();
    until_entered(&s, 4).await;
    let over = modern_raw(s.addr, 9, "resources/read", json!({"uri": GATE_RESOURCE})).await;
    assert_eq!(
        (over.status, over.json()),
        (429, json!({"error": PRINCIPAL_FULL}))
    );
    let call_over = modern_raw(
        s.addr,
        10,
        "tools/call",
        json!({"name": SLOW_TOOL, "arguments": {}}),
    )
    .await;
    assert_eq!(call_over.status, 429);
    let list = modern_raw(s.addr, 11, "tools/list", json!({})).await;
    assert_eq!(list.status, 200, "{}", list.body);
    assert_eq!(s.entered.load(Ordering::SeqCst), 4, "more handlers ran");
    s.gate.add_permits(4);
    for h in held {
        let r = h.await.expect("read task");
        assert!(r.get("result").is_some(), "{r}");
    }
    s.gate.add_permits(1);
    let mut ok = false;
    for _ in 0..30 {
        let r = modern_raw(s.addr, 12, "resources/read", json!({"uri": GATE_RESOURCE})).await;
        if r.status == 200 {
            ok = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(ok, "the slots were never released");
}

// A cancel that arrives before the handler has taken its charge must not free the
// slot: the handler still starts and runs (the tool here ignores the cancel, as one
// in the middle of an operation does). Calls posted back to back with their cancels
// leave at most the principal's four slots running, whichever of them the cancel
// overtakes. Whether the cancel
// overtakes a handler is timing; the unit test `a_cancel_before_the_handler_takes_
// its_charge_keeps_it` (sse.rs) pins that case, this one the end to end result.
#[tokio::test]
async fn a_cancel_before_the_handler_starts_keeps_the_slot() {
    let s = start(small_cap_limits()).await;
    let (_sse, sid) = initialized_session(s.addr).await;
    let mut admitted = 0;
    for id in 1..=12u64 {
        let status = post_message(s.addr, &sid, &call(id)).await.status;
        if status == 202 {
            admitted += 1;
            let cancel = json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":id}});
            assert_eq!(post_message(s.addr, &sid, &cancel).await.status, 202);
        } else {
            assert_eq!(status, 429);
        }
    }
    assert_eq!(admitted, 4);
    until_entered(&s, 4).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(s.entered.load(Ordering::SeqCst), 4, "a cancel freed a slot");
    // The handlers end, and the slots are free again.
    s.gate.add_permits(4);
    assert!(accepted_soon(&s, &sid, &call(99)).await);
}

// B1: a handler that panics gives its charge back.
#[tokio::test]
async fn a_panicking_handler_releases_its_byte_charge() {
    let s = start(charge_limits()).await;
    let (_sse, sid) = initialized_session(s.addr).await;
    let r = post_message(s.addr, &sid, &padded_with(1, BIG, json!({"panic": true}))).await;
    assert_eq!(r.status, 202, "{}", r.body);
    until_entered(&s, 1).await;
    let (_other, other_sid) = initialized_session(s.addr).await;
    assert!(accepted_soon(&s, &other_sid, &padded(2, BIG)).await);
}

// B1, `2025-11-25` Streamable session: a client that disconnects from a held call
// does not stop it (the engine keeps the call running), so the charge stays until
// the handler ends, not until the response stream is dropped.
#[tokio::test]
async fn a_disconnected_streamable_call_stays_charged_until_its_handler_ends() {
    const V: &str = "2025-11-25";
    let s = start(charge_limits()).await;
    s.gate.add_permits(0);
    let r = streamable_initialize(s.addr, V).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let sid = r.header("mcp-session-id").expect("session id");
    let headers = [
        JSON_CT,
        ACCEPT_BOTH,
        ("Mcp-Session-Id", sid.as_str()),
        ("MCP-Protocol-Version", V),
    ];
    let note = json!({"jsonrpc":"2.0","method":"notifications/initialized"});
    let r = authed(
        s.addr,
        "POST",
        "/mcp",
        &headers,
        note.to_string().as_bytes(),
    )
    .await;
    assert_eq!(r.status, 202, "{}", r.body);
    let call = padded(1, BIG).to_string();
    let held = tokio::spawn({
        let (addr, sid) = (s.addr, sid.clone());
        async move {
            let h = [
                JSON_CT,
                ACCEPT_BOTH,
                ("Mcp-Session-Id", sid.as_str()),
                ("MCP-Protocol-Version", V),
            ];
            authed(addr, "POST", "/mcp", &h, call.as_bytes()).await
        }
    });
    until_entered(&s, 1).await;
    // The client goes away with the call still running.
    held.abort();
    let _ = held.await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let big = json!({"name": SLOW_TOOL, "arguments": {"pad": "x".repeat(BIG)}});
    let over = modern_raw(s.addr, 2, "tools/call", big.clone()).await;
    assert_eq!(over.status, 429, "{}", over.body);
    s.gate.add_permits(1);
    let mut freed = false;
    for _ in 0..30 {
        s.gate.add_permits(1);
        if modern_raw(s.addr, 3, "tools/call", big.clone())
            .await
            .status
            == 200
        {
            freed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(freed, "the charge was never released");
}

// B1, stateless `2026-07-28`: the same charge applies while the call runs, small
// requests pass meanwhile, and a held call still does not hold a body slot
// (review M1).
#[tokio::test]
async fn stateless_calls_are_charged_while_outstanding() {
    let s = start(charge_limits()).await;
    let big = || json!({"name": SLOW_TOOL, "arguments": {"pad": "x".repeat(BIG)}});
    let held = tokio::spawn({
        let addr = s.addr;
        let params = big();
        async move { modern(addr, 1, "tools/call", params).await }
    });
    until_entered(&s, 1).await;
    let over = modern_raw(s.addr, 2, "tools/call", big()).await;
    assert_eq!(
        (over.status, over.json()),
        (429, json!({"error": PRINCIPAL_FULL}))
    );
    // Small requests are served meanwhile.
    let list = modern(s.addr, 3, "tools/list", json!({})).await;
    assert!(list["result"]["tools"].is_array(), "{list}");
    s.gate.add_permits(1);
    let v = held.await.expect("call task");
    assert_ne!(v["result"]["isError"], json!(true), "{v}");
    // The response ended: the charge is back.
    s.gate.add_permits(1);
    let mut again = None;
    for _ in 0..30 {
        let r = modern_raw(s.addr, 5, "tools/call", big()).await;
        if r.status == 200 {
            again = Some(rpc_reply(&r, 5));
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let again = again.expect("charge never released");
    assert_ne!(again["result"]["isError"], json!(true), "{again}");
}

// RT-mcp2-04 review H2: a body that is small but built to expand into a huge
// parsed tree is refused 413 before it is parsed; the same size of string
// content, which parses to one node, is not.
#[tokio::test]
async fn pathological_small_body_is_refused_before_parsing() {
    let s = start(HttpLimits::default()).await;
    let h = [JSON_CT, ACCEPT_BOTH];
    // ~300 KB, 150 000 commas: far under maxJsonBytes, over maxJsonNodes.
    let flat = format!("[{}0]", "0,".repeat(150_000));
    assert!(flat.len() < 400_000);
    let r = authed(s.addr, "POST", "/mcp", &h, flat.as_bytes()).await;
    assert_eq!(
        (r.status, r.json()),
        (413, json!({"error": "Request body too complex"}))
    );
    // Nesting: 150 000 `[` is just as many nodes (and past any parser depth).
    let deep = format!("{}{}", "[".repeat(150_000), "]".repeat(150_000));
    let r = authed(s.addr, "POST", "/mcp", &h, deep.as_bytes()).await;
    assert_eq!(r.status, 413, "{}", r.body);
    // The same bytes as string content are one node and reach the parser.
    let text = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{{"x":"{}"}}}}"#,
        ",[{".repeat(100_000)
    );
    let r = authed(s.addr, "POST", "/mcp", &h, text.as_bytes()).await;
    assert_ne!(r.status, 413, "{}", r.body);
    // Everything was released.
    admitted_after_refusal(s.addr, 100, 429).await;
}

/// Opens a keep-alive connection and authenticates it with one `/health` call.
async fn authed_keepalive(addr: SocketAddr) -> TcpStream {
    let mut c = TcpStream::connect(addr).await.expect("connect");
    let head = format!(
        "GET /health HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: {}\r\n\r\n",
        addr.port(),
        bearer()
    );
    c.write_all(head.as_bytes()).await.expect("write");
    let mut buf = [0u8; 1024];
    let n = tokio::time::timeout(Duration::from_secs(5), c.read(&mut buf))
        .await
        .expect("reply in time")
        .expect("read");
    assert!(
        buf[..n].starts_with(b"HTTP/1.1 200"),
        "{}",
        String::from_utf8_lossy(&buf[..n])
    );
    c
}

/// True when the server closes `c` without answering a request.
async fn refused(addr: SocketAddr, mut c: TcpStream) -> bool {
    let _ = c
        .write_all(&request_bytes(
            addr,
            "GET",
            "/health",
            &[("Authorization", &bearer())],
            b"",
        ))
        .await;
    let mut raw = Vec::new();
    let read = tokio::time::timeout(Duration::from_secs(5), c.read_to_end(&mut raw))
        .await
        .expect("closed in time");
    read.is_err() || raw.is_empty()
}

// Review M1: once every slot holds an authenticated connection, further
// connections are closed at accept.
#[tokio::test]
async fn connection_cap_closes_excess_connections() {
    let limits = HttpLimits {
        max_connections: 2,
        ..HttpLimits::default()
    };
    let s = start(limits).await;
    let _a = authed_keepalive(s.addr).await;
    let _b = authed_keepalive(s.addr).await;
    let c = TcpStream::connect(s.addr).await.expect("c");
    assert!(refused(s.addr, c).await);
}

// Review F1: silent sockets from one address, filling the per-peer
// unauthenticated cap or the global cap, do not lock out an authenticated
// client from that address.
#[tokio::test]
async fn silent_sockets_do_not_lock_out_authenticated_client() {
    for limits in [
        HttpLimits {
            max_unauthenticated_per_peer: 4,
            ..HttpLimits::default()
        },
        HttpLimits {
            max_connections: 4,
            ..HttpLimits::default()
        },
    ] {
        let s = start(limits).await;
        let mut silent = Vec::new();
        for _ in 0..8 {
            silent.push(TcpStream::connect(s.addr).await.expect("silent"));
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        let r = send(
            s.addr,
            "GET",
            "/health",
            &[("Authorization", &bearer())],
            b"",
        )
        .await;
        assert_eq!(r.status, 200);
    }
}

// Review F1: authenticated connections from one address (a reverse proxy's
// keep-alive pool) are not limited by the per-peer unauthenticated cap.
#[tokio::test]
async fn per_peer_cap_spares_authenticated_connections() {
    let limits = HttpLimits {
        max_unauthenticated_per_peer: 1,
        ..HttpLimits::default()
    };
    let s = start(limits).await;
    let mut pool = Vec::new();
    for _ in 0..3 {
        pool.push(authed_keepalive(s.addr).await);
    }
    let r = send(
        s.addr,
        "GET",
        "/health",
        &[("Authorization", &bearer())],
        b"",
    )
    .await;
    assert_eq!(r.status, 200);
    // Review L1: none of the pool was evicted to make room.
    for c in &mut pool {
        assert!(serves(s.addr, c).await, "pooled connection was evicted");
    }
}

/// True when `c`, kept alive, still answers an authenticated request.
async fn serves(addr: SocketAddr, c: &mut TcpStream) -> bool {
    let head = format!(
        "GET /health HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: {}\r\n\r\n",
        addr.port(),
        bearer()
    );
    if c.write_all(head.as_bytes()).await.is_err() {
        return false;
    }
    let mut buf = [0u8; 1024];
    matches!(
        tokio::time::timeout(Duration::from_secs(5), c.read(&mut buf)).await,
        Ok(Ok(n)) if buf[..n].starts_with(b"HTTP/1.1 200")
    )
}

// Review L1: one peer's silent connections over its cap evict its oldest,
// and only that one.
#[tokio::test]
async fn per_peer_cap_evicts_oldest_silent_connection() {
    const CAP: usize = 4;
    let limits = HttpLimits {
        max_unauthenticated_per_peer: CAP,
        ..HttpLimits::default()
    };
    let s = start(limits).await;
    let mut silent = Vec::new();
    for _ in 0..=CAP {
        silent.push(TcpStream::connect(s.addr).await.expect("silent"));
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let mut buf = [0u8; 16];
    let first = tokio::time::timeout(Duration::from_secs(5), silent[0].read(&mut buf))
        .await
        .expect("oldest closed in time");
    assert!(matches!(first, Ok(0) | Err(_)), "oldest not evicted");
    let newest = tokio::time::timeout(Duration::from_millis(300), silent[CAP].read(&mut buf)).await;
    assert!(newest.is_err(), "newest connection was closed");
}

// Review F1: a connection that never authenticates is closed after
// `preauth_timeout`, well before the header timeout.
#[tokio::test]
async fn unauthenticated_connection_is_closed_after_preauth_timeout() {
    let limits = HttpLimits {
        preauth_timeout: Duration::from_millis(300),
        ..HttpLimits::default()
    };
    let s = start(limits).await;
    let mut c = TcpStream::connect(s.addr).await.expect("connect");
    let mut raw = Vec::new();
    let read = tokio::time::timeout(Duration::from_secs(5), c.read_to_end(&mut raw))
        .await
        .expect("closed by the pre-auth deadline");
    assert!(read.is_err() || raw.is_empty());
}

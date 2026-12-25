//! The MCP Skills extension (SEP-2640) through the real `McpHandler`, over stdio
//! and Streamable HTTP: the `2026-07-28` surface, what earlier versions keep, and
//! the authorization seam. No test here has a reachable instance.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{BufRead, Write};
use std::process::{Command, Stdio};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode, header};
use hpm_cli::SingleUser;
use hpm_core::client::ClientDeps;
use hpm_core::config::{ConfigManager, Env};
use hpm_core::credential::provider::InstanceClients;
use hpm_core::keychain::MemorySecretStore;
use hpm_core::registry::InstanceRegistry;
use hpm_protocol::McpHandler;
use hpm_protocol::transport::limits::HttpSecurity;
use hpm_protocol::transport::{
    AuthChallenge, AuthRequest, HttpApp, HttpAuthenticator, HttpConfig, PeerAddrs,
};
use hpm_tools::dispatcher::{Dispatcher, RequiredPropertiesValidator, Services};
use hpm_tools::families::{self, FamilyDeps};
use hpm_tools::registration::ToolRegistry;
use hpm_tools::single_user::{
    AllowAll, LocalOnlyCredentials, PassThrough, StderrAudit, UnloadedClassification,
};
use hpm_tools::skills;
use hpm_types::BoxFut;
use hpm_types::audit::{
    AttemptRecord, AuditAux, AuditError, AuditEvent, AuditSink, PendingAttempt, SinkFailurePolicy,
    TerminalOutcome,
};
use hpm_types::context::{
    AdmissionInput, AdmissionKey, ClientIdentity, DeploymentMode, Principal, ProgressSink,
    ProtocolVersion, RequestContext, ResolvedInstance, TrustedRoot, VerifiedHttpIdentity,
};
use hpm_types::limits::{Admission, AdmissionLimiter, AdmissionPermit, LimitExceeded};
use hpm_types::operation::{OperationSet, ScriptOperandGuard, Subject};
use hpm_types::policy::{Decision, PolicyDecision, PolicyEngine, PolicyError};
use hpm_types::protect::{DataProtector, InputVerdict, ProtectError, Protected, ProtectionContext};
use hpm_types::registry::{
    DefaultSource, InstanceEntry, RegistryChange, RegistryError, RegistryStore, RegistryView,
};
use hpm_types::tool::{OutputClass, ResultBody, ToolError};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, ReadHalf, WriteHalf};
use tokio_util::sync::CancellationToken;
use tower::Service;

const MODERN: &str = "2026-07-28";
const SESSION: &str = "2025-11-25";
const EXTENSION: &str = "io.modelcontextprotocol/skills";
const TRIAGE: &str = "skill://incident-triage/SKILL.md";
const LOCAL: &str = "127.0.0.1:3000";
const WITHIN: Duration = Duration::from_secs(10);

static KEY: LazyLock<AdmissionKey> =
    LazyLock::new(|| AdmissionKey::mint().expect("first mint in this process"));

// ---------------------------------------------------------------- composition

fn config(env: &[(&str, &str)]) -> (Arc<ConfigManager>, ClientDeps) {
    let env = Env::from_pairs(env);
    let config = Arc::new(ConfigManager::new(
        Arc::new(InstanceRegistry::new(env.clone())),
        env,
    ));
    let deps = ClientDeps::production(Arc::new(MemorySecretStore::default())).expect("deps");
    (config, deps)
}

/// The tools a single-user server registers, without its services.
fn registry() -> ToolRegistry {
    let (config, deps) = config(&[]);
    let store = deps.credential_store.clone();
    let clients = Arc::new(InstanceClients::from_config(config.clone(), deps));
    let family = FamilyDeps::new(clients, config, store);
    let mut registry = ToolRegistry::new().expect("registry");
    families::register_all(&mut registry, &family).expect("families");
    registry
}

fn services() -> Services {
    Services {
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
    }
}

fn dispatcher(services: Services) -> Dispatcher {
    Dispatcher::new(registry(), services, *KEY)
}

fn stdio_handler(d: Dispatcher) -> McpHandler {
    McpHandler::builder(TrustedRoot::single_user_stdio(), Arc::new(d)).build()
}

/// Denies everything under `skill://incident-triage/`.
struct HideTriage;

fn hidden(subject: &Subject) -> bool {
    matches!(subject, Subject::Resource(u) if u.starts_with("skill://incident-triage/"))
}

impl PolicyEngine for HideTriage {
    fn decide<'a>(
        &'a self,
        _: &'a RequestContext,
        ops: &'a OperationSet,
    ) -> BoxFut<'a, Result<PolicyDecision, PolicyError>> {
        let decision = if ops.0.iter().any(|o| hidden(&o.subject)) {
            Decision::Deny {
                reason: "NOT_YOURS".into(),
            }
        } else {
            Decision::Allow
        };
        Box::pin(async move {
            Ok(PolicyDecision {
                decision,
                policy_version: 1,
            })
        })
    }
    fn visible<'a>(&'a self, _: &'a RequestContext, subject: &'a Subject) -> BoxFut<'a, bool> {
        let visible = !hidden(subject);
        Box::pin(async move { visible })
    }
    fn enforces(&self) -> bool {
        true
    }
}

/// Active protection that fails the test if anything reaches it.
struct Untouchable;

impl DataProtector for Untouchable {
    fn is_passthrough(&self) -> bool {
        false
    }
    fn pin<'a>(
        &'a self,
        _: &'a RequestContext,
        _: Subject,
        _: Arc<OperationSet>,
        _: OutputClass,
    ) -> BoxFut<'a, Result<Arc<ProtectionContext>, ProtectError>> {
        panic!("protector saw a skill read")
    }
    fn guard_input<'a>(
        &'a self,
        _: &'a ProtectionContext,
        _: &'a Value,
    ) -> BoxFut<'a, Result<InputVerdict, ProtectError>> {
        panic!("protector saw a skill read")
    }
    fn protect_result<'a>(
        &'a self,
        _: &'a ProtectionContext,
        _: ResultBody,
    ) -> BoxFut<'a, Result<Protected<ResultBody>, ProtectError>> {
        panic!("protector saw skill bytes")
    }
    fn protect_error<'a>(
        &'a self,
        _: &'a ProtectionContext,
        _: ToolError,
    ) -> BoxFut<'a, ToolError> {
        panic!("protector saw a skill read")
    }
    fn protect_progress(&self, _: &ProtectionContext, _: String) -> Option<String> {
        panic!("protector saw a skill read")
    }
    fn protect_resource<'a>(
        &'a self,
        _: &'a ProtectionContext,
        _: Value,
    ) -> BoxFut<'a, Result<Protected<Value>, ProtectError>> {
        panic!("protector saw skill bytes")
    }
}

/// Records the kind and subjects of each audit event.
#[derive(Default)]
struct Spy(Mutex<Vec<String>>);

impl AuditSink for Spy {
    fn begin_attempt<'a>(
        &'a self,
        _: AttemptRecord,
    ) -> BoxFut<'a, Result<PendingAttempt, AuditError>> {
        panic!("a skill read is not a mutation")
    }
    fn complete<'a>(
        &'a self,
        _: &'a PendingAttempt,
        _: TerminalOutcome,
    ) -> BoxFut<'a, Result<(), AuditError>> {
        panic!("a skill read is not a mutation")
    }
    fn record<'a>(&'a self, _: AuditEvent) -> BoxFut<'a, Result<(), AuditError>> {
        Box::pin(async { Ok(()) })
    }
    fn record_with<'a>(
        &'a self,
        e: AuditEvent,
        aux: AuditAux<'a>,
    ) -> BoxFut<'a, Result<(), AuditError>> {
        let kind = match &e {
            AuditEvent::Read { .. } => "read",
            AuditEvent::Denied { .. } => "denied",
            _ => "other",
        };
        let subjects: Vec<String> = aux
            .ops
            .iter()
            .flat_map(|ops| ops.0.iter())
            .map(|o| format!("{:?}", o.subject))
            .collect();
        let instance = aux
            .ctx
            .instance()
            .map(|i| format!(" @{}", i.instance_id))
            .unwrap_or_default();
        self.0
            .lock()
            .unwrap()
            .push(format!("{kind} {}{instance}", subjects.join(",")));
        Box::pin(async { Ok(()) })
    }
    fn failure_policy(&self) -> SinkFailurePolicy {
        SinkFailurePolicy::BestEffort
    }
    fn audits_reads(&self) -> bool {
        true
    }
}

/// A registry whose selected default is `prod`.
struct ProdDefault;

impl RegistryStore for ProdDefault {
    fn snapshot_for(&self, _: &Principal) -> Arc<RegistryView> {
        Arc::new(RegistryView {
            registry_version: 1,
            instances: vec![InstanceEntry {
                instance_id: "prod-id".into(),
                name: "prod".into(),
                canonical_url: "https://prod.invalid".into(),
                auth: Value::Null,
                config_version: 1,
            }],
            selected_default: Some("prod".into()),
            default_source: DefaultSource::Registry,
            env_fallback: false,
        })
    }
    fn apply<'a>(&'a self, _: u64, _: RegistryChange) -> BoxFut<'a, Result<u64, RegistryError>> {
        panic!("nothing changes the registry")
    }
}

/// A caller granted `dev` only: any operation on another instance is denied.
struct DevOnly;

impl PolicyEngine for DevOnly {
    fn decide<'a>(
        &'a self,
        _: &'a RequestContext,
        ops: &'a OperationSet,
    ) -> BoxFut<'a, Result<PolicyDecision, PolicyError>> {
        let decision = if ops
            .0
            .iter()
            .all(|o| o.instance_id.as_deref().is_none_or(|i| i == "dev-id"))
        {
            Decision::Allow
        } else {
            Decision::Deny {
                reason: "OTHER_INSTANCE".into(),
            }
        };
        Box::pin(async move {
            Ok(PolicyDecision {
                decision,
                policy_version: 1,
            })
        })
    }
    fn visible<'a>(&'a self, _: &'a RequestContext, _: &'a Subject) -> BoxFut<'a, bool> {
        Box::pin(async { true })
    }
    fn enforces(&self) -> bool {
        true
    }
}

struct NoProgress;

impl ProgressSink for NoProgress {
    fn emit(&self, _: f64, _: Option<f64>, _: Option<String>) -> BoxFut<'_, ()> {
        Box::pin(async {})
    }
}

struct Refuse;

impl AdmissionLimiter for Refuse {
    fn admit(&self, _: Admission<'_>) -> Result<AdmissionPermit, LimitExceeded> {
        Err(LimitExceeded::new(
            "inflight",
            "RATE_LIMITED_INFLIGHT",
            None,
        ))
    }
}

// ---------------------------------------------------------------- stdio client

fn meta() -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": MODERN,
        "io.modelcontextprotocol/clientInfo": {"name": "t", "version": "1"},
        "io.modelcontextprotocol/clientCapabilities": {}
    })
}

struct StdioClient {
    tx: WriteHalf<DuplexStream>,
    lines: tokio::io::Lines<BufReader<ReadHalf<DuplexStream>>>,
    id: u64,
}

impl StdioClient {
    fn serve(handler: McpHandler) -> Self {
        let (client_io, server_io) = tokio::io::duplex(1 << 22);
        let (server_read, server_write) = tokio::io::split(server_io);
        tokio::spawn(hpm_protocol::stdio::serve_io(
            handler,
            server_read,
            server_write,
        ));
        let (client_read, tx) = tokio::io::split(client_io);
        Self {
            tx,
            lines: BufReader::new(client_read).lines(),
            id: 0,
        }
    }

    async fn write(&mut self, message: &Value) {
        self.tx
            .write_all(format!("{message}\n").as_bytes())
            .await
            .expect("write");
    }

    /// The whole response to one request with these `params`.
    async fn send(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        let id = self.id;
        self.write(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .await;
        loop {
            let line = tokio::time::timeout(WITHIN, self.lines.next_line())
                .await
                .expect("line in time")
                .expect("read")
                .expect("line");
            let v: Value = serde_json::from_str(&line).expect("json");
            if v["id"] == id {
                return v;
            }
        }
    }

    /// A `2026-07-28` request.
    async fn modern(&mut self, method: &str, mut params: Value) -> Value {
        params["_meta"] = meta();
        self.send(method, params).await
    }

    /// Runs the legacy handshake and returns the `initialize` response.
    async fn initialize(&mut self) -> Value {
        let reply = self
            .send(
                "initialize",
                json!({"protocolVersion": SESSION, "capabilities": {},
                       "clientInfo": {"name": "t", "version": "1"}}),
            )
            .await;
        self.write(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
            .await;
        reply
    }
}

fn digest(bytes: &[u8]) -> String {
    let hash: String = Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("sha256:{hash}")
}

fn entries(reply: &Value) -> &Vec<Value> {
    reply["result"]["skills"]
        .as_array()
        .unwrap_or_else(|| panic!("no skills: {reply}"))
}

/// Reads one listed resource and checks it against its digest and size.
fn check_contents(reply: &Value, resource: &Value) {
    let result = &reply["result"];
    assert_eq!(result["resultType"], "complete", "{reply}");
    assert_eq!(result["ttlMs"], 300_000);
    assert_eq!(result["cacheScope"], "public");
    let contents = &result["contents"][0];
    assert_eq!(contents["uri"], resource["uri"]);
    let text = contents["text"].as_str().expect("text");
    assert_eq!(resource["size"], text.len(), "{}", resource["uri"]);
    assert_eq!(
        resource["digest"],
        digest(text.as_bytes()),
        "{}",
        resource["uri"]
    );
}

// ---------------------------------------------------------------- stdio

#[tokio::test]
async fn stdio_lists_gets_and_reads_every_skill_with_matching_digests() {
    let mut client = StdioClient::serve(stdio_handler(dispatcher(services())));
    let discover = client.modern("server/discover", json!({})).await;
    assert_eq!(
        discover["result"]["capabilities"]["extensions"],
        json!({ EXTENSION: {} })
    );

    let list = client.modern("skills/list", json!({})).await;
    assert_eq!(list["result"]["resultType"], "complete", "{list}");
    assert_eq!(list["result"]["ttlMs"], 300_000);
    assert_eq!(list["result"]["cacheScope"], "public");
    assert!(list["result"].get("nextCursor").is_none());
    // Every bundled skill's tools exist in the full registry.
    assert_eq!(entries(&list).len(), skills::bundled().len());

    for (entry, bundled) in entries(&list).clone().iter().zip(skills::bundled()) {
        assert_eq!(entry["uri"], bundled.uri().expect("SKILL.md"));
        assert_eq!(
            entry["frontmatter"],
            Value::Object(bundled.frontmatter.clone())
        );
        let got = client
            .modern("skills/get", json!({"uri": entry["uri"]}))
            .await;
        assert_eq!(&got["result"]["skill"], entry, "{got}");
        assert_eq!(got["result"]["resultType"], "complete");
        for resource in entry["resources"].as_array().expect("files") {
            let read = client
                .modern("resources/read", json!({"uri": resource["uri"]}))
                .await;
            check_contents(&read, resource);
        }
    }

    // Skills are not ordinary listed resources.
    let resources = client.modern("resources/list", json!({})).await;
    assert_eq!(
        resources["result"]["resources"]
            .as_array()
            .expect("resources")
            .len(),
        2
    );
}

#[tokio::test]
async fn versions_before_2026_07_28_see_no_extension_and_no_skills() {
    let mut client = StdioClient::serve(stdio_handler(dispatcher(services())));
    let init = client.initialize().await;
    assert!(
        init["result"]["capabilities"].get("extensions").is_none(),
        "{init}"
    );
    // What a server without the extension answers, whatever the URI.
    for (method, params) in [
        ("skills/list", json!({})),
        ("skills/get", json!({"uri": TRIAGE})),
        ("skills/get", json!({"uri": "skill://no-such/SKILL.md"})),
        ("skills/get", json!({"uri": "not-a-skill-uri"})),
    ] {
        let reply = client.send(method, params.clone()).await;
        assert_eq!(
            reply["error"],
            json!({"code": -32601, "message": method}),
            "{method} {params}"
        );
    }
    let read = client.send("resources/read", json!({"uri": TRIAGE})).await;
    assert_eq!(
        read["error"],
        json!({"code": -32602, "message": format!("Unknown resource: {TRIAGE}"),
               "data": {"uri": TRIAGE}})
    );
    let resources = client.send("resources/list", json!({})).await;
    assert_eq!(
        resources["result"]["resources"]
            .as_array()
            .expect("resources")
            .len(),
        2
    );
}

#[tokio::test]
async fn only_the_exact_listed_uri_reads_a_file() {
    let mut client = StdioClient::serve(stdio_handler(dispatcher(services())));
    for uri in [
        "skill://incident-triage/nope.md",
        "skill://incident-triage",
        "skill://incident-triage/",
        "skill://incident-triage/SKILL.md/",
        "skill://incident-triage/skill.md",
        "skill://Incident-Triage/SKILL.md",
        "SKILL://incident-triage/SKILL.md",
        "skill://incident-triage/%53KILL.md",
        "skill://incident-triage/./SKILL.md",
        "skill://incident-triage/../acl-management/SKILL.md",
        "skill://incident-triage/%2e%2e/acl-management/SKILL.md",
        "skill://acl-management/../incident-triage/SKILL.md",
        "skill://incident-triage/SKILL.md?x=1",
        "skill://incident-triage/SKILL.md#x",
        "skill:///incident-triage/SKILL.md",
    ] {
        let read = client.modern("resources/read", json!({"uri": uri})).await;
        assert_eq!(read["error"]["code"], -32602, "{uri}: {read}");
        assert_eq!(read["error"]["data"], json!({"uri": uri}));
        let get = client.modern("skills/get", json!({"uri": uri})).await;
        assert_eq!(get["error"]["code"], -32602, "{uri}: {get}");
    }
}

#[tokio::test]
async fn a_hidden_skill_is_unlisted_and_answers_like_an_unknown_one() {
    let spy = Arc::new(Spy::default());
    let mut s = services();
    s.policy = Arc::new(HideTriage);
    s.audit = spy.clone();
    let mut client = StdioClient::serve(stdio_handler(dispatcher(s)));

    let list = client.modern("skills/list", json!({})).await;
    assert_eq!(entries(&list).len(), skills::bundled().len() - 1);
    assert!(entries(&list).iter().all(|e| e["uri"] != TRIAGE));
    // Listings of a policy-enforcing single-user server stay cacheable as before.
    assert_eq!(list["result"]["cacheScope"], "public");

    let unknown_uri = "skill://no-such-skill/SKILL.md";
    let denied = client.modern("skills/get", json!({"uri": TRIAGE})).await;
    let unknown = client
        .modern("skills/get", json!({"uri": unknown_uri}))
        .await;
    assert_eq!(
        denied["error"].to_string().replace(TRIAGE, unknown_uri),
        unknown["error"].to_string()
    );
    assert_eq!(denied["error"]["code"], -32602);

    // `resources/read` goes through ordinary admission and audit.
    let read = client
        .modern("resources/read", json!({"uri": TRIAGE}))
        .await;
    assert_eq!(read["error"]["code"], -32603, "{read}");
    assert!(read.to_string().contains("NOT_YOURS"), "{read}");
    let other = "skill://acl-management/SKILL.md";
    let ok = client.modern("resources/read", json!({"uri": other})).await;
    assert!(ok["result"]["contents"][0]["text"].is_string(), "{ok}");
    assert_eq!(
        *spy.0.lock().unwrap(),
        [
            format!("denied Resource(\"{TRIAGE}\")"),
            format!("read Resource(\"{other}\")"),
        ]
    );
}

#[tokio::test]
async fn a_refused_admission_limit_refuses_the_read() {
    let d = dispatcher(services()).with_admission_limiter(Arc::new(Refuse));
    let mut client = StdioClient::serve(stdio_handler(d));
    let read = client
        .modern("resources/read", json!({"uri": TRIAGE}))
        .await;
    assert!(
        read["error"]["message"]
            .as_str()
            .is_some_and(|m| m.starts_with("RATE_LIMITED")),
        "{read}"
    );
}

#[tokio::test]
async fn a_skill_read_is_neither_authorized_against_nor_audited_as_the_default_instance() {
    let spy = Arc::new(Spy::default());
    let mut s = services();
    s.policy = Arc::new(DevOnly);
    s.audit = spy.clone();
    let handler = McpHandler::builder(TrustedRoot::single_user_stdio(), Arc::new(dispatcher(s)))
        .registry(Arc::new(ProdDefault))
        .build();
    let mut client = StdioClient::serve(handler);

    // An ordinary resource is read on the default instance, which is refused.
    let denied = client
        .modern("resources/read", json!({"uri": "servicenow://instance"}))
        .await;
    assert!(denied.to_string().contains("OTHER_INSTANCE"), "{denied}");
    let read = client
        .modern("resources/read", json!({"uri": TRIAGE}))
        .await;
    assert!(read["result"]["contents"][0]["text"].is_string(), "{read}");
    assert_eq!(
        *spy.0.lock().unwrap(),
        [
            "denied Resource(\"servicenow://instance\") @prod-id".to_owned(),
            format!("read Resource(\"{TRIAGE}\")"),
        ]
    );
}

#[tokio::test]
async fn an_embedder_context_that_names_an_instance_does_not_bind_a_skill_read_to_it() {
    let mut s = services();
    s.policy = Arc::new(DevOnly);
    let d = dispatcher(s);
    let ctx = TrustedRoot::single_user_stdio()
        .admit(
            AdmissionInput {
                mcp_request_id: "1".into(),
                protocol_version: ProtocolVersion::new(MODERN),
                client_capabilities: Value::Null,
                client_name: "t".into(),
                instance: Some(ResolvedInstance {
                    instance_id: "prod-id".into(),
                    canonical_url: "https://prod.invalid".into(),
                    config_version: 1,
                }),
                instance_miss: None,
                cancel: CancellationToken::new(),
                deadline: Instant::now() + WITHIN,
                progress: Arc::new(NoProgress),
            },
            None,
        )
        .expect("admitted");
    let file = d.skill_file(TRIAGE).expect("bundled");
    assert!(d.read_skill_file(&ctx, file).await.is_ok());
}

#[tokio::test]
async fn an_admission_failure_fails_closed() {
    // An HTTP root served without a verified identity resolves no principal.
    let handler = McpHandler::builder(
        TrustedRoot::streamable_http(DeploymentMode::SingleUser),
        Arc::new(dispatcher(services())),
    )
    .build();
    let mut client = StdioClient::serve(handler);
    for (method, params) in [
        ("skills/list", json!({})),
        ("skills/get", json!({"uri": TRIAGE})),
        ("resources/read", json!({"uri": TRIAGE})),
    ] {
        let reply = client.modern(method, params).await;
        assert!(reply.get("result").is_none(), "{method}: {reply}");
        assert_eq!(reply["error"]["code"], -32603, "{method}: {reply}");
    }
}

#[tokio::test]
async fn active_data_protection_never_sees_a_skill() {
    let mut s = services();
    s.protector = Arc::new(Untouchable);
    let mut client = StdioClient::serve(stdio_handler(dispatcher(s)));
    let list = client.modern("skills/list", json!({})).await;
    let entry = entries(&list)
        .iter()
        .find(|e| e["uri"] == TRIAGE)
        .expect("listed")
        .clone();
    client.modern("skills/get", json!({"uri": TRIAGE})).await;
    let read = client
        .modern("resources/read", json!({"uri": TRIAGE}))
        .await;
    check_contents(&read, &entry["resources"][0]);
}

#[tokio::test]
async fn fewer_registered_tools_serve_only_the_skills_that_need_no_others() {
    let mut registry = registry();
    registry.retain_docs_only();
    let registered: Vec<&str> = registry.tools().iter().map(|t| t.name).collect();
    let expected: Vec<&str> = skills::bundled()
        .iter()
        .filter(|s| s.tools.iter().all(|t| registered.contains(&t.as_str())))
        .map(|s| s.name.as_str())
        .collect();
    let d = Dispatcher::new(registry, services(), *KEY);
    let mut client = StdioClient::serve(stdio_handler(d));
    let list = client.modern("skills/list", json!({})).await;
    let listed: Vec<&str> = entries(&list)
        .iter()
        .map(|e| e["frontmatter"]["name"].as_str().expect("name"))
        .collect();
    assert_eq!(listed, expected);
    assert!(listed.contains(&"servicenow-docs-mcp") && !listed.contains(&"incident-triage"));
    let get = client.modern("skills/get", json!({"uri": TRIAGE})).await;
    assert_eq!(get["error"]["code"], -32602, "{get}");
    let read = client
        .modern("resources/read", json!({"uri": TRIAGE}))
        .await;
    assert_eq!(read["error"]["code"], -32602, "{read}");
}

#[tokio::test]
async fn happy_mcp_skills_false_removes_the_extension_and_the_methods() {
    let (config, deps) = config(&[("HAPPY_MCP_SKILLS", "False")]);
    let d = SingleUser::new(config, deps)
        .dispatcher(*KEY)
        .expect("dispatcher");
    let handler = McpHandler::builder(TrustedRoot::single_user_stdio(), d).build();
    let mut client = StdioClient::serve(handler);
    let discover = client.modern("server/discover", json!({})).await;
    assert!(
        discover["result"]["capabilities"]
            .get("extensions")
            .is_none(),
        "{discover}"
    );
    for method in ["skills/list", "skills/get"] {
        let reply = client.modern(method, json!({"uri": TRIAGE})).await;
        assert_eq!(reply["error"]["code"], -32601, "{method}: {reply}");
    }
    let read = client
        .modern("resources/read", json!({"uri": TRIAGE}))
        .await;
    assert_eq!(read["error"]["code"], -32602, "{read}");
}

/// Replays sessions captured from the 7.3.1 binary and compares every response
/// line byte for byte; only the server's own version may differ.
#[test]
fn legacy_sessions_answer_byte_for_byte_like_7_3_1() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/wire-7.3.1/legacy-stdio.json"
    );
    let fixture: Value =
        serde_json::from_str(&std::fs::read_to_string(path).expect("fixture")).expect("json");
    for session in fixture["sessions"].as_array().expect("sessions") {
        let home = tempfile::tempdir().expect("home");
        let mut command = Command::new(env!("CARGO_BIN_EXE_happy-platform-mcp"));
        command.env_clear();
        for keep in ["PATH", "SystemRoot", "SYSTEMROOT", "TEMP", "TMP"] {
            if let Some(v) = std::env::var_os(keep) {
                command.env(keep, v);
            }
        }
        let mut child = command
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .env("HAPPY_CONFIG_PATH", home.path().join("instances.json"))
            .env("HAPPY_MCP_DOCS_ONLY", "true")
            .current_dir(home.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn");
        let mut stdin = child.stdin.take().expect("stdin");
        let mut lines = BufRead::lines(std::io::BufReader::new(
            child.stdout.take().expect("stdout"),
        ));
        let mut expected = session["responses"].as_array().expect("responses").iter();
        // One request at a time: responses are compared in request order.
        for request in session["requests"].as_array().expect("requests") {
            writeln!(stdin, "{request}").expect("write");
            if request.get("id").is_none() {
                continue;
            }
            let want = expected
                .next()
                .and_then(Value::as_str)
                .expect("line")
                .replace(
                    r#""version":"7.3.1""#,
                    concat!(r#""version":""#, env!("CARGO_PKG_VERSION"), r#"""#),
                );
            let got = lines.next().expect("a response").expect("read");
            assert_eq!(got, want, "{} {request}", session["protocolVersion"]);
        }
        drop(stdin);
        assert!(child.wait().expect("exit").success());
    }
}

// ---------------------------------------------------------------- HTTP

struct Bearer;

impl HttpAuthenticator for Bearer {
    fn authenticate<'a>(
        &'a self,
        req: AuthRequest<'a>,
    ) -> BoxFut<'a, Result<VerifiedHttpIdentity, AuthChallenge>> {
        let ok = req.headers.contains_key(header::AUTHORIZATION);
        Box::pin(async move {
            if !ok {
                return Err(AuthChallenge::unauthorized(None));
            }
            Ok(VerifiedHttpIdentity::new(
                Principal::LocalBearer {
                    token_fingerprint: [7; 32],
                },
                ClientIdentity {
                    client_id: "c".into(),
                    verified: true,
                },
                Vec::new().into(),
            ))
        })
    }
}

fn app() -> Router {
    let d = Arc::new(dispatcher(services()));
    let streamable = McpHandler::builder(
        TrustedRoot::streamable_http(DeploymentMode::SingleUser),
        d.clone(),
    )
    .build();
    let sse = McpHandler::builder(TrustedRoot::legacy_sse(DeploymentMode::SingleUser), d).build();
    let config = HttpConfig::new(
        HttpSecurity::new(
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            &[],
            &[],
        )
        .expect("security"),
        Arc::new(|| json!({})),
        Arc::new(|| Box::pin(async { Ok(json!([])) })),
    );
    HttpApp::with_authenticator(streamable, sse, config, Arc::new(Bearer)).router()
}

/// One `2026-07-28` POST to `/mcp`: the status and the JSON-RPC response.
async fn http(
    app: &Router,
    method: &str,
    mut params: Value,
    headers: &[(&str, &str)],
    authorized: bool,
) -> (StatusCode, Value) {
    params["_meta"] = meta();
    let body = json!({"jsonrpc":"2.0","id":1,"method":method,"params":params});
    let mut req = Request::builder()
        .method("POST")
        .uri("/mcp")
        .header(header::HOST, LOCAL)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ACCEPT, "application/json, text/event-stream")
        .header("MCP-Protocol-Version", MODERN);
    if authorized {
        req = req.header(header::AUTHORIZATION, "Bearer t");
    }
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let mut req = req.body(Body::from(body.to_string())).expect("request");
    req.extensions_mut().insert(ConnectInfo(PeerAddrs {
        local: LOCAL.parse().expect("addr"),
        remote: "127.0.0.1:50000".parse().expect("addr"),
    }));
    let response = app.clone().call(req).await.expect("infallible");
    let status = response.status();
    let bytes = tokio::time::timeout(WITHIN, to_bytes(response.into_body(), 1 << 22))
        .await
        .expect("body in time")
        .expect("body");
    let text = String::from_utf8_lossy(&bytes);
    let json = text
        .lines()
        .find_map(|l| l.strip_prefix("data:").filter(|d| d.contains("jsonrpc")))
        .unwrap_or(&text);
    (
        status,
        serde_json::from_str(json.trim()).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn a_legacy_http_session_is_offered_no_extension() {
    let body = json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{
        "protocolVersion": SESSION, "capabilities": {},
        "clientInfo": {"name": "t", "version": "1"}}});
    let mut req = Request::builder()
        .method("POST")
        .uri("/mcp")
        .header(header::HOST, LOCAL)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ACCEPT, "application/json, text/event-stream")
        .header(header::AUTHORIZATION, "Bearer t")
        .body(Body::from(body.to_string()))
        .expect("request");
    req.extensions_mut().insert(ConnectInfo(PeerAddrs {
        local: LOCAL.parse().expect("addr"),
        remote: "127.0.0.1:50000".parse().expect("addr"),
    }));
    let response = app().call(req).await.expect("infallible");
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = tokio::time::timeout(WITHIN, to_bytes(response.into_body(), 1 << 20))
        .await
        .expect("body in time")
        .expect("body");
    let text = String::from_utf8_lossy(&bytes);
    assert!(text.contains("serverInfo"), "{text}");
    assert!(!text.contains("extensions"), "{text}");
}

#[tokio::test]
async fn http_lists_gets_and_reads_with_the_standard_headers_and_auth() {
    let app = app();
    let (status, list) = http(
        &app,
        "skills/list",
        json!({}),
        &[("Mcp-Method", "skills/list")],
        true,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(entries(&list).len(), skills::bundled().len());

    let (status, get) = http(
        &app,
        "skills/get",
        json!({"uri": TRIAGE}),
        &[("Mcp-Method", "skills/get")],
        true,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{get}");
    let entry = get["result"]["skill"].clone();
    assert!(entries(&list).contains(&entry));

    let (status, read) = http(
        &app,
        "resources/read",
        json!({"uri": TRIAGE}),
        &[("Mcp-Method", "resources/read"), ("Mcp-Name", TRIAGE)],
        true,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{read}");
    check_contents(&read, &entry["resources"][0]);

    // The method header must name the body's method, as for `resources/list`.
    for headers in [&[][..], &[("Mcp-Method", "resources/list")][..]] {
        let (status, reply) = http(&app, "skills/list", json!({}), headers, true).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{reply}");
    }
    let (status, _) = http(
        &app,
        "skills/list",
        json!({}),
        &[("Mcp-Method", "skills/list")],
        false,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

//! rmcp `ServerHandler` shared by every transport: admission, then the dispatcher.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use axum::http::request::Parts;
use hpm_tools::dispatcher::Dispatcher;
use hpm_tools::skills::{BundledSkill, SkillContent, SkillFile};
use hpm_types::BoxFut;
use hpm_types::context::{
    AdmissionInput, DeploymentMode, Principal, ProgressSink, ProtocolVersion, TransportKind,
    TrustedRoot, VerifiedHttpIdentity,
};
use hpm_types::continuation::{
    ConnectPrompt, ContinuationBinding, ContinuationHandle, ContinuationStore, select_prompt,
};
use hpm_types::dispatch::DispatchOutcome;
use hpm_types::operation::Subject;
use hpm_types::policy::ListChangeSource;
use hpm_types::registry::RegistryStore;
use hpm_types::tool::{ToolDescriptor, ToolError};
use rmcp::model::{
    CacheScope, CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock,
    DiscoverResult, GetSkillRequestMethod, GetSkillRequestParams, GetSkillResult, Implementation,
    InitializeRequestParams, InitializeResult, JsonObject, ListPromptsRequestMethod,
    ListPromptsResult, ListResourcesResult, ListSkillsRequestMethod, ListSkillsResult,
    ListToolsResult, PaginatedRequestParams, ProgressNotificationParam, ProgressToken,
    ReadResourceRequestParams, ReadResourceResponse, ReadResourceResult, Resource,
    ResourceContents, ServerCapabilities, ServerConfig, Skill, SkillFrontmatter, SkillResource,
    SkillResources, SubscriptionFilter, Tool, ToolAnnotations,
};
use rmcp::service::{NotificationContext, Peer, RequestContext, SubscriptionContext};
use rmcp::{ErrorData, RoleServer, ServerHandler};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::continuation::{
    self, CONTINUATION_TTL, MemoryContinuationStore, args_digest, redeem_error,
};
use crate::transport::body_budget::{BodyPermit, RequestCharge};
use crate::transport::sse::request_id_key;

pub const SERVER_NAME: &str = "happy-platform-mcp";
/// Per-call deadline until the configuration lane supplies one.
const CALL_DEADLINE: Duration = Duration::from_secs(600);
/// C4 freshness hint for cacheable complete results on `2026-07-28`.
pub const LIST_TTL_MS: u64 = 300_000;

struct Inner {
    root: TrustedRoot,
    dispatcher: Arc<Dispatcher>,
    continuations: Arc<dyn ContinuationStore>,
    registry: Option<Arc<dyn RegistryStore>>,
    list_changes: Option<Arc<dyn ListChangeSource>>,
    /// The wire entries of `dispatcher.skills()`, in its order.
    skills: Vec<Skill>,
}

/// Set by `initialize`, which only protocol versions before `2026-07-28` have:
/// such a session never sees the skills extension. A clone is a new session.
#[derive(Default)]
struct LegacySession(AtomicBool);

impl Clone for LegacySession {
    fn clone(&self) -> Self {
        Self::default()
    }
}

/// Cheap to clone: Streamable HTTP builds one per session from a factory.
#[derive(Clone)]
pub struct McpHandler {
    inner: Arc<Inner>,
    legacy: LegacySession,
    /// Identity verified when a legacy SSE session was opened. The SSE adapter has
    /// no per-message `Parts`; every message on the session inherits it.
    session_identity: Option<VerifiedHttpIdentity>,
    /// Teardown token of that SSE session (see `until_cancelled`).
    session_closed: Option<CancellationToken>,
    /// Where a legacy SSE session keeps the byte charges of its outstanding
    /// requests, for a tool call to take (see [`McpHandler::take_charge`]).
    charges: Option<ChargeLookup>,
}

/// Takes the byte charge of the request with this JSON-RPC id key from a legacy
/// SSE session.
pub(crate) type ChargeLookup = Arc<dyn Fn(&str) -> Option<BodyPermit> + Send + Sync>;

/// Builds an [`McpHandler`]. Optional services are set here, before the handler
/// exists, so a setting can never be dropped on an already shared handler.
pub struct McpHandlerBuilder {
    root: TrustedRoot,
    dispatcher: Arc<Dispatcher>,
    continuations: Option<Arc<dyn ContinuationStore>>,
    registry: Option<Arc<dyn RegistryStore>>,
    list_changes: Option<Arc<dyn ListChangeSource>>,
}

impl McpHandlerBuilder {
    /// Replaces the single-process continuation store (enterprise: replicated).
    pub fn continuations(mut self, store: Arc<dyn ContinuationStore>) -> Self {
        self.continuations = Some(store);
        self
    }

    /// Resolves the call's instance from the registry view of the admitted
    /// principal (`args.instance`, else the selected default).
    pub fn registry(mut self, registry: Arc<dyn RegistryStore>) -> Self {
        self.registry = Some(registry);
        self
    }

    /// Advertises `tools.listChanged` and `resources.listChanged` and pushes
    /// `notifications/tools/list_changed` and `notifications/resources/list_changed`
    /// whenever `source`'s epoch rises: to every `2026-07-28` `subscriptions/listen`
    /// stream that asked for them, and to every legacy session (stdio, legacy SSE,
    /// `2025-*` Streamable HTTP) once it is initialized. Without this call no
    /// list-changed capability is advertised and `subscriptions/listen` answers
    /// `-32601`.
    pub fn list_changes(mut self, source: Arc<dyn ListChangeSource>) -> Self {
        self.list_changes = Some(source);
        self
    }

    pub fn build(self) -> McpHandler {
        let skills = self
            .dispatcher
            .skills()
            .iter()
            .map(|s| skill_entry(s))
            .collect();
        McpHandler {
            legacy: LegacySession::default(),
            inner: Arc::new(Inner {
                skills,
                root: self.root,
                dispatcher: self.dispatcher,
                continuations: self
                    .continuations
                    .unwrap_or_else(|| Arc::new(MemoryContinuationStore::default())),
                registry: self.registry,
                list_changes: self.list_changes,
            }),
            session_identity: None,
            session_closed: None,
            charges: None,
        }
    }
}

impl McpHandler {
    pub fn builder(root: TrustedRoot, dispatcher: Arc<Dispatcher>) -> McpHandlerBuilder {
        McpHandlerBuilder {
            root,
            dispatcher,
            continuations: None,
            registry: None,
            list_changes: None,
        }
    }

    /// A handler with the in-memory continuation store and no registry.
    pub fn new(root: TrustedRoot, dispatcher: Arc<Dispatcher>) -> Self {
        Self::builder(root, dispatcher).build()
    }

    /// `closed` is the SSE session's teardown token: a call whose cancellation
    /// comes from teardown (disconnect, idle, lifetime) keeps running (C7).
    pub(crate) fn for_session(
        &self,
        identity: VerifiedHttpIdentity,
        closed: CancellationToken,
        charges: ChargeLookup,
    ) -> Self {
        Self {
            inner: self.inner.clone(),
            legacy: LegacySession::default(),
            session_identity: Some(identity),
            session_closed: Some(closed),
            charges: Some(charges),
        }
    }

    /// The byte charge the transport made for this request (see
    /// `transport::body_budget`), if there is one. A call holds it until it ends,
    /// whatever ends it, so the request's memory stays charged for exactly as
    /// long as the call can use it, including after its session closed.
    fn take_charge(&self, context: &RequestContext<RoleServer>) -> Option<BodyPermit> {
        if let Some(lookup) = &self.charges {
            let key = serde_json::to_value(&context.id).ok()?;
            return lookup(&request_id_key(&key));
        }
        context
            .extensions
            .get::<Parts>()?
            .extensions
            .get::<RequestCharge>()?
            .take()
    }

    fn cache_scope(&self) -> CacheScope {
        match self.inner.root.mode() {
            DeploymentMode::SingleUser => CacheScope::Public,
            // Policy-filtered listings depend on the caller.
            _ => CacheScope::Private,
        }
    }

    /// Step 0: trusted admission of one request. `instance` is the raw per-call
    /// `instance` argument (tools) or `None` (the selected default); it is
    /// interpreted once here, with 6.2.0 `resolveClient` semantics.
    fn admit(
        &self,
        context: &RequestContext<RoleServer>,
        instance: Option<&Value>,
        cancel: CancellationToken,
    ) -> Result<hpm_types::context::RequestContext, ErrorData> {
        self.admit_in(context, self.inner.registry.as_deref(), instance, cancel)
    }

    /// Step 0 of a skill request. Bundled text belongs to no instance, so none is
    /// resolved: the caller's default is neither authorized against nor audited.
    fn admit_bundled(
        &self,
        context: &RequestContext<RoleServer>,
        cancel: CancellationToken,
    ) -> Result<hpm_types::context::RequestContext, ErrorData> {
        self.admit_in(context, None, None, cancel)
    }

    fn admit_in(
        &self,
        context: &RequestContext<RoleServer>,
        registry: Option<&dyn RegistryStore>,
        instance: Option<&Value>,
        cancel: CancellationToken,
    ) -> Result<hpm_types::context::RequestContext, ErrorData> {
        let inner = &self.inner;
        // Modern requests carry version and capabilities per request (`_meta`);
        // legacy ones negotiated them at initialize.
        let peer_info = context.peer.peer_info();
        let protocol_version = context
            .meta
            .protocol_version()
            .or_else(|| peer_info.as_ref().map(|i| i.protocol_version.clone()))
            .map(|v| ProtocolVersion::new(v.as_str()))
            .unwrap_or_else(|| ProtocolVersion::new(""));
        let client_capabilities = context
            .meta
            .client_capabilities()
            .and_then(|c| serde_json::to_value(c).ok())
            .or_else(|| {
                peer_info
                    .as_ref()
                    .and_then(|i| serde_json::to_value(&i.capabilities).ok())
            })
            .unwrap_or(Value::Null);
        let client_name = context
            .meta
            .client_info()
            .map(|i| i.name)
            .or_else(|| peer_info.as_ref().map(|i| i.client_info.name.clone()))
            .unwrap_or_default();
        let identity = http_identity(context).or_else(|| self.session_identity.clone());
        let mut input = AdmissionInput {
            mcp_request_id: context.id.to_string(),
            protocol_version,
            client_capabilities,
            client_name,
            instance: None,
            instance_miss: None,
            cancel,
            deadline: Instant::now() + CALL_DEADLINE,
            progress: Arc::new(PeerProgress {
                peer: context.peer.clone(),
                token: context.meta.get_progress_token(),
            }),
        };
        // Principal is fixed by the transport: only stdio is the local operator;
        // HTTP is the verified identity, and a missing one resolves nothing (it
        // fails in `admit`, W2-E L6).
        let principal = match (&identity, inner.root.transport()) {
            (Some(i), _) => Some(i.principal.clone()),
            (None, TransportKind::Stdio) => Some(Principal::LocalOperator),
            (None, _) => None,
        };
        if let (Some(registry), Some(principal)) = (registry, principal) {
            match registry
                .snapshot_for(&principal)
                .resolve_requested(instance)
            {
                Ok(resolved) => input.instance = resolved,
                Err(miss) => input.instance_miss = Some(miss),
            }
        }
        inner
            .root
            .admit(input, identity)
            .map_err(|e| ErrorData::internal_error(e.to_string(), None))
    }
}

/// Request-bound progress: routed by the request's progress token; unroutable
/// progress is dropped, never broadcast (RFC §2.1 wiring step 3, C8).
struct PeerProgress {
    peer: Peer<RoleServer>,
    token: Option<ProgressToken>,
}

impl ProgressSink for PeerProgress {
    fn emit(&self, progress: f64, total: Option<f64>, message: Option<String>) -> BoxFut<'_, ()> {
        Box::pin(async move {
            let Some(token) = self.token.clone() else {
                return;
            };
            let mut param = ProgressNotificationParam::new(token, progress);
            param.total = total;
            param.message = message;
            // A closed peer cannot receive progress; the call itself reports the outcome.
            let _ = self.peer.notify_progress(param).await;
        })
    }
}

fn to_rmcp_tool(d: &ToolDescriptor) -> Tool {
    // Registration guarantees the schema parses as an object.
    let schema: JsonObject = serde_json::from_str(d.input_schema_json).unwrap_or_default();
    let mut tool = Tool::new(d.name, d.description, Arc::new(schema));
    if let Some(title) = d.title {
        tool = tool.with_title(title);
    }
    // D4 hints from the D-05 row: advisory only.
    if let Some(hints) = &d.annotations {
        let mut a = ToolAnnotations::new();
        a.read_only_hint = hints.read_only_hint;
        a.destructive_hint = hints.destructive_hint;
        a.idempotent_hint = hints.idempotent_hint;
        a.open_world_hint = hints.open_world_hint;
        tool = tool.with_annotations(a);
    }
    tool
}

/// 6.2.0 tool-call text for a failure: `Error: ${message}` for handler messages
/// and for credential preparation failures (`Credential not found`, OAuth
/// errors, `Instance changed during credential resolution`), which 6.2.0 throws
/// inside the request and renders through the same catch block.
pub(crate) fn error_text(e: &ToolError) -> String {
    match e {
        ToolError::Message(m) | ToolError::Upstream { message: m, .. } => format!("Error: {m}"),
        ToolError::Credential(c) => format!("Error: {c}"),
        ToolError::Text(t) => t.clone(),
        // PS-6: an admission refusal renders its scope plus the retry hint.
        ToolError::RateLimited {
            scope,
            retry_after_secs,
        } => hpm_types::limits::rate_limited_text(scope, *retry_after_secs),
        other => other.to_string(),
    }
}

/// 6.2.0 success results carry no `isError` (rmcp's `success` sets `false`).
fn success(content: Vec<ContentBlock>) -> CallToolResult {
    let mut result = CallToolResult::success(content);
    result.is_error = None;
    result
}

/// `Some(true)` → error result; `Some(false)` → success with `isError: false`;
/// `None` → success without `isError` (6.2.0 default).
fn rendered_result(r: hpm_types::dispatch::Rendered) -> CallToolResult {
    let content = vec![ContentBlock::text(r.text)];
    match r.is_error {
        Some(true) => CallToolResult::error(content),
        Some(false) => {
            let mut result = CallToolResult::success(content);
            result.is_error = Some(false);
            result
        }
        None => success(content),
    }
}

fn http_identity(context: &RequestContext<RoleServer>) -> Option<VerifiedHttpIdentity> {
    context
        .extensions
        .get::<Parts>()
        .and_then(|p| p.extensions.get::<VerifiedHttpIdentity>())
        .cloned()
}

/// C7: cancellation is cooperative so the dispatcher always finalizes its audit
/// record (review M2). Once rmcp cancels the request (`notifications/cancelled`
/// on stdio, legacy SSE and `2025-*` Streamable sessions, or the `2026-07-28`
/// request stream closing), the call's own token `cancel` (handed to `admit`, so
/// to every handler and outbound call) is cancelled and the work is still
/// awaited: an op cut short reports `Unknown`, and nothing is replayed. rmcp
/// drops the response of a cancelled request.
///
/// rmcp also cancels every request when a session's service stops. For a legacy
/// SSE session that is teardown (disconnect, idle, lifetime), which is not a
/// cancel: when `session_closed` fired, `cancel` stays live (review M1).
async fn until_cancelled<T>(
    session_closed: Option<&CancellationToken>,
    context: &RequestContext<RoleServer>,
    cancel: &CancellationToken,
    work: impl Future<Output = T>,
) -> T {
    let mut work = std::pin::pin!(work);
    tokio::select! {
        biased;
        () = context.ct.cancelled() => {}
        out = &mut work => return out,
    }
    if !session_closed.is_some_and(CancellationToken::is_cancelled) {
        cancel.cancel();
    }
    work.await
}

/// How often a legacy session's push task checks that its peer is still there.
const PEER_POLL: Duration = Duration::from_secs(2);

/// Notifies one legacy session of every epoch bump until the peer closes, the
/// session is torn down or a send fails.
async fn push_list_changes(
    source: Arc<dyn ListChangeSource>,
    peer: Peer<RoleServer>,
    closed: Option<CancellationToken>,
) {
    let mut seen = source.epoch();
    loop {
        let torn_down = async {
            match &closed {
                Some(c) => c.cancelled().await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            () = torn_down => return,
            () = source.changed(seen) => {}
            () = tokio::time::sleep(PEER_POLL) => {
                if peer.is_transport_closed() {
                    return;
                }
                continue;
            }
        }
        seen = source.epoch();
        if peer.notify_tool_list_changed().await.is_err()
            || peer.notify_resource_list_changed().await.is_err()
        {
            return;
        }
    }
}

/// Skills are a `2026-07-28` feature here: earlier versions keep the 7.3.1 wire.
fn skills_era(context: &RequestContext<RoleServer>) -> bool {
    context
        .protocol_version()
        .is_some_and(|v| v.as_str() >= rmcp::model::ProtocolVersion::V_2026_07_28.as_str())
}

/// The `skills/list` and `skills/get` entry of one bundled skill. Digests and
/// sizes are of the embedded bytes `resources/read` returns.
fn skill_entry(skill: &BundledSkill) -> Skill {
    let mut extra = skill.frontmatter.clone();
    extra.remove("name");
    let description = match extra.remove("description") {
        Some(Value::String(text)) => text,
        // Refused by scripts/sync-skills.mjs.
        _ => String::new(),
    };
    let mut frontmatter = SkillFrontmatter::new(skill.name.clone(), description);
    frontmatter.extra = extra;
    let files = skill
        .files
        .iter()
        .map(|f| SkillResource::new(f.uri.clone(), f.digest.clone(), f.bytes.len() as u64))
        .collect();
    Skill::new(
        format!("skill://{}/SKILL.md", skill.name),
        frontmatter,
        SkillResources::Files(files),
    )
}

impl McpHandler {
    /// `resources/read` of one bundled skill file.
    async fn read_skill(
        &self,
        file: &'static SkillFile,
        ctx: hpm_types::context::RequestContext,
        context: &RequestContext<RoleServer>,
        cancel: &CancellationToken,
    ) -> Result<ReadResourceResponse, ErrorData> {
        let _permit = until_cancelled(
            self.session_closed.as_ref(),
            context,
            cancel,
            self.inner.dispatcher.read_skill_file(&ctx, file),
        )
        .await
        .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
        let uri = file.uri.clone();
        let mime_type = Some(file.mime_type.to_owned());
        let contents = match &file.content {
            SkillContent::Text(text) => ResourceContents::TextResourceContents {
                uri,
                mime_type,
                text: (*text).to_owned(),
                meta: None,
            },
            SkillContent::Blob(blob) => ResourceContents::BlobResourceContents {
                uri,
                mime_type,
                blob: blob.clone(),
                meta: None,
            },
        };
        let mut result = ReadResourceResult::new(vec![contents]);
        result.ttl_ms = Some(LIST_TTL_MS);
        result.cache_scope = Some(self.cache_scope());
        Ok(result.into())
    }
}

impl ServerHandler for McpHandler {
    fn get_info(&self) -> ServerConfig {
        // C9: tools and resources; no logging/prompts/sampling/roots.
        let mut capabilities = if self.inner.list_changes.is_some() {
            ServerCapabilities::builder()
                .enable_tools()
                .enable_tool_list_changed()
                .enable_resources()
                .enable_resources_list_changed()
                .build()
        } else {
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .build()
        };
        if !self.inner.skills.is_empty() && !self.legacy.0.load(Ordering::Relaxed) {
            capabilities.extensions = ServerCapabilities::builder()
                .enable_skills()
                .build()
                .extensions;
        }
        InitializeResult::new(capabilities)
            .with_server_info(Implementation::new(SERVER_NAME, env!("CARGO_PKG_VERSION")))
    }

    async fn initialize(
        &self,
        request: InitializeRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<InitializeResult, ErrorData> {
        self.legacy.0.store(true, Ordering::Relaxed);
        // The rest is rmcp's default `initialize`.
        context.peer.set_peer_info(request.clone());
        self.negotiate_initialize(&request)
    }

    /// PS-2: only the two list-changed categories, and only when a
    /// [`ListChangeSource`] is attached; otherwise `subscriptions/listen` stays
    /// `-32601` as in 7.1.0.
    fn accepted_subscription_filter(
        &self,
        requested: &SubscriptionFilter,
    ) -> Option<SubscriptionFilter> {
        self.inner.list_changes.as_ref()?;
        let mut filter = SubscriptionFilter::new();
        filter.tools_list_changed = (requested.tools_list_changed == Some(true)).then_some(true);
        filter.resources_list_changed =
            (requested.resources_list_changed == Some(true)).then_some(true);
        Some(filter)
    }

    async fn listen(&self, context: SubscriptionContext) -> Result<(), ErrorData> {
        let Some(source) = self.inner.list_changes.clone() else {
            context.cancelled().await;
            return Ok(());
        };
        let accepted = context.accepted().clone();
        let sink = context.sink().clone();
        let mut seen = source.epoch();
        loop {
            tokio::select! {
                () = context.cancelled() => return Ok(()),
                () = source.changed(seen) => {}
            }
            // Read before notifying: a bump during the send is picked up next round.
            seen = source.epoch();
            if accepted.tools_list_changed == Some(true)
                && sink.notify_tool_list_changed().await.is_err()
            {
                return Ok(());
            }
            if accepted.resources_list_changed == Some(true)
                && sink.notify_resource_list_changed().await.is_err()
            {
                return Ok(());
            }
        }
    }

    /// PS-2: one push task per initialized legacy session.
    async fn on_initialized(&self, context: NotificationContext<RoleServer>) {
        if let Some(source) = self.inner.list_changes.clone() {
            tokio::spawn(push_list_changes(
                source,
                context.peer,
                self.session_closed.clone(),
            ));
        }
    }

    async fn discover(
        &self,
        context: RequestContext<RoleServer>,
    ) -> Result<DiscoverResult, ErrorData> {
        // C4: discovery is static per listener and protocol era.
        let mut info = self.get_info();
        if !skills_era(&context) {
            info.capabilities.extensions = None;
        }
        Ok(
            DiscoverResult::from_server_info(self.supported_protocol_versions().into_owned(), info)
                .with_ttl_ms(LIST_TTL_MS)
                .with_cache_scope(self.cache_scope()),
        )
    }

    /// A per-caller filter like `list_resources`, failing closed on admission.
    async fn list_skills(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListSkillsResult, ErrorData> {
        if !skills_era(&context) {
            return Err(ErrorData::method_not_found::<ListSkillsRequestMethod>());
        }
        let ctx = self.admit_bundled(&context, CancellationToken::new())?;
        let dispatcher = &self.inner.dispatcher;
        let mut skills = Vec::with_capacity(self.inner.skills.len());
        for (skill, entry) in dispatcher.skills().iter().zip(&self.inner.skills) {
            if dispatcher.skill_visible(&ctx, skill).await {
                skills.push(entry.clone());
            }
        }
        let mut result = ListSkillsResult::with_all_items(skills);
        result.ttl_ms = Some(LIST_TTL_MS);
        result.cache_scope = Some(self.cache_scope());
        Ok(result)
    }

    async fn get_skill(
        &self,
        request: GetSkillRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<GetSkillResult, ErrorData> {
        if !skills_era(&context) {
            return Err(ErrorData::method_not_found::<GetSkillRequestMethod>());
        }
        let ctx = self.admit_bundled(&context, CancellationToken::new())?;
        let dispatcher = &self.inner.dispatcher;
        let found = dispatcher
            .skills()
            .iter()
            .zip(&self.inner.skills)
            .find(|(_, entry)| entry.uri == request.uri);
        if let Some((skill, entry)) = found
            && dispatcher.skill_visible(&ctx, skill).await
        {
            let mut result = GetSkillResult::new(entry.clone());
            result.ttl_ms = Some(LIST_TTL_MS);
            result.cache_scope = Some(self.cache_scope());
            return Ok(result);
        }
        // One answer for unknown and not visible.
        Err(ErrorData::invalid_params(
            format!("Unknown skill: {}", request.uri),
            Some(json!({ "uri": request.uri })),
        ))
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        // Listing is a per-caller filter (spec §5.5, §9 item 4), never authorization:
        // `call_tool` still decides. Admission failure fails closed (the same error
        // class `call_tool` returns), never the unfiltered list.
        let ctx = self.admit(&context, None, CancellationToken::new())?;
        let mut result = ListToolsResult::with_all_items(
            self.inner
                .dispatcher
                .visible_tools(&ctx)
                .await
                .into_iter()
                .map(to_rmcp_tool)
                .collect(),
        );
        // C4 on `2026-07-28` only: rmcp strips `resultType` for legacy peers but not
        // `ttlMs`/`cacheScope` (S1 G4), so legacy wires stay equal to 6.2.0.
        if context.meta.protocol_version().is_some() {
            result.ttl_ms = Some(LIST_TTL_MS);
            result.cache_scope = Some(self.cache_scope());
        }
        Ok(result)
    }

    /// rmcp's default `get_tool` returns `None` and bypasses lookup-based validation;
    /// it must delegate to the same registry as `call_tool`/`list_tools` (RFC §2.1).
    /// Deliberately unfiltered: it takes no request context, and `call_tool` decides
    /// authorization, so an unlisted tool stays callable-if-allowed.
    fn get_tool(&self, name: &str) -> Option<Tool> {
        self.inner.dispatcher.get_tool(name).map(to_rmcp_tool)
    }

    /// No prompts capability is declared (C9). `2026-07-28` discovery requires the
    /// handlers to match it, so modern requests get `-32601` (as 6.2.0 always
    /// did); legacy peers keep the 7.0 empty list (surface deviation).
    async fn list_prompts(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, ErrorData> {
        if context.meta.protocol_version().is_some() {
            return Err(ErrorData::method_not_found::<ListPromptsRequestMethod>());
        }
        Ok(ListPromptsResult::default())
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        // Same contract as `list_tools`: a per-caller filter, failing closed on admission.
        let ctx = self.admit(&context, None, CancellationToken::new())?;
        Ok(ListResourcesResult::with_all_items(
            self.inner
                .dispatcher
                .visible_resources(&ctx)
                .await
                .into_iter()
                .map(|r| {
                    Resource::new(r.uri, r.name)
                        .with_description(r.description)
                        .with_mime_type(r.mime_type)
                })
                .collect(),
        ))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        // Held by this future until it ends, like a tool call's: a resource read
        // runs the embedder's dispatcher and can last as long as a tool.
        let _charge = self.take_charge(&context);
        let cancel = CancellationToken::new();
        let res = self
            .inner
            .dispatcher
            .resources()
            .iter()
            .find(|r| r.uri == request.uri);
        if res.is_none()
            && skills_era(&context)
            && let Some(file) = self.inner.dispatcher.skill_file(&request.uri)
        {
            let ctx = self.admit_bundled(&context, cancel.clone())?;
            return self.read_skill(file, ctx, &context, &cancel).await;
        }
        // Before the unknown-URI answer: a failed admission wins over it.
        let ctx = self.admit(&context, None, cancel.clone())?;
        let Some(res) = res else {
            // Owner decision (SEP-2164), every era: unknown URI is -32602 + data.uri.
            return Err(ErrorData::invalid_params(
                format!("Unknown resource: {}", request.uri),
                Some(json!({ "uri": request.uri })),
            ));
        };
        let mime_type = res.mime_type.to_owned();
        // 6.2.0: every other failure is a JSON-RPC internal error with the message.
        let body = until_cancelled(
            self.session_closed.as_ref(),
            &context,
            &cancel,
            self.inner.dispatcher.read_resource(&ctx, res),
        )
        .await
        .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
        let text = serde_json::to_string_pretty(&body)
            .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
        Ok(
            ReadResourceResult::new(vec![ResourceContents::TextResourceContents {
                uri: request.uri,
                mime_type: Some(mime_type),
                text,
                meta: None,
            }])
            .into(),
        )
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let inner = &self.inner;
        // Held by this future until it ends or is dropped, or unwinds.
        let _charge = self.take_charge(&context);
        let args = Value::Object(request.arguments.unwrap_or_default());
        let cancel = CancellationToken::new();
        let ctx = self.admit(&context, args.get("instance"), cancel.clone())?;

        let subject_name = inner.dispatcher.get_tool(&request.name).map(|d| d.name);
        // Taken once, so the arguments can be moved into the call below instead of
        // being copied for as long as the call runs.
        let digest = subject_name.map(|_| args_digest(&args));
        let binding = |expires_at: SystemTime| {
            subject_name
                .zip(digest)
                .map(|(name, digest)| ContinuationBinding {
                    principal: ctx.principal().clone(),
                    client_id: ctx.client().client_id.clone(),
                    method: "tools/call",
                    subject: Subject::Tool(name),
                    args_digest: digest,
                    instance_id: ctx.instance().map(|i| i.instance_id.clone()),
                    config_version: ctx.instance().map_or(0, |i| i.config_version),
                    expires_at,
                })
        };

        // MRTR retry: redeem the single-use handle before anything is admitted.
        if let Some(state) = request.request_state.as_deref() {
            let presented = binding(SystemTime::now()).ok_or_else(|| {
                ErrorData::invalid_params(format!("Unknown tool: {}", request.name), None)
            })?;
            inner
                .continuations
                .redeem(&ContinuationHandle(state.to_owned()), &presented)
                .await
                .map_err(|e| redeem_error(&e))?;
        }

        match until_cancelled(
            self.session_closed.as_ref(),
            &context,
            &cancel,
            inner.dispatcher.call_tool(&ctx, &request.name, args),
        )
        .await
        {
            Ok(DispatchOutcome::Rendered(r)) => Ok(rendered_result(r).into()),
            Ok(DispatchOutcome::ConnectRequired { connect_url }) => {
                // RFC §4.1: chosen from the verified version and capabilities.
                let handle = if ctx.protocol_version().supports_mrtr() {
                    let b = binding(SystemTime::now() + CONTINUATION_TTL)
                        .ok_or_else(|| ErrorData::internal_error("unknown subject", None))?;
                    inner
                        .continuations
                        .issue(b)
                        .await
                        .map_err(|e| ErrorData::internal_error(e.to_string(), None))?
                } else {
                    ContinuationHandle(String::new())
                };
                match select_prompt(
                    ctx.protocol_version(),
                    ctx.client_capabilities(),
                    connect_url,
                    handle,
                ) {
                    ConnectPrompt::InputRequired { url, handle } => {
                        Ok(continuation::input_required(&url, handle))
                    }
                    ConnectPrompt::LegacyUrlElicitation { url } => {
                        Err(continuation::legacy_url_elicitation(&url))
                    }
                    ConnectPrompt::ConnectLink { url } => Ok(continuation::connect_link(&url)),
                    _ => Err(ErrorData::internal_error("unexpected connect prompt", None)),
                }
            }
            Ok(_) => Err(ErrorData::internal_error(
                "unexpected dispatch outcome",
                None,
            )),
            // C6: lookup and validation failures are JSON-RPC invalid params.
            Err(ToolError::InvalidParams(msg)) => Err(ErrorData::invalid_params(msg, None)),
            // Every other failure is a tool result with isError (6.2.0 parity).
            Err(e) => Ok(CallToolResult::error(vec![ContentBlock::text(error_text(&e))]).into()),
        }
    }
}

#[cfg(test)]
mod error_text_tests {
    use hpm_types::credential::CredentialError;
    use hpm_types::tool::ToolError;

    use super::error_text;

    #[test]
    fn credential_errors_render_like_the_6_2_0_catch_block() {
        assert_eq!(
            error_text(&ToolError::Credential(CredentialError::GenerationMoved)),
            "Error: Instance changed during credential resolution"
        );
        assert_eq!(
            error_text(&ToolError::Credential(CredentialError::Backend(
                "Credential not found".into()
            ))),
            "Error: Credential not found"
        );
        assert_eq!(
            error_text(&ToolError::Message("boom".into())),
            "Error: boom"
        );
        assert_eq!(
            error_text(&ToolError::Text("❌ Script reported errors".into())),
            "❌ Script reported errors"
        );
    }

    #[test]
    fn rate_limited_renders_the_code_scope_and_retry_hint() {
        assert_eq!(
            error_text(&ToolError::RateLimited {
                scope: "rate",
                retry_after_secs: Some(7),
            }),
            "RATE_LIMITED: rate (retry after 7 s)"
        );
        assert_eq!(
            error_text(&ToolError::RateLimited {
                scope: "inflight",
                retry_after_secs: None,
            }),
            "RATE_LIMITED: inflight"
        );
    }

    fn rendered(is_error: Option<bool>) -> rmcp::model::CallToolResult {
        super::rendered_result(hpm_types::dispatch::Rendered {
            text: "t".into(),
            is_error,
        })
    }

    #[test]
    fn rendered_is_error_maps_to_error_explicit_false_or_omitted() {
        assert_eq!(rendered(Some(true)).is_error, Some(true));
        assert_eq!(rendered(Some(false)).is_error, Some(false));
        assert_eq!(rendered(None).is_error, None);
    }
}

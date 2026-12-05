//! Official `rmcp` stdio MCP bridge for Weftleaf S4 (Phase 2).
//!
//! Architecture invariants (spec sections 4, 16, 17):
//! - Zero GPUI, SQLite, `pulldown-cmark`, `notify`, or daemon-crate dependencies.
//! - Protocol framing and version negotiation are handled exclusively by official `rmcp`.
//! - `stdout` carries ONLY MCP JSON-RPC frames; all bridge diagnostics go strictly to `stderr`
//!   and never log secrets, binding tokens, or full note bodies.
//! - Authentication is enforced server-side on `weftleafd` via connection-level `AuthContext`
//!   (`ClientKind::McpBridge` + revocable `binding_id` / `binding_token`).
//! - Exposes exactly the four S4 core memory tools:
//!   `get_project_context`, `search_memory`, `read_source`, `memory_write`.

use std::process::ExitCode;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use clap::Subcommand;
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{
    CallToolResult, ContentBlock, Implementation, InitializeRequestParams, InitializeResult,
    ServerCapabilities, ServerConfig,
};
use rmcp::service::RequestContext;
use rmcp::transport::stdio;
use rmcp::{
    ErrorData as McpError, RoleServer, ServerHandler, ServiceExt, schemars, tool, tool_handler,
    tool_router,
};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::Mutex;
use weftleaf_core::{
    BindingId, CoreError, DEFAULT_MEMORY_MAX_OUTPUT_BYTES, ErrorCode, GetProjectContextRequest,
    GetProjectContextResponse, MAX_MEMORY_OUTPUT_BYTES, MEMORY_TOOL_GET_PROJECT_CONTEXT,
    MEMORY_TOOL_MEMORY_WRITE, MEMORY_TOOL_READ_SOURCE, MEMORY_TOOL_SEARCH_MEMORY,
    MemoryEvidenceInput, MemoryId, MemoryKind, MemoryScope, MemoryTrustBadge, MemoryWriteMode,
    MemoryWriteRequest, MemoryWriteResponse, MemoryWriteVisibility, ReadSourceRange,
    ReadSourceRequest, ReadSourceResponse, RuleOriginKind, SearchMemoryRequest,
    SearchMemoryResponse, SourceId, SourceRevision, WEFTLEAF_MCP_INSTRUCTIONS,
};
use weftleaf_protocol::{
    ClientKind, IpcClient, ProfilePaths, ServiceRequest, ServiceResponse,
    ensure_daemon_with_binding,
};

const DAEMON_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Subcommand)]
pub enum McpCommands {
    /// Run the official `rmcp` stdio MCP server bound to a revocable client binding.
    Serve {
        /// Client binding UUID created via Desktop UI or `weftleaf-cli binding create`.
        #[arg(long)]
        binding: String,
        /// Optional explicit binding token override (defaults to local profile credential file).
        #[arg(long)]
        token: Option<String>,
    },
}

pub async fn run_mcp_cmd(profile: &ProfilePaths, action: McpCommands) -> ExitCode {
    match action {
        McpCommands::Serve { binding, token } => {
            serve_stdio(profile, &binding, token.as_deref()).await
        }
    }
}

async fn serve_stdio(
    profile: &ProfilePaths,
    binding_arg: &str,
    token_override: Option<&str>,
) -> ExitCode {
    let binding_id = match BindingId::from_str(binding_arg.trim()) {
        Ok(id) => id,
        Err(err) => {
            eprintln!("weftleaf mcp serve: invalid --binding UUID: {err}");
            return ExitCode::FAILURE;
        }
    };

    let token = match token_override {
        Some(t) if !t.trim().is_empty() => t.trim().to_string(),
        Some(_) => {
            eprintln!("weftleaf mcp serve: --token cannot be empty");
            return ExitCode::FAILURE;
        }
        None => match profile.load_binding_token(binding_id) {
            Ok(t) => t,
            Err(err) => {
                eprintln!("weftleaf mcp serve: {err}");
                return ExitCode::FAILURE;
            }
        },
    };

    // Establish and verify the scoped connection up front so invalid or revoked bindings
    // fail fast rather than hanging silently behind an unauthenticated stdio loop.
    let initial_client = match ensure_daemon_with_binding(
        profile,
        ClientKind::McpBridge,
        env!("CARGO_PKG_VERSION"),
        Some(binding_id),
        Some(&token),
        DAEMON_CONNECT_TIMEOUT,
    )
    .await
    {
        Ok(connected) => connected.client,
        Err(err) => {
            eprintln!(
                "weftleaf mcp serve: daemon connection/auth failed ({}): {}",
                err.code, err.message
            );
            return ExitCode::FAILURE;
        }
    };

    let server = WeftleafMcpServer::new(profile.clone(), binding_id, token, initial_client);
    let running = match server.serve(stdio()).await {
        Ok(running) => running,
        Err(err) => {
            eprintln!("weftleaf mcp serve: failed to initialize MCP stdio transport: {err}");
            return ExitCode::FAILURE;
        }
    };

    let peer_summary = if let Some(peer) = running.peer().peer_info() {
        format!(
            "mode=initialize binding={} client={}/{} negotiated_protocol={}",
            binding_id, peer.client_info.name, peer.client_info.version, peer.protocol_version
        )
    } else {
        format!("mode=inline binding={binding_id}")
    };
    append_bridge_handshake_log(profile, &peer_summary);

    match running.waiting().await {
        Ok(_) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("weftleaf mcp serve: MCP session terminated with error: {err}");
            ExitCode::FAILURE
        }
    }
}

// ── Tool Parameter Schemas ───────────────────────────────────────────────────

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
#[schemars(description = "Parameters for L0 deterministic project context and tag map loading.")]
struct GetProjectContextParams {
    /// Repository-relative file or directory paths currently being planned or edited.
    #[serde(default)]
    target_paths: Vec<String>,
    /// Short description of the current task (optional context hint).
    #[serde(default)]
    task: Option<String>,
    /// Optional UTF-8 byte budget cap (default 32768, hard server cap 65536).
    #[serde(default)]
    max_output_bytes: Option<usize>,
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
#[schemars(
    description = "Parameters for L1 progressive memory search (supports tag-only browsing and/or keyword/symptom search)."
)]
struct SearchMemoryParams {
    /// Optional literal search query (keywords, error messages, code symbols, CJK).
    #[serde(default)]
    query: Option<String>,
    /// Optional hierarchical tag filters (e.g. `[\"windows/ime\", \"rust/ipc\"]`). Can be used without `query`.
    #[serde(default)]
    tags: Vec<String>,
    /// Optional scope filter: `\"project\"` or `\"global\"`. Can only narrow authorized scope.
    #[serde(default)]
    scope: Option<String>,
    /// Optional memory kind filter: `\"rule\"`, `\"pitfall\"`, `\"decision\"`, `\"convention\"`, `\"preference\"`, or `\"reference\"`.
    #[serde(default)]
    kind: Option<String>,
    /// Maximum cards to return (default 20, max 50).
    #[serde(default)]
    limit: Option<usize>,
    /// Opaque pagination cursor from a previous `search_memory` call.
    #[serde(default)]
    cursor: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[schemars(description = "Optional 1-based inclusive line range for bounded reading.")]
struct ReadSourceRangeParams {
    /// 1-based inclusive starting line number.
    #[serde(default)]
    start_line: Option<u32>,
    /// 1-based inclusive ending line number.
    #[serde(default)]
    end_line: Option<u32>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[schemars(description = "Parameters for L2 bounded source reading with exact revision check.")]
struct ReadSourceParams {
    /// Source UUID obtained from `get_project_context` or `search_memory`.
    source_id: String,
    /// Expected BLAKE3 `SourceRevision` (e.g. `\"b3:...\"`) to detect stale content.
    expected_revision: String,
    /// Optional 1-based inclusive line range.
    #[serde(default)]
    range: Option<ReadSourceRangeParams>,
    /// Optional UTF-8 byte cap (default 32768, hard server cap 65536).
    #[serde(default)]
    max_output_bytes: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[schemars(description = "Structured evidence supporting a recorded memory entry.")]
struct MemoryEvidenceParams {
    /// Repository-relative file path or identifier that verified this finding.
    source_path: String,
    /// Optional 1-based start line.
    #[serde(default)]
    line_start: Option<u32>,
    /// Optional 1-based end line.
    #[serde(default)]
    line_end: Option<u32>,
    /// Optional revision digest observed when verifying.
    #[serde(default)]
    revision: Option<String>,
    /// Short factual note describing how this finding was verified.
    verification_note: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[schemars(
    description = "Parameters for controlled autonomous project memory write or self-correction update."
)]
struct MemoryWriteParams {
    /// Memory kind: `\"pitfall\"`, `\"decision\"`, `\"convention\"`, `\"preference\"`, `\"reference\"`, or `\"rule\"` (writing `rule` does NOT activate a rule without human approval).
    kind: String,
    /// Concise human-readable title (becomes the `# H1` heading).
    title: String,
    /// Markdown body (recommended structure: when it triggers / what to do next / evidence). Must stay within 8 KiB and contain no secrets.
    body_md: String,
    /// Optional hierarchical tags (e.g. `[\"rust/ipc\", \"windows/named-pipe\"]`).
    #[serde(default)]
    tags: Vec<String>,
    /// Optional supporting evidence records (verified paths/lines/notes).
    #[serde(default)]
    evidence: Vec<MemoryEvidenceParams>,
    /// Required idempotency key unique to this logical write (safe for retries).
    idempotency_key: String,
    /// Target memory partition: `\"project\"` (repository-specific) or `\"global\"` (cross-project personal conventions/preferences). Enforced server-side by the binding's write policy (`ai_auto` / `project_only` / `global_only` / `read_only`).
    #[serde(default)]
    target_scope: Option<String>,
    /// Optional existing `memory_id` UUID when revising your own `ai_unreviewed` entry. Must be paired with `expected_revision`.
    #[serde(default)]
    memory_id: Option<String>,
    /// Required exact BLAKE3 `SourceRevision` when `memory_id` is provided.
    #[serde(default)]
    expected_revision: Option<String>,
}

// ── MCP Server Handler ───────────────────────────────────────────────────────

#[derive(Clone)]
struct WeftleafMcpServer {
    profile: ProfilePaths,
    binding_id: BindingId,
    binding_token: String,
    client: Arc<Mutex<Option<IpcClient>>>,
    tool_router: ToolRouter<Self>,
}

impl WeftleafMcpServer {
    fn new(
        profile: ProfilePaths,
        binding_id: BindingId,
        binding_token: String,
        initial_client: IpcClient,
    ) -> Self {
        Self {
            profile,
            binding_id,
            binding_token,
            client: Arc::new(Mutex::new(Some(initial_client))),
            tool_router: Self::tool_router(),
        }
    }

    /// Executes a scoped daemon IPC call, retrying ONCE if the local pipe disconnected.
    /// Revoked or unauthorized bindings are NEVER retried with elevated privileges.
    async fn send_scoped(&self, request: ServiceRequest) -> Result<ServiceResponse, CoreError> {
        let mut guard = self.client.lock().await;
        if guard.is_none() {
            let connected = ensure_daemon_with_binding(
                &self.profile,
                ClientKind::McpBridge,
                env!("CARGO_PKG_VERSION"),
                Some(self.binding_id),
                Some(&self.binding_token),
                DAEMON_CONNECT_TIMEOUT,
            )
            .await?;
            *guard = Some(connected.client);
        }

        let first_res = {
            let client = guard.as_mut().ok_or_else(|| {
                CoreError::new(ErrorCode::TransportDisconnected, "IPC client missing")
            })?;
            client.send_request(request.clone()).await
        };

        match first_res {
            Ok(v) => Ok(v),
            Err(err) if err.code == ErrorCode::TransportDisconnected => {
                // Pipe dropped or daemon restarted; attempt a single clean reconnect using the
                // exact same binding credentials.
                *guard = None;
                let connected = ensure_daemon_with_binding(
                    &self.profile,
                    ClientKind::McpBridge,
                    env!("CARGO_PKG_VERSION"),
                    Some(self.binding_id),
                    Some(&self.binding_token),
                    DAEMON_CONNECT_TIMEOUT,
                )
                .await?;
                *guard = Some(connected.client);
                let client = guard.as_mut().ok_or_else(|| {
                    CoreError::new(
                        ErrorCode::TransportDisconnected,
                        "IPC client missing after reconnect",
                    )
                })?;
                client.send_request(request).await
            }
            Err(err) => Err(err),
        }
    }
}

#[tool_router]
impl WeftleafMcpServer {
    #[tool(
        name = "get_project_context",
        description = "L0: Load deterministic active rules (project > host AGENTS.md > global, conflicts preserved) and the authorized tag map for target paths.",
        annotations(
            title = "Get Project Context (L0)",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn get_project_context(
        &self,
        Parameters(params): Parameters<GetProjectContextParams>,
    ) -> Result<CallToolResult, McpError> {
        let clamped_budget = params
            .max_output_bytes
            .map(|b| b.clamp(1024, MAX_MEMORY_OUTPUT_BYTES));
        let req = GetProjectContextRequest {
            project_id: None,
            target_paths: params.target_paths,
            task: params.task,
            max_output_bytes: clamped_budget,
        };

        match self
            .send_scoped(ServiceRequest::GetProjectContext(req))
            .await
        {
            Ok(ServiceResponse::ProjectContextLoaded(resp)) => Ok(build_project_context_result(
                &resp,
                clamped_budget.unwrap_or(DEFAULT_MEMORY_MAX_OUTPUT_BYTES),
            )),
            Ok(_) => Ok(core_error_to_tool_result(
                MEMORY_TOOL_GET_PROJECT_CONTEXT,
                &CoreError::new(
                    ErrorCode::ProtocolMismatch,
                    "unexpected daemon response for get_project_context",
                ),
            )),
            Err(err) => Ok(core_error_to_tool_result(
                MEMORY_TOOL_GET_PROJECT_CONTEXT,
                &err,
            )),
        }
    }

    #[tool(
        name = "search_memory",
        description = "L1: Search or browse authorized project/global memories by tags and/or literal query. Returns deduplicated lightweight cards with trust badges.",
        annotations(
            title = "Search Memory (L1)",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn search_memory(
        &self,
        Parameters(params): Parameters<SearchMemoryParams>,
    ) -> Result<CallToolResult, McpError> {
        let parsed_scope = match params
            .scope
            .as_deref()
            .map(MemoryScope::from_str)
            .transpose()
        {
            Ok(s) => s,
            Err(err) => return Ok(core_error_to_tool_result(MEMORY_TOOL_SEARCH_MEMORY, &err)),
        };
        let parsed_kind = match params.kind.as_deref().map(MemoryKind::from_str).transpose() {
            Ok(k) => k,
            Err(err) => return Ok(core_error_to_tool_result(MEMORY_TOOL_SEARCH_MEMORY, &err)),
        };

        let req = SearchMemoryRequest {
            project_id: None,
            query: params.query,
            tags: params.tags,
            scope: parsed_scope,
            kind: parsed_kind,
            limit: params.limit,
            cursor: params.cursor,
        };

        match self.send_scoped(ServiceRequest::SearchMemory(req)).await {
            Ok(ServiceResponse::MemorySearched(resp)) => Ok(build_search_memory_result(&resp)),
            Ok(_) => Ok(core_error_to_tool_result(
                MEMORY_TOOL_SEARCH_MEMORY,
                &CoreError::new(
                    ErrorCode::ProtocolMismatch,
                    "unexpected daemon response for search_memory",
                ),
            )),
            Err(err) => Ok(core_error_to_tool_result(MEMORY_TOOL_SEARCH_MEMORY, &err)),
        }
    }

    #[tool(
        name = "read_source",
        description = "L2: Read bounded content and authorized linked sources for a memory source_id at an exact expected_revision (returns StaleRevision if changed).",
        annotations(
            title = "Read Memory Source (L2)",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn read_source(
        &self,
        Parameters(params): Parameters<ReadSourceParams>,
    ) -> Result<CallToolResult, McpError> {
        let source_id = match SourceId::from_str(params.source_id.trim()) {
            Ok(id) => id,
            Err(err) => return Ok(core_error_to_tool_result(MEMORY_TOOL_READ_SOURCE, &err)),
        };
        let expected_revision = match SourceRevision::parse(params.expected_revision.trim()) {
            Ok(r) => r,
            Err(err) => return Ok(core_error_to_tool_result(MEMORY_TOOL_READ_SOURCE, &err)),
        };
        let range = params.range.map(|r| ReadSourceRange {
            start_line: r.start_line,
            end_line: r.end_line,
        });
        let clamped_budget = params
            .max_output_bytes
            .map(|b| b.clamp(1024, MAX_MEMORY_OUTPUT_BYTES));

        let req = ReadSourceRequest {
            source_id,
            expected_revision,
            range,
            max_output_bytes: clamped_budget,
        };

        match self.send_scoped(ServiceRequest::ReadSource(req)).await {
            Ok(ServiceResponse::SourceRead(resp)) => Ok(build_read_source_result(
                &resp,
                clamped_budget.unwrap_or(DEFAULT_MEMORY_MAX_OUTPUT_BYTES),
            )),
            Ok(_) => Ok(core_error_to_tool_result(
                MEMORY_TOOL_READ_SOURCE,
                &CoreError::new(
                    ErrorCode::ProtocolMismatch,
                    "unexpected daemon response for read_source",
                ),
            )),
            Err(err) => Ok(core_error_to_tool_result(MEMORY_TOOL_READ_SOURCE, &err)),
        }
    }

    #[tool(
        name = "memory_write",
        description = "Write or revise a memory entry in the authorized project or global partition (ai_unreviewed, idempotent via idempotency_key; target_scope routing is enforced server-side by the binding policy).",
        annotations(
            title = "Write Memory Entry",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn memory_write(
        &self,
        Parameters(params): Parameters<MemoryWriteParams>,
    ) -> Result<CallToolResult, McpError> {
        let kind = match MemoryKind::from_str(&params.kind) {
            Ok(k) => k,
            Err(err) => return Ok(core_error_to_tool_result(MEMORY_TOOL_MEMORY_WRITE, &err)),
        };
        let target_scope = match params
            .target_scope
            .as_deref()
            .map(MemoryScope::from_str)
            .transpose()
        {
            Ok(s) => s,
            Err(err) => return Ok(core_error_to_tool_result(MEMORY_TOOL_MEMORY_WRITE, &err)),
        };

        let mode = match (params.memory_id, params.expected_revision) {
            (Some(mid_s), Some(rev_s)) => {
                let mid = match MemoryId::from_str(mid_s.trim()) {
                    Ok(id) => id,
                    Err(err) => {
                        return Ok(core_error_to_tool_result(MEMORY_TOOL_MEMORY_WRITE, &err));
                    }
                };
                let rev = match SourceRevision::parse(rev_s.trim()) {
                    Ok(r) => r,
                    Err(err) => {
                        return Ok(core_error_to_tool_result(MEMORY_TOOL_MEMORY_WRITE, &err));
                    }
                };
                MemoryWriteMode::Update {
                    memory_id: mid,
                    expected_revision: rev,
                }
            }
            (None, None) => MemoryWriteMode::Create,
            _ => {
                let err = CoreError::new(
                    ErrorCode::InvalidPath,
                    "memory_id and expected_revision must be provided together when updating an existing memory",
                );
                return Ok(core_error_to_tool_result(MEMORY_TOOL_MEMORY_WRITE, &err));
            }
        };

        let evidence = params
            .evidence
            .into_iter()
            .map(|e| MemoryEvidenceInput {
                source_path: e.source_path,
                line_start: e.line_start,
                line_end: e.line_end,
                revision: e.revision,
                verification_note: e.verification_note,
            })
            .collect();

        let req = MemoryWriteRequest {
            project_id: None,
            target_scope,
            mode,
            kind,
            title: params.title,
            body_md: params.body_md,
            tags: params.tags,
            evidence,
            idempotency_key: params.idempotency_key,
        };

        match self.send_scoped(ServiceRequest::MemoryWrite(req)).await {
            Ok(ServiceResponse::MemoryWritten(resp)) => Ok(build_memory_write_result(&resp)),
            Ok(_) => Ok(core_error_to_tool_result(
                MEMORY_TOOL_MEMORY_WRITE,
                &CoreError::new(
                    ErrorCode::ProtocolMismatch,
                    "unexpected daemon response for memory_write",
                ),
            )),
            Err(err) => Ok(core_error_to_tool_result(MEMORY_TOOL_MEMORY_WRITE, &err)),
        }
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for WeftleafMcpServer {
    fn get_info(&self) -> ServerConfig {
        let mut server_impl = Implementation::new("weftleaf", env!("CARGO_PKG_VERSION"));
        server_impl.title = Some("Weftleaf Local Memory Bank".to_string());
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(server_impl)
            .with_instructions(WEFTLEAF_MCP_INSTRUCTIONS)
    }

    async fn initialize(
        &self,
        request: InitializeRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<InitializeResult, McpError> {
        context.peer.set_peer_info(request.clone());
        let result = self.negotiate_initialize(&request)?;
        let line = format!(
            "initialize binding={} client={}/{} requested_protocol={} negotiated_protocol={}",
            self.binding_id,
            request.client_info.name,
            request.client_info.version,
            request.protocol_version,
            result.protocol_version
        );
        eprintln!("weftleaf mcp: {line}");
        Ok(result)
    }
}

fn append_bridge_handshake_log(profile: &ProfilePaths, line: &str) {
    if std::fs::create_dir_all(&profile.logs_dir).is_ok() {
        let log_path = profile.logs_dir.join("mcp-bridge.log");
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_path)
        {
            use std::io::Write as _;
            let _ = writeln!(f, "weftleaf mcp: {line}");
        }
    }
}

// ── Single-Source-of-Truth Result Rendering & Budget Enforcement ─────────────

fn core_error_to_tool_result(tool: &str, err: &CoreError) -> CallToolResult {
    let code_str = err.code.to_string();
    let payload = json!({
        "tool": tool,
        "error_code": code_str,
        "message": err.message,
        "recoverable": err.recoverable,
        "request_id": err.request_id.map(|id| id.to_string()),
    });
    let mut res = CallToolResult::structured_error(payload);
    res.content = vec![ContentBlock::text(format!(
        "[weftleaf:{tool}] error ({}): {}",
        err.code, err.message
    ))];
    res
}

fn origin_kind_label(origin: RuleOriginKind) -> &'static str {
    match origin {
        RuleOriginKind::ProjectRule => "project_rule",
        RuleOriginKind::HostRuleFile => "host_rule_file",
        RuleOriginKind::GlobalRule => "global_rule",
    }
}

fn trust_badge_label(badge: MemoryTrustBadge) -> &'static str {
    match badge {
        MemoryTrustBadge::Rule => "rule",
        MemoryTrustBadge::Approved => "approved",
        MemoryTrustBadge::AiUnreviewed => "ai_unreviewed",
    }
}

fn visibility_label(v: MemoryWriteVisibility) -> &'static str {
    match v {
        MemoryWriteVisibility::SameBindingUnreviewed => "same_binding_unreviewed",
        MemoryWriteVisibility::Proposal => "proposal",
        MemoryWriteVisibility::Approved => "approved",
    }
}

fn truncate_utf8_bytes(text: &str, max_bytes: usize) -> (String, bool) {
    if text.len() <= max_bytes {
        return (text.to_string(), false);
    }
    let suffix = "\n... [truncated to UTF-8 output budget]";
    let keep = max_bytes.saturating_sub(suffix.len());
    let mut cut = keep.min(text.len());
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    let mut out = String::with_capacity(cut + suffix.len());
    out.push_str(&text[..cut]);
    out.push_str(suffix);
    (out, true)
}

fn build_project_context_result(
    resp: &GetProjectContextResponse,
    max_output_bytes: usize,
) -> CallToolResult {
    let budget = max_output_bytes.clamp(1024, MAX_MEMORY_OUTPUT_BYTES);
    let mut out = String::new();
    out.push_str(&format!(
        "project_id: {}\nstatus: {}\nmandatory_rules_complete: {}\npath_scope_resolved: {}\nindex_state: {}\ntruncated: {}\n",
        resp.project_id,
        resp.status,
        resp.mandatory_rules_complete,
        resp.path_scope_resolved,
        resp.index_state,
        resp.truncated
    ));
    if !resp.omitted_rule_ids.is_empty() {
        out.push_str(&format!(
            "omitted_rule_ids: {}\n",
            resp.omitted_rule_ids.join(", ")
        ));
    }
    if !resp.warnings.is_empty() {
        out.push_str("warnings:\n");
        for w in &resp.warnings {
            out.push_str(&format!("- {w}\n"));
        }
    }
    if !resp.conflicts.is_empty() {
        out.push_str("conflicts:\n");
        for c in &resp.conflicts {
            out.push_str(&format!(
                "- scope={} project_rule={} vs global_rule={}: {}\n",
                c.scope, c.project_rule_id, c.global_rule_id, c.note
            ));
        }
    }
    if resp.rules.is_empty() {
        out.push_str("\nrules: (none matched)\n");
    } else {
        out.push_str(&format!("\nrules ({}):\n", resp.rules.len()));
        for r in &resp.rules {
            out.push_str(&format!(
                "\n### [{}] {} (rule_id={}, source_id={}, scope={}, revision={})\nreason: {}\n{}\n",
                origin_kind_label(r.origin_kind),
                r.relative_path,
                r.rule_id,
                r.source_id
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| "host_file".to_string()),
                r.scope,
                r.revision,
                r.selection_reason,
                r.content.trim_end()
            ));
        }
    }
    if resp.tag_map.is_empty() {
        out.push_str("\ntag_map: (empty)\n");
    } else {
        let tags_line = resp
            .tag_map
            .iter()
            .map(|t| format!("{} ({})", t.tag, t.note_count))
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str(&format!("\ntag_map: {tags_line}\n"));
    }

    let (text, _) = truncate_utf8_bytes(&out, budget);
    let value = serde_json::to_value(resp).unwrap_or_else(|_| json!({ "status": resp.status }));
    let mut result = CallToolResult::structured(value);
    result.content = vec![ContentBlock::text(text)];
    result
}

fn build_search_memory_result(resp: &SearchMemoryResponse) -> CallToolResult {
    let mut out = String::new();
    out.push_str(&format!(
        "project_id: {}\ntotal_hits: {}\nreturned: {}\nindex_generation: {}\nfreshness: {}\ntruncated: {}\n",
        resp.project_id,
        resp.total_hits,
        resp.hits.len(),
        resp.index_generation,
        resp.freshness,
        resp.truncated
    ));
    if !resp.normalized_tags.is_empty() {
        out.push_str(&format!(
            "normalized_tags: {}\n",
            resp.normalized_tags.join(", ")
        ));
    }
    if let Some(cursor) = &resp.next_cursor {
        out.push_str(&format!("next_cursor: {cursor}\n"));
    }
    if resp.hits.is_empty() {
        out.push_str("\nhits: (none)\n");
    } else {
        out.push_str("\nhits:\n");
        for (i, h) in resp.hits.iter().enumerate() {
            let tags_str = if h.tags.is_empty() {
                "-".to_string()
            } else {
                h.tags.join(", ")
            };
            out.push_str(&format!(
                "{}. [{}|{}|{}] {} ({})\n   memory_id={} source_id={} revision={}\n   tags: {}\n   snippet: {}\n",
                i + 1,
                h.scope,
                trust_badge_label(h.trust_badge),
                h.kind,
                h.title,
                h.relative_path,
                h.memory_id,
                h.source_id,
                h.revision,
                tags_str,
                h.snippet.replace('\n', " ")
            ));
        }
    }

    let (text, _) = truncate_utf8_bytes(&out, MAX_MEMORY_OUTPUT_BYTES);
    let value =
        serde_json::to_value(resp).unwrap_or_else(|_| json!({ "total_hits": resp.total_hits }));
    let mut result = CallToolResult::structured(value);
    result.content = vec![ContentBlock::text(text)];
    result
}

fn build_read_source_result(resp: &ReadSourceResponse, max_output_bytes: usize) -> CallToolResult {
    let budget = max_output_bytes.clamp(1024, MAX_MEMORY_OUTPUT_BYTES);
    let out = match resp {
        ReadSourceResponse::Current {
            source_id,
            memory_id,
            vault_id,
            scope,
            relative_path,
            title,
            revision,
            trust_badge,
            content,
            truncated,
            linked_sources,
        } => {
            let mut s = format!(
                "status: current\nsource_id: {source_id}\nmemory_id: {}\nvault_id: {vault_id}\nscope: {scope}\ntrust_badge: {}\ntitle: {title}\nrelative_path: {relative_path}\nrevision: {revision}\ntruncated: {truncated}\n\n{content}\n",
                memory_id
                    .map(|id| id.to_string())
                    .unwrap_or_else(|| "none".to_string()),
                trust_badge_label(*trust_badge),
            );
            if !linked_sources.is_empty() {
                s.push_str("\nauthorized_linked_sources:\n");
                for l in linked_sources {
                    s.push_str(&format!(
                        "- [{}] {} ({}) source_id={} revision={}\n",
                        trust_badge_label(l.trust_badge),
                        l.title,
                        l.relative_path,
                        l.source_id,
                        l.revision
                    ));
                }
            }
            s
        }
        ReadSourceResponse::StaleRevision {
            source_id,
            relative_path,
            expected_revision,
            current_revision,
            deleted,
            reason,
        } => format!(
            "status: stale_revision\nsource_id: {source_id}\nrelative_path: {relative_path}\nexpected_revision: {expected_revision}\ncurrent_revision: {}\ndeleted: {deleted}\nreason: {reason}\n",
            current_revision
                .as_ref()
                .map(|r| r.as_str().to_string())
                .unwrap_or_else(|| "none".to_string()),
        ),
    };

    let (text, _) = truncate_utf8_bytes(&out, budget);
    let value = serde_json::to_value(resp).unwrap_or_else(|_| json!({ "status": "unknown" }));
    let mut result = CallToolResult::structured(value);
    result.content = vec![ContentBlock::text(text)];
    result
}

fn build_memory_write_result(resp: &MemoryWriteResponse) -> CallToolResult {
    let mut out = format!(
        "persisted: {}\nvisibility: {}\ntrust_state: {}\nindex_state: {}\ndeduplicated: {}\nmemory_id: {}\nsource_id: {}\nvault_id: {}\nrelative_path: {}\nrevision: {}\n",
        resp.persisted,
        visibility_label(resp.visibility),
        resp.trust_state,
        resp.index_state,
        resp.deduplicated,
        resp.memory_id,
        resp.source_id
            .map(|id| id.to_string())
            .unwrap_or_else(|| "none".to_string()),
        resp.vault_id,
        resp.relative_path,
        resp.revision
    );
    if !resp.similar_existing.is_empty() {
        out.push_str("\nsimilar_existing:\n");
        for sim in &resp.similar_existing {
            out.push_str(&format!(
                "- [{}] {} memory_id={} source_id={} revision={} tags={}\n",
                trust_badge_label(sim.trust_badge),
                sim.title,
                sim.memory_id,
                sim.source_id,
                sim.revision,
                sim.tags.join(", ")
            ));
        }
    }

    let (text, _) = truncate_utf8_bytes(&out, MAX_MEMORY_OUTPUT_BYTES);
    let value =
        serde_json::to_value(resp).unwrap_or_else(|_| json!({ "persisted": resp.persisted }));
    let mut result = CallToolResult::structured(value);
    result.content = vec![ContentBlock::text(text)];
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use weftleaf_core::{IndexGeneration, IndexState, ProjectId, TagSummary, VaultId};

    #[test]
    fn tool_router_exposes_exact_four_s4_tools_with_annotations() {
        let router = WeftleafMcpServer::tool_router();
        let tools = router.list_all();
        let mut names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
        names.sort_unstable();
        assert_eq!(
            names,
            vec![
                "get_project_context",
                "memory_write",
                "read_source",
                "search_memory"
            ]
        );

        for tool in &tools {
            let ann = tool
                .annotations
                .as_ref()
                .expect("every S4 tool should declare annotations");
            if tool.name == "memory_write" {
                assert_eq!(ann.read_only_hint, Some(false));
                assert_eq!(ann.idempotent_hint, Some(true));
            } else {
                assert_eq!(ann.read_only_hint, Some(true));
            }
            assert_eq!(ann.open_world_hint, Some(false));
        }
    }

    #[test]
    fn project_context_result_keeps_text_and_structured_content_in_sync() {
        let resp = GetProjectContextResponse {
            project_id: ProjectId::new(),
            status: "complete".to_string(),
            mandatory_rules_complete: true,
            path_scope_resolved: true,
            index_state: IndexState::Ready,
            rules: Vec::new(),
            omitted_rule_ids: Vec::new(),
            tag_map: vec![TagSummary {
                tag: "rust/ipc".to_string(),
                note_count: 3,
            }],
            conflicts: Vec::new(),
            warnings: Vec::new(),
            truncated: false,
        };
        let result = build_project_context_result(&resp, DEFAULT_MEMORY_MAX_OUTPUT_BYTES);
        assert_eq!(result.is_error, Some(false));
        let structured = result.structured_content.expect("structured_content");
        assert_eq!(structured["mandatory_rules_complete"], true);
        assert_eq!(structured["tag_map"][0]["tag"], "rust/ipc");
        let text = result.content[0]
            .as_text()
            .expect("text block")
            .text
            .as_str();
        assert!(text.contains("rust/ipc (3)"));
        assert!(text.contains("mandatory_rules_complete: true"));
    }

    #[test]
    fn utf8_truncation_respects_char_boundaries_and_budget() {
        let s = "你好世界".repeat(100);
        let (out, truncated) = truncate_utf8_bytes(&s, 80);
        assert!(truncated);
        assert!(out.len() <= 80);
        assert!(out.contains("truncated"));
    }

    #[test]
    fn search_memory_result_renders_cards_and_structured_json() {
        let resp = SearchMemoryResponse {
            project_id: ProjectId::new(),
            query: Some("ime".to_string()),
            normalized_tags: vec!["windows/ime".to_string()],
            index_generation: IndexGeneration::new(4),
            freshness: IndexState::Ready,
            total_hits: 1,
            hits: vec![weftleaf_core::MemorySearchCard {
                memory_id: MemoryId::new(),
                source_id: SourceId::new(),
                vault_id: VaultId::new(),
                scope: MemoryScope::Project,
                kind: MemoryKind::Pitfall,
                title: "IME 组合态".to_string(),
                relative_path: "pitfall-ime.md".to_string(),
                tags: vec!["windows/ime".to_string()],
                snippet: "组合态禁止自动落盘".to_string(),
                trust_badge: MemoryTrustBadge::AiUnreviewed,
                revision: SourceRevision::from_bytes(b"demo"),
                score: 1.5,
                updated_at_ms: 1,
            }],
            next_cursor: None,
            truncated: false,
        };
        let res = build_search_memory_result(&resp);
        assert_eq!(res.is_error, Some(false));
        assert!(res.structured_content.is_some());
        let text = &res.content[0].as_text().unwrap().text;
        assert!(text.contains("ai_unreviewed"));
        assert!(text.contains("IME 组合态"));
    }
}

//! Official `rmcp` stdio MCP bridge for Weftleaf unified two-layer AI memory.
//!
//! Architecture invariants:
//! - Zero GPUI, SQLite, `pulldown-cmark`, `notify`, or daemon-crate dependencies.
//! - `stdout` carries ONLY MCP JSON-RPC frames; diagnostics go strictly to `stderr`
//!   and never log secrets, client tokens, or full memory bodies.
//! - Authentication is enforced server-side on `weftleafd` via revocable client credentials
//!   (`--client <slug>` resolved from `<profile_dir>/clients/<slug>.token`).
//! - Session project scope is resolved server-side from explicit launch config, MCP `roots/list`,
//!   or trusted startup `cwd` bounded by authorized development roots—never from model arguments.
//! - Exposes exactly 5 tools: `list_memories`, `read_memory`, `remember`, `update_memory`, `forget_memory`.

use std::path::PathBuf;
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
use rmcp::service::{NotificationContext, Peer, RequestContext};
use rmcp::transport::stdio;
use rmcp::{
    ErrorData as McpError, RoleServer, ServerHandler, ServiceExt, schemars, tool, tool_handler,
    tool_router,
};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::Mutex;
use weftleaf_core::{
    CoreError, ErrorCode, ForgetMemoryRequest, ForgetMemoryResponse, ListMemoriesRequest,
    ListMemoriesResponse, MEMORY_TOOL_FORGET, MEMORY_TOOL_LIST, MEMORY_TOOL_READ,
    MEMORY_TOOL_REMEMBER, MEMORY_TOOL_UPDATE, MemoryScope, ReadMemoryRequest, ReadMemoryResponse,
    RememberRequest, RememberResponse, ResolveSessionProjectRequest, UpdateMemoryRequest,
    UpdateMemoryResponse, WEFTLEAF_MCP_INSTRUCTIONS, normalize_client_slug,
};
use weftleaf_protocol::{
    ClientKind, IpcClient, ProfilePaths, ServiceRequest, ServiceResponse, ensure_daemon_with_client,
};

const DAEMON_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Subcommand)]
pub enum McpCommands {
    /// Run the official `rmcp` stdio MCP server using a revocable AI client credential.
    Serve {
        /// AI client slug created via Desktop Settings or `weftleaf-cli client add` (e.g. `codex`).
        #[arg(long)]
        client: String,
        /// Optional explicit client token override (defaults to local profile credential file).
        #[arg(long)]
        token: Option<String>,
        /// Optional explicit project root directory passed by a host launcher template.
        #[arg(long)]
        project_root: Option<PathBuf>,
    },
}

pub async fn run_mcp_cmd(profile: &ProfilePaths, action: McpCommands) -> ExitCode {
    match action {
        McpCommands::Serve {
            client,
            token,
            project_root,
        } => serve_stdio(profile, &client, token.as_deref(), project_root).await,
    }
}

async fn serve_stdio(
    profile: &ProfilePaths,
    client_arg: &str,
    token_override: Option<&str>,
    explicit_project_root: Option<PathBuf>,
) -> ExitCode {
    let client_slug = match normalize_client_slug(client_arg) {
        Ok(s) => s,
        Err(err) => {
            eprintln!("weftleaf mcp serve: invalid --client slug: {err}");
            return ExitCode::FAILURE;
        }
    };

    let token = match token_override {
        Some(t) if !t.trim().is_empty() => t.trim().to_string(),
        Some(_) => {
            eprintln!("weftleaf mcp serve: --token cannot be empty");
            return ExitCode::FAILURE;
        }
        None => match profile.load_client_token(&client_slug) {
            Ok(t) => t,
            Err(err) => {
                eprintln!("weftleaf mcp serve: {err}");
                return ExitCode::FAILURE;
            }
        },
    };

    let initial_client = match ensure_daemon_with_client(
        profile,
        ClientKind::McpBridge,
        env!("CARGO_PKG_VERSION"),
        Some(&client_slug),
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

    let startup_cwd = std::env::current_dir()
        .ok()
        .map(|p| p.to_string_lossy().into_owned());
    let explicit_str = explicit_project_root.map(|p| p.to_string_lossy().into_owned());

    let server = WeftleafMcpServer::new(
        profile.clone(),
        client_slug.clone(),
        token,
        initial_client,
        startup_cwd,
        explicit_str,
    );

    let running = match server.serve(stdio()).await {
        Ok(running) => running,
        Err(err) => {
            eprintln!("weftleaf mcp serve: failed to initialize MCP stdio transport: {err}");
            return ExitCode::FAILURE;
        }
    };

    let peer_summary = if let Some(peer) = running.peer().peer_info() {
        format!(
            "mode=initialize client_slug={} host={}/{} negotiated_protocol={}",
            client_slug, peer.client_info.name, peer.client_info.version, peer.protocol_version
        )
    } else {
        format!("mode=inline client_slug={client_slug}")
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

// ── Tool Parameter Schemas (5 Minimal Tools) ─────────────────────────────────

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
#[schemars(
    description = "Browse the compact memory index (omit `query`) or run full-text/code-symbol search (pass `query`)."
)]
struct ListMemoriesParams {
    /// Optional layer filter: `\"project\"` or `\"global\"`. Omit to inspect both layers.
    #[serde(default)]
    layer: Option<String>,
    /// Optional search query (supports Chinese, English, and code symbols). Omit for index overview.
    #[serde(default)]
    query: Option<String>,
    /// Optional pagination cursor returned by a previous `list_memories` call.
    #[serde(default)]
    cursor: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[schemars(
    description = "Read the full Markdown body and current `rev` token of one memory entry."
)]
struct ReadMemoryParams {
    /// Short memory ID shown by `list_memories` (e.g. `m_7kd4w2p9`).
    id: String,
    /// Optional UTF-8 byte cap for large entries.
    #[serde(default)]
    max_output_bytes: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[schemars(
    description = "Save one focused durable fact to project memory (default) or global user memory (`layer: \"global\"`)."
)]
struct RememberParams {
    /// Concise human-readable title (at most 120 characters).
    title: String,
    /// One-line summary shown in the index so future sessions know when to read this memory.
    description: String,
    /// Markdown body explaining the fact, why it holds, and how to apply it (max 8 KiB, no secrets).
    body: String,
    /// Target layer: `\"project\"` (default when a project is active) or `\"global\"` (cross-project personal preferences).
    #[serde(default)]
    layer: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[schemars(
    description = "Update an existing memory entry or move it between `project` and `global`. Pass only changed fields plus the latest `rev` from `read_memory`."
)]
struct UpdateMemoryParams {
    /// Short memory ID (e.g. `m_7kd4w2p9`).
    id: String,
    /// Latest opaque `rev` token returned by `read_memory` (or `remember`/`update_memory`).
    rev: String,
    /// Optional replacement title.
    #[serde(default)]
    title: Option<String>,
    /// Optional replacement one-line summary.
    #[serde(default)]
    description: Option<String>,
    /// Optional replacement Markdown body.
    #[serde(default)]
    body: Option<String>,
    /// Optional target layer (`\"project\"` or `\"global\"`) to move the entry while keeping its ID.
    #[serde(default)]
    layer: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[schemars(
    description = "Move an obsolete, wrong, or merged memory entry to the recoverable trash. Call `read_memory` first to confirm its content and obtain `rev`."
)]
struct ForgetMemoryParams {
    /// Short memory ID (e.g. `m_7kd4w2p9`).
    id: String,
    /// Latest opaque `rev` token returned by `read_memory`.
    rev: String,
}

// ── MCP Server Handler ───────────────────────────────────────────────────────

#[derive(Debug, Clone)]
struct SessionResolveState {
    initialized: bool,
    last_request: ResolveSessionProjectRequest,
}

#[derive(Clone)]
struct WeftleafMcpServer {
    profile: ProfilePaths,
    client_slug: String,
    client_token: String,
    ipc: Arc<Mutex<Option<IpcClient>>>,
    resolve_state: Arc<Mutex<SessionResolveState>>,
    tool_router: ToolRouter<Self>,
}

impl WeftleafMcpServer {
    fn new(
        profile: ProfilePaths,
        client_slug: String,
        client_token: String,
        initial_client: IpcClient,
        startup_cwd: Option<String>,
        explicit_project_root: Option<String>,
    ) -> Self {
        Self {
            profile,
            client_slug,
            client_token,
            ipc: Arc::new(Mutex::new(Some(initial_client))),
            resolve_state: Arc::new(Mutex::new(SessionResolveState {
                initialized: false,
                last_request: ResolveSessionProjectRequest {
                    roots: Vec::new(),
                    cwd: startup_cwd,
                    explicit_project_root,
                },
            })),
            tool_router: Self::tool_router(),
        }
    }

    async fn sync_project_from_peer(&self, peer: &Peer<RoleServer>) {
        let supports_roots = peer
            .peer_info()
            .is_some_and(|info| info.capabilities.roots.is_some());

        let mut roots_paths = Vec::new();
        if supports_roots {
            #[allow(deprecated)]
            match peer.list_roots().await {
                Ok(result) => {
                    for root in result.roots {
                        if let Some(local_path) = file_uri_to_local_path(&root.uri) {
                            roots_paths.push(local_path);
                        }
                    }
                }
                Err(err) => {
                    eprintln!(
                        "weftleaf mcp: roots/list failed ({err}); falling back to cwd/global"
                    );
                }
            }
        }

        let req = {
            let mut st = self.resolve_state.lock().await;
            st.last_request.roots = roots_paths;
            st.initialized = true;
            st.last_request.clone()
        };

        if let Err(err) = self
            .send_scoped_raw(ServiceRequest::ResolveSessionProject(req))
            .await
        {
            eprintln!("weftleaf mcp: resolve_session_project failed: {err}");
        }
    }

    async fn ensure_project_resolved_once(&self) {
        let maybe_req = {
            let mut st = self.resolve_state.lock().await;
            if st.initialized {
                None
            } else {
                st.initialized = true;
                Some(st.last_request.clone())
            }
        };
        if let Some(req) = maybe_req {
            let _ = self
                .send_scoped_raw(ServiceRequest::ResolveSessionProject(req))
                .await;
        }
    }

    async fn send_scoped(&self, request: ServiceRequest) -> Result<ServiceResponse, CoreError> {
        self.ensure_project_resolved_once().await;
        self.send_scoped_raw(request).await
    }

    /// Executes a scoped daemon IPC call, reconnecting ONCE on pipe disconnect and re-applying
    /// the session's project resolution context before retrying.
    async fn send_scoped_raw(&self, request: ServiceRequest) -> Result<ServiceResponse, CoreError> {
        let mut guard = self.ipc.lock().await;
        if guard.is_none() {
            let connected = ensure_daemon_with_client(
                &self.profile,
                ClientKind::McpBridge,
                env!("CARGO_PKG_VERSION"),
                Some(&self.client_slug),
                Some(&self.client_token),
                DAEMON_CONNECT_TIMEOUT,
            )
            .await?;
            *guard = Some(connected.client);
            let resolve_req = self.resolve_state.lock().await.last_request.clone();
            if let Some(client) = guard.as_mut() {
                let _ = client
                    .send_request(ServiceRequest::ResolveSessionProject(resolve_req))
                    .await;
            }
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
                *guard = None;
                let connected = ensure_daemon_with_client(
                    &self.profile,
                    ClientKind::McpBridge,
                    env!("CARGO_PKG_VERSION"),
                    Some(&self.client_slug),
                    Some(&self.client_token),
                    DAEMON_CONNECT_TIMEOUT,
                )
                .await?;
                *guard = Some(connected.client);
                let resolve_req = self.resolve_state.lock().await.last_request.clone();
                let client = guard.as_mut().ok_or_else(|| {
                    CoreError::new(
                        ErrorCode::TransportDisconnected,
                        "IPC client missing after reconnect",
                    )
                })?;
                if !matches!(request, ServiceRequest::ResolveSessionProject(_)) {
                    let _ = client
                        .send_request(ServiceRequest::ResolveSessionProject(resolve_req))
                        .await;
                }
                client.send_request(request).await
            }
            Err(err) => Err(err),
        }
    }
}

#[tool_router]
impl WeftleafMcpServer {
    #[tool(
        name = "list_memories",
        description = "List compact index entries (project + global) or search across them by keywords/code symbols.",
        annotations(
            title = "List or Search Memories",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn list_memories(
        &self,
        Parameters(params): Parameters<ListMemoriesParams>,
    ) -> Result<CallToolResult, McpError> {
        let layer = match params
            .layer
            .as_deref()
            .map(MemoryScope::from_str)
            .transpose()
        {
            Ok(l) => l,
            Err(err) => return Ok(core_error_to_tool_result(MEMORY_TOOL_LIST, &err)),
        };

        let req = ListMemoriesRequest {
            layer,
            query: params.query,
            cursor: params.cursor,
            max_output_bytes: None,
        };
        match self.send_scoped(ServiceRequest::ListMemories(req)).await {
            Ok(ServiceResponse::MemoriesListed(resp)) => Ok(build_list_result(&resp)),
            Ok(_) => Ok(core_error_to_tool_result(
                MEMORY_TOOL_LIST,
                &CoreError::new(
                    ErrorCode::ProtocolMismatch,
                    "unexpected daemon response for list_memories",
                ),
            )),
            Err(err) => Ok(core_error_to_tool_result(MEMORY_TOOL_LIST, &err)),
        }
    }

    #[tool(
        name = "read_memory",
        description = "Read the full content and current `rev` token of one memory entry by its short ID.",
        annotations(
            title = "Read Memory",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn read_memory(
        &self,
        Parameters(params): Parameters<ReadMemoryParams>,
    ) -> Result<CallToolResult, McpError> {
        let req = ReadMemoryRequest {
            id: params.id,
            max_output_bytes: params.max_output_bytes,
        };
        match self.send_scoped(ServiceRequest::ReadMemory(req)).await {
            Ok(ServiceResponse::MemoryRead(resp)) => Ok(build_read_result(&resp)),
            Ok(_) => Ok(core_error_to_tool_result(
                MEMORY_TOOL_READ,
                &CoreError::new(
                    ErrorCode::ProtocolMismatch,
                    "unexpected daemon response for read_memory",
                ),
            )),
            Err(err) => Ok(core_error_to_tool_result(MEMORY_TOOL_READ, &err)),
        }
    }

    #[tool(
        name = "remember",
        description = "Save one durable fact to project memory (default) or global user memory (`layer: \"global\"`). Never save secrets or transient work logs.",
        annotations(
            title = "Remember Fact",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn remember(
        &self,
        Parameters(params): Parameters<RememberParams>,
    ) -> Result<CallToolResult, McpError> {
        let layer = match params
            .layer
            .as_deref()
            .map(MemoryScope::from_str)
            .transpose()
        {
            Ok(l) => l,
            Err(err) => return Ok(core_error_to_tool_result(MEMORY_TOOL_REMEMBER, &err)),
        };
        let op_id = format!("mcp-rem-{}", weftleaf_core::OperationId::new());
        let req = RememberRequest {
            title: params.title,
            description: params.description,
            body: params.body,
            layer,
            op_id: Some(op_id),
        };
        match self.send_scoped(ServiceRequest::Remember(req)).await {
            Ok(ServiceResponse::MemoryRemembered(resp)) => Ok(build_remember_result(&resp)),
            Ok(_) => Ok(core_error_to_tool_result(
                MEMORY_TOOL_REMEMBER,
                &CoreError::new(
                    ErrorCode::ProtocolMismatch,
                    "unexpected daemon response for remember",
                ),
            )),
            Err(err) => Ok(core_error_to_tool_result(MEMORY_TOOL_REMEMBER, &err)),
        }
    }

    #[tool(
        name = "update_memory",
        description = "Update an existing memory entry or move it between `project` and `global`. Requires the latest `rev` from `read_memory`.",
        annotations(
            title = "Update Memory",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn update_memory(
        &self,
        Parameters(params): Parameters<UpdateMemoryParams>,
    ) -> Result<CallToolResult, McpError> {
        let layer = match params
            .layer
            .as_deref()
            .map(MemoryScope::from_str)
            .transpose()
        {
            Ok(l) => l,
            Err(err) => return Ok(core_error_to_tool_result(MEMORY_TOOL_UPDATE, &err)),
        };
        let op_id = format!("mcp-upd-{}", weftleaf_core::OperationId::new());
        let req = UpdateMemoryRequest {
            id: params.id,
            rev: params.rev,
            title: params.title,
            description: params.description,
            body: params.body,
            layer,
            op_id: Some(op_id),
        };
        match self.send_scoped(ServiceRequest::UpdateMemory(req)).await {
            Ok(ServiceResponse::MemoryUpdated(resp)) => Ok(build_update_result(&resp)),
            Ok(_) => Ok(core_error_to_tool_result(
                MEMORY_TOOL_UPDATE,
                &CoreError::new(
                    ErrorCode::ProtocolMismatch,
                    "unexpected daemon response for update_memory",
                ),
            )),
            Err(err) => Ok(core_error_to_tool_result(MEMORY_TOOL_UPDATE, &err)),
        }
    }

    #[tool(
        name = "forget_memory",
        description = "Move an obsolete or merged memory entry to recoverable trash. Requires `rev` from `read_memory`.",
        annotations(
            title = "Forget Memory",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn forget_memory(
        &self,
        Parameters(params): Parameters<ForgetMemoryParams>,
    ) -> Result<CallToolResult, McpError> {
        let op_id = format!("mcp-fgt-{}", weftleaf_core::OperationId::new());
        let req = ForgetMemoryRequest {
            id: params.id,
            rev: params.rev,
            op_id: Some(op_id),
        };
        match self.send_scoped(ServiceRequest::ForgetMemory(req)).await {
            Ok(ServiceResponse::MemoryForgotten(resp)) => Ok(build_forget_result(&resp)),
            Ok(_) => Ok(core_error_to_tool_result(
                MEMORY_TOOL_FORGET,
                &CoreError::new(
                    ErrorCode::ProtocolMismatch,
                    "unexpected daemon response for forget_memory",
                ),
            )),
            Err(err) => Ok(core_error_to_tool_result(MEMORY_TOOL_FORGET, &err)),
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
        eprintln!(
            "weftleaf mcp: initialize client_slug={} host={}/{} negotiated_protocol={}",
            self.client_slug,
            request.client_info.name,
            request.client_info.version,
            result.protocol_version
        );
        Ok(result)
    }

    async fn on_initialized(&self, context: NotificationContext<RoleServer>) {
        self.sync_project_from_peer(&context.peer).await;
    }

    async fn on_roots_list_changed(&self, context: NotificationContext<RoleServer>) {
        self.sync_project_from_peer(&context.peer).await;
    }
}

// ── File URI Decoding & Result Rendering ─────────────────────────────────────

fn file_uri_to_local_path(uri: &str) -> Option<String> {
    let rest = uri.trim().strip_prefix("file://")?;
    let path_part = if let Some(after_local) = rest.strip_prefix("localhost/") {
        format!("/{after_local}")
    } else {
        rest.to_string()
    };
    let decoded = percent_decode(&path_part);
    #[cfg(windows)]
    {
        // Convert `/E:/code/repo` -> `E:\code\repo`
        let bytes = decoded.as_bytes();
        if bytes.len() >= 3
            && bytes[0] == b'/'
            && bytes[1].is_ascii_alphabetic()
            && bytes[2] == b':'
        {
            return Some(decoded[1..].replace('/', "\\"));
        }
        Some(decoded.replace('/', "\\"))
    }
    #[cfg(not(windows))]
    {
        Some(decoded)
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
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

fn core_error_to_tool_result(tool: &str, err: &CoreError) -> CallToolResult {
    let payload = json!({
        "tool": tool,
        "error_code": err.code.to_string(),
        "message": err.message,
        "recoverable": err.recoverable,
    });
    let mut res = CallToolResult::structured_error(payload);
    res.content = vec![ContentBlock::text(format!(
        "[{}] {}",
        err.code, err.message
    ))];
    res
}

fn build_list_result(resp: &ListMemoriesResponse) -> CallToolResult {
    let mut lines = Vec::new();
    match &resp.project_name {
        Some(name) => lines.push(format!(
            "Project memory ({name}) [{} entries]:",
            resp.project_total
        )),
        None => {
            let reason = resp
                .project_unresolved_reason
                .as_deref()
                .unwrap_or("global-only mode");
            lines.push(format!("Project memory: (unavailable — {reason})"));
        }
    }

    let proj_items: Vec<_> = resp
        .items
        .iter()
        .filter(|i| i.layer == MemoryScope::Project)
        .collect();
    if proj_items.is_empty() && resp.project_name.is_some() {
        lines.push("(none yet)".to_string());
    }
    for item in proj_items {
        let lock = if item.protected { " [protected]" } else { "" };
        let desc = if item.description.is_empty() {
            String::new()
        } else {
            format!(": {}", item.description)
        };
        lines.push(format!("- [{}] {}{}{}", item.id, item.title, desc, lock));
        if let Some(ref ex) = item.excerpt {
            lines.push(format!("  > {ex}"));
        }
    }
    if resp.project_omitted > 0 {
        lines.push(format!(
            "({} more project entries omitted)",
            resp.project_omitted
        ));
    }

    lines.push(String::new());
    lines.push(format!(
        "Global memory (about the user) [{} entries]:",
        resp.global_total
    ));
    let glob_items: Vec<_> = resp
        .items
        .iter()
        .filter(|i| i.layer == MemoryScope::Global)
        .collect();
    if glob_items.is_empty() {
        lines.push("(none yet)".to_string());
    }
    for item in glob_items {
        let lock = if item.protected { " [protected]" } else { "" };
        let desc = if item.description.is_empty() {
            String::new()
        } else {
            format!(": {}", item.description)
        };
        lines.push(format!("- [{}] {}{}{}", item.id, item.title, desc, lock));
        if let Some(ref ex) = item.excerpt {
            lines.push(format!("  > {ex}"));
        }
    }
    if resp.global_omitted > 0 {
        lines.push(format!(
            "({} more global entries omitted)",
            resp.global_omitted
        ));
    }
    if let Some(ref next) = resp.next_cursor {
        lines.push(format!("next_cursor: {next}"));
    }

    let mut res = CallToolResult::structured(serde_json::to_value(resp).unwrap_or(json!({})));
    res.content = vec![ContentBlock::text(lines.join("\n"))];
    res
}

fn build_read_result(resp: &ReadMemoryResponse) -> CallToolResult {
    let mut lines = vec![format!(
        "[{}] {} (layer: {}, rev: {}, author: {}{})",
        resp.id,
        resp.title,
        resp.layer,
        resp.rev,
        resp.author,
        if resp.protected { ", protected" } else { "" }
    )];
    if !resp.description.is_empty() {
        lines.push(format!("Summary: {}", resp.description));
    }
    lines.push(String::new());
    lines.push(resp.body.clone());
    if resp.truncated {
        lines.push("\n(truncated by max_output_bytes)".to_string());
    }

    let mut res = CallToolResult::structured(serde_json::to_value(resp).unwrap_or(json!({})));
    res.content = vec![ContentBlock::text(lines.join("\n"))];
    res
}

fn build_remember_result(resp: &RememberResponse) -> CallToolResult {
    let mut text = if resp.deduplicated {
        format!(
            "Already saved in {} memory as {} (rev {}).",
            resp.layer, resp.id, resp.rev
        )
    } else {
        format!(
            "Saved to {} memory as {} (rev {}). The user can inspect or undo it in Weftleaf.",
            resp.layer, resp.id, resp.rev
        )
    };
    if !resp.similar_hints.is_empty() {
        text.push_str("\nSimilar existing entries (consider merging if overlapping):");
        for h in &resp.similar_hints {
            text.push_str(&format!("\n- [{}] {} ({})", h.id, h.title, h.layer));
        }
    }

    let mut res = CallToolResult::structured(serde_json::to_value(resp).unwrap_or(json!({})));
    res.content = vec![ContentBlock::text(text)];
    res
}

fn build_update_result(resp: &UpdateMemoryResponse) -> CallToolResult {
    let text = if resp.moved {
        format!(
            "Updated and moved {} to {} memory (rev {}).",
            resp.id, resp.layer, resp.rev
        )
    } else {
        format!(
            "Updated {} in {} memory (rev {}).",
            resp.id, resp.layer, resp.rev
        )
    };
    let mut res = CallToolResult::structured(serde_json::to_value(resp).unwrap_or(json!({})));
    res.content = vec![ContentBlock::text(text)];
    res
}

fn build_forget_result(resp: &ForgetMemoryResponse) -> CallToolResult {
    let text = format!(
        "Moved {} ({}) from {} memory to recoverable trash.",
        resp.id, resp.title, resp.layer
    );
    let mut res = CallToolResult::structured(serde_json::to_value(resp).unwrap_or(json!({})));
    res.content = vec![ContentBlock::text(text)];
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_windows_file_uris_cleanly() {
        #[cfg(windows)]
        {
            assert_eq!(
                file_uri_to_local_path("file:///E:/code/My%20Repo"),
                Some(r"E:\code\My Repo".to_string())
            );
            assert_eq!(
                file_uri_to_local_path("file://localhost/E:/code/WeftLeaf"),
                Some(r"E:\code\WeftLeaf".to_string())
            );
        }
        assert_eq!(file_uri_to_local_path("https://example.com/a"), None);
    }
}

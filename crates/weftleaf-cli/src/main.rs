mod inbox_cmd;
mod mcp_bridge;
mod memory_cmd;
mod sync_cmd;
mod webdav_backup_cmd;

use std::path::PathBuf;
use std::process::ExitCode;
use std::str::FromStr;
use std::time::Duration;

use clap::{Parser, Subcommand};
use weftleaf_core::{DiagnosticsReport, SearchNotesRequest, VaultId, VaultKind};
use weftleaf_protocol::{
    ClientKind, IpcClient, PROTOCOL_MAJOR_VERSION, ProfilePaths, ensure_daemon,
    try_connect_existing,
};

use crate::inbox_cmd::InboxCommands;
use crate::mcp_bridge::McpCommands;
use crate::memory_cmd::{AgentCommands, ClientCommands, MemoryCommands, VaultCommands};
use crate::sync_cmd::SyncCommands;
use crate::webdav_backup_cmd::{BackupCommands, WebDavCommands};

#[derive(Debug, Parser)]
#[command(name = "weftleaf-cli", version, about = "Weftleaf command-line client")]
struct Cli {
    /// Isolated profile directory matching weftleafd and weftleaf.
    #[arg(long, global = true)]
    profile_dir: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Query live daemon status over local IPC (starts weftleafd if needed).
    Status {
        /// Emit structured JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Gracefully stop the running background weftleafd service (and remove its tray icon).
    Stop {
        /// Emit structured JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Emit controlled diagnostic information about platform, profile, and daemon connectivity.
    Diagnostics {
        /// Emit structured JSON output.
        #[arg(long)]
        json: bool,
        /// Do not auto-start the daemon if it is currently stopped.
        #[arg(long)]
        no_start: bool,
    },
    /// List vaults registered in persistent state.sqlite.
    Vaults {
        /// Emit structured JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Manage derived search/link indexes (`profile/index.sqlite`) without touching persistent state.
    Index {
        #[command(subcommand)]
        action: IndexCommands,
    },
    /// Run local FTS5 + CJK/symbol lexical search against a vault via weftleafd.
    Search {
        /// Vault UUID (or vault directory path to open/resolve).
        #[arg(long)]
        vault: String,
        /// Search query text (treated safely as literal text, never raw FTS5 syntax).
        query: String,
        /// Optional tag filter.
        #[arg(long)]
        tag: Option<String>,
        /// Max results per page (default 20, max 50).
        #[arg(long)]
        limit: Option<usize>,
        /// Pagination cursor from a previous response.
        #[arg(long)]
        cursor: Option<String>,
        /// Emit structured JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Create, open, or remove Notes vaults.
    Vault {
        #[command(subcommand)]
        action: VaultCommands,
    },
    /// Manage revocable external MCP clients.
    Client {
        #[command(subcommand)]
        action: ClientCommands,
    },
    /// Manage the unified two-layer AI memory bank, authorized dev roots, trash, and undo.
    Memory {
        #[command(subcommand)]
        action: MemoryCommands,
    },
    /// Scoped Agent CLI using the same 5-tool contract as MCP (`--client <slug>`).
    Agent {
        /// AI client slug (e.g. `codex`).
        #[arg(long)]
        client: String,
        /// Optional explicit client token override (defaults to local profile credential file).
        #[arg(long)]
        token: Option<String>,
        /// Optional explicit project root directory.
        #[arg(long)]
        project_root: Option<PathBuf>,
        #[command(subcommand)]
        action: AgentCommands,
    },
    /// Official rmcp stdio MCP bridge (`weftleaf-cli mcp serve --client <slug>`).
    Mcp {
        #[command(subcommand)]
        action: McpCommands,
    },
    /// Manage cloud sync pairing, manual sync, pause/resume, and attachment cache via weftleafd.
    Sync {
        #[command(subcommand)]
        action: SyncCommands,
    },
    /// Capture or list offline fleeting-thought inbox notes via weftleafd.
    Inbox {
        #[command(subcommand)]
        action: InboxCommands,
    },
    /// Configure and run WebDAV bi-directional vault sync via weftleafd.
    Webdav {
        #[command(subcommand)]
        action: WebDavCommands,
    },
    /// Create, schedule, list, delete, and safely restore local or WebDAV vault backups via weftleafd.
    Backup {
        #[command(subcommand)]
        action: BackupCommands,
    },
}

#[derive(Debug, Subcommand)]
enum IndexCommands {
    /// Rebuild ONLY the derived index for a vault (preserves state.sqlite, files, and recoveries).
    Rebuild {
        /// Vault UUID (or vault directory path to open/resolve).
        #[arg(long)]
        vault: String,
        /// Emit structured JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Show derived index freshness, generation, and counts.
    Status {
        /// Optional vault UUID to scope counts.
        #[arg(long)]
        vault: Option<String>,
        /// Emit structured JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Trigger an incremental scan for a vault.
    Scan {
        /// Vault UUID (or vault directory path to open/resolve).
        #[arg(long)]
        vault: String,
        /// Emit structured JSON output.
        #[arg(long)]
        json: bool,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let profile = match ProfilePaths::resolve(cli.profile_dir.as_deref()) {
        Ok(p) => p,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::FAILURE;
        }
    };

    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("error: failed to initialize async runtime: {err}");
            return ExitCode::FAILURE;
        }
    };

    rt.block_on(async move {
        match cli.command {
            Commands::Status { json } => run_status(&profile, json).await,
            Commands::Stop { json } => run_stop(&profile, json).await,
            Commands::Diagnostics { json, no_start } => {
                run_diagnostics(&profile, json, no_start).await
            }
            Commands::Vaults { json } => run_vaults(&profile, json).await,
            Commands::Index { action } => match action {
                IndexCommands::Rebuild { vault, json } => {
                    run_index_rebuild(&profile, &vault, json).await
                }
                IndexCommands::Status { vault, json } => {
                    run_index_status(&profile, vault.as_deref(), json).await
                }
                IndexCommands::Scan { vault, json } => run_index_scan(&profile, &vault, json).await,
            },
            Commands::Search {
                vault,
                query,
                tag,
                limit,
                cursor,
                json,
            } => run_search(&profile, &vault, query, tag, limit, cursor, json).await,
            Commands::Vault { action } => memory_cmd::run_vault_cmd(&profile, action).await,
            Commands::Client { action } => memory_cmd::run_client_cmd(&profile, action).await,
            Commands::Memory { action } => memory_cmd::run_memory_cmd(&profile, action).await,
            Commands::Agent {
                client,
                token,
                project_root,
                action,
            } => {
                memory_cmd::run_agent_cmd(&profile, &client, token.as_deref(), project_root, action)
                    .await
            }
            Commands::Mcp { action } => mcp_bridge::run_mcp_cmd(&profile, action).await,
            Commands::Sync { action } => sync_cmd::run_sync_cmd(&profile, action).await,
            Commands::Inbox { action } => inbox_cmd::run_inbox_cmd(&profile, action).await,
            Commands::Webdav { action } => {
                webdav_backup_cmd::run_webdav_cmd(&profile, action).await
            }
            Commands::Backup { action } => {
                webdav_backup_cmd::run_backup_cmd(&profile, action).await
            }
        }
    })
}

pub(crate) async fn connect_cli(profile: &ProfilePaths) -> Result<IpcClient, ExitCode> {
    match ensure_daemon(
        profile,
        ClientKind::Cli,
        env!("CARGO_PKG_VERSION"),
        Duration::from_secs(5),
    )
    .await
    {
        Ok(c) => Ok(c.client),
        Err(err) => {
            eprintln!("error: {err}");
            Err(ExitCode::FAILURE)
        }
    }
}

pub(crate) async fn resolve_vault_arg(
    client: &mut IpcClient,
    raw: &str,
) -> Result<VaultId, ExitCode> {
    if let Ok(id) = VaultId::from_str(raw.trim()) {
        return Ok(id);
    }
    let path = std::path::Path::new(raw);
    if path.is_dir() {
        match client.open_vault(raw.to_string()).await {
            Ok(summary) => return Ok(summary.vault_id),
            Err(err) => {
                eprintln!("error: failed to open vault `{raw}`: {err}");
                return Err(ExitCode::FAILURE);
            }
        }
    }
    eprintln!("error: `{raw}` is neither a valid VaultId UUID nor an existing vault directory");
    Err(ExitCode::FAILURE)
}

async fn run_status(profile: &ProfilePaths, json: bool) -> ExitCode {
    let mut client = match connect_cli(profile).await {
        Ok(c) => c,
        Err(code) => return code,
    };

    match client.get_status().await {
        Ok(status) => {
            if json {
                return print_json_result(serde_json::to_string_pretty(&status));
            }
            println!("Weftleaf Daemon Status");
            println!("  version:            {}", status.version);
            println!("  protocol_version:   {}", status.protocol_version);
            println!("  instance_id:        {}", status.daemon_instance_id);
            println!("  pid:                {}", status.pid);
            println!("  uptime_secs:        {}", status.uptime_secs);
            println!("  active_clients:     {}", status.active_clients);
            println!("  pending_operations: {}", status.pending_operations);
            println!("  idle_shutdown_secs: {}", status.idle_shutdown_secs);
            println!("  tray_active:        {}", status.tray_active);
            println!("  index_state:        {}", status.index_state);
            println!("  index_generation:   {}", status.index_generation);
            println!("  indexed_sources:    {}", status.indexed_sources);
            println!("  pending_index_jobs: {}", status.pending_index_jobs);
            println!("  profile_dir:        {}", status.profile_dir);
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

async fn run_stop(profile: &ProfilePaths, json: bool) -> ExitCode {
    match try_connect_existing(profile, ClientKind::Cli, env!("CARGO_PKG_VERSION")).await {
        Ok(Some(mut connected)) => match connected.client.shutdown_daemon().await {
            Ok(()) => {
                if json {
                    return print_json_result(serde_json::to_string_pretty(&serde_json::json!({
                        "stopped": true,
                        "already_stopped": false,
                    })));
                }
                println!("weftleafd shutdown scheduled");
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("error: failed to stop weftleafd: {err}");
                ExitCode::FAILURE
            }
        },
        Ok(None) => {
            if json {
                return print_json_result(serde_json::to_string_pretty(&serde_json::json!({
                    "stopped": true,
                    "already_stopped": true,
                })));
            }
            println!("weftleafd is not running");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("error: failed to connect to weftleafd: {err}");
            ExitCode::FAILURE
        }
    }
}

async fn run_diagnostics(profile: &ProfilePaths, json: bool, no_start: bool) -> ExitCode {
    let mut warnings = Vec::new();
    let conn_result = if no_start {
        try_connect_existing(profile, ClientKind::Cli, env!("CARGO_PKG_VERSION")).await
    } else {
        ensure_daemon(
            profile,
            ClientKind::Cli,
            env!("CARGO_PKG_VERSION"),
            Duration::from_secs(5),
        )
        .await
        .map(Some)
    };

    let report = match conn_result {
        Ok(Some(mut connected)) => match connected.client.get_diagnostics().await {
            Ok(diag) => diag,
            Err(err) => {
                warnings.push(format!("daemon diagnostics request failed: {err}"));
                offline_diagnostics(profile, warnings)
            }
        },
        Ok(None) => {
            warnings.push("daemon is not running (--no-start specified)".to_string());
            offline_diagnostics(profile, warnings)
        }
        Err(err) => {
            warnings.push(format!("unable to connect to daemon: {err}"));
            offline_diagnostics(profile, warnings)
        }
    };

    if json {
        return print_json_result(serde_json::to_string_pretty(&report));
    }

    println!("Weftleaf Diagnostics");
    println!("  app_version:      {}", report.app_version);
    println!("  protocol_version: {}", report.protocol_version);
    println!("  platform:         {}/{}", report.platform, report.arch);
    println!("  profile_dir:      {}", report.profile_dir);
    println!("  pipe_name:        {}", report.pipe_name);
    println!("  daemon_connected: {}", report.daemon_connected);
    if let Some(v) = report.state_db_schema_version {
        println!("  state_db_schema:  v{v}");
    }
    if let Some(v) = report.index_db_schema_version {
        println!("  index_db_schema:  v{v}");
    }
    if let Some(status) = &report.daemon_status {
        println!("  daemon_pid:       {}", status.pid);
        println!("  daemon_instance:  {}", status.daemon_instance_id);
        println!(
            "  index_state:      {} (gen {}, {} sources)",
            status.index_state, status.index_generation, status.indexed_sources
        );
    }
    for w in &report.recoverable_warnings {
        println!("  warning:          {w}");
    }

    ExitCode::SUCCESS
}

async fn run_vaults(profile: &ProfilePaths, json: bool) -> ExitCode {
    let mut client = match connect_cli(profile).await {
        Ok(c) => c,
        Err(code) => return code,
    };

    match client.list_vaults().await {
        Ok(vaults) => {
            if json {
                return print_json_result(serde_json::to_string_pretty(&vaults));
            }
            if vaults.is_empty() {
                println!("No vaults registered yet.");
            } else {
                for v in vaults {
                    let avail = if v.available { "available" } else { "missing" };
                    let domain = match (v.kind, v.memory_scope) {
                        (VaultKind::Notes, _) => "notes".to_string(),
                        (VaultKind::Memory, Some(s)) => format!("memory/{s}"),
                        (VaultKind::Memory, None) => "memory".to_string(),
                    };
                    println!(
                        "{}  [{}|{}]  {}  ({})",
                        v.vault_id, domain, avail, v.display_name, v.root_path
                    );
                }
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

async fn run_index_rebuild(profile: &ProfilePaths, vault_arg: &str, json: bool) -> ExitCode {
    let mut client = match connect_cli(profile).await {
        Ok(c) => c,
        Err(code) => return code,
    };
    let vault_id = match resolve_vault_arg(&mut client, vault_arg).await {
        Ok(id) => id,
        Err(code) => return code,
    };

    match client.rebuild_index(vault_id).await {
        Ok(report) => {
            if json {
                return print_json_result(serde_json::to_string_pretty(&report));
            }
            println!("Derived index rebuilt for vault {}", report.vault_id);
            println!("  generation:    {}", report.generation);
            println!("  indexed_files: {}", report.indexed_files);
            println!("  skipped_files: {}", report.skipped_files);
            println!("  failed_files:  {}", report.failed_files);
            println!("  total_chunks:  {}", report.total_chunks);
            println!("  total_links:   {}", report.total_links);
            println!("  total_tags:    {}", report.total_tags);
            println!("  elapsed_ms:    {} ms", report.elapsed_ms);
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

async fn run_index_status(profile: &ProfilePaths, vault_arg: Option<&str>, json: bool) -> ExitCode {
    let mut client = match connect_cli(profile).await {
        Ok(c) => c,
        Err(code) => return code,
    };
    let vault_id = match vault_arg {
        Some(raw) => match resolve_vault_arg(&mut client, raw).await {
            Ok(id) => Some(id),
            Err(code) => return code,
        },
        None => None,
    };

    match client.get_index_status(vault_id).await {
        Ok(status) => {
            if json {
                return print_json_result(serde_json::to_string_pretty(&status));
            }
            println!("Weftleaf Index Status");
            println!("  state:           {}", status.state);
            println!("  generation:      {}", status.generation);
            println!("  schema_version:  v{}", status.index_schema_version);
            println!("  indexed_sources: {}", status.indexed_sources);
            println!("  total_chunks:    {}", status.total_chunks);
            println!("  total_links:     {}", status.total_links);
            println!("  total_tags:      {}", status.total_tags);
            println!("  pending_jobs:    {}", status.pending_jobs);
            if let Some(err) = &status.last_error {
                println!("  last_error:      {err}");
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

async fn run_index_scan(profile: &ProfilePaths, vault_arg: &str, json: bool) -> ExitCode {
    let mut client = match connect_cli(profile).await {
        Ok(c) => c,
        Err(code) => return code,
    };
    let vault_id = match resolve_vault_arg(&mut client, vault_arg).await {
        Ok(id) => id,
        Err(code) => return code,
    };

    match client.trigger_index_scan(vault_id).await {
        Ok(vid) => {
            if json {
                return print_json_result(serde_json::to_string_pretty(&serde_json::json!({
                    "vault_id": vid,
                    "status": "queued"
                })));
            }
            println!("Incremental index scan queued for vault {vid}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

async fn run_search(
    profile: &ProfilePaths,
    vault_arg: &str,
    query: String,
    tag_filter: Option<String>,
    limit: Option<usize>,
    cursor: Option<String>,
    json: bool,
) -> ExitCode {
    let mut client = match connect_cli(profile).await {
        Ok(c) => c,
        Err(code) => return code,
    };
    let vault_id = match resolve_vault_arg(&mut client, vault_arg).await {
        Ok(id) => id,
        Err(code) => return code,
    };

    match client
        .search_notes(SearchNotesRequest {
            vault_id,
            query,
            tag_filter,
            limit,
            cursor,
        })
        .await
    {
        Ok(resp) => {
            if json {
                return print_json_result(serde_json::to_string_pretty(&resp));
            }
            println!(
                "Found {} hit(s) [gen {}, freshness {}]",
                resp.total_hits, resp.index_generation, resp.freshness
            );
            for (i, hit) in resp.hits.iter().enumerate() {
                let heading_suffix = if hit.heading_path.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", hit.heading_path.join(" > "))
                };
                println!(
                    "{}. {} [L{}-L{}]{}",
                    i + 1,
                    hit.relative_path,
                    hit.range.start_line,
                    hit.range.end_line,
                    heading_suffix
                );
                println!("   {}", hit.snippet.replace('\n', " "));
            }
            if let Some(next) = &resp.next_cursor {
                println!("next_cursor: {next}");
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

pub(crate) fn print_json_result(res: Result<String, serde_json::Error>) -> ExitCode {
    match res {
        Ok(out) => {
            println!("{out}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("error: failed to format JSON output: {err}");
            ExitCode::FAILURE
        }
    }
}

fn offline_diagnostics(profile: &ProfilePaths, warnings: Vec<String>) -> DiagnosticsReport {
    DiagnosticsReport {
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        protocol_version: PROTOCOL_MAJOR_VERSION,
        platform: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        profile_dir: profile.profile_dir.to_string_lossy().into_owned(),
        pipe_name: profile.pipe_name.clone(),
        daemon_connected: false,
        daemon_status: None,
        state_db_schema_version: None,
        index_db_schema_version: None,
        index_generation: None,
        index_state: None,
        recoverable_warnings: warnings,
    }
}

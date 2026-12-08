//! Clean CLI subcommands for unified two-layer AI memory management and scoped Agent access.

use std::path::PathBuf;
use std::process::ExitCode;
use std::str::FromStr;
use std::time::Duration;

use clap::Subcommand;
use weftleaf_core::{
    ActivityId, AiClientPreset, ClientId, ConfigureMemoryStorageRequest, CreateAiClientRequest,
    CreateVaultRequest, ForgetMemoryRequest, ListMemoriesRequest, ListMemoryEntriesRequest,
    MemoryId, MemoryScope, MoveMemoryRequest, ProjectId, ReadMemoryRequest, RememberRequest,
    ResolveSessionProjectRequest, SetMemoryProtectedRequest, UpdateMemoryRequest, VaultId,
    VaultKind, build_standard_mcp_config, normalize_client_slug,
};
use weftleaf_protocol::{ClientKind, ProfilePaths, ensure_daemon_with_client};

use crate::{connect_cli, print_json_result};

#[derive(Debug, Subcommand)]
pub enum VaultCommands {
    /// Create a new ordinary Markdown Notes vault.
    Create {
        #[arg(long)]
        parent: PathBuf,
        #[arg(long)]
        name: String,
        #[arg(long)]
        json: bool,
    },
    /// Open/register an existing Notes directory.
    Open {
        #[arg(long)]
        path: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Unregister/deactivate a vault without deleting files on disk.
    Remove {
        #[arg(long)]
        vault: String,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum ClientCommands {
    /// Add a revocable external MCP client and print its standard MCP (stdio) JSON config.
    Add {
        /// Legacy preset flag kept for backward compatibility (defaults to standard `generic`).
        #[arg(long, default_value = "generic")]
        preset: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        slug: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// List registered AI clients and their last active project/call timestamp.
    List {
        #[arg(long)]
        json: bool,
    },
    /// Revoke an AI client credential immediately.
    Revoke {
        #[arg(long)]
        client_id: String,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum MemoryCommands {
    /// Show memory bank status, switch state, authorized dev roots, and partitions.
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Enable external AI access to the memory bank.
    Enable {
        #[arg(long)]
        json: bool,
    },
    /// Disable external AI access immediately (local desktop editing stays available).
    Disable {
        #[arg(long)]
        json: bool,
    },
    /// Configure unified memory bank root directory.
    Storage {
        #[arg(long, conflicts_with = "reset")]
        set_root: Option<PathBuf>,
        #[arg(long, conflicts_with = "set_root")]
        reset: bool,
        #[arg(long)]
        json: bool,
    },
    /// Manage authorized development root directories for automatic project memory detection.
    Roots {
        #[command(subcommand)]
        action: RootsCommands,
    },
    /// List memory entries in the unified bank.
    List {
        #[arg(long)]
        scope: Option<String>,
        #[arg(long)]
        trashed: bool,
        #[arg(long)]
        query: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Toggle explicit AI protection lock on a memory entry.
    Protect {
        #[arg(long)]
        memory: String,
        #[arg(long, conflicts_with = "off")]
        on: bool,
        #[arg(long, conflicts_with = "on")]
        off: bool,
        #[arg(long)]
        json: bool,
    },
    /// Move a memory entry between global and a project partition (preserves ID and history).
    Move {
        #[arg(long)]
        memory: String,
        #[arg(long)]
        scope: String,
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Move a memory entry into the recoverable trash.
    Trash {
        #[arg(long)]
        memory: String,
        #[arg(long)]
        json: bool,
    },
    /// Restore a memory entry from the trash.
    Restore {
        #[arg(long)]
        memory: String,
        #[arg(long)]
        json: bool,
    },
    /// Permanently purge a memory entry and its snapshots.
    Purge {
        #[arg(long)]
        memory: String,
        #[arg(long)]
        json: bool,
    },
    /// Show recent memory change activities.
    Activities {
        #[arg(long, default_value_t = 30)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// Undo a recent memory activity if the entry has not changed since.
    Undo {
        #[arg(long)]
        activity: String,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum RootsCommands {
    List {
        #[arg(long)]
        json: bool,
    },
    Add {
        path: PathBuf,
        #[arg(long)]
        json: bool,
    },
    Remove {
        path: PathBuf,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum AgentCommands {
    /// List or search memories visible to the current session.
    List {
        #[arg(long)]
        layer: Option<String>,
        #[arg(long)]
        query: Option<String>,
        #[arg(long)]
        cursor: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Read one memory entry in full with its current `rev` token.
    Read {
        id: String,
        #[arg(long)]
        json: bool,
    },
    /// Save a new durable fact to project (default) or global memory.
    Remember {
        #[arg(long)]
        title: String,
        #[arg(long)]
        description: String,
        #[arg(long)]
        body: String,
        #[arg(long)]
        layer: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Update an existing memory entry or move it across layers.
    Update {
        #[arg(long)]
        id: String,
        #[arg(long)]
        rev: String,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        description: Option<String>,
        #[arg(long)]
        body: Option<String>,
        #[arg(long)]
        layer: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Move an obsolete memory entry to recoverable trash.
    Forget {
        #[arg(long)]
        id: String,
        #[arg(long)]
        rev: String,
        #[arg(long)]
        json: bool,
    },
}

pub async fn run_vault_cmd(profile: &ProfilePaths, action: VaultCommands) -> ExitCode {
    let mut client = match connect_cli(profile).await {
        Ok(c) => c,
        Err(code) => return code,
    };
    match action {
        VaultCommands::Create { parent, name, json } => {
            let req = CreateVaultRequest {
                parent_dir: parent.to_string_lossy().into_owned(),
                name,
                kind: VaultKind::Notes,
                memory_scope: None,
            };
            match client.create_vault(req).await {
                Ok(v) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&v));
                    }
                    println!("Created vault {} ({})", v.display_name, v.root_path);
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        VaultCommands::Open { path, json } => {
            match client.open_vault(path.to_string_lossy().into_owned()).await {
                Ok(v) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&v));
                    }
                    println!("Opened vault {} ({})", v.display_name, v.root_path);
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        VaultCommands::Remove { vault, json } => {
            let Ok(vault_id) = VaultId::from_str(vault.trim()) else {
                eprintln!("error: invalid vault UUID `{vault}`");
                return ExitCode::FAILURE;
            };
            match client.remove_vault(vault_id).await {
                Ok(_) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(
                            &serde_json::json!({ "removed": true, "vault_id": vault_id }),
                        ));
                    }
                    println!("Removed vault {vault_id}");
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
    }
}

pub async fn run_client_cmd(profile: &ProfilePaths, action: ClientCommands) -> ExitCode {
    let mut client = match connect_cli(profile).await {
        Ok(c) => c,
        Err(code) => return code,
    };
    match action {
        ClientCommands::Add {
            preset,
            name,
            slug,
            json,
        } => {
            let parsed_preset = match AiClientPreset::from_str(&preset) {
                Ok(p) => p,
                Err(err) => {
                    eprintln!("error: {err}");
                    return ExitCode::FAILURE;
                }
            };
            match client
                .create_ai_client(CreateAiClientRequest {
                    preset: parsed_preset,
                    display_name: name,
                    slug,
                })
                .await
            {
                Ok(created) => {
                    if let Err(err) =
                        profile.save_client_token(&created.client.slug, &created.raw_token)
                    {
                        eprintln!("error: created client but failed to save local token: {err}");
                        return ExitCode::FAILURE;
                    }
                    let cli_exe = std::env::current_exe()
                        .ok()
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "weftleaf-cli".to_string());
                    let custom_profile = detect_custom_profile_arg(&profile.profile_dir);
                    let mcp_config = build_standard_mcp_config(
                        &cli_exe,
                        &created.client.slug,
                        custom_profile.as_deref(),
                    );
                    let snippet = mcp_config.to_mcp_servers_json();
                    if json {
                        return print_json_result(serde_json::to_string_pretty(
                            &serde_json::json!({
                                "client": created.client,
                                "mcp_config": mcp_config,
                                "snippet": snippet,
                            }),
                        ));
                    }
                    println!(
                        "Added MCP client `{}` ({}) [slug: {}]",
                        created.client.display_name, created.client.client_id, created.client.slug
                    );
                    println!("\n标准 MCP 配置 (stdio):\n{snippet}");
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        ClientCommands::List { json } => match client.list_ai_clients().await {
            Ok(list) => {
                if json {
                    return print_json_result(serde_json::to_string_pretty(&list));
                }
                if list.is_empty() {
                    println!("No AI clients configured.");
                } else {
                    for c in list {
                        let proj = c.last_project_name.as_deref().unwrap_or("—");
                        println!(
                            "{}  [{} | {}]  {}  (last project: {})",
                            c.client_id,
                            c.slug,
                            c.status.as_str(),
                            c.display_name,
                            proj
                        );
                    }
                }
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::FAILURE
            }
        },
        ClientCommands::Revoke { client_id, json } => {
            let Ok(cid) = ClientId::from_str(client_id.trim()) else {
                eprintln!("error: invalid client UUID `{client_id}`");
                return ExitCode::FAILURE;
            };
            match client.revoke_ai_client(cid).await {
                Ok(revoked) => {
                    profile.remove_client_token(&revoked.slug);
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&revoked));
                    }
                    println!(
                        "Revoked AI client `{}` ({})",
                        revoked.display_name, revoked.slug
                    );
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
    }
}

pub async fn run_memory_cmd(profile: &ProfilePaths, action: MemoryCommands) -> ExitCode {
    let mut client = match connect_cli(profile).await {
        Ok(c) => c,
        Err(code) => return code,
    };
    match action {
        MemoryCommands::Status { json } => match client.get_memory_storage_status().await {
            Ok(status) => {
                if json {
                    return print_json_result(serde_json::to_string_pretty(&status));
                }
                println!("Weftleaf Memory Bank");
                println!("  enabled:       {}", status.memory_enabled);
                println!(
                    "  root_path:     {} ({})",
                    status.root_path,
                    if status.is_default {
                        "default"
                    } else {
                        "custom"
                    }
                );
                println!(
                    "  allowed_roots: {}",
                    if status.allowed_project_roots.is_empty() {
                        "(none)".to_string()
                    } else {
                        status.allowed_project_roots.join(", ")
                    }
                );
                println!("  projects:      {}", status.project_vaults.len());
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::FAILURE
            }
        },
        MemoryCommands::Enable { json } | MemoryCommands::Disable { json } => {
            let enabled = matches!(action, MemoryCommands::Enable { .. });
            match client
                .configure_memory_storage(ConfigureMemoryStorageRequest {
                    root_dir: None,
                    memory_enabled: Some(enabled),
                    allowed_project_roots: None,
                })
                .await
            {
                Ok(status) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&status));
                    }
                    println!(
                        "External AI memory access: {}",
                        if status.memory_enabled {
                            "enabled"
                        } else {
                            "disabled"
                        }
                    );
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        MemoryCommands::Storage {
            set_root,
            reset,
            json,
        } => {
            let root_dir = if reset {
                Some(None)
            } else {
                set_root.map(|p| Some(p.to_string_lossy().into_owned()))
            };
            let res = if root_dir.is_some() {
                client
                    .configure_memory_storage(ConfigureMemoryStorageRequest {
                        root_dir,
                        memory_enabled: None,
                        allowed_project_roots: None,
                    })
                    .await
            } else {
                client.get_memory_storage_status().await
            };
            match res {
                Ok(status) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&status));
                    }
                    println!("Memory root: {}", status.root_path);
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        MemoryCommands::Roots { action } => match action {
            RootsCommands::List { json } => match client.get_memory_storage_status().await {
                Ok(status) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(
                            &status.allowed_project_roots,
                        ));
                    }
                    for r in status.allowed_project_roots {
                        println!("{r}");
                    }
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            },
            RootsCommands::Add { path, json } => {
                let mut status = match client.get_memory_storage_status().await {
                    Ok(s) => s,
                    Err(err) => {
                        eprintln!("error: {err}");
                        return ExitCode::FAILURE;
                    }
                };
                status
                    .allowed_project_roots
                    .push(path.to_string_lossy().into_owned());
                match client
                    .configure_memory_storage(ConfigureMemoryStorageRequest {
                        root_dir: None,
                        memory_enabled: None,
                        allowed_project_roots: Some(status.allowed_project_roots),
                    })
                    .await
                {
                    Ok(updated) => {
                        if json {
                            return print_json_result(serde_json::to_string_pretty(
                                &updated.allowed_project_roots,
                            ));
                        }
                        println!(
                            "Authorized dev roots: {}",
                            updated.allowed_project_roots.join(", ")
                        );
                        ExitCode::SUCCESS
                    }
                    Err(err) => {
                        eprintln!("error: {err}");
                        ExitCode::FAILURE
                    }
                }
            }
            RootsCommands::Remove { path, json } => {
                let mut status = match client.get_memory_storage_status().await {
                    Ok(s) => s,
                    Err(err) => {
                        eprintln!("error: {err}");
                        return ExitCode::FAILURE;
                    }
                };
                let target = path
                    .to_string_lossy()
                    .replace('\\', "/")
                    .to_ascii_lowercase();
                status.allowed_project_roots.retain(|r| {
                    r.replace('\\', "/")
                        .trim_end_matches('/')
                        .to_ascii_lowercase()
                        != target.trim_end_matches('/')
                });
                match client
                    .configure_memory_storage(ConfigureMemoryStorageRequest {
                        root_dir: None,
                        memory_enabled: None,
                        allowed_project_roots: Some(status.allowed_project_roots),
                    })
                    .await
                {
                    Ok(updated) => {
                        if json {
                            return print_json_result(serde_json::to_string_pretty(
                                &updated.allowed_project_roots,
                            ));
                        }
                        println!(
                            "Authorized dev roots: {}",
                            updated.allowed_project_roots.join(", ")
                        );
                        ExitCode::SUCCESS
                    }
                    Err(err) => {
                        eprintln!("error: {err}");
                        ExitCode::FAILURE
                    }
                }
            }
        },
        MemoryCommands::List {
            scope,
            trashed,
            query,
            json,
        } => {
            let parsed_scope = match scope.as_deref().map(MemoryScope::from_str).transpose() {
                Ok(s) => s,
                Err(err) => {
                    eprintln!("error: {err}");
                    return ExitCode::FAILURE;
                }
            };
            match client
                .list_memory_entries(ListMemoryEntriesRequest {
                    vault_id: None,
                    scope: parsed_scope,
                    include_trashed: trashed,
                    only_trashed: trashed,
                    query,
                    limit: Some(200),
                })
                .await
            {
                Ok(list) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&list));
                    }
                    for item in list {
                        let prot = if item.protected { " [protected]" } else { "" };
                        println!(
                            "[{}] ({}) {}{}",
                            item.short_id, item.scope, item.title, prot
                        );
                    }
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        MemoryCommands::Protect {
            memory,
            on,
            off,
            json,
        } => {
            let Ok(memory_id) = MemoryId::from_str(memory.trim()) else {
                eprintln!("error: invalid memory UUID `{memory}`");
                return ExitCode::FAILURE;
            };
            let protected = if off { false } else { on || true };
            match client
                .set_memory_protected(SetMemoryProtectedRequest {
                    memory_id,
                    protected,
                })
                .await
            {
                Ok(entry) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&entry));
                    }
                    println!(
                        "Memory {} protection: {}",
                        entry.short_id,
                        if entry.protected { "ON" } else { "OFF" }
                    );
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        MemoryCommands::Move {
            memory,
            scope,
            project,
            json,
        } => {
            let Ok(memory_id) = MemoryId::from_str(memory.trim()) else {
                eprintln!("error: invalid memory UUID `{memory}`");
                return ExitCode::FAILURE;
            };
            let target_scope = match MemoryScope::from_str(&scope) {
                Ok(s) => s,
                Err(err) => {
                    eprintln!("error: {err}");
                    return ExitCode::FAILURE;
                }
            };
            let target_project_id = match project {
                Some(p) => match ProjectId::from_str(p.trim()) {
                    Ok(pid) => Some(pid),
                    Err(err) => {
                        eprintln!("error: invalid project UUID: {err}");
                        return ExitCode::FAILURE;
                    }
                },
                None => None,
            };
            match client
                .move_memory(MoveMemoryRequest {
                    memory_id,
                    target_scope,
                    target_project_id,
                })
                .await
            {
                Ok(resp) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&resp));
                    }
                    println!("Moved {} to {}", resp.entry.short_id, resp.entry.scope);
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        MemoryCommands::Trash { memory, json } => {
            let Ok(memory_id) = MemoryId::from_str(memory.trim()) else {
                eprintln!("error: invalid memory UUID `{memory}`");
                return ExitCode::FAILURE;
            };
            match client.trash_memory(memory_id).await {
                Ok(entry) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&entry));
                    }
                    println!("Trashed {} ({})", entry.short_id, entry.title);
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        MemoryCommands::Restore { memory, json } => {
            let Ok(memory_id) = MemoryId::from_str(memory.trim()) else {
                eprintln!("error: invalid memory UUID `{memory}`");
                return ExitCode::FAILURE;
            };
            match client.restore_memory(memory_id).await {
                Ok(entry) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&entry));
                    }
                    println!("Restored {} ({})", entry.short_id, entry.title);
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        MemoryCommands::Purge { memory, json } => {
            let Ok(memory_id) = MemoryId::from_str(memory.trim()) else {
                eprintln!("error: invalid memory UUID `{memory}`");
                return ExitCode::FAILURE;
            };
            match client.purge_memory(memory_id).await {
                Ok(()) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(
                            &serde_json::json!({ "purged": true, "memory_id": memory_id }),
                        ));
                    }
                    println!("Purged memory {memory_id}");
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        MemoryCommands::Activities { limit, json } => {
            match client.list_memory_activities(None, limit).await {
                Ok(list) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&list));
                    }
                    for a in list {
                        let undo = if a.can_undo { " [undoable]" } else { "" };
                        println!("{}  {}{}", a.activity_id, a.summary_zh, undo);
                    }
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        MemoryCommands::Undo { activity, json } => {
            let Ok(activity_id) = ActivityId::from_str(activity.trim()) else {
                eprintln!("error: invalid activity UUID `{activity}`");
                return ExitCode::FAILURE;
            };
            match client.undo_memory_activity(activity_id).await {
                Ok(resp) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&resp));
                    }
                    println!("{}", resp.summary_zh);
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
    }
}

pub async fn run_agent_cmd(
    profile: &ProfilePaths,
    client_arg: &str,
    token_override: Option<&str>,
    project_root: Option<PathBuf>,
    action: AgentCommands,
) -> ExitCode {
    let slug = match normalize_client_slug(client_arg) {
        Ok(s) => s,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::FAILURE;
        }
    };
    let token = match token_override {
        Some(t) if !t.trim().is_empty() => t.trim().to_string(),
        _ => match profile.load_client_token(&slug) {
            Ok(t) => t,
            Err(err) => {
                eprintln!("error: {err}");
                return ExitCode::FAILURE;
            }
        },
    };
    let mut ipc = match ensure_daemon_with_client(
        profile,
        ClientKind::Cli,
        env!("CARGO_PKG_VERSION"),
        Some(&slug),
        Some(&token),
        Duration::from_secs(5),
    )
    .await
    {
        Ok(c) => c.client,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::FAILURE;
        }
    };

    let cwd = std::env::current_dir()
        .ok()
        .map(|p| p.to_string_lossy().into_owned());
    let explicit = project_root.map(|p| p.to_string_lossy().into_owned());
    if let Err(err) = ipc
        .resolve_session_project(ResolveSessionProjectRequest {
            roots: Vec::new(),
            cwd,
            explicit_project_root: explicit,
        })
        .await
    {
        eprintln!("error: {err}");
        return ExitCode::FAILURE;
    }

    match action {
        AgentCommands::List {
            layer,
            query,
            cursor,
            json,
        } => {
            let parsed_layer = match layer.as_deref().map(MemoryScope::from_str).transpose() {
                Ok(l) => l,
                Err(err) => {
                    eprintln!("error: {err}");
                    return ExitCode::FAILURE;
                }
            };
            match ipc
                .list_memories(ListMemoriesRequest {
                    layer: parsed_layer,
                    query,
                    cursor,
                    max_output_bytes: None,
                })
                .await
            {
                Ok(resp) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&resp));
                    }
                    for item in resp.items {
                        println!(
                            "[{}] ({}) {} — {}",
                            item.id, item.layer, item.title, item.description
                        );
                    }
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        AgentCommands::Read { id, json } => {
            match ipc
                .read_memory(ReadMemoryRequest {
                    id,
                    max_output_bytes: None,
                })
                .await
            {
                Ok(resp) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&resp));
                    }
                    println!(
                        "[{}] {} (rev: {})\n\n{}",
                        resp.id, resp.title, resp.rev, resp.body
                    );
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        AgentCommands::Remember {
            title,
            description,
            body,
            layer,
            json,
        } => {
            let parsed_layer = match layer.as_deref().map(MemoryScope::from_str).transpose() {
                Ok(l) => l,
                Err(err) => {
                    eprintln!("error: {err}");
                    return ExitCode::FAILURE;
                }
            };
            match ipc
                .remember(RememberRequest {
                    title,
                    description,
                    body,
                    layer: parsed_layer,
                    op_id: None,
                })
                .await
            {
                Ok(resp) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&resp));
                    }
                    println!("Saved {} ({}, rev {})", resp.id, resp.layer, resp.rev);
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        AgentCommands::Update {
            id,
            rev,
            title,
            description,
            body,
            layer,
            json,
        } => {
            let parsed_layer = match layer.as_deref().map(MemoryScope::from_str).transpose() {
                Ok(l) => l,
                Err(err) => {
                    eprintln!("error: {err}");
                    return ExitCode::FAILURE;
                }
            };
            match ipc
                .update_memory(UpdateMemoryRequest {
                    id,
                    rev,
                    title,
                    description,
                    body,
                    layer: parsed_layer,
                    op_id: None,
                })
                .await
            {
                Ok(resp) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&resp));
                    }
                    println!("Updated {} ({}, rev {})", resp.id, resp.layer, resp.rev);
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        AgentCommands::Forget { id, rev, json } => {
            match ipc
                .forget_memory(ForgetMemoryRequest {
                    id,
                    rev,
                    op_id: None,
                })
                .await
            {
                Ok(resp) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&resp));
                    }
                    println!("Trashed {} ({})", resp.id, resp.title);
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
    }
}

fn detect_custom_profile_arg(current_profile_dir: &std::path::Path) -> Option<String> {
    let default_paths = ProfilePaths::resolve(None).ok()?;
    let cur = current_profile_dir
        .to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_ascii_lowercase();
    let def = default_paths
        .profile_dir
        .to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_ascii_lowercase();
    if cur == def {
        None
    } else {
        Some(current_profile_dir.to_string_lossy().into_owned())
    }
}

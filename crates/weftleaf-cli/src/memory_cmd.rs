//! Human governance CLI (`vault` / `project` / `binding` / `memory`) and
//! scoped Agent verification CLI (`agent --binding <id> ...`).
//!
//! Strictly communicates with `weftleafd` over local IPC — zero GPUI/SQLite/notify dependencies.

use std::process::ExitCode;
use std::str::FromStr;
use std::time::Duration;

use clap::Subcommand;
use weftleaf_core::{
    ActivateRuleRequest, BindingId, ConfigureMemoryStorageRequest, CreateClientBindingRequest,
    CreateProjectRequest, CreateVaultRequest, DeactivateRuleRequest, EnsureMemoryPartitionRequest,
    GetProjectContextRequest, ListMemoryEntriesRequest, MemoryId, MemoryKind, MemoryScope,
    MemoryTrustState, MemoryWriteMode, MemoryWritePolicy, MemoryWriteRequest, ProjectId,
    PromoteMemoryToGlobalRequest, ReadSourceRange, ReadSourceRequest, ReadSourceResponse,
    ReviewMemoryAction, ReviewMemoryRequest, RollbackMemoryRequest, RuleId, SearchMemoryRequest,
    SnapshotId, SourceId, SourceRevision, UpdateProjectRequest, VaultId, VaultKind,
};
use weftleaf_protocol::{ClientKind, IpcClient, ProfilePaths, ensure_daemon_with_binding};

use crate::{connect_cli, print_json_result};

#[derive(Debug, Subcommand)]
pub enum VaultCommands {
    /// Open or register an existing local folder as a Notes or Memory vault.
    Open {
        path: String,
        #[arg(long, default_value = "notes")]
        kind: String,
        #[arg(long)]
        scope: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Create a new local Notes or Memory vault folder.
    Create {
        #[arg(long)]
        parent: String,
        #[arg(long)]
        name: String,
        #[arg(long, default_value = "notes")]
        kind: String,
        #[arg(long)]
        scope: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Unregister a Notes vault or logically deactivate a Memory vault (preserving audit history).
    Remove {
        #[arg(long)]
        vault: String,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum ProjectCommands {
    /// Register a project with its code root (auto-creates project/global partitions under unified memory root when vault IDs are omitted).
    Create {
        #[arg(long)]
        name: String,
        #[arg(long)]
        code_root: String,
        #[arg(long)]
        project_memory_vault: Option<String>,
        #[arg(long)]
        global_memory_vault: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// List active projects.
    List {
        #[arg(long)]
        json: bool,
    },
    /// Attach or detach a project's global memory vault.
    SetGlobal {
        #[arg(long)]
        project: String,
        #[arg(long)]
        global_memory_vault: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum BindingCommands {
    /// Create a revocable client binding and save its credential to the local profile store.
    Create {
        #[arg(long)]
        project: String,
        #[arg(long)]
        name: String,
        #[arg(long)]
        allow_project_write: bool,
        #[arg(long)]
        allow_global_read: bool,
        /// Write scope policy: `read_only`, `project_only`, `global_only`, or `ai_auto`.
        #[arg(long)]
        write_policy: Option<String>,
        #[arg(long)]
        max_output_bytes: Option<usize>,
        /// Include raw binding token in stdout output (otherwise saved only in local profile store).
        #[arg(long)]
        show_token: bool,
        #[arg(long)]
        json: bool,
    },
    /// List client bindings (optionally filtered by project).
    List {
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Revoke a client binding immediately (effective on live connections).
    Revoke {
        #[arg(long)]
        binding: String,
        #[arg(long)]
        json: bool,
    },
    /// Print inspect-only MCP client configuration or thin AGENTS.md snippet (never embeds tokens or edits external files).
    Config {
        #[arg(long)]
        binding: String,
        /// Output format: `codex-toml` (default), `codex-cmd`, `json`, or `agents-md`.
        #[arg(long, default_value = "codex-toml")]
        format: String,
        /// Optional override for the `weftleaf-cli` executable path shown in the snippet.
        #[arg(long)]
        cli_path: Option<String>,
        /// Optional project name label (used for `agents-md` format).
        #[arg(long)]
        project_name: Option<String>,
        /// Include `--profile-dir <profile>` in generated command arguments.
        #[arg(long)]
        include_profile_dir: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum MemoryCommands {
    /// List memory entries in a Memory vault.
    List {
        #[arg(long)]
        vault: String,
        #[arg(long)]
        state: Option<String>,
        #[arg(long)]
        kind: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Approve a memory entry at an exact BLAKE3 revision.
    Approve {
        #[arg(long)]
        memory: String,
        #[arg(long)]
        expected_revision: String,
        #[arg(long)]
        json: bool,
    },
    /// Reject a memory entry at an exact BLAKE3 revision.
    Reject {
        #[arg(long)]
        memory: String,
        #[arg(long)]
        expected_revision: String,
        #[arg(long)]
        json: bool,
    },
    /// Archive a memory entry at an exact BLAKE3 revision.
    Archive {
        #[arg(long)]
        memory: String,
        #[arg(long)]
        expected_revision: String,
        #[arg(long)]
        json: bool,
    },
    /// Activate a memory entry as an L0 deterministic rule against its exact BLAKE3 revision.
    ActivateRule {
        #[arg(long)]
        memory: String,
        #[arg(long)]
        expected_revision: String,
        #[arg(long, default_value = "*")]
        scope_pattern: String,
        #[arg(long, default_value_t = 0)]
        priority: i32,
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Deactivate an active rule binding.
    DeactivateRule {
        #[arg(long)]
        rule: String,
        #[arg(long)]
        json: bool,
    },
    /// Promote a verified project memory entry into a Global memory vault.
    Promote {
        #[arg(long)]
        memory: String,
        #[arg(long)]
        expected_revision: String,
        #[arg(long)]
        global_vault: String,
        #[arg(long)]
        json: bool,
    },
    /// Roll back a memory entry to a previously recorded recovery snapshot.
    Rollback {
        #[arg(long)]
        memory: String,
        #[arg(long)]
        snapshot: String,
        #[arg(long)]
        expected_revision: String,
        #[arg(long)]
        json: bool,
    },
    /// List structured memory audit log entries (never includes note bodies or credentials).
    Audit {
        #[arg(long)]
        project: Option<String>,
        #[arg(long, default_value_t = 50)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// Inspect or configure the unified memory bank storage root (`global/` + `projects/`).
    Storage {
        /// Optional new unified memory root path (`--reset` reverts to the default memory root).
        #[arg(long)]
        set_root: Option<String>,
        /// Reset unified memory root back to the default location (`<Documents>/Weftleaf/Memory`, or `<profile>/memory` when isolated).
        #[arg(long)]
        reset: bool,
        #[arg(long)]
        json: bool,
    },
    /// Ensure (create or open) the global partition or a named project partition under the unified memory root.
    Partition {
        #[arg(long, default_value = "global")]
        scope: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum AgentCommands {
    /// L0: Fetch deterministic project/global rules and authorized tag map.
    Context {
        #[arg(long = "path")]
        target_paths: Vec<String>,
        #[arg(long)]
        task: Option<String>,
        #[arg(long)]
        max_bytes: Option<usize>,
        #[arg(long)]
        json: bool,
    },
    /// L1: Search or tag-browse authorized project/global memories.
    Search {
        #[arg(long)]
        query: Option<String>,
        #[arg(long = "tag")]
        tags: Vec<String>,
        #[arg(long)]
        scope: Option<String>,
        #[arg(long)]
        kind: Option<String>,
        #[arg(long)]
        limit: Option<usize>,
        #[arg(long)]
        cursor: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// L2: Bounded deep read of an authorized memory source at exact expected revision.
    Read {
        #[arg(long)]
        source: String,
        #[arg(long)]
        revision: String,
        #[arg(long)]
        start_line: Option<u32>,
        #[arg(long)]
        end_line: Option<u32>,
        #[arg(long)]
        max_bytes: Option<usize>,
        #[arg(long)]
        json: bool,
    },
    /// Write or self-correct an autonomous project memory entry.
    Write {
        #[arg(long)]
        kind: String,
        #[arg(long)]
        title: String,
        #[arg(long)]
        body: String,
        #[arg(long = "tag")]
        tags: Vec<String>,
        #[arg(long)]
        scope: Option<String>,
        #[arg(long)]
        idempotency_key: String,
        #[arg(long)]
        memory_id: Option<String>,
        #[arg(long)]
        expected_revision: Option<String>,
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
        VaultCommands::Open {
            path,
            kind,
            scope,
            json,
        } => {
            let k = match VaultKind::from_str(&kind) {
                Ok(v) => v,
                Err(err) => {
                    eprintln!("error: {err}");
                    return ExitCode::FAILURE;
                }
            };
            let s = match scope.as_deref().map(MemoryScope::from_str).transpose() {
                Ok(v) => v,
                Err(err) => {
                    eprintln!("error: {err}");
                    return ExitCode::FAILURE;
                }
            };
            match client.open_vault_with_kind(path, k, s).await {
                Ok(v) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&v));
                    }
                    println!(
                        "Opened vault {} ({:?}/{:?}): {}",
                        v.vault_id, v.kind, v.memory_scope, v.root_path
                    );
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        VaultCommands::Create {
            parent,
            name,
            kind,
            scope,
            json,
        } => {
            let k = match VaultKind::from_str(&kind) {
                Ok(v) => v,
                Err(err) => {
                    eprintln!("error: {err}");
                    return ExitCode::FAILURE;
                }
            };
            let s = match scope.as_deref().map(MemoryScope::from_str).transpose() {
                Ok(v) => v,
                Err(err) => {
                    eprintln!("error: {err}");
                    return ExitCode::FAILURE;
                }
            };
            match client
                .create_vault(CreateVaultRequest {
                    parent_dir: parent,
                    name,
                    kind: k,
                    memory_scope: s,
                })
                .await
            {
                Ok(v) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&v));
                    }
                    println!(
                        "Created vault {} ({:?}/{:?}): {}",
                        v.vault_id, v.kind, v.memory_scope, v.root_path
                    );
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        VaultCommands::Remove { vault, json } => {
            let vid = match VaultId::from_str(&vault) {
                Ok(id) => id,
                Err(err) => {
                    eprintln!("error: {err}");
                    return ExitCode::FAILURE;
                }
            };
            match client.remove_vault(vid).await {
                Ok(removed_id) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(
                            &serde_json::json!({
                                "vault_id": removed_id,
                                "removed": true
                            }),
                        ));
                    }
                    println!("Removed/deactivated vault {removed_id}");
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

pub async fn run_project_cmd(profile: &ProfilePaths, action: ProjectCommands) -> ExitCode {
    let mut client = match connect_cli(profile).await {
        Ok(c) => c,
        Err(code) => return code,
    };
    match action {
        ProjectCommands::Create {
            name,
            code_root,
            project_memory_vault,
            global_memory_vault,
            json,
        } => {
            let pmv = match project_memory_vault
                .as_deref()
                .map(VaultId::from_str)
                .transpose()
            {
                Ok(id) => id,
                Err(err) => {
                    eprintln!("error: invalid project_memory_vault: {err}");
                    return ExitCode::FAILURE;
                }
            };
            let gmv = match global_memory_vault
                .as_deref()
                .map(VaultId::from_str)
                .transpose()
            {
                Ok(id) => id,
                Err(err) => {
                    eprintln!("error: invalid global_memory_vault: {err}");
                    return ExitCode::FAILURE;
                }
            };
            match client
                .create_project(CreateProjectRequest {
                    name,
                    code_root_path: code_root,
                    project_memory_vault_id: pmv,
                    global_memory_vault_id: gmv,
                    attach_unified_global: None,
                })
                .await
            {
                Ok(p) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&p));
                    }
                    println!("Created project {} ({})", p.project_id, p.name);
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        ProjectCommands::List { json } => match client.list_projects().await {
            Ok(list) => {
                if json {
                    return print_json_result(serde_json::to_string_pretty(&list));
                }
                if list.is_empty() {
                    println!("No active projects.");
                } else {
                    for p in list {
                        println!(
                            "{}  {}  code={}  pmv={}  gmv={:?}",
                            p.project_id,
                            p.name,
                            p.code_root_path,
                            p.project_memory_vault_id,
                            p.global_memory_vault_id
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
        ProjectCommands::SetGlobal {
            project,
            global_memory_vault,
            json,
        } => {
            let pid = match ProjectId::from_str(&project) {
                Ok(id) => id,
                Err(err) => {
                    eprintln!("error: {err}");
                    return ExitCode::FAILURE;
                }
            };
            let gmv = match global_memory_vault
                .as_deref()
                .map(VaultId::from_str)
                .transpose()
            {
                Ok(id) => id,
                Err(err) => {
                    eprintln!("error: {err}");
                    return ExitCode::FAILURE;
                }
            };
            match client
                .update_project(UpdateProjectRequest {
                    project_id: pid,
                    name: None,
                    global_memory_vault_id: Some(gmv),
                })
                .await
            {
                Ok(p) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&p));
                    }
                    println!(
                        "Updated project {} global_memory_vault={:?}",
                        p.project_id, p.global_memory_vault_id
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

pub async fn run_binding_cmd(profile: &ProfilePaths, action: BindingCommands) -> ExitCode {
    if let BindingCommands::Config {
        binding,
        format,
        cli_path,
        project_name,
        include_profile_dir,
    } = action
    {
        let bid = match BindingId::from_str(binding.trim()) {
            Ok(id) => id,
            Err(err) => {
                eprintln!("error: invalid --binding UUID: {err}");
                return ExitCode::FAILURE;
            }
        };
        let exe = cli_path.unwrap_or_else(|| {
            std::env::current_exe()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|_| "weftleaf-cli.exe".to_string())
        });
        let profile_arg =
            include_profile_dir.then(|| profile.profile_dir.to_string_lossy().into_owned());
        let snippet = match format.trim().to_ascii_lowercase().as_str() {
            "codex-toml" | "codex" => {
                weftleaf_core::format_codex_mcp_toml_snippet(&exe, bid, profile_arg.as_deref())
            }
            "codex-cmd" => {
                weftleaf_core::format_codex_mcp_add_command(&exe, bid, profile_arg.as_deref())
            }
            "json" => {
                weftleaf_core::format_generic_mcp_json_snippet(&exe, bid, profile_arg.as_deref())
            }
            "agents-md" | "agents" => {
                let label = project_name.as_deref().unwrap_or("Weftleaf Project");
                weftleaf_core::format_thin_agents_md_snippet(label)
            }
            other => {
                eprintln!(
                    "error: unsupported --format `{other}` (expected codex-toml, codex-cmd, json, or agents-md)"
                );
                return ExitCode::FAILURE;
            }
        };
        print!("{snippet}");
        if !snippet.ends_with('\n') {
            println!();
        }
        return ExitCode::SUCCESS;
    }

    let mut client = match connect_cli(profile).await {
        Ok(c) => c,
        Err(code) => return code,
    };
    match action {
        BindingCommands::Create {
            project,
            name,
            allow_project_write,
            allow_global_read,
            write_policy,
            max_output_bytes,
            show_token,
            json,
        } => {
            let pid = match ProjectId::from_str(&project) {
                Ok(id) => id,
                Err(err) => {
                    eprintln!("error: {err}");
                    return ExitCode::FAILURE;
                }
            };
            let parsed_policy = match write_policy
                .as_deref()
                .map(MemoryWritePolicy::from_str)
                .transpose()
            {
                Ok(p) => p,
                Err(err) => {
                    eprintln!("error: {err}");
                    return ExitCode::FAILURE;
                }
            };
            match client
                .create_client_binding(CreateClientBindingRequest {
                    project_id: pid,
                    display_name: name,
                    allow_project_write,
                    allow_global_read,
                    write_policy: parsed_policy,
                    allowed_tools: Vec::new(),
                    max_output_bytes,
                })
                .await
            {
                Ok(created) => {
                    let saved_path = match profile
                        .save_binding_token(created.binding.binding_id, &created.binding_token)
                    {
                        Ok(p) => p,
                        Err(err) => {
                            eprintln!(
                                "error: binding created but failed to save local token: {err}"
                            );
                            return ExitCode::FAILURE;
                        }
                    };
                    if json {
                        if show_token {
                            return print_json_result(serde_json::to_string_pretty(&created));
                        }
                        return print_json_result(serde_json::to_string_pretty(
                            &serde_json::json!({
                                "binding": created.binding,
                                "token_saved_at": saved_path
                            }),
                        ));
                    }
                    println!(
                        "Created binding {} ({}) [policy={}, global_read={}]",
                        created.binding.binding_id,
                        created.binding.display_name,
                        created.binding.write_policy,
                        created.binding.allow_global_read
                    );
                    println!(
                        "  credential stored in local profile: {}",
                        saved_path.display()
                    );
                    if show_token {
                        println!("  binding_token: {}", created.binding_token);
                    }
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        BindingCommands::List { project, json } => {
            let pid = match project.as_deref().map(ProjectId::from_str).transpose() {
                Ok(id) => id,
                Err(err) => {
                    eprintln!("error: {err}");
                    return ExitCode::FAILURE;
                }
            };
            match client.list_client_bindings(pid).await {
                Ok(list) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&list));
                    }
                    for b in list {
                        println!(
                            "{}  [{}]  {}  project={}  write={}  global_read={}",
                            b.binding_id,
                            b.status.as_str(),
                            b.display_name,
                            b.project_id,
                            b.allow_project_write,
                            b.allow_global_read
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
        BindingCommands::Revoke { binding, json } => {
            let bid = match BindingId::from_str(&binding) {
                Ok(id) => id,
                Err(err) => {
                    eprintln!("error: {err}");
                    return ExitCode::FAILURE;
                }
            };
            match client.revoke_client_binding(bid).await {
                Ok(revoked) => {
                    profile.remove_binding_token(bid);
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&revoked));
                    }
                    println!("Revoked client binding {}", revoked.binding_id);
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        BindingCommands::Config { .. } => unreachable!("handled offline above"),
    }
}

pub async fn run_memory_cmd(profile: &ProfilePaths, action: MemoryCommands) -> ExitCode {
    let mut client = match connect_cli(profile).await {
        Ok(c) => c,
        Err(code) => return code,
    };
    match action {
        MemoryCommands::List {
            vault,
            state,
            kind,
            json,
        } => {
            let vid = match VaultId::from_str(&vault) {
                Ok(id) => id,
                Err(err) => {
                    eprintln!("error: {err}");
                    return ExitCode::FAILURE;
                }
            };
            let ts = match state.as_deref().map(MemoryTrustState::from_str).transpose() {
                Ok(v) => v,
                Err(err) => {
                    eprintln!("error: {err}");
                    return ExitCode::FAILURE;
                }
            };
            let mk = match kind.as_deref().map(MemoryKind::from_str).transpose() {
                Ok(v) => v,
                Err(err) => {
                    eprintln!("error: {err}");
                    return ExitCode::FAILURE;
                }
            };
            match client
                .list_memory_entries(ListMemoryEntriesRequest {
                    vault_id: vid,
                    trust_state: ts,
                    kind: mk,
                    limit: None,
                })
                .await
            {
                Ok(list) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&list));
                    }
                    for m in list {
                        println!(
                            "{}  [{}]  ({})  {}  tags={:?}  rev={}",
                            m.memory_id, m.trust_state, m.kind, m.title, m.tags, m.current_revision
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
        MemoryCommands::Approve {
            memory,
            expected_revision,
            json,
        } => {
            run_review_action(
                &mut client,
                &memory,
                &expected_revision,
                ReviewMemoryAction::Approve,
                json,
            )
            .await
        }
        MemoryCommands::Reject {
            memory,
            expected_revision,
            json,
        } => {
            run_review_action(
                &mut client,
                &memory,
                &expected_revision,
                ReviewMemoryAction::Reject,
                json,
            )
            .await
        }
        MemoryCommands::Archive {
            memory,
            expected_revision,
            json,
        } => {
            run_review_action(
                &mut client,
                &memory,
                &expected_revision,
                ReviewMemoryAction::Archive,
                json,
            )
            .await
        }
        MemoryCommands::ActivateRule {
            memory,
            expected_revision,
            scope_pattern,
            priority,
            project,
            json,
        } => {
            let mid = match MemoryId::from_str(&memory) {
                Ok(id) => id,
                Err(err) => {
                    eprintln!("error: {err}");
                    return ExitCode::FAILURE;
                }
            };
            let rev = match SourceRevision::parse(expected_revision) {
                Ok(r) => r,
                Err(err) => {
                    eprintln!("error: {err}");
                    return ExitCode::FAILURE;
                }
            };
            let pid = match project.as_deref().map(ProjectId::from_str).transpose() {
                Ok(id) => id,
                Err(err) => {
                    eprintln!("error: {err}");
                    return ExitCode::FAILURE;
                }
            };
            match client
                .activate_rule(ActivateRuleRequest {
                    memory_id: mid,
                    expected_revision: rev,
                    scope_pattern,
                    priority,
                    project_id: pid,
                })
                .await
            {
                Ok(rb) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&rb));
                    }
                    println!(
                        "Activated rule {} (scope={}, priority={})",
                        rb.rule_id, rb.scope_pattern, rb.priority
                    );
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        MemoryCommands::DeactivateRule { rule, json } => {
            let rid = match RuleId::from_str(&rule) {
                Ok(id) => id,
                Err(err) => {
                    eprintln!("error: {err}");
                    return ExitCode::FAILURE;
                }
            };
            match client
                .deactivate_rule(DeactivateRuleRequest { rule_id: rid })
                .await
            {
                Ok(rb) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&rb));
                    }
                    println!("Deactivated rule {}", rb.rule_id);
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        MemoryCommands::Promote {
            memory,
            expected_revision,
            global_vault,
            json,
        } => {
            let mid = match MemoryId::from_str(&memory) {
                Ok(id) => id,
                Err(err) => {
                    eprintln!("error: {err}");
                    return ExitCode::FAILURE;
                }
            };
            let rev = match SourceRevision::parse(expected_revision) {
                Ok(r) => r,
                Err(err) => {
                    eprintln!("error: {err}");
                    return ExitCode::FAILURE;
                }
            };
            let gvid = match VaultId::from_str(&global_vault) {
                Ok(id) => id,
                Err(err) => {
                    eprintln!("error: {err}");
                    return ExitCode::FAILURE;
                }
            };
            match client
                .promote_memory_to_global(PromoteMemoryToGlobalRequest {
                    memory_id: mid,
                    expected_revision: rev,
                    target_global_vault_id: gvid,
                })
                .await
            {
                Ok(resp) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&resp));
                    }
                    println!(
                        "Promoted {} -> global entry {} ({})",
                        resp.source_memory_id,
                        resp.global_entry.memory_id,
                        resp.global_entry.relative_path
                    );
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        MemoryCommands::Rollback {
            memory,
            snapshot,
            expected_revision,
            json,
        } => {
            let mid = match MemoryId::from_str(&memory) {
                Ok(id) => id,
                Err(err) => {
                    eprintln!("error: {err}");
                    return ExitCode::FAILURE;
                }
            };
            let sid = match SnapshotId::from_str(&snapshot) {
                Ok(id) => id,
                Err(err) => {
                    eprintln!("error: {err}");
                    return ExitCode::FAILURE;
                }
            };
            let rev = match SourceRevision::parse(expected_revision) {
                Ok(r) => r,
                Err(err) => {
                    eprintln!("error: {err}");
                    return ExitCode::FAILURE;
                }
            };
            match client
                .rollback_memory(RollbackMemoryRequest {
                    memory_id: mid,
                    snapshot_id: sid,
                    expected_revision: rev,
                })
                .await
            {
                Ok(resp) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&resp));
                    }
                    println!(
                        "Rolled back {} to snapshot {} (new rev={})",
                        resp.entry.memory_id,
                        resp.restored_from_snapshot,
                        resp.entry.current_revision
                    );
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        MemoryCommands::Audit {
            project,
            limit,
            json,
        } => {
            let pid = match project.as_deref().map(ProjectId::from_str).transpose() {
                Ok(id) => id,
                Err(err) => {
                    eprintln!("error: {err}");
                    return ExitCode::FAILURE;
                }
            };
            match client.list_memory_audit_log(pid, limit).await {
                Ok(list) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&list));
                    }
                    for a in list {
                        println!(
                            "{}  [{}]  {}  outcome={}  items={}  {}ms",
                            a.timestamp_ms,
                            a.actor_kind,
                            a.action,
                            a.outcome,
                            a.item_count,
                            a.latency_ms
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
        MemoryCommands::Storage {
            set_root,
            reset,
            json,
        } => {
            let res = if reset {
                client
                    .configure_memory_storage(ConfigureMemoryStorageRequest {
                        root_path: None,
                        initialize: true,
                    })
                    .await
            } else if let Some(root_path) = set_root {
                client
                    .configure_memory_storage(ConfigureMemoryStorageRequest {
                        root_path: Some(root_path),
                        initialize: true,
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
                    println!(
                        "Unified memory root: {} ({})",
                        status.root_path,
                        if status.is_default {
                            "default"
                        } else {
                            "custom"
                        }
                    );
                    if let Some(g) = status.global_vault {
                        println!("  global:  {} ({})", g.display_name, g.root_path);
                    } else {
                        println!("  global:  <not initialized>");
                    }
                    for pv in status.project_vaults {
                        println!("  project: {} ({})", pv.display_name, pv.root_path);
                    }
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        MemoryCommands::Partition { scope, name, json } => {
            let parsed_scope = match MemoryScope::from_str(&scope) {
                Ok(s) => s,
                Err(err) => {
                    eprintln!("error: {err}");
                    return ExitCode::FAILURE;
                }
            };
            match client
                .ensure_memory_partition(EnsureMemoryPartitionRequest {
                    scope: parsed_scope,
                    name,
                })
                .await
            {
                Ok(vault) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&vault));
                    }
                    println!(
                        "Ensured {} partition: {} ({}) [{}]",
                        parsed_scope, vault.display_name, vault.root_path, vault.vault_id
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

async fn run_review_action(
    client: &mut IpcClient,
    memory: &str,
    expected_revision: &str,
    action: ReviewMemoryAction,
    json: bool,
) -> ExitCode {
    let mid = match MemoryId::from_str(memory) {
        Ok(id) => id,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::FAILURE;
        }
    };
    let rev = match SourceRevision::parse(expected_revision) {
        Ok(r) => r,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::FAILURE;
        }
    };
    match client
        .review_memory(ReviewMemoryRequest {
            memory_id: mid,
            expected_revision: rev,
            action,
            superseded_by: None,
        })
        .await
    {
        Ok(entry) => {
            if json {
                return print_json_result(serde_json::to_string_pretty(&entry));
            }
            println!(
                "Updated memory {} -> state={}",
                entry.memory_id, entry.trust_state
            );
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

pub async fn run_agent_cmd(
    profile: &ProfilePaths,
    binding_arg: &str,
    token_override: Option<&str>,
    action: AgentCommands,
) -> ExitCode {
    let binding_id = match BindingId::from_str(binding_arg.trim()) {
        Ok(id) => id,
        Err(err) => {
            eprintln!("error: invalid --binding UUID: {err}");
            return ExitCode::FAILURE;
        }
    };
    let token = match token_override {
        Some(t) => t.to_string(),
        None => match profile.load_binding_token(binding_id) {
            Ok(t) => t,
            Err(err) => {
                eprintln!("error: {err}");
                return ExitCode::FAILURE;
            }
        },
    };

    let mut client = match ensure_daemon_with_binding(
        profile,
        ClientKind::McpBridge,
        env!("CARGO_PKG_VERSION"),
        Some(binding_id),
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

    match action {
        AgentCommands::Context {
            target_paths,
            task,
            max_bytes,
            json,
        } => {
            match client
                .get_project_context(GetProjectContextRequest {
                    project_id: None,
                    target_paths,
                    task,
                    max_output_bytes: max_bytes,
                })
                .await
            {
                Ok(resp) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&resp));
                    }
                    println!(
                        "Project {} context: status={} mandatory_complete={} rules={} tags={}",
                        resp.project_id,
                        resp.status,
                        resp.mandatory_rules_complete,
                        resp.rules.len(),
                        resp.tag_map.len()
                    );
                    for r in &resp.rules {
                        println!(
                            "  - [{:?}] {} ({}) rev={}",
                            r.origin_kind, r.relative_path, r.scope, r.revision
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
        AgentCommands::Search {
            query,
            tags,
            scope,
            kind,
            limit,
            cursor,
            json,
        } => {
            let parsed_scope = match scope.as_deref().map(MemoryScope::from_str).transpose() {
                Ok(v) => v,
                Err(err) => {
                    eprintln!("error: {err}");
                    return ExitCode::FAILURE;
                }
            };
            let parsed_kind = match kind.as_deref().map(MemoryKind::from_str).transpose() {
                Ok(v) => v,
                Err(err) => {
                    eprintln!("error: {err}");
                    return ExitCode::FAILURE;
                }
            };
            match client
                .search_memory(SearchMemoryRequest {
                    project_id: None,
                    query,
                    tags,
                    scope: parsed_scope,
                    kind: parsed_kind,
                    limit,
                    cursor,
                })
                .await
            {
                Ok(resp) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&resp));
                    }
                    println!("Found {} memory hit(s)", resp.total_hits);
                    for h in &resp.hits {
                        println!(
                            "  - {} [{:?}/{:?}] {} ({}) tags={:?}",
                            h.memory_id, h.scope, h.trust_badge, h.title, h.relative_path, h.tags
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
        AgentCommands::Read {
            source,
            revision,
            start_line,
            end_line,
            max_bytes,
            json,
        } => {
            let sid = match SourceId::from_str(&source) {
                Ok(id) => id,
                Err(err) => {
                    eprintln!("error: {err}");
                    return ExitCode::FAILURE;
                }
            };
            let rev = match SourceRevision::parse(revision) {
                Ok(r) => r,
                Err(err) => {
                    eprintln!("error: {err}");
                    return ExitCode::FAILURE;
                }
            };
            let range = if start_line.is_some() || end_line.is_some() {
                Some(ReadSourceRange {
                    start_line,
                    end_line,
                })
            } else {
                None
            };
            match client
                .read_source(ReadSourceRequest {
                    source_id: sid,
                    expected_revision: rev,
                    range,
                    max_output_bytes: max_bytes,
                })
                .await
            {
                Ok(resp) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&resp));
                    }
                    match resp {
                        ReadSourceResponse::Current {
                            title,
                            relative_path,
                            trust_badge,
                            content,
                            ..
                        } => {
                            println!("[{:?}] {} ({})", trust_badge, title, relative_path);
                            println!("{content}");
                        }
                        ReadSourceResponse::StaleRevision { reason, .. } => {
                            println!("StaleRevision: {reason}");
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
        AgentCommands::Write {
            kind,
            title,
            body,
            tags,
            scope,
            idempotency_key,
            memory_id,
            expected_revision,
            json,
        } => {
            let parsed_kind = match MemoryKind::from_str(&kind) {
                Ok(k) => k,
                Err(err) => {
                    eprintln!("error: {err}");
                    return ExitCode::FAILURE;
                }
            };
            let parsed_scope = match scope.as_deref().map(MemoryScope::from_str).transpose() {
                Ok(s) => s,
                Err(err) => {
                    eprintln!("error: {err}");
                    return ExitCode::FAILURE;
                }
            };
            let mode = match (memory_id, expected_revision) {
                (Some(mid_s), Some(rev_s)) => {
                    let mid = match MemoryId::from_str(&mid_s) {
                        Ok(id) => id,
                        Err(err) => {
                            eprintln!("error: {err}");
                            return ExitCode::FAILURE;
                        }
                    };
                    let rev = match SourceRevision::parse(rev_s) {
                        Ok(r) => r,
                        Err(err) => {
                            eprintln!("error: {err}");
                            return ExitCode::FAILURE;
                        }
                    };
                    MemoryWriteMode::Update {
                        memory_id: mid,
                        expected_revision: rev,
                    }
                }
                (None, None) => MemoryWriteMode::Create,
                _ => {
                    eprintln!(
                        "error: --memory-id and --expected-revision must be supplied together"
                    );
                    return ExitCode::FAILURE;
                }
            };
            match client
                .memory_write(MemoryWriteRequest {
                    project_id: None,
                    target_scope: parsed_scope,
                    mode,
                    kind: parsed_kind,
                    title,
                    body_md: body,
                    tags,
                    evidence: Vec::new(),
                    idempotency_key,
                })
                .await
            {
                Ok(resp) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&resp));
                    }
                    println!(
                        "Memory written: id={} path={} state={} visibility={:?} rev={}",
                        resp.memory_id,
                        resp.relative_path,
                        resp.trust_state,
                        resp.visibility,
                        resp.revision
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

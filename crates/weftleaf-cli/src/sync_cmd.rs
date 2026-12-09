use std::process::ExitCode;
use std::str::FromStr;

use clap::{Subcommand, ValueEnum};
use weftleaf_core::{
    AttachmentGovernanceFilter, AttachmentGovernanceSort, SyncBindingStatus, SyncPairingRequest,
    SyncSetEnabledRequest, SyncUnbindRequest, VaultId, format_file_size,
};
use weftleaf_protocol::ProfilePaths;

use crate::{connect_cli, print_json_result, resolve_vault_arg};

#[derive(Debug, Subcommand)]
pub(crate) enum SyncCommands {
    /// Show cloud sync binding status for one vault or all bound vaults.
    Status {
        /// Optional vault UUID or directory path (omit to list all bound vaults).
        #[arg(long)]
        vault: Option<String>,
        /// Emit structured JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Pair a local Notes vault with a weftleaf-server using a one-time pairing code or pairing JSON.
    Pair {
        /// Local Notes vault UUID or directory path.
        #[arg(long)]
        vault: String,
        /// Server base URL (e.g. `https://sync.example.com`; optional if `--code` is pairing JSON).
        #[arg(long, default_value = "")]
        server: String,
        /// One-time pairing code or full pairing JSON payload emitted by `weftleaf-server pair`.
        #[arg(long)]
        code: String,
        /// Optional human-readable device name shown on the sync server.
        #[arg(long)]
        device_name: Option<String>,
        /// Optional remote vault UUID when the pairing code grants access to multiple vaults.
        #[arg(long)]
        remote_vault: Option<String>,
        /// Emit structured JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Trigger an immediate bidirectional sync pass via weftleafd.
    Now {
        /// Local Notes vault UUID or directory path.
        #[arg(long)]
        vault: String,
        /// Emit structured JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Pause background cloud sync for a vault (preserves binding and local outbox).
    Pause {
        /// Local Notes vault UUID or directory path.
        #[arg(long)]
        vault: String,
        /// Emit structured JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Resume background cloud sync for a paused vault.
    Resume {
        /// Local Notes vault UUID or directory path.
        #[arg(long)]
        vault: String,
        /// Emit structured JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Unbind a vault from cloud sync (never deletes local notes or attachments).
    Unbind {
        /// Local Notes vault UUID or directory path.
        #[arg(long)]
        vault: String,
        /// Also ask the remote server to revoke this device token.
        #[arg(long)]
        revoke: bool,
        /// Emit structured JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Inspect evictable local sync cache versus first-class Vault attachment originals.
    Storage {
        /// Local Notes vault UUID or directory path.
        #[arg(long)]
        vault: String,
        /// Optional entry filter (`all`, `duplicates`, `unreferenced`).
        #[arg(long, value_enum, default_value_t = CliGovernanceFilter::All)]
        filter: CliGovernanceFilter,
        /// Optional entry sort (`size`, `path`, `modified`).
        #[arg(long, value_enum, default_value_t = CliGovernanceSort::Size)]
        sort: CliGovernanceSort,
        /// Maximum attachment entries to return (default 200).
        #[arg(long)]
        limit: Option<usize>,
        /// Emit structured JSON output.
        #[arg(long)]
        json: bool,
    },
    /// Clear evictable local sync cache for a vault (never deletes Vault originals).
    ClearCache {
        /// Local Notes vault UUID or directory path.
        #[arg(long)]
        vault: String,
        /// Emit structured JSON output.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum CliGovernanceFilter {
    All,
    Duplicates,
    Unreferenced,
}

impl From<CliGovernanceFilter> for AttachmentGovernanceFilter {
    fn from(value: CliGovernanceFilter) -> Self {
        match value {
            CliGovernanceFilter::All => Self::All,
            CliGovernanceFilter::Duplicates => Self::Duplicates,
            CliGovernanceFilter::Unreferenced => Self::Unreferenced,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum CliGovernanceSort {
    Size,
    Path,
    Modified,
}

impl From<CliGovernanceSort> for AttachmentGovernanceSort {
    fn from(value: CliGovernanceSort) -> Self {
        match value {
            CliGovernanceSort::Size => Self::SizeDesc,
            CliGovernanceSort::Path => Self::PathAsc,
            CliGovernanceSort::Modified => Self::ModifiedDesc,
        }
    }
}

pub(crate) async fn run_sync_cmd(profile: &ProfilePaths, action: SyncCommands) -> ExitCode {
    let mut client = match connect_cli(profile).await {
        Ok(c) => c,
        Err(code) => return code,
    };

    match action {
        SyncCommands::Status { vault, json } => {
            if let Some(vault_arg) = vault {
                let vault_id = match resolve_vault_arg(&mut client, &vault_arg).await {
                    Ok(id) => id,
                    Err(code) => return code,
                };
                match client.get_sync_status(vault_id).await {
                    Ok(status) => {
                        if json {
                            return print_json_result(serde_json::to_string_pretty(&status));
                        }
                        print_sync_status(&status);
                        ExitCode::SUCCESS
                    }
                    Err(err) => {
                        eprintln!("error: {err}");
                        ExitCode::FAILURE
                    }
                }
            } else {
                match client.list_sync_statuses().await {
                    Ok(list) => {
                        if json {
                            return print_json_result(serde_json::to_string_pretty(&list));
                        }
                        if list.is_empty() {
                            println!("No vaults are currently bound for cloud sync.");
                        } else {
                            for (idx, st) in list.iter().enumerate() {
                                if idx > 0 {
                                    println!();
                                }
                                print_sync_status(st);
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
        }
        SyncCommands::Pair {
            vault,
            server,
            code,
            device_name,
            remote_vault,
            json,
        } => {
            let vault_id = match resolve_vault_arg(&mut client, &vault).await {
                Ok(id) => id,
                Err(code) => return code,
            };
            let remote_vault_id = match remote_vault {
                Some(raw) => match VaultId::from_str(raw.trim()) {
                    Ok(id) => Some(id),
                    Err(err) => {
                        eprintln!("error: invalid --remote-vault UUID: {err}");
                        return ExitCode::FAILURE;
                    }
                },
                None => None,
            };
            let req = SyncPairingRequest {
                vault_id,
                server_url: server,
                pairing_code: code,
                device_name,
                remote_vault_id,
            };
            match client.pair_sync_vault(req).await {
                Ok(status) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&status));
                    }
                    print_sync_status(&status);
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        SyncCommands::Now { vault, json } => {
            let vault_id = match resolve_vault_arg(&mut client, &vault).await {
                Ok(id) => id,
                Err(code) => return code,
            };
            match client.trigger_sync_now(vault_id).await {
                Ok(report) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&report));
                    }
                    println!("Cloud Sync Pass Complete");
                    println!("  vault_id:         {}", report.vault_id);
                    println!("  bootstrapped:     {}", report.bootstrapped);
                    println!("  enqueued_puts:    {}", report.enqueued_puts);
                    println!("  enqueued_deletes: {}", report.enqueued_deletes);
                    println!("  pushed_commits:   {}", report.pushed_commits);
                    println!("  pulled_changes:   {}", report.pulled_changes);
                    println!("  auto_merged:      {}", report.auto_merged);
                    println!("  conflicts:        {}", report.conflicts_recorded);
                    println!("  applied_cursor:   {}", report.applied_cursor);
                    if let Some(ep) = report.vault_epoch {
                        println!("  vault_epoch:      {ep}");
                    }
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        SyncCommands::Pause { ref vault, json } | SyncCommands::Resume { ref vault, json } => {
            let enabled = matches!(action, SyncCommands::Resume { .. });
            let vault_id = match resolve_vault_arg(&mut client, vault).await {
                Ok(id) => id,
                Err(code) => return code,
            };
            match client
                .set_sync_enabled(SyncSetEnabledRequest { vault_id, enabled })
                .await
            {
                Ok(status) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&status));
                    }
                    print_sync_status(&status);
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        SyncCommands::Unbind {
            vault,
            revoke,
            json,
        } => {
            let vault_id = match resolve_vault_arg(&mut client, &vault).await {
                Ok(id) => id,
                Err(code) => return code,
            };
            match client
                .unbind_sync_vault(SyncUnbindRequest {
                    vault_id,
                    revoke_remote_device: revoke,
                })
                .await
            {
                Ok(id) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(
                            &serde_json::json!({
                                "unbound": true,
                                "vault_id": id,
                                "revoked_remote": revoke,
                            }),
                        ));
                    }
                    println!("Unbound vault {id} from cloud sync (local files preserved).");
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        SyncCommands::Storage {
            vault,
            filter,
            sort,
            limit,
            json,
        } => {
            let vault_id = match resolve_vault_arg(&mut client, &vault).await {
                Ok(id) => id,
                Err(code) => return code,
            };
            match client
                .inspect_attachment_governance_filtered(vault_id, filter.into(), sort.into(), limit)
                .await
            {
                Ok(report) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&report));
                    }
                    println!("Attachment & Local Cache Governance");
                    println!("  vault_id:              {}", report.vault_id);
                    println!(
                        "  evictable_local_cache: {} ({} files)",
                        format_file_size(report.evictable_cache_bytes),
                        report.evictable_cache_files
                    );
                    println!(
                        "  vault_originals:       {} ({} files)",
                        format_file_size(report.vault_attachment_bytes),
                        report.vault_attachment_count
                    );
                    println!(
                        "  duplicate_reclaimable: {} ({} files)",
                        format_file_size(report.duplicate_reclaimable_bytes),
                        report.duplicate_attachment_count
                    );
                    println!(
                        "  unreferenced_originals: {} ({} files; never auto-deleted)",
                        format_file_size(report.unreferenced_attachment_bytes),
                        report.unreferenced_attachment_count
                    );
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        SyncCommands::ClearCache { vault, json } => {
            let vault_id = match resolve_vault_arg(&mut client, &vault).await {
                Ok(id) => id,
                Err(code) => return code,
            };
            match client.clear_sync_cache(vault_id).await {
                Ok(resp) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&resp));
                    }
                    println!(
                        "Cleared {} evictable cache file(s) ({}) for vault {}.",
                        resp.removed_files,
                        format_file_size(resp.freed_bytes),
                        resp.vault_id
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

fn print_sync_status(st: &SyncBindingStatus) {
    println!("Cloud Sync Status ({})", st.vault_id);
    println!("  bound:                {}", st.bound);
    println!(
        "  state:                {:?} ({})",
        st.state,
        st.state.label_zh()
    );
    println!("  sync_enabled:         {}", st.sync_enabled);
    if let Some(url) = &st.server_url {
        println!("  server_url:           {url}");
    }
    if let Some(rv) = st.remote_vault_id {
        println!("  remote_vault_id:      {rv}");
    }
    if let Some(dev) = &st.device_id {
        println!("  device_id:            {dev}");
    }
    if let Some(ep) = &st.vault_epoch {
        println!("  vault_epoch:          {ep}");
    }
    println!("  applied_cursor:       {}", st.applied_cursor);
    println!("  sse_connected:        {}", st.sse_connected);
    println!("  pending_outbox:       {}", st.pending_outbox_count);
    println!("  conflict_outbox:      {}", st.conflict_outbox_count);
    println!("  unresolved_recovery:  {}", st.unresolved_recovery_count);
    if let Some(err) = &st.last_error {
        println!("  last_error:           {err}");
    }
}

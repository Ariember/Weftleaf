use std::process::ExitCode;

use clap::{Subcommand, ValueEnum};
use weftleaf_core::{
    BackupLocation, BackupRestoreMode, BackupTargetKind, ConfigureBackupRequest,
    CreateBackupRequest, DeleteBackupRequest, ListBackupsRequest, RestoreBackupRequest,
    WebDavCredentialScope, WebDavSyncConfigureRequest, WebDavSyncSetEnabledRequest,
    WebDavSyncUnbindRequest, WebDavTestConnectionRequest, format_file_size,
};
use weftleaf_protocol::{ProfilePaths, ServiceRequest, ServiceResponse};

use crate::{connect_cli, print_json_result, resolve_vault_arg};

#[derive(Debug, Subcommand)]
pub enum WebDavCommands {
    /// Test connectivity, credentials, and DAV support for a WebDAV endpoint.
    Test {
        #[arg(long)]
        url: String,
        #[arg(long, default_value = "")]
        username: String,
        #[arg(long)]
        password: Option<String>,
        #[arg(long, default_value = "")]
        remote_path: String,
        #[arg(long)]
        json: bool,
    },
    /// Show WebDAV bi-directional sync status for a vault.
    Status {
        #[arg(long)]
        vault: String,
        #[arg(long)]
        json: bool,
    },
    /// Configure and bind WebDAV bi-directional sync for a Notes vault.
    Configure {
        #[arg(long)]
        vault: String,
        #[arg(long)]
        url: String,
        #[arg(long, default_value = "")]
        username: String,
        #[arg(long)]
        password: Option<String>,
        #[arg(long, default_value = "")]
        remote_path: String,
        #[arg(long, default_value_t = 300)]
        interval_secs: u64,
        #[arg(long)]
        paused: bool,
        #[arg(long)]
        json: bool,
    },
    /// Pause WebDAV background sync without losing binding or tracking baseline.
    Pause {
        #[arg(long)]
        vault: String,
        #[arg(long)]
        json: bool,
    },
    /// Resume paused WebDAV background sync.
    Resume {
        #[arg(long)]
        vault: String,
        #[arg(long)]
        json: bool,
    },
    /// Trigger an immediate WebDAV bi-directional sync pass.
    Now {
        #[arg(long)]
        vault: String,
        #[arg(long)]
        json: bool,
    },
    /// Unbind a vault from WebDAV sync (local files are never deleted).
    Unbind {
        #[arg(long)]
        vault: String,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliBackupTarget {
    Local,
    Webdav,
    Both,
}

impl From<CliBackupTarget> for BackupTargetKind {
    fn from(value: CliBackupTarget) -> Self {
        match value {
            CliBackupTarget::Local => BackupTargetKind::Local,
            CliBackupTarget::Webdav => BackupTargetKind::WebDav,
            CliBackupTarget::Both => BackupTargetKind::LocalAndWebDav,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliBackupLocation {
    Local,
    Webdav,
}

impl From<CliBackupLocation> for BackupLocation {
    fn from(value: CliBackupLocation) -> Self {
        match value {
            CliBackupLocation::Local => BackupLocation::Local,
            CliBackupLocation::Webdav => BackupLocation::WebDav,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliRestoreMode {
    NewVault,
    Overwrite,
}

impl From<CliRestoreMode> for BackupRestoreMode {
    fn from(value: CliRestoreMode) -> Self {
        match value {
            CliRestoreMode::NewVault => BackupRestoreMode::NewVault,
            CliRestoreMode::Overwrite => BackupRestoreMode::OverwriteExisting,
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum BackupCommands {
    /// Show backup policy & schedule configuration for a vault.
    Config {
        #[arg(long)]
        vault: String,
        #[arg(long)]
        json: bool,
    },
    /// Configure automatic backup schedule, retention, local directory, and WebDAV target.
    Configure {
        #[arg(long)]
        vault: String,
        #[arg(long)]
        enabled: bool,
        #[arg(long, value_enum, default_value = "local")]
        target: CliBackupTarget,
        #[arg(long, default_value = "")]
        local_dir: String,
        #[arg(long, default_value_t = true)]
        include_attachments: bool,
        #[arg(long, default_value_t = 1440)]
        interval_minutes: u64,
        #[arg(long, default_value_t = 10)]
        max_retention: usize,
        #[arg(long)]
        webdav_url: Option<String>,
        #[arg(long)]
        webdav_username: Option<String>,
        #[arg(long)]
        webdav_password: Option<String>,
        #[arg(long)]
        webdav_remote_path: Option<String>,
        #[arg(long)]
        clear_webdav_password: bool,
        #[arg(long)]
        json: bool,
    },
    /// Create a vault ZIP backup immediately (local, WebDAV, both, or custom output path).
    Now {
        #[arg(long)]
        vault: String,
        #[arg(long, value_enum)]
        target: Option<CliBackupTarget>,
        #[arg(long)]
        no_attachments: bool,
        #[arg(long)]
        label: Option<String>,
        #[arg(long)]
        output: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// List available local and WebDAV backups for a vault.
    List {
        #[arg(long)]
        vault: String,
        #[arg(long)]
        local_only: bool,
        #[arg(long)]
        json: bool,
    },
    /// Delete a specific local or WebDAV backup by backup_id or filename.
    Delete {
        #[arg(long)]
        vault: String,
        #[arg(long, value_enum)]
        location: CliBackupLocation,
        #[arg(long)]
        backup: String,
        #[arg(long)]
        json: bool,
    },
    /// Restore a vault from a local or WebDAV ZIP backup (as new vault or overwrite with safety backup).
    Restore {
        #[arg(long)]
        vault: Option<String>,
        #[arg(long, value_enum, default_value = "local")]
        location: CliBackupLocation,
        #[arg(long)]
        backup: String,
        #[arg(long, value_enum, default_value = "new-vault")]
        mode: CliRestoreMode,
        #[arg(long)]
        target_dir: Option<String>,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

pub async fn run_webdav_cmd(profile: &ProfilePaths, action: WebDavCommands) -> ExitCode {
    let mut client = match connect_cli(profile).await {
        Ok(c) => c,
        Err(code) => return code,
    };

    match action {
        WebDavCommands::Test {
            url,
            username,
            password,
            remote_path,
            json,
        } => {
            let req = WebDavTestConnectionRequest {
                server_url: url,
                username,
                password,
                remote_path,
                fallback_vault_id: None,
                fallback_scope: Some(WebDavCredentialScope::Sync),
            };
            match client
                .send_request(ServiceRequest::TestWebDavConnection(req))
                .await
            {
                Ok(ServiceResponse::WebDavConnectionTested(resp)) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&resp));
                    } else {
                        println!("webdav_ok: {}", resp.ok);
                        println!("url: {}", resp.normalized_url);
                        println!("remote_path: {}", resp.normalized_remote_path);
                        println!("supports_dav: {}", resp.supports_dav);
                        println!("remote_path_exists: {}", resp.remote_path_exists);
                        println!("latency_ms: {}", resp.latency_ms);
                    }
                    ExitCode::SUCCESS
                }
                Ok(other) => {
                    eprintln!("error: unexpected response: {other:?}");
                    ExitCode::FAILURE
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        WebDavCommands::Status { vault, json } => {
            let vault_id = match resolve_vault_arg(&mut client, &vault).await {
                Ok(id) => id,
                Err(code) => return code,
            };
            match client
                .send_request(ServiceRequest::GetWebDavSyncStatus { vault_id })
                .await
            {
                Ok(ServiceResponse::WebDavSyncStatusLoaded(status)) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&*status));
                    } else {
                        println!("vault_id: {}", status.vault_id);
                        println!("bound: {}", status.bound);
                        println!("state: {}", status.state.label_zh());
                        println!("enabled: {}", status.enabled);
                        if let Some(u) = &status.server_url {
                            println!("server_url: {u}");
                        }
                        if let Some(p) = &status.remote_path {
                            println!("remote_path: {p}");
                        }
                        println!("tracked_files: {}", status.tracked_file_count);
                        println!(
                            "unresolved_recoveries: {}",
                            status.unresolved_recovery_count
                        );
                        if let Some(err) = &status.last_error {
                            println!("last_error: {err}");
                        }
                    }
                    ExitCode::SUCCESS
                }
                Ok(other) => {
                    eprintln!("error: unexpected response: {other:?}");
                    ExitCode::FAILURE
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        WebDavCommands::Configure {
            vault,
            url,
            username,
            password,
            remote_path,
            interval_secs,
            paused,
            json,
        } => {
            let vault_id = match resolve_vault_arg(&mut client, &vault).await {
                Ok(id) => id,
                Err(code) => return code,
            };
            let req = WebDavSyncConfigureRequest {
                vault_id,
                server_url: url,
                username,
                password,
                remote_path,
                enabled: !paused,
                sync_interval_secs: interval_secs,
            };
            match client
                .send_request(ServiceRequest::ConfigureWebDavSync(req))
                .await
            {
                Ok(ServiceResponse::WebDavSyncStatusLoaded(status)) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&*status));
                    } else {
                        println!("configured WebDAV sync for vault {}", status.vault_id);
                        println!("state: {}", status.state.label_zh());
                    }
                    ExitCode::SUCCESS
                }
                Ok(other) => {
                    eprintln!("error: unexpected response: {other:?}");
                    ExitCode::FAILURE
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        WebDavCommands::Pause { ref vault, json } | WebDavCommands::Resume { ref vault, json } => {
            let enabled = matches!(action, WebDavCommands::Resume { .. });
            let vault_id = match resolve_vault_arg(&mut client, vault).await {
                Ok(id) => id,
                Err(code) => return code,
            };
            match client
                .send_request(ServiceRequest::SetWebDavSyncEnabled(
                    WebDavSyncSetEnabledRequest { vault_id, enabled },
                ))
                .await
            {
                Ok(ServiceResponse::WebDavSyncStatusLoaded(status)) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&*status));
                    } else {
                        println!("vault {}: {}", status.vault_id, status.state.label_zh());
                    }
                    ExitCode::SUCCESS
                }
                Ok(other) => {
                    eprintln!("error: unexpected response: {other:?}");
                    ExitCode::FAILURE
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        WebDavCommands::Now { vault, json } => {
            let vault_id = match resolve_vault_arg(&mut client, &vault).await {
                Ok(id) => id,
                Err(code) => return code,
            };
            match client
                .send_request(ServiceRequest::TriggerWebDavSyncNow { vault_id })
                .await
            {
                Ok(ServiceResponse::WebDavSyncTriggered(rep)) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&*rep));
                    } else {
                        println!(
                            "webdav sync completed in {} ms: uploaded={} downloaded={} merged={} conflicts={} deleted_remote={} deleted_local={}",
                            rep.elapsed_ms,
                            rep.uploaded,
                            rep.downloaded,
                            rep.merged,
                            rep.conflicts_recorded,
                            rep.deleted_remote,
                            rep.deleted_local
                        );
                    }
                    ExitCode::SUCCESS
                }
                Ok(other) => {
                    eprintln!("error: unexpected response: {other:?}");
                    ExitCode::FAILURE
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        WebDavCommands::Unbind { vault, json } => {
            let vault_id = match resolve_vault_arg(&mut client, &vault).await {
                Ok(id) => id,
                Err(code) => return code,
            };
            match client
                .send_request(ServiceRequest::UnbindWebDavSync(WebDavSyncUnbindRequest {
                    vault_id,
                }))
                .await
            {
                Ok(ServiceResponse::WebDavSyncUnbound { vault_id }) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(
                            &serde_json::json!({ "unbound": true, "vault_id": vault_id }),
                        ));
                    } else {
                        println!("unbound WebDAV sync for vault {vault_id}");
                    }
                    ExitCode::SUCCESS
                }
                Ok(other) => {
                    eprintln!("error: unexpected response: {other:?}");
                    ExitCode::FAILURE
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
    }
}

pub async fn run_backup_cmd(profile: &ProfilePaths, action: BackupCommands) -> ExitCode {
    let mut client = match connect_cli(profile).await {
        Ok(c) => c,
        Err(code) => return code,
    };

    match action {
        BackupCommands::Config { vault, json } => {
            let vault_id = match resolve_vault_arg(&mut client, &vault).await {
                Ok(id) => id,
                Err(code) => return code,
            };
            match client
                .send_request(ServiceRequest::GetBackupConfig { vault_id })
                .await
            {
                Ok(ServiceResponse::BackupConfigLoaded(cfg)) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&*cfg));
                    } else {
                        println!("vault_id: {}", cfg.vault_id);
                        println!("scheduled_enabled: {}", cfg.enabled);
                        println!("target: {}", cfg.target_kind.label_zh());
                        println!("local_dir: {}", cfg.effective_local_dir);
                        println!("include_attachments: {}", cfg.include_attachments);
                        println!("interval_minutes: {}", cfg.interval_minutes);
                        println!("max_retention: {}", cfg.max_retention);
                        if let Some(url) = &cfg.webdav_url {
                            println!("webdav_url: {url}");
                        }
                        if let Some(err) = &cfg.last_error {
                            println!("last_error: {err}");
                        }
                    }
                    ExitCode::SUCCESS
                }
                Ok(other) => {
                    eprintln!("error: unexpected response: {other:?}");
                    ExitCode::FAILURE
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        BackupCommands::Configure {
            vault,
            enabled,
            target,
            local_dir,
            include_attachments,
            interval_minutes,
            max_retention,
            webdav_url,
            webdav_username,
            webdav_password,
            webdav_remote_path,
            clear_webdav_password,
            json,
        } => {
            let vault_id = match resolve_vault_arg(&mut client, &vault).await {
                Ok(id) => id,
                Err(code) => return code,
            };
            let req = ConfigureBackupRequest {
                vault_id,
                enabled,
                target_kind: target.into(),
                local_dir,
                include_attachments,
                interval_minutes,
                max_retention,
                webdav_url,
                webdav_username,
                webdav_password,
                webdav_remote_path,
                clear_webdav_password,
            };
            match client
                .send_request(ServiceRequest::ConfigureBackup(req))
                .await
            {
                Ok(ServiceResponse::BackupConfigLoaded(cfg)) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&*cfg));
                    } else {
                        println!("updated backup config for vault {}", cfg.vault_id);
                        println!(
                            "target: {} | local_dir: {}",
                            cfg.target_kind.label_zh(),
                            cfg.effective_local_dir
                        );
                    }
                    ExitCode::SUCCESS
                }
                Ok(other) => {
                    eprintln!("error: unexpected response: {other:?}");
                    ExitCode::FAILURE
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        BackupCommands::Now {
            vault,
            target,
            no_attachments,
            label,
            output,
            json,
        } => {
            let vault_id = match resolve_vault_arg(&mut client, &vault).await {
                Ok(id) => id,
                Err(code) => return code,
            };
            let req = CreateBackupRequest {
                vault_id,
                target_kind: target.map(Into::into),
                include_attachments: if no_attachments { Some(false) } else { None },
                label,
                output_path: output,
            };
            match client
                .send_request(ServiceRequest::CreateBackupNow(req))
                .await
            {
                Ok(ServiceResponse::BackupCreated(resp)) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&*resp));
                    } else {
                        println!("backup finished in {} ms", resp.elapsed_ms);
                        if let Some(loc) = &resp.local_backup {
                            println!(
                                "local: {} ({}, {} files)",
                                loc.storage_path,
                                format_file_size(loc.archive_size_bytes),
                                loc.file_count
                            );
                        }
                        if let Some(dav) = &resp.webdav_backup {
                            println!(
                                "webdav: {} ({})",
                                dav.storage_path,
                                format_file_size(dav.archive_size_bytes)
                            );
                        }
                        if resp.pruned_local_count > 0 || resp.pruned_webdav_count > 0 {
                            println!(
                                "pruned: local={} webdav={}",
                                resp.pruned_local_count, resp.pruned_webdav_count
                            );
                        }
                    }
                    ExitCode::SUCCESS
                }
                Ok(other) => {
                    eprintln!("error: unexpected response: {other:?}");
                    ExitCode::FAILURE
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        BackupCommands::List {
            vault,
            local_only,
            json,
        } => {
            let vault_id = match resolve_vault_arg(&mut client, &vault).await {
                Ok(id) => id,
                Err(code) => return code,
            };
            let req = ListBackupsRequest {
                vault_id,
                include_webdav: !local_only,
            };
            match client.send_request(ServiceRequest::ListBackups(req)).await {
                Ok(ServiceResponse::BackupsListed(resp)) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&*resp));
                    } else {
                        println!("Local backups ({}):", resp.local_backups.len());
                        for b in &resp.local_backups {
                            println!(
                                "  - {} [{}] ({}) id={}",
                                b.file_name,
                                b.trigger.label_zh(),
                                format_file_size(b.archive_size_bytes),
                                b.backup_id
                            );
                        }
                        println!("WebDAV backups ({}):", resp.webdav_backups.len());
                        for b in &resp.webdav_backups {
                            println!(
                                "  - {} [{}] ({}) id={}",
                                b.file_name,
                                b.trigger.label_zh(),
                                format_file_size(b.archive_size_bytes),
                                b.backup_id
                            );
                        }
                        if let Some(err) = &resp.webdav_error {
                            println!("webdav_warning: {err}");
                        }
                    }
                    ExitCode::SUCCESS
                }
                Ok(other) => {
                    eprintln!("error: unexpected response: {other:?}");
                    ExitCode::FAILURE
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        BackupCommands::Delete {
            vault,
            location,
            backup,
            json,
        } => {
            let vault_id = match resolve_vault_arg(&mut client, &vault).await {
                Ok(id) => id,
                Err(code) => return code,
            };
            let req = DeleteBackupRequest {
                vault_id,
                location: location.into(),
                backup_id_or_name: backup,
            };
            match client.send_request(ServiceRequest::DeleteBackup(req)).await {
                Ok(ServiceResponse::BackupDeleted(resp)) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&resp));
                    } else {
                        println!(
                            "deleted={} location={} file={}",
                            resp.deleted,
                            resp.location.as_str(),
                            resp.file_name
                        );
                    }
                    ExitCode::SUCCESS
                }
                Ok(other) => {
                    eprintln!("error: unexpected response: {other:?}");
                    ExitCode::FAILURE
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        BackupCommands::Restore {
            vault,
            location,
            backup,
            mode,
            target_dir,
            name,
            json,
        } => {
            let vault_id = match vault {
                Some(v) => match resolve_vault_arg(&mut client, &v).await {
                    Ok(id) => Some(id),
                    Err(code) => return code,
                },
                None => None,
            };
            let req = RestoreBackupRequest {
                vault_id,
                location: location.into(),
                backup_path_or_name: backup,
                mode: mode.into(),
                target_root_path: target_dir,
                new_vault_name: name,
            };
            match client
                .send_request(ServiceRequest::RestoreBackup(req))
                .await
            {
                Ok(ServiceResponse::BackupRestored(resp)) => {
                    if json {
                        return print_json_result(serde_json::to_string_pretty(&*resp));
                    } else {
                        println!(
                            "restored vault `{}` ({}) at {} in {} ms (files={}, archived_stale={})",
                            resp.vault_name,
                            resp.vault_id,
                            resp.root_path,
                            resp.elapsed_ms,
                            resp.restored_files,
                            resp.archived_stale_files
                        );
                        if let Some(safety) = &resp.safety_backup {
                            println!("pre_restore_safety_backup: {}", safety.storage_path);
                        }
                    }
                    ExitCode::SUCCESS
                }
                Ok(other) => {
                    eprintln!("error: unexpected response: {other:?}");
                    ExitCode::FAILURE
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    ExitCode::FAILURE
                }
            }
        }
    }
}

use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{OptionalExtension, params};
use weftleaf_core::{
    BackupLocation, BackupRecord, BackupTargetKind, BackupTriggerKind, CoreError, ErrorCode,
    VaultId,
};

use crate::state_db::StateDb;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebDavSyncBindingRecord {
    pub vault_id: VaultId,
    pub server_url: String,
    pub username: String,
    pub remote_path: String,
    pub sync_interval_secs: u64,
    pub enabled: bool,
    pub last_synced_at_ms: Option<i64>,
    pub last_error: Option<String>,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebDavSyncEntryRecord {
    pub vault_id: VaultId,
    pub relative_path: String,
    pub path_fold_key: String,
    pub last_local_hash: Option<String>,
    pub last_local_size: Option<u64>,
    pub last_remote_etag: Option<String>,
    pub last_remote_modified: Option<String>,
    pub last_remote_size: Option<u64>,
    pub ancestor_blob_id: Option<String>,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupConfigRecord {
    pub vault_id: VaultId,
    pub enabled: bool,
    pub target_kind: BackupTargetKind,
    pub local_dir: String,
    pub include_attachments: bool,
    pub interval_minutes: u64,
    pub max_retention: usize,
    pub webdav_url: Option<String>,
    pub webdav_username: Option<String>,
    pub webdav_remote_path: Option<String>,
    pub last_backup_at_ms: Option<i64>,
    pub last_error: Option<String>,
    pub updated_at_ms: i64,
}

impl StateDb {
    // ── webdav_sync_bindings ─────────────────────────────────────────────────

    pub fn upsert_webdav_sync_binding(
        &self,
        binding: &WebDavSyncBindingRecord,
    ) -> Result<(), CoreError> {
        let now = if binding.updated_at_ms > 0 {
            binding.updated_at_ms
        } else {
            now_unix_ms()
        };
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO webdav_sync_bindings (
                    vault_id, server_url, username, remote_path, sync_interval_secs,
                    enabled, last_synced_at_ms, last_error, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(vault_id) DO UPDATE SET
                    server_url = excluded.server_url,
                    username = excluded.username,
                    remote_path = excluded.remote_path,
                    sync_interval_secs = excluded.sync_interval_secs,
                    enabled = excluded.enabled,
                    last_synced_at_ms = excluded.last_synced_at_ms,
                    last_error = excluded.last_error,
                    updated_at_ms = excluded.updated_at_ms",
                params![
                    binding.vault_id.to_string(),
                    &binding.server_url,
                    &binding.username,
                    &binding.remote_path,
                    binding.sync_interval_secs as i64,
                    i32::from(binding.enabled),
                    binding.last_synced_at_ms,
                    &binding.last_error,
                    now,
                ],
            )
            .map_err(map_sql_err)?;
            Ok(())
        })
    }

    pub fn get_webdav_sync_binding(
        &self,
        vault_id: VaultId,
    ) -> Result<Option<WebDavSyncBindingRecord>, CoreError> {
        let vid = vault_id.to_string();
        self.with_conn(|conn| {
            let row = conn
                .query_row(
                    "SELECT vault_id, server_url, username, remote_path, sync_interval_secs,
                            enabled, last_synced_at_ms, last_error, updated_at_ms
                     FROM webdav_sync_bindings
                     WHERE vault_id = ?1",
                    params![&vid],
                    parse_webdav_binding_row,
                )
                .optional()
                .map_err(map_sql_err)?;
            match row {
                Some(parsed) => Ok(Some(parsed?)),
                None => Ok(None),
            }
        })
    }

    pub fn list_webdav_sync_bindings(&self) -> Result<Vec<WebDavSyncBindingRecord>, CoreError> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT vault_id, server_url, username, remote_path, sync_interval_secs,
                            enabled, last_synced_at_ms, last_error, updated_at_ms
                     FROM webdav_sync_bindings
                     ORDER BY vault_id ASC",
                )
                .map_err(map_sql_err)?;
            let rows = stmt
                .query_map([], parse_webdav_binding_row)
                .map_err(map_sql_err)?;
            let mut out = Vec::new();
            for item in rows {
                out.push(item.map_err(map_sql_err)??);
            }
            Ok(out)
        })
    }

    pub fn delete_webdav_sync_binding(&self, vault_id: VaultId) -> Result<(), CoreError> {
        let vid = vault_id.to_string();
        self.with_conn(|conn| {
            let tx = conn.unchecked_transaction().map_err(map_sql_err)?;
            tx.execute(
                "DELETE FROM webdav_sync_entries WHERE vault_id = ?1",
                params![&vid],
            )
            .map_err(map_sql_err)?;
            tx.execute(
                "DELETE FROM webdav_sync_bindings WHERE vault_id = ?1",
                params![&vid],
            )
            .map_err(map_sql_err)?;
            tx.commit().map_err(map_sql_err)?;
            Ok(())
        })
    }

    // ── webdav_sync_entries ──────────────────────────────────────────────────

    pub fn upsert_webdav_sync_entry(&self, entry: &WebDavSyncEntryRecord) -> Result<(), CoreError> {
        let now = if entry.updated_at_ms > 0 {
            entry.updated_at_ms
        } else {
            now_unix_ms()
        };
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO webdav_sync_entries (
                    vault_id, relative_path, path_fold_key, last_local_hash,
                    last_local_size, last_remote_etag, last_remote_modified,
                    last_remote_size, ancestor_blob_id, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT(vault_id, relative_path) DO UPDATE SET
                    path_fold_key = excluded.path_fold_key,
                    last_local_hash = excluded.last_local_hash,
                    last_local_size = excluded.last_local_size,
                    last_remote_etag = excluded.last_remote_etag,
                    last_remote_modified = excluded.last_remote_modified,
                    last_remote_size = excluded.last_remote_size,
                    ancestor_blob_id = excluded.ancestor_blob_id,
                    updated_at_ms = excluded.updated_at_ms",
                params![
                    entry.vault_id.to_string(),
                    &entry.relative_path,
                    &entry.path_fold_key,
                    &entry.last_local_hash,
                    entry.last_local_size.map(|v| v as i64),
                    &entry.last_remote_etag,
                    &entry.last_remote_modified,
                    entry.last_remote_size.map(|v| v as i64),
                    &entry.ancestor_blob_id,
                    now,
                ],
            )
            .map_err(map_sql_err)?;
            Ok(())
        })
    }

    pub fn list_webdav_sync_entries(
        &self,
        vault_id: VaultId,
    ) -> Result<Vec<WebDavSyncEntryRecord>, CoreError> {
        let vid = vault_id.to_string();
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT vault_id, relative_path, path_fold_key, last_local_hash,
                            last_local_size, last_remote_etag, last_remote_modified,
                            last_remote_size, ancestor_blob_id, updated_at_ms
                     FROM webdav_sync_entries
                     WHERE vault_id = ?1
                     ORDER BY relative_path ASC",
                )
                .map_err(map_sql_err)?;
            let rows = stmt
                .query_map(params![&vid], parse_webdav_entry_row)
                .map_err(map_sql_err)?;
            let mut out = Vec::new();
            for item in rows {
                out.push(item.map_err(map_sql_err)??);
            }
            Ok(out)
        })
    }

    pub fn count_webdav_sync_entries(&self, vault_id: VaultId) -> Result<usize, CoreError> {
        let vid = vault_id.to_string();
        self.with_conn(|conn| {
            let count: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM webdav_sync_entries WHERE vault_id = ?1",
                    params![&vid],
                    |row| row.get(0),
                )
                .map_err(map_sql_err)?;
            Ok(count.max(0) as usize)
        })
    }

    pub fn delete_webdav_sync_entry(
        &self,
        vault_id: VaultId,
        relative_path: &str,
    ) -> Result<(), CoreError> {
        let vid = vault_id.to_string();
        self.with_conn(|conn| {
            conn.execute(
                "DELETE FROM webdav_sync_entries WHERE vault_id = ?1 AND relative_path = ?2",
                params![&vid, relative_path],
            )
            .map_err(map_sql_err)?;
            Ok(())
        })
    }

    pub fn clear_webdav_sync_entries(&self, vault_id: VaultId) -> Result<(), CoreError> {
        let vid = vault_id.to_string();
        self.with_conn(|conn| {
            conn.execute(
                "DELETE FROM webdav_sync_entries WHERE vault_id = ?1",
                params![&vid],
            )
            .map_err(map_sql_err)?;
            Ok(())
        })
    }

    // ── backup_configs ───────────────────────────────────────────────────────

    pub fn upsert_backup_config(&self, cfg: &BackupConfigRecord) -> Result<(), CoreError> {
        let now = if cfg.updated_at_ms > 0 {
            cfg.updated_at_ms
        } else {
            now_unix_ms()
        };
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO backup_configs (
                    vault_id, enabled, target_kind, local_dir, include_attachments,
                    interval_minutes, max_retention, webdav_url, webdav_username,
                    webdav_remote_path, last_backup_at_ms, last_error, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
                 ON CONFLICT(vault_id) DO UPDATE SET
                    enabled = excluded.enabled,
                    target_kind = excluded.target_kind,
                    local_dir = excluded.local_dir,
                    include_attachments = excluded.include_attachments,
                    interval_minutes = excluded.interval_minutes,
                    max_retention = excluded.max_retention,
                    webdav_url = excluded.webdav_url,
                    webdav_username = excluded.webdav_username,
                    webdav_remote_path = excluded.webdav_remote_path,
                    last_backup_at_ms = excluded.last_backup_at_ms,
                    last_error = excluded.last_error,
                    updated_at_ms = excluded.updated_at_ms",
                params![
                    cfg.vault_id.to_string(),
                    i32::from(cfg.enabled),
                    cfg.target_kind.as_str(),
                    &cfg.local_dir,
                    i32::from(cfg.include_attachments),
                    cfg.interval_minutes as i64,
                    cfg.max_retention as i64,
                    &cfg.webdav_url,
                    &cfg.webdav_username,
                    &cfg.webdav_remote_path,
                    cfg.last_backup_at_ms,
                    &cfg.last_error,
                    now,
                ],
            )
            .map_err(map_sql_err)?;
            Ok(())
        })
    }

    pub fn get_backup_config(
        &self,
        vault_id: VaultId,
    ) -> Result<Option<BackupConfigRecord>, CoreError> {
        let vid = vault_id.to_string();
        self.with_conn(|conn| {
            let row = conn
                .query_row(
                    "SELECT vault_id, enabled, target_kind, local_dir, include_attachments,
                            interval_minutes, max_retention, webdav_url, webdav_username,
                            webdav_remote_path, last_backup_at_ms, last_error, updated_at_ms
                     FROM backup_configs
                     WHERE vault_id = ?1",
                    params![&vid],
                    parse_backup_config_row,
                )
                .optional()
                .map_err(map_sql_err)?;
            match row {
                Some(parsed) => Ok(Some(parsed?)),
                None => Ok(None),
            }
        })
    }

    pub fn list_enabled_backup_configs(&self) -> Result<Vec<BackupConfigRecord>, CoreError> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT vault_id, enabled, target_kind, local_dir, include_attachments,
                            interval_minutes, max_retention, webdav_url, webdav_username,
                            webdav_remote_path, last_backup_at_ms, last_error, updated_at_ms
                     FROM backup_configs
                     WHERE enabled = 1
                     ORDER BY vault_id ASC",
                )
                .map_err(map_sql_err)?;
            let rows = stmt
                .query_map([], parse_backup_config_row)
                .map_err(map_sql_err)?;
            let mut out = Vec::new();
            for item in rows {
                out.push(item.map_err(map_sql_err)??);
            }
            Ok(out)
        })
    }

    // ── backup_records ───────────────────────────────────────────────────────

    pub fn insert_backup_record(&self, record: &BackupRecord) -> Result<(), CoreError> {
        self.with_conn(|conn| {
            conn.execute(
                "INSERT OR REPLACE INTO backup_records (
                    backup_id, vault_id, vault_name, trigger_kind, location, file_name,
                    storage_path, archive_size_bytes, file_count, markdown_count,
                    canvas_count, attachment_count, content_hash, created_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                params![
                    &record.backup_id,
                    record.vault_id.to_string(),
                    &record.vault_name,
                    record.trigger.as_str(),
                    record.location.as_str(),
                    &record.file_name,
                    &record.storage_path,
                    record.archive_size_bytes as i64,
                    record.file_count as i64,
                    record.markdown_count as i64,
                    record.canvas_count as i64,
                    record.attachment_count as i64,
                    &record.content_hash,
                    record.created_at_ms,
                ],
            )
            .map_err(map_sql_err)?;
            Ok(())
        })
    }

    pub fn list_backup_records(
        &self,
        vault_id: VaultId,
        location: Option<BackupLocation>,
    ) -> Result<Vec<BackupRecord>, CoreError> {
        let vid = vault_id.to_string();
        self.with_conn(|conn| {
            let mut out = Vec::new();
            if let Some(loc) = location {
                let mut stmt = conn
                    .prepare(
                        "SELECT backup_id, vault_id, vault_name, trigger_kind, location, file_name,
                                storage_path, archive_size_bytes, file_count, markdown_count,
                                canvas_count, attachment_count, content_hash, created_at_ms
                         FROM backup_records
                         WHERE vault_id = ?1 AND location = ?2
                         ORDER BY created_at_ms DESC",
                    )
                    .map_err(map_sql_err)?;
                let rows = stmt
                    .query_map(params![&vid, loc.as_str()], parse_backup_record_row)
                    .map_err(map_sql_err)?;
                for item in rows {
                    out.push(item.map_err(map_sql_err)??);
                }
            } else {
                let mut stmt = conn
                    .prepare(
                        "SELECT backup_id, vault_id, vault_name, trigger_kind, location, file_name,
                                storage_path, archive_size_bytes, file_count, markdown_count,
                                canvas_count, attachment_count, content_hash, created_at_ms
                         FROM backup_records
                         WHERE vault_id = ?1
                         ORDER BY created_at_ms DESC",
                    )
                    .map_err(map_sql_err)?;
                let rows = stmt
                    .query_map(params![&vid], parse_backup_record_row)
                    .map_err(map_sql_err)?;
                for item in rows {
                    out.push(item.map_err(map_sql_err)??);
                }
            }
            Ok(out)
        })
    }

    pub fn get_backup_record(&self, backup_id: &str) -> Result<Option<BackupRecord>, CoreError> {
        self.with_conn(|conn| {
            let row = conn
                .query_row(
                    "SELECT backup_id, vault_id, vault_name, trigger_kind, location, file_name,
                            storage_path, archive_size_bytes, file_count, markdown_count,
                            canvas_count, attachment_count, content_hash, created_at_ms
                     FROM backup_records
                     WHERE backup_id = ?1",
                    params![backup_id],
                    parse_backup_record_row,
                )
                .optional()
                .map_err(map_sql_err)?;
            match row {
                Some(parsed) => Ok(Some(parsed?)),
                None => Ok(None),
            }
        })
    }

    pub fn delete_backup_record(&self, backup_id: &str) -> Result<bool, CoreError> {
        self.with_conn(|conn| {
            let affected = conn
                .execute(
                    "DELETE FROM backup_records WHERE backup_id = ?1",
                    params![backup_id],
                )
                .map_err(map_sql_err)?;
            Ok(affected > 0)
        })
    }

    pub fn delete_backup_record_by_name(
        &self,
        vault_id: VaultId,
        location: BackupLocation,
        file_name: &str,
    ) -> Result<bool, CoreError> {
        let vid = vault_id.to_string();
        self.with_conn(|conn| {
            let affected = conn
                .execute(
                    "DELETE FROM backup_records
                     WHERE vault_id = ?1 AND location = ?2 AND file_name = ?3",
                    params![&vid, location.as_str(), file_name],
                )
                .map_err(map_sql_err)?;
            Ok(affected > 0)
        })
    }
}

fn parse_webdav_binding_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<WebDavSyncBindingRecord, CoreError>> {
    let vault_id_str: String = row.get(0)?;
    let server_url: String = row.get(1)?;
    let username: String = row.get(2)?;
    let remote_path: String = row.get(3)?;
    let sync_interval_secs: i64 = row.get(4)?;
    let enabled: i32 = row.get(5)?;
    let last_synced_at_ms: Option<i64> = row.get(6)?;
    let last_error: Option<String> = row.get(7)?;
    let updated_at_ms: i64 = row.get(8)?;
    Ok(
        VaultId::from_str(&vault_id_str).map(|vault_id| WebDavSyncBindingRecord {
            vault_id,
            server_url,
            username,
            remote_path,
            sync_interval_secs: sync_interval_secs.max(0) as u64,
            enabled: enabled != 0,
            last_synced_at_ms,
            last_error,
            updated_at_ms,
        }),
    )
}

fn parse_webdav_entry_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<WebDavSyncEntryRecord, CoreError>> {
    let vault_id_str: String = row.get(0)?;
    let relative_path: String = row.get(1)?;
    let path_fold_key: String = row.get(2)?;
    let last_local_hash: Option<String> = row.get(3)?;
    let last_local_size: Option<i64> = row.get(4)?;
    let last_remote_etag: Option<String> = row.get(5)?;
    let last_remote_modified: Option<String> = row.get(6)?;
    let last_remote_size: Option<i64> = row.get(7)?;
    let ancestor_blob_id: Option<String> = row.get(8)?;
    let updated_at_ms: i64 = row.get(9)?;
    Ok(
        VaultId::from_str(&vault_id_str).map(|vault_id| WebDavSyncEntryRecord {
            vault_id,
            relative_path,
            path_fold_key,
            last_local_hash,
            last_local_size: last_local_size.map(|v| v.max(0) as u64),
            last_remote_etag,
            last_remote_modified,
            last_remote_size: last_remote_size.map(|v| v.max(0) as u64),
            ancestor_blob_id,
            updated_at_ms,
        }),
    )
}

fn parse_backup_config_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<BackupConfigRecord, CoreError>> {
    let vault_id_str: String = row.get(0)?;
    let enabled: i32 = row.get(1)?;
    let target_kind_str: String = row.get(2)?;
    let local_dir: String = row.get(3)?;
    let include_attachments: i32 = row.get(4)?;
    let interval_minutes: i64 = row.get(5)?;
    let max_retention: i64 = row.get(6)?;
    let webdav_url: Option<String> = row.get(7)?;
    let webdav_username: Option<String> = row.get(8)?;
    let webdav_remote_path: Option<String> = row.get(9)?;
    let last_backup_at_ms: Option<i64> = row.get(10)?;
    let last_error: Option<String> = row.get(11)?;
    let updated_at_ms: i64 = row.get(12)?;
    Ok(
        VaultId::from_str(&vault_id_str).map(|vault_id| BackupConfigRecord {
            vault_id,
            enabled: enabled != 0,
            target_kind: BackupTargetKind::parse(&target_kind_str)
                .unwrap_or(BackupTargetKind::Local),
            local_dir,
            include_attachments: include_attachments != 0,
            interval_minutes: interval_minutes.max(0) as u64,
            max_retention: max_retention.max(1) as usize,
            webdav_url,
            webdav_username,
            webdav_remote_path,
            last_backup_at_ms,
            last_error,
            updated_at_ms,
        }),
    )
}

fn parse_backup_record_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<BackupRecord, CoreError>> {
    let backup_id: String = row.get(0)?;
    let vault_id_str: String = row.get(1)?;
    let vault_name: String = row.get(2)?;
    let trigger_str: String = row.get(3)?;
    let location_str: String = row.get(4)?;
    let file_name: String = row.get(5)?;
    let storage_path: String = row.get(6)?;
    let archive_size_bytes: i64 = row.get(7)?;
    let file_count: i64 = row.get(8)?;
    let markdown_count: i64 = row.get(9)?;
    let canvas_count: i64 = row.get(10)?;
    let attachment_count: i64 = row.get(11)?;
    let content_hash: String = row.get(12)?;
    let created_at_ms: i64 = row.get(13)?;
    Ok(
        VaultId::from_str(&vault_id_str).map(|vault_id| BackupRecord {
            backup_id,
            vault_id,
            vault_name,
            trigger: BackupTriggerKind::parse(&trigger_str).unwrap_or(BackupTriggerKind::Manual),
            location: BackupLocation::parse(&location_str).unwrap_or(BackupLocation::Local),
            file_name,
            storage_path,
            archive_size_bytes: archive_size_bytes.max(0) as u64,
            file_count: file_count.max(0) as u64,
            markdown_count: markdown_count.max(0) as u64,
            canvas_count: canvas_count.max(0) as u64,
            attachment_count: attachment_count.max(0) as u64,
            content_hash,
            created_at_ms,
        }),
    )
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn map_sql_err(err: rusqlite::Error) -> CoreError {
    CoreError::new(
        ErrorCode::Internal,
        format!("sqlite error in webdav/backup store: {err}"),
    )
}

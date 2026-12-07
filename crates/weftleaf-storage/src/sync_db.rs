use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{OptionalExtension, params};
use weftleaf_core::{CoreError, ErrorCode, OperationId, SourceId, VaultId};

use crate::state_db::StateDb;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncBindingRecord {
    pub vault_id: VaultId,
    pub server_url: String,
    pub server_id: String,
    pub remote_vault_id: String,
    pub device_id: String,
    pub vault_epoch: Option<String>,
    pub enc_mode: String,
    pub applied_cursor: u64,
    pub bootstrap_watermark: Option<u64>,
    pub bootstrap_page_token: Option<String>,
    pub sync_enabled: bool,
    pub last_synced_at_ms: Option<i64>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncObjectRecord {
    pub vault_id: VaultId,
    pub source_id: SourceId,
    pub base_head_version: u64,
    pub base_path: Option<String>,
    pub base_path_fold_key: Option<String>,
    pub base_blob_id: Option<String>,
    pub base_byte_length: Option<u64>,
    pub base_deleted: bool,
    pub ancestor_blob_id: Option<String>,
    /// `"materialized"` | `"metadata_only"` | `"pinned"`
    pub materialized_state: String,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncOutboxRecord {
    pub op_id: OperationId,
    pub vault_id: VaultId,
    pub source_id: SourceId,
    pub expected_head_version: u64,
    /// `"put"` | `"delete"`
    pub kind: String,
    pub target_path: Option<String>,
    pub target_path_fold_key: Option<String>,
    pub blob_id: Option<String>,
    pub byte_length: Option<u64>,
    pub staged_blob_path: Option<String>,
    /// `"pending"` | `"uploading"` | `"committing"` | `"conflict"` | `"error"`
    pub status: String,
    pub attempt_count: u32,
    pub next_attempt_at_ms: Option<i64>,
    pub last_error_code: Option<String>,
    pub last_error: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncTransferRecord {
    pub transfer_id: String,
    pub vault_id: VaultId,
    /// `"upload"` | `"download"`
    pub direction: String,
    pub op_id: Option<OperationId>,
    pub blob_id: String,
    pub upload_id: Option<String>,
    pub total_bytes: u64,
    pub completed_bytes: u64,
    pub part_size: Option<u64>,
    pub completed_parts_json: Option<String>,
    pub temp_file_path: String,
    pub os_task_id: Option<String>,
    /// `"queued"` | `"running"` | `"paused"` | `"completed"` | `"failed"`
    pub status: String,
    pub expires_at_ms: Option<i64>,
    pub updated_at_ms: i64,
}

impl StateDb {
    // ── sync_bindings ────────────────────────────────────────────────────────

    pub fn upsert_sync_binding(&self, binding: &SyncBindingRecord) -> Result<(), CoreError> {
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO sync_bindings (
                    vault_id, server_url, server_id, remote_vault_id, device_id,
                    vault_epoch, enc_mode, applied_cursor, bootstrap_watermark,
                    bootstrap_page_token, sync_enabled, last_synced_at_ms, last_error
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
                 ON CONFLICT(vault_id) DO UPDATE SET
                    server_url = excluded.server_url,
                    server_id = excluded.server_id,
                    remote_vault_id = excluded.remote_vault_id,
                    device_id = excluded.device_id,
                    vault_epoch = excluded.vault_epoch,
                    enc_mode = excluded.enc_mode,
                    applied_cursor = excluded.applied_cursor,
                    bootstrap_watermark = excluded.bootstrap_watermark,
                    bootstrap_page_token = excluded.bootstrap_page_token,
                    sync_enabled = excluded.sync_enabled,
                    last_synced_at_ms = excluded.last_synced_at_ms,
                    last_error = excluded.last_error",
                params![
                    binding.vault_id.to_string(),
                    &binding.server_url,
                    &binding.server_id,
                    &binding.remote_vault_id,
                    &binding.device_id,
                    binding.vault_epoch.as_deref(),
                    &binding.enc_mode,
                    i64::try_from(binding.applied_cursor).unwrap_or(i64::MAX),
                    binding
                        .bootstrap_watermark
                        .map(|v| i64::try_from(v).unwrap_or(i64::MAX)),
                    binding.bootstrap_page_token.as_deref(),
                    i64::from(binding.sync_enabled),
                    binding.last_synced_at_ms,
                    binding.last_error.as_deref(),
                ],
            )
            .map_err(map_sql_err)?;
            Ok(())
        })
    }

    pub fn get_sync_binding(
        &self,
        vault_id: VaultId,
    ) -> Result<Option<SyncBindingRecord>, CoreError> {
        self.with_conn(|conn| {
            let row = conn
                .query_row(
                    "SELECT server_url, server_id, remote_vault_id, device_id,
                            vault_epoch, enc_mode, applied_cursor, bootstrap_watermark,
                            bootstrap_page_token, sync_enabled, last_synced_at_ms, last_error
                     FROM sync_bindings
                     WHERE vault_id = ?1",
                    params![vault_id.to_string()],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, String>(3)?,
                            row.get::<_, Option<String>>(4)?,
                            row.get::<_, String>(5)?,
                            row.get::<_, i64>(6)?,
                            row.get::<_, Option<i64>>(7)?,
                            row.get::<_, Option<String>>(8)?,
                            row.get::<_, i64>(9)?,
                            row.get::<_, Option<i64>>(10)?,
                            row.get::<_, Option<String>>(11)?,
                        ))
                    },
                )
                .optional()
                .map_err(map_sql_err)?;
            let Some((
                server_url,
                server_id,
                remote_vault_id,
                device_id,
                vault_epoch,
                enc_mode,
                applied_cursor,
                bootstrap_watermark,
                bootstrap_page_token,
                sync_enabled,
                last_synced_at_ms,
                last_error,
            )) = row
            else {
                return Ok(None);
            };
            Ok(Some(SyncBindingRecord {
                vault_id,
                server_url,
                server_id,
                remote_vault_id,
                device_id,
                vault_epoch,
                enc_mode,
                applied_cursor: u64::try_from(applied_cursor).unwrap_or(0),
                bootstrap_watermark: bootstrap_watermark.and_then(|v| u64::try_from(v).ok()),
                bootstrap_page_token,
                sync_enabled: sync_enabled != 0,
                last_synced_at_ms,
                last_error,
            }))
        })
    }

    pub fn list_sync_bindings(&self) -> Result<Vec<SyncBindingRecord>, CoreError> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT vault_id, server_url, server_id, remote_vault_id, device_id,
                            vault_epoch, enc_mode, applied_cursor, bootstrap_watermark,
                            bootstrap_page_token, sync_enabled, last_synced_at_ms, last_error
                     FROM sync_bindings
                     ORDER BY vault_id ASC",
                )
                .map_err(map_sql_err)?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, Option<String>>(5)?,
                        row.get::<_, String>(6)?,
                        row.get::<_, i64>(7)?,
                        row.get::<_, Option<i64>>(8)?,
                        row.get::<_, Option<String>>(9)?,
                        row.get::<_, i64>(10)?,
                        row.get::<_, Option<i64>>(11)?,
                        row.get::<_, Option<String>>(12)?,
                    ))
                })
                .map_err(map_sql_err)?;
            let mut out = Vec::new();
            for item in rows {
                let (
                    vid,
                    server_url,
                    server_id,
                    remote_vault_id,
                    device_id,
                    vault_epoch,
                    enc_mode,
                    applied_cursor,
                    bootstrap_watermark,
                    bootstrap_page_token,
                    sync_enabled,
                    last_synced_at_ms,
                    last_error,
                ) = item.map_err(map_sql_err)?;
                out.push(SyncBindingRecord {
                    vault_id: VaultId::from_str(&vid)?,
                    server_url,
                    server_id,
                    remote_vault_id,
                    device_id,
                    vault_epoch,
                    enc_mode,
                    applied_cursor: u64::try_from(applied_cursor).unwrap_or(0),
                    bootstrap_watermark: bootstrap_watermark.and_then(|v| u64::try_from(v).ok()),
                    bootstrap_page_token,
                    sync_enabled: sync_enabled != 0,
                    last_synced_at_ms,
                    last_error,
                });
            }
            Ok(out)
        })
    }

    pub fn delete_sync_binding(&self, vault_id: VaultId) -> Result<(), CoreError> {
        self.with_conn(|conn| {
            let tx = conn.unchecked_transaction().map_err(map_sql_err)?;
            let vid = vault_id.to_string();
            tx.execute(
                "DELETE FROM sync_transfers WHERE vault_id = ?1",
                params![&vid],
            )
            .map_err(map_sql_err)?;
            tx.execute("DELETE FROM sync_outbox WHERE vault_id = ?1", params![&vid])
                .map_err(map_sql_err)?;
            tx.execute(
                "DELETE FROM sync_objects WHERE vault_id = ?1",
                params![&vid],
            )
            .map_err(map_sql_err)?;
            tx.execute(
                "DELETE FROM sync_bindings WHERE vault_id = ?1",
                params![&vid],
            )
            .map_err(map_sql_err)?;
            tx.commit().map_err(map_sql_err)?;
            Ok(())
        })
    }

    // ── sync_objects ─────────────────────────────────────────────────────────

    pub fn upsert_sync_object(&self, obj: &SyncObjectRecord) -> Result<(), CoreError> {
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO sync_objects (
                    vault_id, source_id, base_head_version, base_path, base_path_fold_key,
                    base_blob_id, base_byte_length, base_deleted, ancestor_blob_id,
                    materialized_state, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                 ON CONFLICT(vault_id, source_id) DO UPDATE SET
                    base_head_version = excluded.base_head_version,
                    base_path = excluded.base_path,
                    base_path_fold_key = excluded.base_path_fold_key,
                    base_blob_id = excluded.base_blob_id,
                    base_byte_length = excluded.base_byte_length,
                    base_deleted = excluded.base_deleted,
                    ancestor_blob_id = excluded.ancestor_blob_id,
                    materialized_state = excluded.materialized_state,
                    updated_at_ms = excluded.updated_at_ms",
                params![
                    obj.vault_id.to_string(),
                    obj.source_id.to_string(),
                    i64::try_from(obj.base_head_version).unwrap_or(i64::MAX),
                    obj.base_path.as_deref(),
                    obj.base_path_fold_key.as_deref(),
                    obj.base_blob_id.as_deref(),
                    obj.base_byte_length
                        .map(|v| i64::try_from(v).unwrap_or(i64::MAX)),
                    i64::from(obj.base_deleted),
                    obj.ancestor_blob_id.as_deref(),
                    &obj.materialized_state,
                    obj.updated_at_ms,
                ],
            )
            .map_err(map_sql_err)?;
            Ok(())
        })
    }

    pub fn get_sync_object(
        &self,
        vault_id: VaultId,
        source_id: SourceId,
    ) -> Result<Option<SyncObjectRecord>, CoreError> {
        self.with_conn(|conn| {
            let row = conn
                .query_row(
                    "SELECT base_head_version, base_path, base_path_fold_key, base_blob_id,
                            base_byte_length, base_deleted, ancestor_blob_id,
                            materialized_state, updated_at_ms
                     FROM sync_objects
                     WHERE vault_id = ?1 AND source_id = ?2",
                    params![vault_id.to_string(), source_id.to_string()],
                    |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, Option<String>>(1)?,
                            row.get::<_, Option<String>>(2)?,
                            row.get::<_, Option<String>>(3)?,
                            row.get::<_, Option<i64>>(4)?,
                            row.get::<_, i64>(5)?,
                            row.get::<_, Option<String>>(6)?,
                            row.get::<_, String>(7)?,
                            row.get::<_, i64>(8)?,
                        ))
                    },
                )
                .optional()
                .map_err(map_sql_err)?;
            let Some((
                base_head_version,
                base_path,
                base_path_fold_key,
                base_blob_id,
                base_byte_length,
                base_deleted,
                ancestor_blob_id,
                materialized_state,
                updated_at_ms,
            )) = row
            else {
                return Ok(None);
            };
            Ok(Some(SyncObjectRecord {
                vault_id,
                source_id,
                base_head_version: u64::try_from(base_head_version).unwrap_or(0),
                base_path,
                base_path_fold_key,
                base_blob_id,
                base_byte_length: base_byte_length.and_then(|v| u64::try_from(v).ok()),
                base_deleted: base_deleted != 0,
                ancestor_blob_id,
                materialized_state,
                updated_at_ms,
            }))
        })
    }

    pub fn list_sync_objects(&self, vault_id: VaultId) -> Result<Vec<SyncObjectRecord>, CoreError> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT source_id, base_head_version, base_path, base_path_fold_key,
                            base_blob_id, base_byte_length, base_deleted, ancestor_blob_id,
                            materialized_state, updated_at_ms
                     FROM sync_objects
                     WHERE vault_id = ?1
                     ORDER BY source_id ASC",
                )
                .map_err(map_sql_err)?;
            let rows = stmt
                .query_map(params![vault_id.to_string()], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, Option<String>>(4)?,
                        row.get::<_, Option<i64>>(5)?,
                        row.get::<_, i64>(6)?,
                        row.get::<_, Option<String>>(7)?,
                        row.get::<_, String>(8)?,
                        row.get::<_, i64>(9)?,
                    ))
                })
                .map_err(map_sql_err)?;
            let mut out = Vec::new();
            for item in rows {
                let (
                    sid,
                    base_head_version,
                    base_path,
                    base_path_fold_key,
                    base_blob_id,
                    base_byte_length,
                    base_deleted,
                    ancestor_blob_id,
                    materialized_state,
                    updated_at_ms,
                ) = item.map_err(map_sql_err)?;
                out.push(SyncObjectRecord {
                    vault_id,
                    source_id: SourceId::from_str(&sid)?,
                    base_head_version: u64::try_from(base_head_version).unwrap_or(0),
                    base_path,
                    base_path_fold_key,
                    base_blob_id,
                    base_byte_length: base_byte_length.and_then(|v| u64::try_from(v).ok()),
                    base_deleted: base_deleted != 0,
                    ancestor_blob_id,
                    materialized_state,
                    updated_at_ms,
                });
            }
            Ok(out)
        })
    }

    pub fn clear_sync_objects_for_vault(&self, vault_id: VaultId) -> Result<(), CoreError> {
        self.with_conn(|conn| {
            conn.execute(
                "DELETE FROM sync_objects WHERE vault_id = ?1",
                params![vault_id.to_string()],
            )
            .map_err(map_sql_err)?;
            Ok(())
        })
    }

    // ── sync_outbox ──────────────────────────────────────────────────────────

    pub fn upsert_sync_outbox(&self, entry: &SyncOutboxRecord) -> Result<(), CoreError> {
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO sync_outbox (
                    op_id, vault_id, source_id, expected_head_version, kind,
                    target_path, target_path_fold_key, blob_id, byte_length,
                    staged_blob_path, status, attempt_count, next_attempt_at_ms,
                    last_error_code, last_error, created_at_ms, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)
                 ON CONFLICT(op_id) DO UPDATE SET
                    expected_head_version = excluded.expected_head_version,
                    kind = excluded.kind,
                    target_path = excluded.target_path,
                    target_path_fold_key = excluded.target_path_fold_key,
                    blob_id = excluded.blob_id,
                    byte_length = excluded.byte_length,
                    staged_blob_path = excluded.staged_blob_path,
                    status = excluded.status,
                    attempt_count = excluded.attempt_count,
                    next_attempt_at_ms = excluded.next_attempt_at_ms,
                    last_error_code = excluded.last_error_code,
                    last_error = excluded.last_error,
                    updated_at_ms = excluded.updated_at_ms",
                params![
                    entry.op_id.to_string(),
                    entry.vault_id.to_string(),
                    entry.source_id.to_string(),
                    i64::try_from(entry.expected_head_version).unwrap_or(i64::MAX),
                    &entry.kind,
                    entry.target_path.as_deref(),
                    entry.target_path_fold_key.as_deref(),
                    entry.blob_id.as_deref(),
                    entry
                        .byte_length
                        .map(|v| i64::try_from(v).unwrap_or(i64::MAX)),
                    entry.staged_blob_path.as_deref(),
                    &entry.status,
                    i64::from(entry.attempt_count),
                    entry.next_attempt_at_ms,
                    entry.last_error_code.as_deref(),
                    entry.last_error.as_deref(),
                    entry.created_at_ms,
                    entry.updated_at_ms,
                ],
            )
            .map_err(map_sql_err)?;
            Ok(())
        })
    }

    pub fn list_sync_outbox(&self, vault_id: VaultId) -> Result<Vec<SyncOutboxRecord>, CoreError> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT op_id, source_id, expected_head_version, kind,
                            target_path, target_path_fold_key, blob_id, byte_length,
                            staged_blob_path, status, attempt_count, next_attempt_at_ms,
                            last_error_code, last_error, created_at_ms, updated_at_ms
                     FROM sync_outbox
                     WHERE vault_id = ?1
                     ORDER BY COALESCE(byte_length, 0) ASC, created_at_ms ASC",
                )
                .map_err(map_sql_err)?;
            let rows = stmt
                .query_map(params![vault_id.to_string()], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, Option<String>>(4)?,
                        row.get::<_, Option<String>>(5)?,
                        row.get::<_, Option<String>>(6)?,
                        row.get::<_, Option<i64>>(7)?,
                        row.get::<_, Option<String>>(8)?,
                        row.get::<_, String>(9)?,
                        row.get::<_, i64>(10)?,
                        row.get::<_, Option<i64>>(11)?,
                        row.get::<_, Option<String>>(12)?,
                        row.get::<_, Option<String>>(13)?,
                        row.get::<_, i64>(14)?,
                        row.get::<_, i64>(15)?,
                    ))
                })
                .map_err(map_sql_err)?;
            let mut out = Vec::new();
            for item in rows {
                let (
                    op_id,
                    source_id,
                    expected_head_version,
                    kind,
                    target_path,
                    target_path_fold_key,
                    blob_id,
                    byte_length,
                    staged_blob_path,
                    status,
                    attempt_count,
                    next_attempt_at_ms,
                    last_error_code,
                    last_error,
                    created_at_ms,
                    updated_at_ms,
                ) = item.map_err(map_sql_err)?;
                out.push(SyncOutboxRecord {
                    op_id: OperationId::from_str(&op_id)?,
                    vault_id,
                    source_id: SourceId::from_str(&source_id)?,
                    expected_head_version: u64::try_from(expected_head_version).unwrap_or(0),
                    kind,
                    target_path,
                    target_path_fold_key,
                    blob_id,
                    byte_length: byte_length.and_then(|v| u64::try_from(v).ok()),
                    staged_blob_path,
                    status,
                    attempt_count: u32::try_from(attempt_count).unwrap_or(0),
                    next_attempt_at_ms,
                    last_error_code,
                    last_error,
                    created_at_ms,
                    updated_at_ms,
                });
            }
            Ok(out)
        })
    }

    pub fn delete_sync_outbox_entry(&self, op_id: OperationId) -> Result<(), CoreError> {
        self.with_conn(|conn| {
            conn.execute(
                "DELETE FROM sync_outbox WHERE op_id = ?1",
                params![op_id.to_string()],
            )
            .map_err(map_sql_err)?;
            Ok(())
        })
    }

    pub fn delete_sync_outbox_for_source(
        &self,
        vault_id: VaultId,
        source_id: SourceId,
    ) -> Result<(), CoreError> {
        self.with_conn(|conn| {
            conn.execute(
                "DELETE FROM sync_outbox WHERE vault_id = ?1 AND source_id = ?2",
                params![vault_id.to_string(), source_id.to_string()],
            )
            .map_err(map_sql_err)?;
            Ok(())
        })
    }

    // ── sync_transfers ───────────────────────────────────────────────────────

    pub fn upsert_sync_transfer(&self, transfer: &SyncTransferRecord) -> Result<(), CoreError> {
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO sync_transfers (
                    transfer_id, vault_id, direction, op_id, blob_id, upload_id,
                    total_bytes, completed_bytes, part_size, completed_parts_json,
                    temp_file_path, os_task_id, status, expires_at_ms, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
                 ON CONFLICT(transfer_id) DO UPDATE SET
                    upload_id = excluded.upload_id,
                    total_bytes = excluded.total_bytes,
                    completed_bytes = excluded.completed_bytes,
                    part_size = excluded.part_size,
                    completed_parts_json = excluded.completed_parts_json,
                    temp_file_path = excluded.temp_file_path,
                    os_task_id = excluded.os_task_id,
                    status = excluded.status,
                    expires_at_ms = excluded.expires_at_ms,
                    updated_at_ms = excluded.updated_at_ms",
                params![
                    &transfer.transfer_id,
                    transfer.vault_id.to_string(),
                    &transfer.direction,
                    transfer.op_id.map(|id| id.to_string()),
                    &transfer.blob_id,
                    transfer.upload_id.as_deref(),
                    i64::try_from(transfer.total_bytes).unwrap_or(i64::MAX),
                    i64::try_from(transfer.completed_bytes).unwrap_or(i64::MAX),
                    transfer
                        .part_size
                        .map(|v| i64::try_from(v).unwrap_or(i64::MAX)),
                    transfer.completed_parts_json.as_deref(),
                    &transfer.temp_file_path,
                    transfer.os_task_id.as_deref(),
                    &transfer.status,
                    transfer.expires_at_ms,
                    transfer.updated_at_ms,
                ],
            )
            .map_err(map_sql_err)?;
            Ok(())
        })
    }

    pub fn get_sync_transfer(
        &self,
        transfer_id: &str,
    ) -> Result<Option<SyncTransferRecord>, CoreError> {
        self.with_conn(|conn| {
            let row = conn
                .query_row(
                    "SELECT vault_id, direction, op_id, blob_id, upload_id,
                            total_bytes, completed_bytes, part_size, completed_parts_json,
                            temp_file_path, os_task_id, status, expires_at_ms, updated_at_ms
                     FROM sync_transfers
                     WHERE transfer_id = ?1",
                    params![transfer_id],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, Option<String>>(2)?,
                            row.get::<_, String>(3)?,
                            row.get::<_, Option<String>>(4)?,
                            row.get::<_, i64>(5)?,
                            row.get::<_, i64>(6)?,
                            row.get::<_, Option<i64>>(7)?,
                            row.get::<_, Option<String>>(8)?,
                            row.get::<_, String>(9)?,
                            row.get::<_, Option<String>>(10)?,
                            row.get::<_, String>(11)?,
                            row.get::<_, Option<i64>>(12)?,
                            row.get::<_, i64>(13)?,
                        ))
                    },
                )
                .optional()
                .map_err(map_sql_err)?;
            let Some((
                vid,
                direction,
                op_id,
                blob_id,
                upload_id,
                total_bytes,
                completed_bytes,
                part_size,
                completed_parts_json,
                temp_file_path,
                os_task_id,
                status,
                expires_at_ms,
                updated_at_ms,
            )) = row
            else {
                return Ok(None);
            };
            Ok(Some(SyncTransferRecord {
                transfer_id: transfer_id.to_string(),
                vault_id: VaultId::from_str(&vid)?,
                direction,
                op_id: op_id.as_deref().map(OperationId::from_str).transpose()?,
                blob_id,
                upload_id,
                total_bytes: u64::try_from(total_bytes).unwrap_or(0),
                completed_bytes: u64::try_from(completed_bytes).unwrap_or(0),
                part_size: part_size.and_then(|v| u64::try_from(v).ok()),
                completed_parts_json,
                temp_file_path,
                os_task_id,
                status,
                expires_at_ms,
                updated_at_ms,
            }))
        })
    }

    pub fn delete_sync_transfer(&self, transfer_id: &str) -> Result<(), CoreError> {
        self.with_conn(|conn| {
            conn.execute(
                "DELETE FROM sync_transfers WHERE transfer_id = ?1",
                params![transfer_id],
            )
            .map_err(map_sql_err)?;
            Ok(())
        })
    }

    pub fn mark_source_deleted_by_id(
        &self,
        vault_id: VaultId,
        source_id: SourceId,
    ) -> Result<(), CoreError> {
        let now = Self::now_sync_unix_ms();
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE source_identity SET status = 'deleted', updated_at_ms = ?1
                 WHERE vault_id = ?2 AND source_id = ?3 AND status = 'active'",
                params![now, vault_id.to_string(), source_id.to_string()],
            )
            .map_err(map_sql_err)?;
            Ok(())
        })
    }

    pub fn now_sync_unix_ms() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0)
    }
}

fn map_sql_err(err: rusqlite::Error) -> CoreError {
    CoreError::new(ErrorCode::Internal, format!("sync state db error: {err}"))
}

use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, params};
use tracing::warn;
use weftleaf_core::{
    BufferRevision, CoreError, DocumentSnapshotSummary, ErrorCode, MemoryScope, OperationId,
    RecoveryDraftSummary, RecoveryKind, SnapshotId, SourceId, SourceRevision, VAULT_MANIFEST_FILE,
    VAULT_MARKER_DIR, VaultId, VaultKind, VaultStatus, VaultSummary, compute_path_fold_key,
    validate_vault_kind_and_scope,
};

use crate::path_security::{canonicalize_vault_root, path_is_within_root};

pub const STATE_SCHEMA_VERSION: u32 = 8;

pub struct StateDb {
    conn: Mutex<Connection>,
    startup_warnings: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct VaultRecord {
    pub vault_id: VaultId,
    pub root_path: PathBuf,
    pub display_name: String,
    pub kind: VaultKind,
    pub memory_scope: Option<MemoryScope>,
    pub status: VaultStatus,
}

#[derive(Debug, Clone)]
pub struct SourceIdentityRecord {
    pub source_id: SourceId,
    pub vault_id: VaultId,
    pub relative_path: String,
    pub last_known_revision: Option<SourceRevision>,
}

#[derive(Debug, Clone)]
pub struct JournalRecord {
    pub operation_id: OperationId,
    pub status: String,
    pub result_json: Option<String>,
    pub vault_id: String,
    pub source_id: Option<String>,
    pub op_kind: String,
    pub relative_path: String,
    pub expected_revision: Option<String>,
    pub candidate_revision: String,
    pub backup_path: Option<String>,
}

impl StateDb {
    pub fn open(db_path: &Path) -> Result<Self, CoreError> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent).map_err(|err| {
                CoreError::new(
                    ErrorCode::PermissionDenied,
                    format!("failed to create state database directory: {err}"),
                )
            })?;
        }

        let conn = Connection::open(db_path).map_err(|err| {
            CoreError::new(
                ErrorCode::Internal,
                format!("failed to open persistent state database: {err}"),
            )
        })?;

        configure_connection(&conn)?;
        run_migrations(&conn)?;
        let startup_warnings = reconcile_interrupted_operations(&conn)?;

        Ok(Self {
            conn: Mutex::new(conn),
            startup_warnings,
        })
    }

    pub fn schema_version(&self) -> u32 {
        STATE_SCHEMA_VERSION
    }

    pub fn startup_warnings(&self) -> Vec<String> {
        self.startup_warnings.clone()
    }

    pub(crate) fn with_conn<T>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T, CoreError>,
    ) -> Result<T, CoreError> {
        let conn = self.lock_conn()?;
        f(&conn)
    }

    pub fn upsert_vault(&self, canonical_root: &Path) -> Result<VaultSummary, CoreError> {
        self.upsert_vault_with_kind(canonical_root, VaultKind::Notes, None)
    }

    pub fn upsert_vault_with_kind(
        &self,
        canonical_root: &Path,
        kind: VaultKind,
        memory_scope: Option<MemoryScope>,
    ) -> Result<VaultSummary, CoreError> {
        self.upsert_vault_with_kind_and_name(canonical_root, kind, memory_scope, None)
    }

    pub fn upsert_vault_with_kind_and_name(
        &self,
        canonical_root: &Path,
        kind: VaultKind,
        memory_scope: Option<MemoryScope>,
        display_name_override: Option<&str>,
    ) -> Result<VaultSummary, CoreError> {
        validate_vault_kind_and_scope(kind, memory_scope)?;
        let root_str = canonical_root.to_string_lossy().into_owned();
        let display_name = display_name_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| {
                canonical_root
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or_else(|| root_str.clone());
        let now = now_unix_ms();

        let conn = self.lock_conn()?;
        if let Some((existing_id, existing_name, existing_kind_s, existing_scope_s, existing_status_s)) =
            conn.query_row(
                "SELECT vault_id, display_name, kind, memory_scope, status FROM vaults WHERE root_path = ?1",
                params![&root_str],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, String>(4)?,
                    ))
                },
            )
            .optional()
            .map_err(map_sql_err)?
        {
            let existing_kind = VaultKind::from_str(&existing_kind_s)?;
            let existing_scope = existing_scope_s
                .as_deref()
                .map(MemoryScope::from_str)
                .transpose()?;
            if existing_kind != kind || existing_scope != memory_scope {
                return Err(CoreError::new(
                    ErrorCode::InvalidPath,
                    format!(
                        "目录 `{root_str}` 已注册为 {:?}/{:?}，禁止与 {:?}/{:?} 混用或重叠",
                        existing_kind, existing_scope, kind, memory_scope
                    ),
                ));
            }
            let existing_status = VaultStatus::from_str(&existing_status_s)?;
            if existing_status == VaultStatus::Inactive {
                // Re-check overlap against other active vaults before reactivating.
                check_no_overlapping_active_vaults(&conn, canonical_root, kind, Some(&existing_id))?;
            }
            let final_name = display_name_override
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .unwrap_or(existing_name);
            conn.execute(
                "UPDATE vaults SET display_name = ?1, last_opened_at_ms = ?2, status = 'active' WHERE vault_id = ?3",
                params![&final_name, now, &existing_id],
            )
            .map_err(map_sql_err)?;
            let vault_id = VaultId::from_str(&existing_id)?;
            let has_marker = canonical_root
                .join(VAULT_MARKER_DIR)
                .join(VAULT_MANIFEST_FILE)
                .is_file();
            return Ok(VaultSummary {
                vault_id,
                root_path: root_str,
                display_name: final_name,
                available: true,
                has_marker,
                kind: existing_kind,
                memory_scope: existing_scope,
                status: VaultStatus::Active,
            });
        }

        // Enforce ADR-010: forbid notes/memory root overlap (equal, ancestor/descendant, or via symlinks/junctions).
        check_no_overlapping_active_vaults(&conn, canonical_root, kind, None)?;

        let vault_id = VaultId::new();
        conn.execute(
            "INSERT INTO vaults (
                vault_id, root_path, display_name, kind, memory_scope, status,
                created_at_ms, last_opened_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, 'active', ?6, ?7)",
            params![
                vault_id.to_string(),
                &root_str,
                &display_name,
                kind.as_str(),
                memory_scope.map(|s| s.as_str()),
                now,
                now
            ],
        )
        .map_err(map_sql_err)?;

        let has_marker = canonical_root
            .join(VAULT_MARKER_DIR)
            .join(VAULT_MANIFEST_FILE)
            .is_file();
        Ok(VaultSummary {
            vault_id,
            root_path: root_str,
            display_name,
            available: true,
            has_marker,
            kind,
            memory_scope,
            status: VaultStatus::Active,
        })
    }

    /// Unregisters a Notes vault, or logically deactivates a Memory vault while preserving
    /// persistent audit, recovery, snapshot, and operation history (ADR-010).
    pub fn remove_vault(&self, vault_id: VaultId) -> Result<(), CoreError> {
        let vid = vault_id.to_string();
        let now = now_unix_ms();
        let conn = self.lock_conn()?;
        let tx = conn.unchecked_transaction().map_err(map_sql_err)?;
        let kind_opt: Option<String> = tx
            .query_row(
                "SELECT kind FROM vaults WHERE vault_id = ?1",
                params![&vid],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sql_err)?;
        let Some(kind_str) = kind_opt else {
            return Err(CoreError::new(
                ErrorCode::NotFound,
                format!("unknown vault_id: {vault_id}"),
            ));
        };
        let kind = VaultKind::from_str(&kind_str)?;

        if kind == VaultKind::Memory {
            // ADR-010: Logical deactivation preserves memory_audit_log, operation_journal,
            // recovery_records, memory_entries, and memory_snapshots.
            tx.execute(
                "UPDATE vaults SET status = 'inactive' WHERE vault_id = ?1",
                params![&vid],
            )
            .map_err(map_sql_err)?;
            tx.execute(
                "UPDATE rule_bindings SET status = 'disabled', updated_at_ms = ?1 WHERE vault_id = ?2",
                params![now, &vid],
            )
            .map_err(map_sql_err)?;
            tx.execute(
                "UPDATE projects SET status = 'inactive', updated_at_ms = ?1
                 WHERE project_memory_vault_id = ?2",
                params![now, &vid],
            )
            .map_err(map_sql_err)?;
            tx.execute(
                "UPDATE projects SET global_memory_vault_id = NULL, updated_at_ms = ?1
                 WHERE global_memory_vault_id = ?2",
                params![now, &vid],
            )
            .map_err(map_sql_err)?;
            tx.execute(
                "UPDATE client_bindings
                 SET status = 'revoked', revoked_at_ms = COALESCE(revoked_at_ms, ?1), updated_at_ms = ?1
                 WHERE binding_id IN (SELECT binding_id FROM binding_vault_grants WHERE vault_id = ?2)",
                params![now, &vid],
            )
            .map_err(map_sql_err)?;
            tx.commit().map_err(map_sql_err)?;
            return Ok(());
        }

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
        tx.execute(
            "DELETE FROM backup_records WHERE vault_id = ?1",
            params![&vid],
        )
        .map_err(map_sql_err)?;
        tx.execute(
            "DELETE FROM backup_configs WHERE vault_id = ?1",
            params![&vid],
        )
        .map_err(map_sql_err)?;
        tx.execute(
            "DELETE FROM sync_transfers WHERE vault_id = ?1",
            params![&vid],
        )
        .map_err(map_sql_err)?;
        tx.execute(
            "DELETE FROM sync_outbox WHERE vault_id = ?1",
            params![&vid],
        )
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
        tx.execute(
            "DELETE FROM document_snapshots WHERE vault_id = ?1",
            params![&vid],
        )
        .map_err(map_sql_err)?;
        tx.execute(
            "DELETE FROM recovery_records WHERE vault_id = ?1",
            params![&vid],
        )
        .map_err(map_sql_err)?;
        tx.execute(
            "DELETE FROM operation_journal WHERE vault_id = ?1",
            params![&vid],
        )
        .map_err(map_sql_err)?;
        tx.execute(
            "DELETE FROM source_identity WHERE vault_id = ?1",
            params![&vid],
        )
        .map_err(map_sql_err)?;
        tx.execute("DELETE FROM vaults WHERE vault_id = ?1", params![&vid])
            .map_err(map_sql_err)?;
        tx.commit().map_err(map_sql_err)?;
        Ok(())
    }

    pub fn get_vault(&self, vault_id: VaultId) -> Result<VaultRecord, CoreError> {
        let rec = self.get_vault_any_status(vault_id)?;
        if rec.status != VaultStatus::Active {
            return Err(CoreError::new(
                ErrorCode::PermissionDenied,
                format!("vault {vault_id} is inactive"),
            ));
        }
        Ok(rec)
    }

    pub fn get_vault_any_status(&self, vault_id: VaultId) -> Result<VaultRecord, CoreError> {
        let conn = self.lock_conn()?;
        let row = conn
            .query_row(
                "SELECT root_path, display_name, kind, memory_scope, status FROM vaults WHERE vault_id = ?1",
                params![vault_id.to_string()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, String>(4)?,
                    ))
                },
            )
            .optional()
            .map_err(map_sql_err)?;

        let Some((root_path, display_name, kind_s, scope_s, status_s)) = row else {
            return Err(CoreError::new(
                ErrorCode::NotFound,
                format!("unknown vault_id: {vault_id}"),
            ));
        };

        Ok(VaultRecord {
            vault_id,
            root_path: PathBuf::from(root_path),
            display_name,
            kind: VaultKind::from_str(&kind_s)?,
            memory_scope: scope_s.as_deref().map(MemoryScope::from_str).transpose()?,
            status: VaultStatus::from_str(&status_s)?,
        })
    }

    pub fn list_vaults(&self) -> Result<Vec<VaultSummary>, CoreError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT vault_id, root_path, display_name, kind, memory_scope, status
                 FROM vaults
                 WHERE status = 'active'
                 ORDER BY last_opened_at_ms DESC",
            )
            .map_err(map_sql_err)?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, String>(5)?,
                ))
            })
            .map_err(map_sql_err)?;

        let mut out = Vec::new();
        for row in rows {
            let (id_str, root_path, display_name, kind_s, scope_s, status_s) =
                row.map_err(map_sql_err)?;
            let vault_id = VaultId::from_str(&id_str)?;
            let available = Path::new(&root_path).is_dir();
            let has_marker = available
                && Path::new(&root_path)
                    .join(VAULT_MARKER_DIR)
                    .join(VAULT_MANIFEST_FILE)
                    .is_file();
            out.push(VaultSummary {
                vault_id,
                root_path,
                display_name,
                available,
                has_marker,
                kind: VaultKind::from_str(&kind_s)?,
                memory_scope: scope_s.as_deref().map(MemoryScope::from_str).transpose()?,
                status: VaultStatus::from_str(&status_s)?,
            });
        }
        Ok(out)
    }

    pub fn get_or_create_source_identity(
        &self,
        vault_id: VaultId,
        relative_path: &str,
        observed_revision: Option<&SourceRevision>,
    ) -> Result<SourceIdentityRecord, CoreError> {
        let now = now_unix_ms();
        let fold_key = compute_path_fold_key(relative_path);
        let conn = self.lock_conn()?;

        if let Some((sid_str, rev_str)) = conn
            .query_row(
                "SELECT source_id, last_known_revision FROM source_identity
                 WHERE vault_id = ?1 AND relative_path = ?2 AND status = 'active'",
                params![vault_id.to_string(), relative_path],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
            )
            .optional()
            .map_err(map_sql_err)?
        {
            let source_id = SourceId::from_str(&sid_str)?;
            if let Some(rev) = observed_revision {
                conn.execute(
                    "UPDATE source_identity
                     SET last_known_revision = ?1, path_fold_key = ?2, updated_at_ms = ?3
                     WHERE source_id = ?4",
                    params![rev.as_str(), &fold_key, now, &sid_str],
                )
                .map_err(map_sql_err)?;
                return Ok(SourceIdentityRecord {
                    source_id,
                    vault_id,
                    relative_path: relative_path.to_string(),
                    last_known_revision: Some(rev.clone()),
                });
            }
            let parsed_rev = rev_str.map(SourceRevision::parse).transpose()?;
            return Ok(SourceIdentityRecord {
                source_id,
                vault_id,
                relative_path: relative_path.to_string(),
                last_known_revision: parsed_rev,
            });
        }

        // Deleted tombstones at `(vault_id, relative_path)` are intentionally preserved for sync
        // traceability; recreating a file at a previously deleted path allocates a fresh SourceId.
        let source_id = SourceId::new();
        conn.execute(
            "INSERT INTO source_identity (
                source_id, vault_id, relative_path, path_fold_key, last_known_revision, status, updated_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, 'active', ?6)",
            params![
                source_id.to_string(),
                vault_id.to_string(),
                relative_path,
                &fold_key,
                observed_revision.map(SourceRevision::as_str),
                now
            ],
        )
        .map_err(map_sql_err)?;

        Ok(SourceIdentityRecord {
            source_id,
            vault_id,
            relative_path: relative_path.to_string(),
            last_known_revision: observed_revision.cloned(),
        })
    }

    /// Batched `get_or_create_source_identity` executing inside a single `synchronous = FULL`
    /// transaction so bulk vault scans avoid per-file disk fsync storms while preserving full durability.
    pub fn get_or_create_source_identities_batch(
        &self,
        vault_id: VaultId,
        entries: &[(String, SourceRevision)],
    ) -> Result<Vec<SourceId>, CoreError> {
        if entries.is_empty() {
            return Ok(Vec::new());
        }
        let now = now_unix_ms();
        let vid = vault_id.to_string();
        let conn = self.lock_conn()?;
        let tx = conn.unchecked_transaction().map_err(map_sql_err)?;

        let mut out = Vec::with_capacity(entries.len());
        {
            let mut select_stmt = tx
                .prepare_cached(
                    "SELECT source_id, last_known_revision FROM source_identity
                     WHERE vault_id = ?1 AND relative_path = ?2 AND status = 'active'",
                )
                .map_err(map_sql_err)?;
            let mut update_stmt = tx
                .prepare_cached(
                    "UPDATE source_identity
                     SET last_known_revision = ?1, path_fold_key = ?2, updated_at_ms = ?3
                     WHERE source_id = ?4",
                )
                .map_err(map_sql_err)?;
            let mut insert_stmt = tx
                .prepare_cached(
                    "INSERT INTO source_identity (
                        source_id, vault_id, relative_path, path_fold_key, last_known_revision, status, updated_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, 'active', ?6)",
                )
                .map_err(map_sql_err)?;

            for (rel_path, rev) in entries {
                let fold_key = compute_path_fold_key(rel_path);
                if let Some((sid_str, old_rev)) = select_stmt
                    .query_row(params![&vid, rel_path], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
                    })
                    .optional()
                    .map_err(map_sql_err)?
                {
                    let source_id = SourceId::from_str(&sid_str)?;
                    if old_rev.as_deref() != Some(rev.as_str()) {
                        update_stmt
                            .execute(params![rev.as_str(), &fold_key, now, &sid_str])
                            .map_err(map_sql_err)?;
                    }
                    out.push(source_id);
                } else {
                    let source_id = SourceId::new();
                    insert_stmt
                        .execute(params![
                            source_id.to_string(),
                            &vid,
                            rel_path,
                            &fold_key,
                            rev.as_str(),
                            now
                        ])
                        .map_err(map_sql_err)?;
                    out.push(source_id);
                }
            }
        }

        tx.commit().map_err(map_sql_err)?;
        Ok(out)
    }

    /// Looks up a `source_identity` row by `(vault_id, source_id)` along with its current status
    /// (`active` or `deleted`), returning `Ok(None)` if not registered yet.
    pub fn find_source_identity_by_id_with_status(
        &self,
        vault_id: VaultId,
        source_id: SourceId,
    ) -> Result<Option<(SourceIdentityRecord, String)>, CoreError> {
        let conn = self.lock_conn()?;
        let row = conn
            .query_row(
                "SELECT relative_path, last_known_revision, status FROM source_identity
                 WHERE vault_id = ?1 AND source_id = ?2",
                params![vault_id.to_string(), source_id.to_string()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()
            .map_err(map_sql_err)?;

        let Some((relative_path, rev_str, status)) = row else {
            return Ok(None);
        };
        Ok(Some((
            SourceIdentityRecord {
                source_id,
                vault_id,
                relative_path,
                last_known_revision: rev_str.map(SourceRevision::parse).transpose()?,
            },
            status,
        )))
    }

    /// Finds all active `source_identity` rows in `vault_id` whose `path_fold_key` matches.
    pub fn find_active_source_identities_by_fold_key(
        &self,
        vault_id: VaultId,
        path_fold_key: &str,
    ) -> Result<Vec<SourceIdentityRecord>, CoreError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT source_id, relative_path, last_known_revision FROM source_identity
                 WHERE vault_id = ?1 AND path_fold_key = ?2 AND status = 'active'
                 ORDER BY relative_path ASC",
            )
            .map_err(map_sql_err)?;
        let rows = stmt
            .query_map(params![vault_id.to_string(), path_fold_key], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            })
            .map_err(map_sql_err)?;
        let mut out = Vec::new();
        for item in rows {
            let (sid_str, relative_path, rev_str) = item.map_err(map_sql_err)?;
            out.push(SourceIdentityRecord {
                source_id: SourceId::from_str(&sid_str)?,
                vault_id,
                relative_path,
                last_known_revision: rev_str.map(SourceRevision::parse).transpose()?,
            });
        }
        Ok(out)
    }

    /// Records or updates an explicit remote `source_id` at `relative_path` without overwriting
    /// any other active `source_id` occupying that path.
    pub fn upsert_remote_source_identity(
        &self,
        vault_id: VaultId,
        source_id: SourceId,
        relative_path: &str,
        revision: &SourceRevision,
    ) -> Result<SourceIdentityRecord, CoreError> {
        let now = now_unix_ms();
        let vid = vault_id.to_string();
        let sid = source_id.to_string();
        let fold_key = compute_path_fold_key(relative_path);
        let conn = self.lock_conn()?;
        let tx = conn.unchecked_transaction().map_err(map_sql_err)?;

        if let Some(occupant_sid) = tx
            .query_row(
                "SELECT source_id FROM source_identity
                 WHERE vault_id = ?1 AND relative_path = ?2 AND status = 'active' AND source_id != ?3",
                params![&vid, relative_path, &sid],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(map_sql_err)?
        {
            return Err(CoreError::new(
                ErrorCode::RevisionConflict,
                format!(
                    "target path `{relative_path}` is already occupied by active source {occupant_sid}"
                ),
            ));
        }

        if let Some(existing_vid) = tx
            .query_row(
                "SELECT vault_id FROM source_identity WHERE source_id = ?1",
                params![&sid],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(map_sql_err)?
        {
            if existing_vid != vid {
                return Err(CoreError::new(
                    ErrorCode::RevisionConflict,
                    format!("source_id {source_id} already belongs to another vault"),
                ));
            }
            tx.execute(
                "UPDATE source_identity
                 SET relative_path = ?1, path_fold_key = ?2, last_known_revision = ?3,
                     status = 'active', updated_at_ms = ?4
                 WHERE vault_id = ?5 AND source_id = ?6",
                params![relative_path, &fold_key, revision.as_str(), now, &vid, &sid],
            )
            .map_err(map_sql_err)?;
            tx.execute(
                "UPDATE recovery_records
                 SET relative_path = ?1
                 WHERE vault_id = ?2 AND source_id = ?3 AND resolved = 0",
                params![relative_path, &vid, &sid],
            )
            .map_err(map_sql_err)?;
        } else {
            tx.execute(
                "INSERT INTO source_identity (
                    source_id, vault_id, relative_path, path_fold_key, last_known_revision, status, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, 'active', ?6)",
                params![&sid, &vid, relative_path, &fold_key, revision.as_str(), now],
            )
            .map_err(map_sql_err)?;
        }

        tx.commit().map_err(map_sql_err)?;
        Ok(SourceIdentityRecord {
            source_id,
            vault_id,
            relative_path: relative_path.to_string(),
            last_known_revision: Some(revision.clone()),
        })
    }

    pub fn get_source_identity(
        &self,
        vault_id: VaultId,
        source_id: SourceId,
    ) -> Result<SourceIdentityRecord, CoreError> {
        let conn = self.lock_conn()?;
        let row = conn
            .query_row(
                "SELECT relative_path, last_known_revision FROM source_identity
                 WHERE vault_id = ?1 AND source_id = ?2",
                params![vault_id.to_string(), source_id.to_string()],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
            )
            .optional()
            .map_err(map_sql_err)?;

        let Some((relative_path, rev_str)) = row else {
            return Err(CoreError::new(
                ErrorCode::NotFound,
                format!("unknown source_id {source_id} in vault {vault_id}"),
            ));
        };

        Ok(SourceIdentityRecord {
            source_id,
            vault_id,
            relative_path,
            last_known_revision: rev_str.map(SourceRevision::parse).transpose()?,
        })
    }

    /// Looks up an active `source_identity` record by `(vault_id, relative_path)` without creating one.
    pub fn find_source_identity_by_path(
        &self,
        vault_id: VaultId,
        relative_path: &str,
    ) -> Result<Option<SourceIdentityRecord>, CoreError> {
        let conn = self.lock_conn()?;
        let row = conn
            .query_row(
                "SELECT source_id, last_known_revision FROM source_identity
                 WHERE vault_id = ?1 AND relative_path = ?2 AND status = 'active'",
                params![vault_id.to_string(), relative_path],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
            )
            .optional()
            .map_err(map_sql_err)?;

        let Some((sid_str, rev_str)) = row else {
            return Ok(None);
        };
        let source_id = SourceId::from_str(&sid_str)?;
        Ok(Some(SourceIdentityRecord {
            source_id,
            vault_id,
            relative_path: relative_path.to_string(),
            last_known_revision: rev_str.map(SourceRevision::parse).transpose()?,
        }))
    }

    pub fn update_source_revision(
        &self,
        source_id: SourceId,
        revision: &SourceRevision,
    ) -> Result<(), CoreError> {
        let conn = self.lock_conn()?;
        conn.execute(
            "UPDATE source_identity SET last_known_revision = ?1, status = 'active', updated_at_ms = ?2
             WHERE source_id = ?3",
            params![revision.as_str(), now_unix_ms(), source_id.to_string()],
        )
        .map_err(map_sql_err)?;
        Ok(())
    }

    /// Updates the relative path of an existing `source_id` after an in-vault rename, preserving
    /// its stable `SourceId` identity and updating any active recovery records.
    ///
    /// Fails with `RevisionConflict` if another active `source_id` currently occupies
    /// `(vault_id, new_relative_path)`. Existing deleted tombstones are retained for sync
    /// traceability (never silently deleted alongside active rows).
    pub fn rename_source_path(
        &self,
        vault_id: VaultId,
        source_id: SourceId,
        new_relative_path: &str,
        new_revision: &SourceRevision,
    ) -> Result<(), CoreError> {
        let now = now_unix_ms();
        let vid = vault_id.to_string();
        let sid = source_id.to_string();
        let fold_key = compute_path_fold_key(new_relative_path);
        let conn = self.lock_conn()?;
        let tx = conn.unchecked_transaction().map_err(map_sql_err)?;

        if let Some(occupant_sid) = tx
            .query_row(
                "SELECT source_id FROM source_identity
                 WHERE vault_id = ?1 AND relative_path = ?2 AND status = 'active' AND source_id != ?3",
                params![&vid, new_relative_path, &sid],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(map_sql_err)?
        {
            return Err(CoreError::new(
                ErrorCode::RevisionConflict,
                format!(
                    "target path `{new_relative_path}` is already occupied by active source {occupant_sid}"
                ),
            ));
        }

        // Remove only non-active, non-deleted stale rows if any ever existed; preserve deleted
        // tombstones and never touch active rows.
        tx.execute(
            "DELETE FROM source_identity
             WHERE vault_id = ?1 AND relative_path = ?2 AND source_id != ?3
               AND status != 'active' AND status != 'deleted'",
            params![&vid, new_relative_path, &sid],
        )
        .map_err(map_sql_err)?;

        let updated = tx
            .execute(
                "UPDATE source_identity
                 SET relative_path = ?1, path_fold_key = ?2, last_known_revision = ?3,
                     status = 'active', updated_at_ms = ?4
                 WHERE vault_id = ?5 AND source_id = ?6",
                params![
                    new_relative_path,
                    &fold_key,
                    new_revision.as_str(),
                    now,
                    &vid,
                    &sid
                ],
            )
            .map_err(map_sql_err)?;
        if updated == 0 {
            return Err(CoreError::new(
                ErrorCode::NotFound,
                format!("unknown source_id {source_id} in vault {vault_id}"),
            ));
        }

        tx.execute(
            "UPDATE recovery_records
             SET relative_path = ?1
             WHERE vault_id = ?2 AND source_id = ?3 AND resolved = 0",
            params![new_relative_path, &vid, &sid],
        )
        .map_err(map_sql_err)?;
        tx.commit().map_err(map_sql_err)?;
        Ok(())
    }

    pub fn mark_source_deleted_by_path(
        &self,
        vault_id: VaultId,
        relative_path: &str,
    ) -> Result<(), CoreError> {
        let conn = self.lock_conn()?;
        conn.execute(
            "UPDATE source_identity SET status = 'deleted', updated_at_ms = ?1
             WHERE vault_id = ?2 AND relative_path = ?3 AND status = 'active'",
            params![now_unix_ms(), vault_id.to_string(), relative_path],
        )
        .map_err(map_sql_err)?;
        Ok(())
    }

    pub fn lookup_operation(
        &self,
        operation_id: OperationId,
    ) -> Result<Option<JournalRecord>, CoreError> {
        let conn = self.lock_conn()?;
        let row = conn
            .query_row(
                "SELECT status, result_json, vault_id, source_id, op_kind, relative_path,
                        expected_revision, candidate_revision, backup_path
                 FROM operation_journal WHERE operation_id = ?1",
                params![operation_id.to_string()],
                |row| {
                    Ok(JournalRecord {
                        operation_id,
                        status: row.get(0)?,
                        result_json: row.get(1)?,
                        vault_id: row.get(2)?,
                        source_id: row.get(3)?,
                        op_kind: row.get(4)?,
                        relative_path: row.get(5)?,
                        expected_revision: row.get(6)?,
                        candidate_revision: row.get(7)?,
                        backup_path: row.get(8)?,
                    })
                },
            )
            .optional()
            .map_err(map_sql_err)?;
        Ok(row)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_operation_start(
        &self,
        operation_id: OperationId,
        vault_id: VaultId,
        source_id: Option<SourceId>,
        op_kind: &str,
        relative_path: &str,
        expected_revision: Option<&SourceRevision>,
        candidate_revision: &SourceRevision,
        recovery_path: Option<&str>,
        backup_path: Option<&str>,
    ) -> Result<(), CoreError> {
        let now = now_unix_ms();
        let conn = self.lock_conn()?;
        let changed = conn
            .execute(
                "INSERT INTO operation_journal (
                operation_id, vault_id, source_id, op_kind, relative_path,
                expected_revision, candidate_revision, recovery_path, backup_path,
                status, result_json, error_code, created_at_ms, updated_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'in_progress', NULL, NULL, ?10, ?10)
             ON CONFLICT(operation_id) DO UPDATE SET
                status = 'in_progress', result_json = NULL, error_code = NULL,
                recovery_path = excluded.recovery_path, backup_path = excluded.backup_path,
                updated_at_ms = excluded.updated_at_ms
             WHERE operation_journal.status IN ('failed', 'reconciled_uncommitted')
               AND operation_journal.op_kind = 'save_document'
               AND operation_journal.op_kind = excluded.op_kind
               AND operation_journal.vault_id = excluded.vault_id
               AND operation_journal.source_id IS excluded.source_id
               AND operation_journal.relative_path = excluded.relative_path
               AND operation_journal.expected_revision IS excluded.expected_revision
               AND operation_journal.candidate_revision = excluded.candidate_revision",
                params![
                    operation_id.to_string(),
                    vault_id.to_string(),
                    source_id.map(|s| s.to_string()),
                    op_kind,
                    relative_path,
                    expected_revision.map(SourceRevision::as_str),
                    candidate_revision.as_str(),
                    recovery_path,
                    backup_path,
                    now
                ],
            )
            .map_err(map_sql_err)?;
        if changed == 0 {
            return Err(CoreError::new(
                ErrorCode::Busy,
                "operation cannot be restarted with this request or journal state",
            )
            .with_operation_id(operation_id));
        }
        Ok(())
    }

    pub fn finish_operation(
        &self,
        operation_id: OperationId,
        status: &str,
        result_json: Option<&str>,
        error_code: Option<ErrorCode>,
    ) -> Result<(), CoreError> {
        let conn = self.lock_conn()?;
        conn.execute(
            "UPDATE operation_journal
             SET status = ?1, result_json = ?2, error_code = ?3, updated_at_ms = ?4
             WHERE operation_id = ?5",
            params![
                status,
                result_json,
                error_code.map(|c| c.to_string()),
                now_unix_ms(),
                operation_id.to_string()
            ],
        )
        .map_err(map_sql_err)?;
        Ok(())
    }

    pub fn upsert_recovery(
        &self,
        summary: &RecoveryDraftSummary,
        vault_id: VaultId,
    ) -> Result<(), CoreError> {
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO recovery_records (
                recovery_id, vault_id, source_id, relative_path, base_revision,
                buffer_revision, kind, recovery_path, resolved, saved_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0, ?9)
             ON CONFLICT(recovery_id) DO UPDATE SET
                base_revision = excluded.base_revision,
                buffer_revision = excluded.buffer_revision,
                recovery_path = excluded.recovery_path,
                resolved = 0,
                saved_at_ms = excluded.saved_at_ms",
            params![
                &summary.recovery_id,
                vault_id.to_string(),
                summary.source_id.to_string(),
                &summary.relative_path,
                summary.base_revision.as_str(),
                summary.buffer_revision.value() as i64,
                recovery_kind_str(summary.kind),
                &summary.recovery_path,
                summary.saved_at_unix_ms
            ],
        )
        .map_err(map_sql_err)?;
        Ok(())
    }

    /// Marks draft recoveries for `source_id` resolved after a clean save.
    /// Deliberately NEVER auto-resolves `conflict_copy` or `unfinished_operation` entries (spec section 8.5).
    pub fn resolve_drafts_for_source(&self, source_id: SourceId) -> Result<(), CoreError> {
        let conn = self.lock_conn()?;
        conn.execute(
            "UPDATE recovery_records SET resolved = 1
             WHERE source_id = ?1 AND kind = 'draft' AND resolved = 0",
            params![source_id.to_string()],
        )
        .map_err(map_sql_err)?;
        Ok(())
    }

    /// Marks recoveries resolved after user dismissal, or one journal recovery after its operation completes.
    pub fn resolve_recoveries(
        &self,
        vault_id: VaultId,
        recovery_id: Option<&str>,
    ) -> Result<usize, CoreError> {
        let conn = self.lock_conn()?;
        let changed = match recovery_id {
            Some(id) => conn
                .execute(
                    "UPDATE recovery_records SET resolved = 1
                     WHERE vault_id = ?1 AND recovery_id = ?2 AND resolved = 0",
                    params![vault_id.to_string(), id],
                )
                .map_err(map_sql_err)?,
            None => conn
                .execute(
                    "UPDATE recovery_records SET resolved = 1
                     WHERE vault_id = ?1 AND resolved = 0",
                    params![vault_id.to_string()],
                )
                .map_err(map_sql_err)?,
        };
        Ok(changed)
    }

    pub fn latest_unresolved_recovery_for_source(
        &self,
        source_id: SourceId,
    ) -> Result<Option<RecoveryDraftSummary>, CoreError> {
        let conn = self.lock_conn()?;
        let row = conn
            .query_row(
                "SELECT recovery_id, source_id, relative_path, base_revision, buffer_revision, kind, recovery_path, saved_at_ms
                 FROM recovery_records
                 WHERE source_id = ?1 AND resolved = 0
                 ORDER BY saved_at_ms DESC
                 LIMIT 1",
                params![source_id.to_string()],
                parse_recovery_row,
            )
            .optional()
            .map_err(map_sql_err)?;

        row.transpose()
    }

    pub fn list_unresolved_recoveries(
        &self,
        vault_id: VaultId,
    ) -> Result<Vec<RecoveryDraftSummary>, CoreError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT recovery_id, source_id, relative_path, base_revision, buffer_revision, kind, recovery_path, saved_at_ms
                 FROM recovery_records
                 WHERE vault_id = ?1 AND resolved = 0
                 ORDER BY saved_at_ms DESC
                 LIMIT 100",
            )
            .map_err(map_sql_err)?;

        let rows = stmt
            .query_map(params![vault_id.to_string()], parse_recovery_row)
            .map_err(map_sql_err)?;

        let mut out = Vec::new();
        for item in rows {
            out.push(item.map_err(map_sql_err)??);
        }
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn insert_document_snapshot(
        &self,
        vault_id: VaultId,
        source_id: SourceId,
        relative_path: &str,
        revision: &SourceRevision,
        size_bytes: u64,
        snapshot_path: &str,
        reason: &str,
        max_keep: usize,
    ) -> Result<(DocumentSnapshotSummary, Vec<String>), CoreError> {
        let snapshot_id = SnapshotId::new();
        let now = now_unix_ms();
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO document_snapshots (
                snapshot_id, vault_id, source_id, relative_path, revision,
                size_bytes, snapshot_path, reason, created_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                snapshot_id.to_string(),
                vault_id.to_string(),
                source_id.to_string(),
                relative_path,
                revision.as_str(),
                size_bytes as i64,
                snapshot_path,
                reason,
                now
            ],
        )
        .map_err(map_sql_err)?;

        let mut stmt = conn
            .prepare(
                "SELECT snapshot_id, snapshot_path
                 FROM document_snapshots
                 WHERE vault_id = ?1 AND source_id = ?2
                 ORDER BY created_at_ms DESC, rowid DESC",
            )
            .map_err(map_sql_err)?;
        let all: Vec<(String, String)> = stmt
            .query_map(params![vault_id.to_string(), source_id.to_string()], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(map_sql_err)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(map_sql_err)?;
        drop(stmt);

        let mut pruned = Vec::new();
        for (old_id, old_path) in all.into_iter().skip(max_keep) {
            conn.execute(
                "DELETE FROM document_snapshots WHERE snapshot_id = ?1",
                params![old_id],
            )
            .map_err(map_sql_err)?;
            pruned.push(old_path);
        }

        Ok((
            DocumentSnapshotSummary {
                snapshot_id,
                vault_id,
                source_id,
                relative_path: relative_path.to_string(),
                revision: revision.clone(),
                size_bytes,
                reason: reason.to_string(),
                created_at_ms: now,
            },
            pruned,
        ))
    }

    pub fn latest_document_snapshot(
        &self,
        vault_id: VaultId,
        source_id: SourceId,
    ) -> Result<Option<DocumentSnapshotSummary>, CoreError> {
        let conn = self.lock_conn()?;
        conn.query_row(
            "SELECT snapshot_id, vault_id, source_id, relative_path, revision,
                    size_bytes, reason, created_at_ms
             FROM document_snapshots
             WHERE vault_id = ?1 AND source_id = ?2
             ORDER BY created_at_ms DESC, rowid DESC
             LIMIT 1",
            params![vault_id.to_string(), source_id.to_string()],
            parse_document_snapshot_row,
        )
        .optional()
        .map_err(map_sql_err)?
        .transpose()
    }

    pub fn list_document_snapshots(
        &self,
        vault_id: VaultId,
        source_id: SourceId,
        limit: usize,
    ) -> Result<Vec<DocumentSnapshotSummary>, CoreError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT snapshot_id, vault_id, source_id, relative_path, revision,
                        size_bytes, reason, created_at_ms
                 FROM document_snapshots
                 WHERE vault_id = ?1 AND source_id = ?2
                 ORDER BY created_at_ms DESC, rowid DESC
                 LIMIT ?3",
            )
            .map_err(map_sql_err)?;
        let rows = stmt
            .query_map(
                params![vault_id.to_string(), source_id.to_string(), limit as i64],
                parse_document_snapshot_row,
            )
            .map_err(map_sql_err)?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item.map_err(map_sql_err)??);
        }
        Ok(out)
    }

    pub fn get_document_snapshot(
        &self,
        vault_id: VaultId,
        snapshot_id: SnapshotId,
    ) -> Result<Option<(DocumentSnapshotSummary, String)>, CoreError> {
        let conn = self.lock_conn()?;
        let row = conn
            .query_row(
                "SELECT snapshot_id, vault_id, source_id, relative_path, revision,
                        size_bytes, reason, created_at_ms, snapshot_path
                 FROM document_snapshots
                 WHERE vault_id = ?1 AND snapshot_id = ?2",
                params![vault_id.to_string(), snapshot_id.to_string()],
                |r| {
                    let summary = parse_document_snapshot_row(r)?;
                    let path: String = r.get(8)?;
                    Ok((summary, path))
                },
            )
            .optional()
            .map_err(map_sql_err)?;
        match row {
            Some((summary_res, path)) => Ok(Some((summary_res?, path))),
            None => Ok(None),
        }
    }

    /// Rejects configuring a unified memory root that overlaps any active Notes vault
    /// (same directory, ancestor/descendant, or via symlinks / NTFS junctions).
    pub fn check_root_overlaps_active_notes_vault(
        &self,
        canonical_root: &Path,
    ) -> Result<(), CoreError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare("SELECT root_path FROM vaults WHERE status = 'active' AND kind = 'notes'")
            .map_err(map_sql_err)?;
        let notes_roots: Vec<String> = stmt
            .query_map([], |row| row.get(0))
            .map_err(map_sql_err)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(map_sql_err)?;

        for other_root_str in notes_roots {
            let other_path = PathBuf::from(&other_root_str);
            let other_canon = canonicalize_vault_root(&other_path).unwrap_or(other_path);
            let overlaps = path_is_within_root(canonical_root, &other_canon)
                || path_is_within_root(&other_canon, canonical_root);
            if overlaps {
                return Err(CoreError::new(
                    ErrorCode::InvalidPath,
                    format!(
                        "记忆库存放目录 `{}` 与已注册笔记库 `{}` 存在重叠，服务端拒绝设置",
                        canonical_root.display(),
                        other_root_str
                    ),
                ));
            }
        }
        Ok(())
    }

    fn lock_conn(&self) -> Result<std::sync::MutexGuard<'_, Connection>, CoreError> {
        self.conn.lock().map_err(|_| {
            CoreError::new(
                ErrorCode::Internal,
                "persistent state database mutex poisoned",
            )
        })
    }
}

fn configure_connection(conn: &Connection) -> Result<(), CoreError> {
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         PRAGMA journal_mode = WAL;
         PRAGMA synchronous = FULL;
         PRAGMA busy_timeout = 5000;",
    )
    .map_err(map_sql_err)?;

    let fk_enabled: i64 = conn
        .query_row("PRAGMA foreign_keys;", [], |row| row.get(0))
        .map_err(map_sql_err)?;
    if fk_enabled != 1 {
        return Err(CoreError::new(
            ErrorCode::Internal,
            "SQLite foreign_keys pragma failed to activate",
        ));
    }
    Ok(())
}

fn run_migrations(conn: &Connection) -> Result<(), CoreError> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
            version INTEGER PRIMARY KEY,
            applied_at_ms INTEGER NOT NULL
        );",
    )
    .map_err(map_sql_err)?;

    let current: u32 = conn
        .query_row(
            "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
            [],
            |row| row.get(0),
        )
        .map_err(map_sql_err)?;

    if current > STATE_SCHEMA_VERSION {
        return Err(CoreError::new(
            ErrorCode::Internal,
            format!(
                "state.sqlite schema version {current} is newer than supported version {STATE_SCHEMA_VERSION}; refusing to overwrite or delete persistent state"
            ),
        ));
    }

    if current < 1 {
        let tx = conn.unchecked_transaction().map_err(map_sql_err)?;
        tx.execute_batch(
            "CREATE TABLE vaults (
                vault_id TEXT PRIMARY KEY,
                root_path TEXT NOT NULL UNIQUE,
                display_name TEXT NOT NULL,
                created_at_ms INTEGER NOT NULL,
                last_opened_at_ms INTEGER NOT NULL
            );

            CREATE TABLE source_identity (
                source_id TEXT PRIMARY KEY,
                vault_id TEXT NOT NULL REFERENCES vaults(vault_id),
                relative_path TEXT NOT NULL,
                last_known_revision TEXT,
                status TEXT NOT NULL,
                updated_at_ms INTEGER NOT NULL,
                UNIQUE(vault_id, relative_path)
            );

            CREATE TABLE operation_journal (
                operation_id TEXT PRIMARY KEY,
                vault_id TEXT NOT NULL REFERENCES vaults(vault_id),
                source_id TEXT,
                op_kind TEXT NOT NULL,
                relative_path TEXT NOT NULL,
                expected_revision TEXT,
                candidate_revision TEXT NOT NULL,
                recovery_path TEXT,
                backup_path TEXT,
                status TEXT NOT NULL,
                result_json TEXT,
                error_code TEXT,
                created_at_ms INTEGER NOT NULL,
                updated_at_ms INTEGER NOT NULL
            );

            CREATE TABLE recovery_records (
                recovery_id TEXT PRIMARY KEY,
                vault_id TEXT NOT NULL REFERENCES vaults(vault_id),
                source_id TEXT NOT NULL,
                relative_path TEXT NOT NULL,
                base_revision TEXT NOT NULL,
                buffer_revision INTEGER NOT NULL,
                kind TEXT NOT NULL,
                recovery_path TEXT NOT NULL,
                resolved INTEGER NOT NULL DEFAULT 0,
                saved_at_ms INTEGER NOT NULL
            );

            CREATE INDEX idx_source_identity_vault_path
                ON source_identity(vault_id, relative_path);
            CREATE INDEX idx_recovery_records_vault_resolved
                ON recovery_records(vault_id, resolved, saved_at_ms DESC);",
        )
        .map_err(map_sql_err)?;

        tx.execute(
            "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (1, ?1)",
            params![now_unix_ms()],
        )
        .map_err(map_sql_err)?;
        tx.commit().map_err(map_sql_err)?;
    }

    if current < 2 {
        let tx = conn.unchecked_transaction().map_err(map_sql_err)?;
        tx.execute_batch(
            "ALTER TABLE vaults ADD COLUMN kind TEXT NOT NULL DEFAULT 'notes';
            ALTER TABLE vaults ADD COLUMN memory_scope TEXT;
            ALTER TABLE vaults ADD COLUMN status TEXT NOT NULL DEFAULT 'active';

            CREATE TABLE projects (
                project_id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                code_root_path TEXT NOT NULL,
                project_memory_vault_id TEXT NOT NULL REFERENCES vaults(vault_id),
                global_memory_vault_id TEXT REFERENCES vaults(vault_id),
                status TEXT NOT NULL DEFAULT 'active',
                config_version INTEGER NOT NULL DEFAULT 1,
                created_at_ms INTEGER NOT NULL,
                updated_at_ms INTEGER NOT NULL
            );

            CREATE TABLE client_bindings (
                binding_id TEXT PRIMARY KEY,
                project_id TEXT NOT NULL REFERENCES projects(project_id),
                display_name TEXT NOT NULL,
                token_hash TEXT NOT NULL UNIQUE,
                allow_project_write INTEGER NOT NULL DEFAULT 0,
                allow_global_read INTEGER NOT NULL DEFAULT 0,
                allowed_tools_json TEXT NOT NULL,
                max_output_bytes INTEGER NOT NULL DEFAULT 32768,
                status TEXT NOT NULL DEFAULT 'active',
                created_at_ms INTEGER NOT NULL,
                updated_at_ms INTEGER NOT NULL,
                revoked_at_ms INTEGER
            );

            CREATE TABLE binding_vault_grants (
                binding_id TEXT NOT NULL REFERENCES client_bindings(binding_id),
                vault_id TEXT NOT NULL REFERENCES vaults(vault_id),
                access_mode TEXT NOT NULL,
                created_at_ms INTEGER NOT NULL,
                PRIMARY KEY (binding_id, vault_id)
            );

            CREATE TABLE rule_bindings (
                rule_id TEXT PRIMARY KEY,
                vault_id TEXT NOT NULL REFERENCES vaults(vault_id),
                source_id TEXT NOT NULL,
                project_id TEXT REFERENCES projects(project_id),
                scope_pattern TEXT NOT NULL,
                priority INTEGER NOT NULL DEFAULT 0,
                approved_revision TEXT NOT NULL,
                status TEXT NOT NULL,
                created_at_ms INTEGER NOT NULL,
                updated_at_ms INTEGER NOT NULL
            );

            CREATE TABLE memory_entries (
                memory_id TEXT PRIMARY KEY,
                vault_id TEXT NOT NULL REFERENCES vaults(vault_id),
                source_id TEXT NOT NULL UNIQUE,
                relative_path TEXT NOT NULL,
                kind TEXT NOT NULL,
                title TEXT NOT NULL,
                tags_json TEXT NOT NULL,
                trust_state TEXT NOT NULL,
                author_kind TEXT NOT NULL,
                source_binding_id TEXT,
                current_revision TEXT NOT NULL,
                approved_revision TEXT,
                human_locked INTEGER NOT NULL DEFAULT 0,
                superseded_by TEXT,
                created_at_ms INTEGER NOT NULL,
                updated_at_ms INTEGER NOT NULL
            );

            CREATE TABLE memory_evidence (
                evidence_id TEXT PRIMARY KEY,
                memory_id TEXT NOT NULL REFERENCES memory_entries(memory_id),
                source_path TEXT NOT NULL,
                line_start INTEGER,
                line_end INTEGER,
                revision TEXT,
                verification_note TEXT NOT NULL,
                model_claimed INTEGER NOT NULL DEFAULT 1,
                verified_exists INTEGER,
                verified_match INTEGER,
                created_at_ms INTEGER NOT NULL
            );

            CREATE TABLE memory_snapshots (
                snapshot_id TEXT PRIMARY KEY,
                memory_id TEXT NOT NULL REFERENCES memory_entries(memory_id),
                vault_id TEXT NOT NULL REFERENCES vaults(vault_id),
                source_id TEXT NOT NULL,
                revision TEXT NOT NULL,
                snapshot_path TEXT NOT NULL,
                reason TEXT NOT NULL,
                created_at_ms INTEGER NOT NULL
            );

            CREATE TABLE memory_idempotency_receipts (
                binding_id TEXT NOT NULL,
                idempotency_key TEXT NOT NULL,
                request_fingerprint TEXT NOT NULL,
                memory_id TEXT NOT NULL,
                response_json TEXT NOT NULL,
                created_at_ms INTEGER NOT NULL,
                PRIMARY KEY (binding_id, idempotency_key)
            );

            CREATE TABLE memory_audit_log (
                audit_id TEXT PRIMARY KEY,
                timestamp_ms INTEGER NOT NULL,
                actor_kind TEXT NOT NULL,
                binding_id TEXT,
                project_id TEXT,
                vault_id TEXT,
                source_id TEXT,
                memory_id TEXT,
                action TEXT NOT NULL,
                outcome TEXT NOT NULL,
                detail_code TEXT,
                latency_ms INTEGER NOT NULL DEFAULT 0,
                item_count INTEGER NOT NULL DEFAULT 0
            );

            CREATE INDEX idx_projects_memory_vault ON projects(project_memory_vault_id);
            CREATE INDEX idx_client_bindings_project ON client_bindings(project_id, status);
            CREATE INDEX idx_rule_bindings_vault_status ON rule_bindings(vault_id, status);
            CREATE INDEX idx_rule_bindings_project_status ON rule_bindings(project_id, status);
            CREATE INDEX idx_memory_entries_vault_state ON memory_entries(vault_id, trust_state);
            CREATE INDEX idx_memory_entries_source ON memory_entries(source_id);
            CREATE INDEX idx_memory_snapshots_memory ON memory_snapshots(memory_id, created_at_ms DESC);
            CREATE INDEX idx_memory_audit_project_time ON memory_audit_log(project_id, timestamp_ms DESC);",
        )
        .map_err(map_sql_err)?;

        tx.execute(
            "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (2, ?1)",
            params![now_unix_ms()],
        )
        .map_err(map_sql_err)?;
        tx.commit().map_err(map_sql_err)?;
    }

    if current < 3 {
        let tx = conn.unchecked_transaction().map_err(map_sql_err)?;
        tx.execute_batch(
            "ALTER TABLE client_bindings ADD COLUMN write_policy TEXT;
             UPDATE client_bindings
             SET write_policy = CASE WHEN allow_project_write != 0 THEN 'project_only' ELSE 'read_only' END
             WHERE write_policy IS NULL;",
        )
        .map_err(map_sql_err)?;
        tx.execute(
            "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (3, ?1)",
            params![now_unix_ms()],
        )
        .map_err(map_sql_err)?;
        tx.commit().map_err(map_sql_err)?;
    }

    if current < 4 {
        let tx = conn.unchecked_transaction().map_err(map_sql_err)?;
        tx.execute_batch(
            "ALTER TABLE projects ADD COLUMN git_common_dir TEXT;
             ALTER TABLE memory_entries ADD COLUMN short_id TEXT;
             ALTER TABLE memory_entries ADD COLUMN description TEXT NOT NULL DEFAULT '';
             ALTER TABLE memory_entries ADD COLUMN status TEXT NOT NULL DEFAULT 'active';
             ALTER TABLE memory_entries ADD COLUMN protected INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE memory_entries ADD COLUMN source_client_id TEXT;
             ALTER TABLE memory_entries ADD COLUMN trashed_at_ms INTEGER;

             CREATE TABLE ai_clients (
                 client_id TEXT PRIMARY KEY,
                 slug TEXT NOT NULL UNIQUE,
                 display_name TEXT NOT NULL,
                 preset TEXT NOT NULL,
                 token_hash TEXT NOT NULL UNIQUE,
                 status TEXT NOT NULL DEFAULT 'active',
                 last_project_id TEXT REFERENCES projects(project_id),
                 last_tool_call_at_ms INTEGER,
                 created_at_ms INTEGER NOT NULL,
                 revoked_at_ms INTEGER
             );

             CREATE TABLE memory_activities (
                 activity_id TEXT PRIMARY KEY,
                 memory_id TEXT NOT NULL,
                 short_id TEXT NOT NULL,
                 title TEXT NOT NULL,
                 action TEXT NOT NULL,
                 actor_kind TEXT NOT NULL,
                 client_id TEXT,
                 client_name TEXT,
                 from_vault_id TEXT,
                 to_vault_id TEXT,
                 from_scope TEXT,
                 to_scope TEXT,
                 from_project_name TEXT,
                 to_project_name TEXT,
                 from_relative_path TEXT,
                 to_relative_path TEXT,
                 before_snapshot_path TEXT,
                 after_revision TEXT,
                 summary_zh TEXT NOT NULL,
                 undone_at_ms INTEGER,
                 created_at_ms INTEGER NOT NULL
             );

             CREATE TABLE memory_op_receipts (
                 client_id TEXT NOT NULL,
                 op_id TEXT NOT NULL,
                 response_json TEXT NOT NULL,
                 created_at_ms INTEGER NOT NULL,
                 PRIMARY KEY (client_id, op_id)
             );",
        )
        .map_err(map_sql_err)?;

        // Backfill existing memory_entries in-place without modifying disk Markdown files.
        let existing_rows: Vec<(String, String, i64, i64)> = {
            let mut stmt = tx
                .prepare(
                    "SELECT memory_id, trust_state, human_locked, updated_at_ms
                     FROM memory_entries",
                )
                .map_err(map_sql_err)?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, i64>(3)?,
                    ))
                })
                .map_err(map_sql_err)?;
            let mut out = Vec::new();
            for item in rows {
                out.push(item.map_err(map_sql_err)?);
            }
            out
        };

        let mut used_short_ids = std::collections::HashSet::new();
        for (mem_id, trust_state, human_locked, updated_at_ms) in existing_rows {
            let mut short_id = weftleaf_core::generate_short_memory_id();
            while !used_short_ids.insert(short_id.clone()) {
                short_id = weftleaf_core::generate_short_memory_id();
            }
            let is_trashed = matches!(trust_state.as_str(), "archived" | "rejected" | "superseded");
            let status = if is_trashed { "trashed" } else { "active" };
            let trashed_at: Option<i64> = if is_trashed {
                Some(updated_at_ms)
            } else {
                None
            };
            let protected: i64 = if trust_state == "active_rule" || human_locked != 0 {
                1
            } else {
                0
            };
            tx.execute(
                "UPDATE memory_entries
                 SET short_id = ?1, status = ?2, protected = ?3, trashed_at_ms = ?4
                 WHERE memory_id = ?5",
                params![short_id, status, protected, trashed_at, mem_id],
            )
            .map_err(map_sql_err)?;
        }

        tx.execute_batch(
            "CREATE UNIQUE INDEX idx_memory_entries_short_id ON memory_entries(short_id);
             CREATE INDEX idx_memory_entries_vault_status ON memory_entries(vault_id, status, updated_at_ms DESC);
             CREATE INDEX idx_memory_activities_time ON memory_activities(created_at_ms DESC);
             CREATE INDEX idx_projects_git_common ON projects(git_common_dir);",
        )
        .map_err(map_sql_err)?;

        tx.execute(
            "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (4, ?1)",
            params![now_unix_ms()],
        )
        .map_err(map_sql_err)?;
        tx.commit().map_err(map_sql_err)?;
    }

    if current < 5 {
        // Stage 0 migration: allow historical deleted tombstones to coexist with a newly created
        // active SourceId at the same `(vault_id, relative_path)` via a partial unique index, and
        // persist deterministic cross-platform `path_fold_key` for collision detection.
        let tx = conn.unchecked_transaction().map_err(map_sql_err)?;
        tx.execute_batch(
            "CREATE TABLE source_identity_v5 (
                source_id TEXT PRIMARY KEY,
                vault_id TEXT NOT NULL REFERENCES vaults(vault_id),
                relative_path TEXT NOT NULL,
                path_fold_key TEXT NOT NULL,
                last_known_revision TEXT,
                status TEXT NOT NULL,
                updated_at_ms INTEGER NOT NULL
            );",
        )
        .map_err(map_sql_err)?;

        let existing_identities: Vec<(String, String, String, Option<String>, String, i64)> = {
            let mut stmt = tx
                .prepare(
                    "SELECT source_id, vault_id, relative_path, last_known_revision, status, updated_at_ms
                     FROM source_identity",
                )
                .map_err(map_sql_err)?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, i64>(5)?,
                    ))
                })
                .map_err(map_sql_err)?;
            let mut out = Vec::new();
            for item in rows {
                out.push(item.map_err(map_sql_err)?);
            }
            out
        };

        {
            let mut insert_stmt = tx
                .prepare(
                    "INSERT INTO source_identity_v5 (
                        source_id, vault_id, relative_path, path_fold_key,
                        last_known_revision, status, updated_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                )
                .map_err(map_sql_err)?;
            for (sid, vid, rel_path, rev, status, updated_at_ms) in existing_identities {
                let fold_key = compute_path_fold_key(&rel_path);
                insert_stmt
                    .execute(params![
                        sid,
                        vid,
                        rel_path,
                        fold_key,
                        rev,
                        status,
                        updated_at_ms
                    ])
                    .map_err(map_sql_err)?;
            }
        }

        tx.execute_batch(
            "DROP TABLE source_identity;
             ALTER TABLE source_identity_v5 RENAME TO source_identity;
             CREATE UNIQUE INDEX idx_source_identity_active_vault_path
                 ON source_identity(vault_id, relative_path)
                 WHERE status = 'active';
             CREATE INDEX idx_source_identity_vault_path
                 ON source_identity(vault_id, relative_path);
             CREATE INDEX idx_source_identity_vault_fold
                 ON source_identity(vault_id, path_fold_key);",
        )
        .map_err(map_sql_err)?;

        tx.execute(
            "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (5, ?1)",
            params![now_unix_ms()],
        )
        .map_err(map_sql_err)?;
        tx.commit().map_err(map_sql_err)?;
    }

    if current < 6 {
        // Stage 1 migration: add persistent sync tables (CLOUD_SYNC_SPEC.md §5.1).
        let tx = conn.unchecked_transaction().map_err(map_sql_err)?;
        tx.execute_batch(
            "CREATE TABLE sync_bindings (
                vault_id TEXT PRIMARY KEY REFERENCES vaults(vault_id),
                server_url TEXT NOT NULL,
                server_id TEXT NOT NULL,
                remote_vault_id TEXT NOT NULL,
                device_id TEXT NOT NULL,
                vault_epoch TEXT,
                enc_mode TEXT NOT NULL DEFAULT 'plain_v1',
                applied_cursor INTEGER NOT NULL DEFAULT 0,
                bootstrap_watermark INTEGER,
                bootstrap_page_token TEXT,
                sync_enabled INTEGER NOT NULL DEFAULT 1,
                last_synced_at_ms INTEGER,
                last_error TEXT
            );

            CREATE TABLE sync_objects (
                vault_id TEXT NOT NULL REFERENCES vaults(vault_id),
                source_id TEXT NOT NULL,
                base_head_version INTEGER NOT NULL DEFAULT 0,
                base_path TEXT,
                base_path_fold_key TEXT,
                base_blob_id TEXT,
                base_byte_length INTEGER,
                base_deleted INTEGER NOT NULL DEFAULT 0,
                ancestor_blob_id TEXT,
                materialized_state TEXT NOT NULL DEFAULT 'materialized',
                updated_at_ms INTEGER NOT NULL,
                PRIMARY KEY (vault_id, source_id)
            );

            CREATE TABLE sync_outbox (
                op_id TEXT PRIMARY KEY,
                vault_id TEXT NOT NULL REFERENCES vaults(vault_id),
                source_id TEXT NOT NULL,
                expected_head_version INTEGER NOT NULL,
                kind TEXT NOT NULL,
                target_path TEXT,
                target_path_fold_key TEXT,
                blob_id TEXT,
                byte_length INTEGER,
                staged_blob_path TEXT,
                status TEXT NOT NULL,
                attempt_count INTEGER NOT NULL DEFAULT 0,
                next_attempt_at_ms INTEGER,
                last_error_code TEXT,
                last_error TEXT,
                created_at_ms INTEGER NOT NULL,
                updated_at_ms INTEGER NOT NULL
            );

            CREATE TABLE sync_transfers (
                transfer_id TEXT PRIMARY KEY,
                vault_id TEXT NOT NULL REFERENCES vaults(vault_id),
                direction TEXT NOT NULL,
                op_id TEXT,
                blob_id TEXT NOT NULL,
                upload_id TEXT,
                total_bytes INTEGER NOT NULL,
                completed_bytes INTEGER NOT NULL DEFAULT 0,
                part_size INTEGER,
                completed_parts_json TEXT,
                temp_file_path TEXT NOT NULL,
                os_task_id TEXT,
                status TEXT NOT NULL,
                expires_at_ms INTEGER,
                updated_at_ms INTEGER NOT NULL
            );

            CREATE INDEX idx_sync_outbox_vault_status
                ON sync_outbox(vault_id, status, next_attempt_at_ms);
            CREATE INDEX idx_sync_objects_vault_fold
                ON sync_objects(vault_id, base_path_fold_key);",
        )
        .map_err(map_sql_err)?;

        tx.execute(
            "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (6, ?1)",
            params![now_unix_ms()],
        )
        .map_err(map_sql_err)?;
        tx.commit().map_err(map_sql_err)?;
    }

    if current < 7 {
        let tx = conn.unchecked_transaction().map_err(map_sql_err)?;
        tx.execute_batch(
            "CREATE TABLE document_snapshots (
                snapshot_id TEXT PRIMARY KEY,
                vault_id TEXT NOT NULL REFERENCES vaults(vault_id),
                source_id TEXT NOT NULL,
                relative_path TEXT NOT NULL,
                revision TEXT NOT NULL,
                size_bytes INTEGER NOT NULL,
                snapshot_path TEXT NOT NULL,
                reason TEXT NOT NULL,
                created_at_ms INTEGER NOT NULL
            );

            CREATE INDEX idx_document_snapshots_source
                ON document_snapshots(vault_id, source_id, created_at_ms DESC);",
        )
        .map_err(map_sql_err)?;

        tx.execute(
            "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (7, ?1)",
            params![now_unix_ms()],
        )
        .map_err(map_sql_err)?;
        tx.commit().map_err(map_sql_err)?;
    }

    if current < 8 {
        let tx = conn.unchecked_transaction().map_err(map_sql_err)?;
        tx.execute_batch(
            "CREATE TABLE webdav_sync_bindings (
                vault_id TEXT PRIMARY KEY REFERENCES vaults(vault_id),
                server_url TEXT NOT NULL,
                username TEXT NOT NULL DEFAULT '',
                remote_path TEXT NOT NULL DEFAULT '',
                sync_interval_secs INTEGER NOT NULL DEFAULT 300,
                enabled INTEGER NOT NULL DEFAULT 1,
                last_synced_at_ms INTEGER,
                last_error TEXT,
                updated_at_ms INTEGER NOT NULL
            );

            CREATE TABLE webdav_sync_entries (
                vault_id TEXT NOT NULL REFERENCES vaults(vault_id),
                relative_path TEXT NOT NULL,
                path_fold_key TEXT NOT NULL,
                last_local_hash TEXT,
                last_local_size INTEGER,
                last_remote_etag TEXT,
                last_remote_modified TEXT,
                last_remote_size INTEGER,
                ancestor_blob_id TEXT,
                updated_at_ms INTEGER NOT NULL,
                PRIMARY KEY (vault_id, relative_path)
            );

            CREATE TABLE backup_configs (
                vault_id TEXT PRIMARY KEY REFERENCES vaults(vault_id),
                enabled INTEGER NOT NULL DEFAULT 0,
                target_kind TEXT NOT NULL DEFAULT 'local',
                local_dir TEXT NOT NULL DEFAULT '',
                include_attachments INTEGER NOT NULL DEFAULT 1,
                interval_minutes INTEGER NOT NULL DEFAULT 1440,
                max_retention INTEGER NOT NULL DEFAULT 10,
                webdav_url TEXT,
                webdav_username TEXT,
                webdav_remote_path TEXT,
                last_backup_at_ms INTEGER,
                last_error TEXT,
                updated_at_ms INTEGER NOT NULL
            );

            CREATE TABLE backup_records (
                backup_id TEXT PRIMARY KEY,
                vault_id TEXT NOT NULL REFERENCES vaults(vault_id),
                vault_name TEXT NOT NULL,
                trigger_kind TEXT NOT NULL,
                location TEXT NOT NULL,
                file_name TEXT NOT NULL,
                storage_path TEXT NOT NULL,
                archive_size_bytes INTEGER NOT NULL,
                file_count INTEGER NOT NULL,
                markdown_count INTEGER NOT NULL,
                canvas_count INTEGER NOT NULL,
                attachment_count INTEGER NOT NULL,
                content_hash TEXT NOT NULL,
                created_at_ms INTEGER NOT NULL
            );

            CREATE INDEX idx_webdav_sync_entries_fold
                ON webdav_sync_entries(vault_id, path_fold_key);
            CREATE INDEX idx_backup_records_vault_loc
                ON backup_records(vault_id, location, created_at_ms DESC);",
        )
        .map_err(map_sql_err)?;

        tx.execute(
            "INSERT INTO schema_migrations (version, applied_at_ms) VALUES (8, ?1)",
            params![now_unix_ms()],
        )
        .map_err(map_sql_err)?;
        tx.commit().map_err(map_sql_err)?;
    }

    Ok(())
}

/// Enforces ADR-010: refuses registering overlapping roots between Notes and Memory vaults
/// (or between two Memory vaults), resolving symlinks/NTFS junctions via canonical paths.
fn check_no_overlapping_active_vaults(
    conn: &Connection,
    canonical_root: &Path,
    new_kind: VaultKind,
    exclude_vault_id: Option<&str>,
) -> Result<(), CoreError> {
    let mut stmt = conn
        .prepare("SELECT vault_id, root_path, kind FROM vaults WHERE status = 'active'")
        .map_err(map_sql_err)?;
    let existing: Vec<(String, String, String)> = stmt
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .map_err(map_sql_err)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(map_sql_err)?;

    for (vid, other_root_str, other_kind_s) in existing {
        if exclude_vault_id == Some(vid.as_str()) {
            continue;
        }
        let other_kind = VaultKind::from_str(&other_kind_s).unwrap_or(VaultKind::Notes);
        let other_path = PathBuf::from(&other_root_str);
        let other_canon = canonicalize_vault_root(&other_path).unwrap_or(other_path);

        let overlaps = path_is_within_root(canonical_root, &other_canon)
            || path_is_within_root(&other_canon, canonical_root);
        if overlaps && (new_kind == VaultKind::Memory || other_kind == VaultKind::Memory) {
            return Err(CoreError::new(
                ErrorCode::InvalidPath,
                format!(
                    "目录 `{}` 与已注册仓库 `{}`（{:?}）存在相同、父子包含或符号链接/联接点重叠，服务端拒绝注册",
                    canonical_root.display(),
                    other_root_str,
                    other_kind
                ),
            ));
        }
    }
    Ok(())
}

/// Scans incomplete `operation_journal` rows on daemon startup and records explicit diagnostics
/// without ever rolling back or overwriting current disk files (spec section 8.5).
fn reconcile_interrupted_operations(conn: &Connection) -> Result<Vec<String>, CoreError> {
    let mut stmt = conn
        .prepare(
            "SELECT j.operation_id, j.vault_id, j.source_id, j.relative_path, j.expected_revision,
                    j.candidate_revision, j.recovery_path, v.root_path
             FROM operation_journal j
             JOIN vaults v ON v.vault_id = j.vault_id
             WHERE j.status = 'in_progress'",
        )
        .map_err(map_sql_err)?;

    struct PendingJournalRow {
        op_id: String,
        vault_id: String,
        source_id: Option<String>,
        rel_path: String,
        expected_rev: Option<String>,
        cand_rev: String,
        rec_path: Option<String>,
        root_path: String,
    }

    let pending: Vec<PendingJournalRow> = stmt
        .query_map([], |row| {
            Ok(PendingJournalRow {
                op_id: row.get(0)?,
                vault_id: row.get(1)?,
                source_id: row.get(2)?,
                rel_path: row.get(3)?,
                expected_rev: row.get(4)?,
                cand_rev: row.get(5)?,
                rec_path: row.get(6)?,
                root_path: row.get(7)?,
            })
        })
        .map_err(map_sql_err)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(map_sql_err)?;
    drop(stmt);

    let mut warnings = Vec::new();
    let now = now_unix_ms();

    for PendingJournalRow {
        op_id,
        vault_id,
        source_id,
        rel_path,
        expected_rev,
        cand_rev,
        rec_path,
        root_path,
    } in pending
    {
        let disk_path =
            PathBuf::from(&root_path).join(rel_path.replace('/', std::path::MAIN_SEPARATOR_STR));
        let disk_rev = std::fs::read(&disk_path)
            .ok()
            .map(|b| SourceRevision::from_bytes(&b));

        let (new_status, note) = match &disk_rev {
            Some(rev) if rev.as_str() == cand_rev => (
                "reconciled_committed",
                format!(
                    "operation {op_id} for `{rel_path}` had already landed on disk (revision {}); disk preserved",
                    rev.as_str()
                ),
            ),
            Some(rev) if expected_rev.as_deref() == Some(rev.as_str()) => (
                "reconciled_uncommitted",
                format!(
                    "operation {op_id} for `{rel_path}` did not commit before interruption; original file intact and recovery retained"
                ),
            ),
            Some(rev) => (
                "reconciled_diverged",
                format!(
                    "operation {op_id} for `{rel_path}` interrupted while disk moved to {}; preserving current disk file and recovery copy",
                    rev.as_str()
                ),
            ),
            None => (
                "reconciled_missing",
                format!(
                    "operation {op_id} for `{rel_path}` interrupted and target file is missing; recovery copy retained if present"
                ),
            ),
        };

        warn!(operation_id = %op_id, status = new_status, "{note}");
        warnings.push(note);

        conn.execute(
            "UPDATE operation_journal SET status = ?1, updated_at_ms = ?2 WHERE operation_id = ?3",
            params![new_status, now, &op_id],
        )
        .map_err(map_sql_err)?;

        if new_status != "reconciled_committed"
            && let (Some(sid), Some(rp)) = (source_id, rec_path)
            && Path::new(&rp).exists()
        {
            let base = expected_rev.unwrap_or_else(|| cand_rev.clone());
            let _ = conn.execute(
                "INSERT OR IGNORE INTO recovery_records (
                    recovery_id, vault_id, source_id, relative_path, base_revision,
                    buffer_revision, kind, recovery_path, resolved, saved_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, 0, 'unfinished_operation', ?6, 0, ?7)",
                params![
                    format!("unfinished-{op_id}"),
                    vault_id,
                    sid,
                    rel_path,
                    base,
                    rp,
                    now
                ],
            );
        }
    }

    Ok(warnings)
}

fn parse_recovery_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<RecoveryDraftSummary, CoreError>> {
    let recovery_id: String = row.get(0)?;
    let source_id_str: String = row.get(1)?;
    let relative_path: String = row.get(2)?;
    let base_rev_str: String = row.get(3)?;
    let buffer_rev: i64 = row.get(4)?;
    let kind_str: String = row.get(5)?;
    let recovery_path: String = row.get(6)?;
    let saved_at_unix_ms: i64 = row.get(7)?;

    let parsed = (|| -> Result<RecoveryDraftSummary, CoreError> {
        Ok(RecoveryDraftSummary {
            recovery_id,
            source_id: SourceId::from_str(&source_id_str)?,
            relative_path,
            base_revision: SourceRevision::parse(base_rev_str)?,
            buffer_revision: BufferRevision::new(buffer_rev.max(0) as u64),
            kind: parse_recovery_kind(&kind_str),
            recovery_path,
            saved_at_unix_ms,
        })
    })();
    Ok(parsed)
}

fn parse_document_snapshot_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<DocumentSnapshotSummary, CoreError>> {
    let snapshot_id_str: String = row.get(0)?;
    let vault_id_str: String = row.get(1)?;
    let source_id_str: String = row.get(2)?;
    let relative_path: String = row.get(3)?;
    let revision: String = row.get(4)?;
    let size_bytes: i64 = row.get(5)?;
    let reason: String = row.get(6)?;
    let created_at_ms: i64 = row.get(7)?;
    Ok((|| {
        Ok(DocumentSnapshotSummary {
            snapshot_id: SnapshotId::from_str(&snapshot_id_str)?,
            vault_id: VaultId::from_str(&vault_id_str)?,
            source_id: SourceId::from_str(&source_id_str)?,
            relative_path,
            revision: SourceRevision::parse(revision)?,
            size_bytes: size_bytes.max(0) as u64,
            reason,
            created_at_ms,
        })
    })())
}

fn recovery_kind_str(kind: RecoveryKind) -> &'static str {
    match kind {
        RecoveryKind::Draft => "draft",
        RecoveryKind::ConflictCopy => "conflict_copy",
        RecoveryKind::UnfinishedOperation => "unfinished_operation",
    }
}

fn parse_recovery_kind(raw: &str) -> RecoveryKind {
    match raw {
        "draft" => RecoveryKind::Draft,
        "conflict_copy" => RecoveryKind::ConflictCopy,
        _ => RecoveryKind::UnfinishedOperation,
    }
}

pub(crate) fn map_sql_err(err: rusqlite::Error) -> CoreError {
    CoreError::new(
        ErrorCode::Internal,
        format!("persistent state SQLite error: {err}"),
    )
}

pub fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn journal_restarts_only_matching_confirmed_uncommitted_saves() {
        let tmp = tempfile::tempdir().unwrap();
        let db = StateDb::open(&tmp.path().join("state.sqlite")).unwrap();
        let vault = db.upsert_vault(tmp.path()).unwrap();
        let operation_id = OperationId::new();
        let source_id = SourceId::new();
        let expected = SourceRevision::from_bytes(b"original");
        let candidate = SourceRevision::from_bytes(b"candidate");
        let start = |revision: &SourceRevision| {
            db.record_operation_start(
                operation_id,
                vault.vault_id,
                Some(source_id),
                "save_document",
                "note.md",
                Some(&expected),
                revision,
                Some("pending.md"),
                Some("backup.bak"),
            )
        };
        start(&candidate).unwrap();
        assert_eq!(start(&candidate).unwrap_err().code, ErrorCode::Busy);
        assert_eq!(
            db.lookup_operation(operation_id).unwrap().unwrap().status,
            "in_progress"
        );

        db.finish_operation(
            operation_id,
            "failed",
            None,
            Some(ErrorCode::PermissionDenied),
        )
        .unwrap();
        assert_eq!(
            start(&SourceRevision::from_bytes(b"changed request"))
                .unwrap_err()
                .code,
            ErrorCode::Busy
        );
        assert_eq!(
            db.lookup_operation(operation_id).unwrap().unwrap().status,
            "failed"
        );
        start(&candidate).unwrap();
        assert_eq!(
            db.lookup_operation(operation_id).unwrap().unwrap().status,
            "in_progress"
        );

        db.finish_operation(operation_id, "reconciled_uncommitted", None, None)
            .unwrap();
        start(&candidate).unwrap();

        for status in [
            "committed",
            "conflict",
            "committed_with_conflict",
            "reconciled_committed",
            "reconciled_diverged",
            "reconciled_missing",
        ] {
            db.finish_operation(operation_id, status, Some("retained result"), None)
                .unwrap();
            assert_eq!(start(&candidate).unwrap_err().code, ErrorCode::Busy);
            let record = db.lookup_operation(operation_id).unwrap().unwrap();
            assert_eq!(record.status, status);
            assert_eq!(record.result_json.as_deref(), Some("retained result"));
        }
    }

    #[test]
    fn recreate_after_delete_allocates_new_source_id_and_preserves_tombstone() {
        let tmp = tempfile::tempdir().unwrap();
        let db = StateDb::open(&tmp.path().join("state.sqlite")).unwrap();
        let vault = db.upsert_vault(tmp.path()).unwrap();
        let rev = SourceRevision::from_bytes(b"same content");

        let first = db
            .get_or_create_source_identity(vault.vault_id, "notes/alpha.md", Some(&rev))
            .unwrap();
        db.mark_source_deleted_by_path(vault.vault_id, "notes/alpha.md")
            .unwrap();

        let second = db
            .get_or_create_source_identity(vault.vault_id, "notes/alpha.md", Some(&rev))
            .unwrap();
        assert_ne!(
            first.source_id, second.source_id,
            "recreating a deleted path must allocate a fresh SourceId"
        );

        let (_, first_status) = db
            .find_source_identity_by_id_with_status(vault.vault_id, first.source_id)
            .unwrap()
            .unwrap();
        let (_, second_status) = db
            .find_source_identity_by_id_with_status(vault.vault_id, second.source_id)
            .unwrap()
            .unwrap();
        assert_eq!(first_status, "deleted");
        assert_eq!(second_status, "active");

        // Deleting and batch-recreating also preserves all prior tombstones and issues a third ID.
        db.mark_source_deleted_by_path(vault.vault_id, "notes/alpha.md")
            .unwrap();
        let batch_ids = db
            .get_or_create_source_identities_batch(
                vault.vault_id,
                &[("notes/alpha.md".to_string(), rev.clone())],
            )
            .unwrap();
        assert_eq!(batch_ids.len(), 1);
        assert_ne!(batch_ids[0], first.source_id);
        assert_ne!(batch_ids[0], second.source_id);
        assert_eq!(
            db.find_source_identity_by_path(vault.vault_id, "notes/alpha.md")
                .unwrap()
                .unwrap()
                .source_id,
            batch_ids[0]
        );
    }

    #[test]
    fn rename_source_path_rejects_active_target_conflict_and_preserves_deleted_tombstones() {
        let tmp = tempfile::tempdir().unwrap();
        let db = StateDb::open(&tmp.path().join("state.sqlite")).unwrap();
        let vault = db.upsert_vault(tmp.path()).unwrap();
        let rev_a = SourceRevision::from_bytes(b"alpha");
        let rev_b = SourceRevision::from_bytes(b"beta");

        let alpha = db
            .get_or_create_source_identity(vault.vault_id, "a.md", Some(&rev_a))
            .unwrap();
        let beta = db
            .get_or_create_source_identity(vault.vault_id, "b.md", Some(&rev_b))
            .unwrap();

        // Attempting to rename `a.md` onto active `b.md` must fail cleanly without deleting `beta`.
        let err = db
            .rename_source_path(vault.vault_id, alpha.source_id, "b.md", &rev_a)
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::RevisionConflict);
        assert_eq!(
            db.find_source_identity_by_path(vault.vault_id, "a.md")
                .unwrap()
                .unwrap()
                .source_id,
            alpha.source_id
        );
        assert_eq!(
            db.find_source_identity_by_path(vault.vault_id, "b.md")
                .unwrap()
                .unwrap()
                .source_id,
            beta.source_id
        );

        // Once `b.md` is deleted, renaming `a.md` -> `b.md` succeeds while retaining `beta`'s tombstone.
        db.mark_source_deleted_by_path(vault.vault_id, "b.md")
            .unwrap();
        db.rename_source_path(vault.vault_id, alpha.source_id, "b.md", &rev_a)
            .unwrap();
        assert_eq!(
            db.find_source_identity_by_path(vault.vault_id, "b.md")
                .unwrap()
                .unwrap()
                .source_id,
            alpha.source_id
        );
        let (_, beta_status) = db
            .find_source_identity_by_id_with_status(vault.vault_id, beta.source_id)
            .unwrap()
            .unwrap();
        assert_eq!(beta_status, "deleted");
    }

    #[test]
    fn fold_key_lookup_detects_case_and_nfc_nfd_collisions() {
        let tmp = tempfile::tempdir().unwrap();
        let db = StateDb::open(&tmp.path().join("state.sqlite")).unwrap();
        let vault = db.upsert_vault(tmp.path()).unwrap();
        let rev = SourceRevision::from_bytes(b"hello");

        let nfc = db
            .get_or_create_source_identity(vault.vault_id, "Notes/Café.md", Some(&rev))
            .unwrap();
        let nfd_key = compute_path_fold_key("notes/Cafe\u{0301}.MD");
        let matches = db
            .find_active_source_identities_by_fold_key(vault.vault_id, &nfd_key)
            .unwrap();
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].source_id, nfc.source_id);
        assert_eq!(matches[0].relative_path, "Notes/Café.md");
    }

    #[test]
    fn migration_v4_to_v5_backfills_fold_keys_and_enables_tombstone_coexistence() {
        let tmp = tempfile::tempdir().unwrap();
        let db_path = tmp.path().join("state-v4.sqlite");
        let vault_id = VaultId::new();
        let active_sid = SourceId::new();
        let deleted_sid = SourceId::new();

        // Construct a genuine v4 schema database containing table-level UNIQUE(vault_id, relative_path).
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE schema_migrations (
                    version INTEGER PRIMARY KEY,
                    applied_at_ms INTEGER NOT NULL
                );
                CREATE TABLE vaults (
                    vault_id TEXT PRIMARY KEY,
                    root_path TEXT NOT NULL UNIQUE,
                    display_name TEXT NOT NULL,
                    created_at_ms INTEGER NOT NULL,
                    last_opened_at_ms INTEGER NOT NULL,
                    kind TEXT NOT NULL DEFAULT 'notes',
                    memory_scope TEXT,
                    status TEXT NOT NULL DEFAULT 'active'
                );
                CREATE TABLE source_identity (
                    source_id TEXT PRIMARY KEY,
                    vault_id TEXT NOT NULL REFERENCES vaults(vault_id),
                    relative_path TEXT NOT NULL,
                    last_known_revision TEXT,
                    status TEXT NOT NULL,
                    updated_at_ms INTEGER NOT NULL,
                    UNIQUE(vault_id, relative_path)
                );
                CREATE TABLE operation_journal (
                    operation_id TEXT PRIMARY KEY,
                    vault_id TEXT NOT NULL REFERENCES vaults(vault_id),
                    source_id TEXT,
                    op_kind TEXT NOT NULL,
                    relative_path TEXT NOT NULL,
                    expected_revision TEXT,
                    candidate_revision TEXT NOT NULL,
                    recovery_path TEXT,
                    backup_path TEXT,
                    status TEXT NOT NULL,
                    result_json TEXT,
                    error_code TEXT,
                    created_at_ms INTEGER NOT NULL,
                    updated_at_ms INTEGER NOT NULL
                );
                CREATE TABLE recovery_records (
                    recovery_id TEXT PRIMARY KEY,
                    vault_id TEXT NOT NULL REFERENCES vaults(vault_id),
                    source_id TEXT NOT NULL,
                    relative_path TEXT NOT NULL,
                    base_revision TEXT NOT NULL,
                    buffer_revision INTEGER NOT NULL,
                    kind TEXT NOT NULL,
                    recovery_path TEXT NOT NULL,
                    resolved INTEGER NOT NULL DEFAULT 0,
                    saved_at_ms INTEGER NOT NULL
                );
                INSERT INTO schema_migrations (version, applied_at_ms) VALUES (1, 1), (2, 1), (3, 1), (4, 1);",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO vaults (vault_id, root_path, display_name, created_at_ms, last_opened_at_ms)
                 VALUES (?1, ?2, 'v4-vault', 1, 1)",
                params![vault_id.to_string(), tmp.path().to_string_lossy().as_ref()],
            )
            .unwrap();
            let rev = SourceRevision::from_bytes(b"v4-data");
            conn.execute(
                "INSERT INTO source_identity (source_id, vault_id, relative_path, last_known_revision, status, updated_at_ms)
                 VALUES (?1, ?2, 'Notes/Café.md', ?3, 'active', 1)",
                params![active_sid.to_string(), vault_id.to_string(), rev.as_str()],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO source_identity (source_id, vault_id, relative_path, last_known_revision, status, updated_at_ms)
                 VALUES (?1, ?2, 'notes/old.md', ?3, 'deleted', 1)",
                params![deleted_sid.to_string(), vault_id.to_string(), rev.as_str()],
            )
            .unwrap();
        }

        let db = StateDb::open(&db_path).unwrap();
        assert_eq!(db.schema_version(), STATE_SCHEMA_VERSION);

        // Existing active row has backfilled `path_fold_key` matching NFD/case-folded lookup.
        let fold_matches = db
            .find_active_source_identities_by_fold_key(
                vault_id,
                &compute_path_fold_key("notes/Cafe\u{0301}.MD"),
            )
            .unwrap();
        assert_eq!(fold_matches.len(), 1);
        assert_eq!(fold_matches[0].source_id, active_sid);

        // Recreating `notes/old.md` allocates a new active SourceId while preserving the v4 tombstone.
        let rev_new = SourceRevision::from_bytes(b"recreated");
        let recreated = db
            .get_or_create_source_identity(vault_id, "notes/old.md", Some(&rev_new))
            .unwrap();
        assert_ne!(recreated.source_id, deleted_sid);
        let (_, old_status) = db
            .find_source_identity_by_id_with_status(vault_id, deleted_sid)
            .unwrap()
            .unwrap();
        assert_eq!(old_status, "deleted");
    }

    #[test]
    fn schema_v6_sync_tables_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(&dir.path().join("state.sqlite")).unwrap();
        assert_eq!(db.schema_version(), STATE_SCHEMA_VERSION);

        let vault_root = dir.path().join("vault");
        std::fs::create_dir_all(&vault_root).unwrap();
        let vault = db.upsert_vault(&vault_root).unwrap();
        let sid = SourceId::new();
        let op_id = OperationId::new();

        let binding = crate::sync_db::SyncBindingRecord {
            vault_id: vault.vault_id,
            server_url: "https://sync.example.com".to_string(),
            server_id: "srv_1".to_string(),
            remote_vault_id: VaultId::new().to_string(),
            device_id: "dev_1".to_string(),
            vault_epoch: Some("ep_1".to_string()),
            enc_mode: "plain_v1".to_string(),
            applied_cursor: 42,
            bootstrap_watermark: None,
            bootstrap_page_token: None,
            sync_enabled: true,
            last_synced_at_ms: Some(1_700_000_000_000),
            last_error: None,
        };
        db.upsert_sync_binding(&binding).unwrap();
        assert_eq!(db.get_sync_binding(vault.vault_id).unwrap(), Some(binding));

        let obj = crate::sync_db::SyncObjectRecord {
            vault_id: vault.vault_id,
            source_id: sid,
            base_head_version: 3,
            base_path: Some("notes/a.md".to_string()),
            base_path_fold_key: Some(compute_path_fold_key("notes/a.md")),
            base_blob_id: Some(SourceRevision::from_bytes(b"hello").as_str().to_string()),
            base_byte_length: Some(5),
            base_deleted: false,
            ancestor_blob_id: None,
            materialized_state: "materialized".to_string(),
            updated_at_ms: 100,
        };
        db.upsert_sync_object(&obj).unwrap();
        assert_eq!(db.get_sync_object(vault.vault_id, sid).unwrap(), Some(obj));

        let outbox = crate::sync_db::SyncOutboxRecord {
            op_id,
            vault_id: vault.vault_id,
            source_id: sid,
            expected_head_version: 3,
            kind: "put".to_string(),
            target_path: Some("notes/a.md".to_string()),
            target_path_fold_key: Some(compute_path_fold_key("notes/a.md")),
            blob_id: Some(SourceRevision::from_bytes(b"world").as_str().to_string()),
            byte_length: Some(5),
            staged_blob_path: Some("/tmp/op.bin".to_string()),
            status: "pending".to_string(),
            attempt_count: 0,
            next_attempt_at_ms: None,
            last_error_code: None,
            last_error: None,
            created_at_ms: 101,
            updated_at_ms: 101,
        };
        db.upsert_sync_outbox(&outbox).unwrap();
        assert_eq!(db.list_sync_outbox(vault.vault_id).unwrap(), vec![outbox]);

        let transfer = crate::sync_db::SyncTransferRecord {
            transfer_id: "tr-1".to_string(),
            vault_id: vault.vault_id,
            direction: "upload".to_string(),
            op_id: Some(op_id),
            blob_id: SourceRevision::from_bytes(b"world").as_str().to_string(),
            upload_id: Some("up_1".to_string()),
            total_bytes: 100,
            completed_bytes: 50,
            part_size: Some(50),
            completed_parts_json: Some("[1]".to_string()),
            temp_file_path: "/tmp/part".to_string(),
            os_task_id: None,
            status: "running".to_string(),
            expires_at_ms: Some(200),
            updated_at_ms: 102,
        };
        db.upsert_sync_transfer(&transfer).unwrap();
        assert_eq!(db.get_sync_transfer("tr-1").unwrap(), Some(transfer));

        db.delete_sync_binding(vault.vault_id).unwrap();
        assert!(db.get_sync_binding(vault.vault_id).unwrap().is_none());
        assert!(db.list_sync_outbox(vault.vault_id).unwrap().is_empty());
        assert!(db.list_sync_objects(vault.vault_id).unwrap().is_empty());
    }

    #[test]
    fn schema_v7_document_snapshots_insert_list_and_prune() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(&dir.path().join("state.sqlite")).unwrap();
        assert_eq!(db.schema_version(), STATE_SCHEMA_VERSION);

        let vault_root = dir.path().join("vault");
        std::fs::create_dir_all(&vault_root).unwrap();
        let vault = db.upsert_vault(&vault_root).unwrap();
        let sid = SourceId::new();

        let (s1, pruned1) = db
            .insert_document_snapshot(
                vault.vault_id,
                sid,
                "notes/a.md",
                &SourceRevision::from_bytes(b"v1"),
                2,
                "/tmp/s1.md",
                "auto_save",
                2,
            )
            .unwrap();
        assert!(pruned1.is_empty());

        let (s2, pruned2) = db
            .insert_document_snapshot(
                vault.vault_id,
                sid,
                "notes/a.md",
                &SourceRevision::from_bytes(b"v2"),
                2,
                "/tmp/s2.md",
                "manual",
                2,
            )
            .unwrap();
        assert!(pruned2.is_empty());

        let (s3, pruned3) = db
            .insert_document_snapshot(
                vault.vault_id,
                sid,
                "notes/a.md",
                &SourceRevision::from_bytes(b"v3"),
                2,
                "/tmp/s3.md",
                "before_merge",
                2,
            )
            .unwrap();
        assert_eq!(pruned3, vec!["/tmp/s1.md".to_string()]);

        let listed = db.list_document_snapshots(vault.vault_id, sid, 10).unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].snapshot_id, s3.snapshot_id);
        assert_eq!(listed[1].snapshot_id, s2.snapshot_id);
        assert!(
            db.get_document_snapshot(vault.vault_id, s1.snapshot_id)
                .unwrap()
                .is_none()
        );
        let (got, path) = db
            .get_document_snapshot(vault.vault_id, s3.snapshot_id)
            .unwrap()
            .unwrap();
        assert_eq!(got.reason, "before_merge");
        assert_eq!(path, "/tmp/s3.md");
    }
}

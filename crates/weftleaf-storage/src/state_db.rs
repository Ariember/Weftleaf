use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, params};
use tracing::warn;
use weftleaf_core::{
    BufferRevision, CoreError, ErrorCode, OperationId, RecoveryDraftSummary, RecoveryKind,
    SourceId, SourceRevision, VAULT_MANIFEST_FILE, VAULT_MARKER_DIR, VaultId, VaultSummary,
};

pub const STATE_SCHEMA_VERSION: u32 = 1;

pub struct StateDb {
    conn: Mutex<Connection>,
    startup_warnings: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct VaultRecord {
    pub vault_id: VaultId,
    pub root_path: PathBuf,
    pub display_name: String,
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

    pub fn upsert_vault(&self, canonical_root: &Path) -> Result<VaultSummary, CoreError> {
        let root_str = canonical_root.to_string_lossy().into_owned();
        let display_name = canonical_root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| root_str.clone());
        let now = now_unix_ms();

        let conn = self.lock_conn()?;
        if let Some((existing_id, existing_name)) = conn
            .query_row(
                "SELECT vault_id, display_name FROM vaults WHERE root_path = ?1",
                params![&root_str],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(map_sql_err)?
        {
            conn.execute(
                "UPDATE vaults SET last_opened_at_ms = ?1 WHERE vault_id = ?2",
                params![now, &existing_id],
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
                display_name: existing_name,
                available: true,
                has_marker,
            });
        }

        let vault_id = VaultId::new();
        conn.execute(
            "INSERT INTO vaults (vault_id, root_path, display_name, created_at_ms, last_opened_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![vault_id.to_string(), &root_str, &display_name, now, now],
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
        })
    }

    /// Unregisters a vault from persistent `state.sqlite` without touching any files on disk.
    pub fn remove_vault(&self, vault_id: VaultId) -> Result<(), CoreError> {
        let vid = vault_id.to_string();
        let conn = self.lock_conn()?;
        let tx = conn.unchecked_transaction().map_err(map_sql_err)?;
        let exists: Option<String> = tx
            .query_row(
                "SELECT vault_id FROM vaults WHERE vault_id = ?1",
                params![&vid],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sql_err)?;
        if exists.is_none() {
            return Err(CoreError::new(
                ErrorCode::NotFound,
                format!("unknown vault_id: {vault_id}"),
            ));
        }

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
        let conn = self.lock_conn()?;
        let row = conn
            .query_row(
                "SELECT root_path, display_name FROM vaults WHERE vault_id = ?1",
                params![vault_id.to_string()],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(map_sql_err)?;

        let Some((root_path, display_name)) = row else {
            return Err(CoreError::new(
                ErrorCode::NotFound,
                format!("unknown vault_id: {vault_id}"),
            ));
        };

        Ok(VaultRecord {
            vault_id,
            root_path: PathBuf::from(root_path),
            display_name,
        })
    }

    pub fn list_vaults(&self) -> Result<Vec<VaultSummary>, CoreError> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT vault_id, root_path, display_name FROM vaults ORDER BY last_opened_at_ms DESC",
            )
            .map_err(map_sql_err)?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(map_sql_err)?;

        let mut out = Vec::new();
        for row in rows {
            let (id_str, root_path, display_name) = row.map_err(map_sql_err)?;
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
        let conn = self.lock_conn()?;

        if let Some((sid_str, rev_str)) = conn
            .query_row(
                "SELECT source_id, last_known_revision FROM source_identity
                 WHERE vault_id = ?1 AND relative_path = ?2",
                params![vault_id.to_string(), relative_path],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
            )
            .optional()
            .map_err(map_sql_err)?
        {
            let source_id = SourceId::from_str(&sid_str)?;
            if let Some(rev) = observed_revision {
                conn.execute(
                    "UPDATE source_identity SET last_known_revision = ?1, status = 'active', updated_at_ms = ?2
                     WHERE source_id = ?3",
                    params![rev.as_str(), now, &sid_str],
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

        let source_id = SourceId::new();
        conn.execute(
            "INSERT INTO source_identity (source_id, vault_id, relative_path, last_known_revision, status, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4, 'active', ?5)",
            params![
                source_id.to_string(),
                vault_id.to_string(),
                relative_path,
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
                     WHERE vault_id = ?1 AND relative_path = ?2",
                )
                .map_err(map_sql_err)?;
            let mut update_stmt = tx
                .prepare_cached(
                    "UPDATE source_identity SET last_known_revision = ?1, status = 'active', updated_at_ms = ?2
                     WHERE source_id = ?3",
                )
                .map_err(map_sql_err)?;
            let mut insert_stmt = tx
                .prepare_cached(
                    "INSERT INTO source_identity (source_id, vault_id, relative_path, last_known_revision, status, updated_at_ms)
                     VALUES (?1, ?2, ?3, ?4, 'active', ?5)",
                )
                .map_err(map_sql_err)?;

            for (rel_path, rev) in entries {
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
                            .execute(params![rev.as_str(), now, &sid_str])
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
        let conn = self.lock_conn()?;
        let tx = conn.unchecked_transaction().map_err(map_sql_err)?;
        // Remove any stale row previously occupying `(vault_id, new_relative_path)` so the UNIQUE
        // constraint on `(vault_id, relative_path)` does not conflict when reusing a deleted path.
        tx.execute(
            "DELETE FROM source_identity
             WHERE vault_id = ?1 AND relative_path = ?2 AND source_id != ?3",
            params![&vid, new_relative_path, &sid],
        )
        .map_err(map_sql_err)?;
        tx.execute(
            "UPDATE source_identity
             SET relative_path = ?1, last_known_revision = ?2, status = 'active', updated_at_ms = ?3
             WHERE vault_id = ?4 AND source_id = ?5",
            params![new_relative_path, new_revision.as_str(), now, &vid, &sid],
        )
        .map_err(map_sql_err)?;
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
             WHERE vault_id = ?2 AND relative_path = ?3",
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
                "SELECT status, result_json FROM operation_journal WHERE operation_id = ?1",
                params![operation_id.to_string()],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
            )
            .optional()
            .map_err(map_sql_err)?;
        Ok(row.map(|(status, result_json)| JournalRecord {
            operation_id,
            status,
            result_json,
        }))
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
        conn.execute(
            "INSERT INTO operation_journal (
                operation_id, vault_id, source_id, op_kind, relative_path,
                expected_revision, candidate_revision, recovery_path, backup_path,
                status, result_json, error_code, created_at_ms, updated_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'in_progress', NULL, NULL, ?10, ?10)",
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

    /// Explicitly marks one recovery record (by `recovery_id`) or all unresolved recovery records
    /// for `vault_id` as resolved when the user dismisses them in the UI.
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

fn map_sql_err(err: rusqlite::Error) -> CoreError {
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

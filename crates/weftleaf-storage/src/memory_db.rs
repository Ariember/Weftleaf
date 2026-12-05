//! Persistent SQLite operations for dual-domain AI memory, projects, client bindings,
//! deterministic rules, snapshots, idempotency receipts, and audit logs (`state.sqlite` v2).

use std::str::FromStr;

use rusqlite::{OptionalExtension, params};
use weftleaf_core::{
    BindingId, BindingStatus, ClientBindingSummary, CoreError, ErrorCode, MemoryAuditEntry,
    MemoryAuthorKind, MemoryEntrySummary, MemoryEvidenceRecord, MemoryId, MemoryKind, MemoryScope,
    MemorySnapshotSummary, MemoryTrustState, MemoryWritePolicy, ProjectId, ProjectSummary,
    RuleBindingStatus, RuleBindingSummary, RuleId, SnapshotId, SourceId, SourceRevision, VaultId,
};

use crate::state_db::{StateDb, map_sql_err, now_unix_ms};

#[derive(Debug, Clone)]
pub struct ClientBindingRow {
    pub summary: ClientBindingSummary,
    pub token_hash: String,
    pub project_memory_vault_id: VaultId,
    pub global_memory_vault_id: Option<VaultId>,
}

#[derive(Debug, Clone)]
pub struct IdempotencyReceipt {
    pub binding_id: String,
    pub idempotency_key: String,
    pub request_fingerprint: String,
    pub memory_id: MemoryId,
    pub response_json: String,
}

impl StateDb {
    // ── Projects ───────────────────────────────────────────────────────────

    pub fn insert_project(
        &self,
        project_id: ProjectId,
        name: &str,
        code_root_path: &str,
        project_memory_vault_id: VaultId,
        global_memory_vault_id: Option<VaultId>,
    ) -> Result<ProjectSummary, CoreError> {
        let now = now_unix_ms();
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO projects (
                    project_id, name, code_root_path, project_memory_vault_id,
                    global_memory_vault_id, status, config_version, created_at_ms, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, 'active', 1, ?6, ?7)",
                params![
                    project_id.to_string(),
                    name,
                    code_root_path,
                    project_memory_vault_id.to_string(),
                    global_memory_vault_id.map(|v| v.to_string()),
                    now,
                    now,
                ],
            )
            .map_err(map_sql_err)?;
            Ok(ProjectSummary {
                project_id,
                name: name.to_string(),
                code_root_path: code_root_path.to_string(),
                project_memory_vault_id,
                global_memory_vault_id,
                active: true,
                config_version: 1,
                created_at_ms: now,
                updated_at_ms: now,
            })
        })
    }

    pub fn get_project(&self, project_id: ProjectId) -> Result<ProjectSummary, CoreError> {
        self.with_conn(|conn| {
            let row = conn
                .query_row(
                    "SELECT project_id, name, code_root_path, project_memory_vault_id,
                            global_memory_vault_id, status, config_version, created_at_ms, updated_at_ms
                     FROM projects WHERE project_id = ?1",
                    params![project_id.to_string()],
                    parse_project_row,
                )
                .optional()
                .map_err(map_sql_err)?;
            match row {
                Some(Ok(p)) if p.active => Ok(p),
                Some(Ok(_)) => Err(CoreError::new(
                    ErrorCode::PermissionDenied,
                    format!("project {project_id} is inactive"),
                )),
                Some(Err(err)) => Err(err),
                None => Err(CoreError::new(
                    ErrorCode::NotFound,
                    format!("unknown project_id: {project_id}"),
                )),
            }
        })
    }

    pub fn update_project(
        &self,
        project_id: ProjectId,
        name: Option<&str>,
        global_memory_vault_id: Option<Option<VaultId>>,
    ) -> Result<ProjectSummary, CoreError> {
        let mut current = self.get_project(project_id)?;
        if let Some(n) = name {
            current.name = n.to_string();
        }
        if let Some(g) = global_memory_vault_id {
            current.global_memory_vault_id = g;
        }
        let now = now_unix_ms();
        current.config_version = current.config_version.saturating_add(1);
        current.updated_at_ms = now;
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE projects
                 SET name = ?1, global_memory_vault_id = ?2, config_version = ?3, updated_at_ms = ?4
                 WHERE project_id = ?5",
                params![
                    &current.name,
                    current.global_memory_vault_id.map(|v| v.to_string()),
                    current.config_version as i64,
                    now,
                    project_id.to_string(),
                ],
            )
            .map_err(map_sql_err)?;
            Ok(current)
        })
    }

    pub fn list_projects(&self) -> Result<Vec<ProjectSummary>, CoreError> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT project_id, name, code_root_path, project_memory_vault_id,
                            global_memory_vault_id, status, config_version, created_at_ms, updated_at_ms
                     FROM projects WHERE status = 'active' ORDER BY updated_at_ms DESC",
                )
                .map_err(map_sql_err)?;
            let rows = stmt
                .query_map([], parse_project_row)
                .map_err(map_sql_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(map_sql_err)??);
            }
            Ok(out)
        })
    }

    // ── Client Bindings ────────────────────────────────────────────────────

    #[allow(clippy::too_many_arguments)]
    pub fn insert_client_binding(
        &self,
        binding_id: BindingId,
        project: &ProjectSummary,
        display_name: &str,
        token_hash: &str,
        write_policy: MemoryWritePolicy,
        allow_global_read: bool,
        allowed_tools: &[String],
        max_output_bytes: usize,
    ) -> Result<ClientBindingSummary, CoreError> {
        let now = now_unix_ms();
        let allow_project_write = write_policy.allows_project_write();
        let effective_global_read = allow_global_read || write_policy.allows_global_write();
        let tools_json = serde_json::to_string(allowed_tools).map_err(|err| {
            CoreError::new(
                ErrorCode::Internal,
                format!("failed to serialize allowed_tools: {err}"),
            )
        })?;
        self.with_conn(|conn| {
            let tx = conn.unchecked_transaction().map_err(map_sql_err)?;
            tx.execute(
                "INSERT INTO client_bindings (
                    binding_id, project_id, display_name, token_hash,
                    allow_project_write, allow_global_read, write_policy, allowed_tools_json,
                    max_output_bytes, status, created_at_ms, updated_at_ms, revoked_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'active', ?10, ?11, NULL)",
                params![
                    binding_id.to_string(),
                    project.project_id.to_string(),
                    display_name,
                    token_hash,
                    if allow_project_write { 1 } else { 0 },
                    if effective_global_read { 1 } else { 0 },
                    write_policy.as_str(),
                    tools_json,
                    max_output_bytes as i64,
                    now,
                    now,
                ],
            )
            .map_err(map_sql_err)?;

            let project_mode = if write_policy.allows_project_write() {
                "read_write"
            } else {
                "read_only"
            };
            tx.execute(
                "INSERT INTO binding_vault_grants (binding_id, vault_id, access_mode, created_at_ms)
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    binding_id.to_string(),
                    project.project_memory_vault_id.to_string(),
                    project_mode,
                    now,
                ],
            )
            .map_err(map_sql_err)?;

            if effective_global_read
                && let Some(global_vid) = project.global_memory_vault_id
            {
                let global_mode = if write_policy.allows_global_write() {
                    "read_write"
                } else {
                    "read_only"
                };
                tx.execute(
                    "INSERT INTO binding_vault_grants (binding_id, vault_id, access_mode, created_at_ms)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![binding_id.to_string(), global_vid.to_string(), global_mode, now],
                )
                .map_err(map_sql_err)?;
            }

            tx.commit().map_err(map_sql_err)?;
            Ok(ClientBindingSummary {
                binding_id,
                project_id: project.project_id,
                display_name: display_name.to_string(),
                allow_project_write,
                allow_global_read: effective_global_read,
                write_policy,
                allowed_tools: allowed_tools.to_vec(),
                max_output_bytes,
                status: BindingStatus::Active,
                created_at_ms: now,
                updated_at_ms: now,
                revoked_at_ms: None,
            })
        })
    }

    pub fn get_client_binding_row(
        &self,
        binding_id: BindingId,
    ) -> Result<ClientBindingRow, CoreError> {
        self.with_conn(|conn| {
            let row = conn
                .query_row(
                    "SELECT b.binding_id, b.project_id, b.display_name, b.token_hash,
                            b.allow_project_write, b.allow_global_read, b.write_policy,
                            b.allowed_tools_json, b.max_output_bytes, b.status,
                            b.created_at_ms, b.updated_at_ms, b.revoked_at_ms,
                            p.project_memory_vault_id, p.global_memory_vault_id, p.status
                     FROM client_bindings b
                     JOIN projects p ON p.project_id = b.project_id
                     WHERE b.binding_id = ?1",
                    params![binding_id.to_string()],
                    |row| {
                        let bid: String = row.get(0)?;
                        let pid: String = row.get(1)?;
                        let display_name: String = row.get(2)?;
                        let token_hash: String = row.get(3)?;
                        let allow_write: i64 = row.get(4)?;
                        let allow_global: i64 = row.get(5)?;
                        let policy_opt: Option<String> = row.get(6)?;
                        let tools_json: String = row.get(7)?;
                        let max_bytes: i64 = row.get(8)?;
                        let status_str: String = row.get(9)?;
                        let created_at_ms: i64 = row.get(10)?;
                        let updated_at_ms: i64 = row.get(11)?;
                        let revoked_at_ms: Option<i64> = row.get(12)?;
                        let pmv: String = row.get(13)?;
                        let gmv: Option<String> = row.get(14)?;
                        let proj_status: String = row.get(15)?;

                        Ok((|| -> Result<ClientBindingRow, CoreError> {
                            let status = if proj_status == "active" {
                                BindingStatus::from_str(&status_str)?
                            } else {
                                BindingStatus::Revoked
                            };
                            let write_policy =
                                parse_write_policy(policy_opt.as_deref(), allow_write != 0);
                            let allowed_tools: Vec<String> =
                                serde_json::from_str(&tools_json).unwrap_or_default();
                            Ok(ClientBindingRow {
                                summary: ClientBindingSummary {
                                    binding_id: BindingId::from_str(&bid)?,
                                    project_id: ProjectId::from_str(&pid)?,
                                    display_name,
                                    allow_project_write: write_policy.allows_project_write(),
                                    allow_global_read: allow_global != 0
                                        || write_policy.allows_global_write(),
                                    write_policy,
                                    allowed_tools,
                                    max_output_bytes: max_bytes.max(1024) as usize,
                                    status,
                                    created_at_ms,
                                    updated_at_ms,
                                    revoked_at_ms,
                                },
                                token_hash,
                                project_memory_vault_id: VaultId::from_str(&pmv)?,
                                global_memory_vault_id: gmv
                                    .as_deref()
                                    .map(VaultId::from_str)
                                    .transpose()?,
                            })
                        })())
                    },
                )
                .optional()
                .map_err(map_sql_err)?;
            match row {
                Some(Ok(r)) => Ok(r),
                Some(Err(err)) => Err(err),
                None => Err(CoreError::new(
                    ErrorCode::PermissionDenied,
                    "invalid or unknown client binding",
                )),
            }
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_client_binding(
        &self,
        binding_id: BindingId,
        display_name: Option<&str>,
        allow_project_write: Option<bool>,
        allow_global_read: Option<bool>,
        write_policy: Option<MemoryWritePolicy>,
        allowed_tools: Option<&[String]>,
        max_output_bytes: Option<usize>,
    ) -> Result<ClientBindingSummary, CoreError> {
        let mut row = self.get_client_binding_row(binding_id)?;
        if row.summary.status != BindingStatus::Active {
            return Err(CoreError::new(
                ErrorCode::PermissionDenied,
                "cannot update a revoked client binding",
            ));
        }
        if let Some(name) = display_name {
            row.summary.display_name = name.to_string();
        }
        if let Some(policy) = write_policy {
            row.summary.write_policy = policy;
            row.summary.allow_project_write = policy.allows_project_write();
            if policy.allows_global_write() {
                row.summary.allow_global_read = true;
            }
        } else if let Some(w) = allow_project_write {
            row.summary.allow_project_write = w;
            row.summary.write_policy = match (row.summary.write_policy, w) {
                (MemoryWritePolicy::ReadOnly, true) => MemoryWritePolicy::ProjectOnly,
                (MemoryWritePolicy::GlobalOnly, true) => MemoryWritePolicy::AiAuto,
                (MemoryWritePolicy::ProjectOnly, false) => MemoryWritePolicy::ReadOnly,
                (MemoryWritePolicy::AiAuto, false) => MemoryWritePolicy::GlobalOnly,
                (other, _) => other,
            };
        }
        if let Some(g) = allow_global_read {
            row.summary.allow_global_read = g || row.summary.write_policy.allows_global_write();
        }
        if let Some(tools) = allowed_tools {
            row.summary.allowed_tools = tools.to_vec();
        }
        if let Some(mb) = max_output_bytes {
            row.summary.max_output_bytes = mb;
        }
        let now = now_unix_ms();
        row.summary.updated_at_ms = now;
        let tools_json = serde_json::to_string(&row.summary.allowed_tools).map_err(|err| {
            CoreError::new(
                ErrorCode::Internal,
                format!("failed to serialize allowed_tools: {err}"),
            )
        })?;

        self.with_conn(|conn| {
            let tx = conn.unchecked_transaction().map_err(map_sql_err)?;
            tx.execute(
                "UPDATE client_bindings
                 SET display_name = ?1, allow_project_write = ?2, allow_global_read = ?3,
                     write_policy = ?4, allowed_tools_json = ?5, max_output_bytes = ?6,
                     updated_at_ms = ?7
                 WHERE binding_id = ?8",
                params![
                    &row.summary.display_name,
                    if row.summary.allow_project_write { 1 } else { 0 },
                    if row.summary.allow_global_read { 1 } else { 0 },
                    row.summary.write_policy.as_str(),
                    tools_json,
                    row.summary.max_output_bytes as i64,
                    now,
                    binding_id.to_string(),
                ],
            )
            .map_err(map_sql_err)?;

            tx.execute(
                "DELETE FROM binding_vault_grants WHERE binding_id = ?1",
                params![binding_id.to_string()],
            )
            .map_err(map_sql_err)?;

            let project_mode = if row.summary.write_policy.allows_project_write() {
                "read_write"
            } else {
                "read_only"
            };
            tx.execute(
                "INSERT INTO binding_vault_grants (binding_id, vault_id, access_mode, created_at_ms)
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    binding_id.to_string(),
                    row.project_memory_vault_id.to_string(),
                    project_mode,
                    now,
                ],
            )
            .map_err(map_sql_err)?;

            if row.summary.allow_global_read
                && let Some(global_vid) = row.global_memory_vault_id
            {
                let global_mode = if row.summary.write_policy.allows_global_write() {
                    "read_write"
                } else {
                    "read_only"
                };
                tx.execute(
                    "INSERT INTO binding_vault_grants (binding_id, vault_id, access_mode, created_at_ms)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![binding_id.to_string(), global_vid.to_string(), global_mode, now],
                )
                .map_err(map_sql_err)?;
            }

            tx.commit().map_err(map_sql_err)?;
            Ok(row.summary)
        })
    }

    pub fn revoke_client_binding(
        &self,
        binding_id: BindingId,
    ) -> Result<ClientBindingSummary, CoreError> {
        let now = now_unix_ms();
        self.with_conn(|conn| {
            let changed = conn
                .execute(
                    "UPDATE client_bindings
                     SET status = 'revoked', revoked_at_ms = COALESCE(revoked_at_ms, ?1), updated_at_ms = ?1
                     WHERE binding_id = ?2",
                    params![now, binding_id.to_string()],
                )
                .map_err(map_sql_err)?;
            if changed == 0 {
                return Err(CoreError::new(
                    ErrorCode::NotFound,
                    format!("unknown binding_id: {binding_id}"),
                ));
            }
            Ok(())
        })?;
        Ok(self.get_client_binding_row(binding_id)?.summary)
    }

    pub fn list_client_bindings(
        &self,
        project_id: Option<ProjectId>,
    ) -> Result<Vec<ClientBindingSummary>, CoreError> {
        self.with_conn(|conn| {
            let mut out = Vec::new();
            if let Some(pid) = project_id {
                let mut stmt = conn
                    .prepare(
                        "SELECT binding_id, project_id, display_name, allow_project_write,
                                allow_global_read, write_policy, allowed_tools_json,
                                max_output_bytes, status, created_at_ms, updated_at_ms,
                                revoked_at_ms
                         FROM client_bindings
                         WHERE project_id = ?1
                         ORDER BY created_at_ms DESC",
                    )
                    .map_err(map_sql_err)?;
                let rows = stmt
                    .query_map(params![pid.to_string()], parse_binding_summary_row)
                    .map_err(map_sql_err)?;
                for r in rows {
                    out.push(r.map_err(map_sql_err)??);
                }
            } else {
                let mut stmt = conn
                    .prepare(
                        "SELECT binding_id, project_id, display_name, allow_project_write,
                                allow_global_read, write_policy, allowed_tools_json,
                                max_output_bytes, status, created_at_ms, updated_at_ms,
                                revoked_at_ms
                         FROM client_bindings
                         ORDER BY created_at_ms DESC",
                    )
                    .map_err(map_sql_err)?;
                let rows = stmt
                    .query_map([], parse_binding_summary_row)
                    .map_err(map_sql_err)?;
                for r in rows {
                    out.push(r.map_err(map_sql_err)??);
                }
            }
            Ok(out)
        })
    }

    // ── Memory Entries ─────────────────────────────────────────────────────

    #[allow(clippy::too_many_arguments)]
    pub fn insert_memory_entry(
        &self,
        memory_id: MemoryId,
        vault_id: VaultId,
        scope: MemoryScope,
        source_id: SourceId,
        relative_path: &str,
        kind: MemoryKind,
        title: &str,
        tags: &[String],
        trust_state: MemoryTrustState,
        author_kind: MemoryAuthorKind,
        source_binding_id: Option<BindingId>,
        current_revision: &SourceRevision,
        approved_revision: Option<&SourceRevision>,
        human_locked: bool,
    ) -> Result<MemoryEntrySummary, CoreError> {
        let now = now_unix_ms();
        let tags_json = serde_json::to_string(tags).unwrap_or_else(|_| "[]".to_string());
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO memory_entries (
                    memory_id, vault_id, source_id, relative_path, kind, title, tags_json,
                    trust_state, author_kind, source_binding_id, current_revision,
                    approved_revision, human_locked, superseded_by, created_at_ms, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, NULL, ?14, ?15)",
                params![
                    memory_id.to_string(),
                    vault_id.to_string(),
                    source_id.to_string(),
                    relative_path,
                    kind.as_str(),
                    title,
                    tags_json,
                    trust_state.as_str(),
                    author_kind.as_str(),
                    source_binding_id.map(|b| b.to_string()),
                    current_revision.as_str(),
                    approved_revision.map(|r| r.as_str()),
                    if human_locked { 1 } else { 0 },
                    now,
                    now,
                ],
            )
            .map_err(map_sql_err)?;
            Ok(MemoryEntrySummary {
                memory_id,
                vault_id,
                scope,
                source_id,
                relative_path: relative_path.to_string(),
                kind,
                title: title.to_string(),
                tags: tags.to_vec(),
                trust_state,
                author_kind,
                source_binding_id,
                current_revision: current_revision.clone(),
                approved_revision: approved_revision.cloned(),
                human_locked,
                superseded_by: None,
                created_at_ms: now,
                updated_at_ms: now,
            })
        })
    }

    pub fn get_memory_entry_by_id(
        &self,
        memory_id: MemoryId,
    ) -> Result<MemoryEntrySummary, CoreError> {
        self.with_conn(|conn| {
            let row = conn
                .query_row(
                    "SELECT m.memory_id, m.vault_id, v.memory_scope, m.source_id, m.relative_path,
                            m.kind, m.title, m.tags_json, m.trust_state, m.author_kind,
                            m.source_binding_id, m.current_revision, m.approved_revision,
                            m.human_locked, m.superseded_by, m.created_at_ms, m.updated_at_ms
                     FROM memory_entries m
                     JOIN vaults v ON v.vault_id = m.vault_id
                     WHERE m.memory_id = ?1",
                    params![memory_id.to_string()],
                    parse_memory_entry_row,
                )
                .optional()
                .map_err(map_sql_err)?;
            match row {
                Some(Ok(e)) => Ok(e),
                Some(Err(err)) => Err(err),
                None => Err(CoreError::new(
                    ErrorCode::NotFound,
                    format!("unknown memory_id: {memory_id}"),
                )),
            }
        })
    }

    pub fn get_memory_entry_by_source(
        &self,
        source_id: SourceId,
    ) -> Result<Option<MemoryEntrySummary>, CoreError> {
        self.with_conn(|conn| {
            let row = conn
                .query_row(
                    "SELECT m.memory_id, m.vault_id, v.memory_scope, m.source_id, m.relative_path,
                            m.kind, m.title, m.tags_json, m.trust_state, m.author_kind,
                            m.source_binding_id, m.current_revision, m.approved_revision,
                            m.human_locked, m.superseded_by, m.created_at_ms, m.updated_at_ms
                     FROM memory_entries m
                     JOIN vaults v ON v.vault_id = m.vault_id
                     WHERE m.source_id = ?1",
                    params![source_id.to_string()],
                    parse_memory_entry_row,
                )
                .optional()
                .map_err(map_sql_err)?;
            match row {
                Some(Ok(e)) => Ok(Some(e)),
                Some(Err(err)) => Err(err),
                None => Ok(None),
            }
        })
    }

    pub fn get_memory_title_by_path(
        &self,
        vault_id: VaultId,
        relative_path: &str,
    ) -> Result<Option<String>, CoreError> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT title FROM memory_entries WHERE vault_id = ?1 AND relative_path = ?2",
                params![vault_id.to_string(), relative_path],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(map_sql_err)
        })
    }

    pub fn list_memory_entries_for_vault(
        &self,
        vault_id: VaultId,
    ) -> Result<Vec<MemoryEntrySummary>, CoreError> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT m.memory_id, m.vault_id, v.memory_scope, m.source_id, m.relative_path,
                            m.kind, m.title, m.tags_json, m.trust_state, m.author_kind,
                            m.source_binding_id, m.current_revision, m.approved_revision,
                            m.human_locked, m.superseded_by, m.created_at_ms, m.updated_at_ms
                     FROM memory_entries m
                     JOIN vaults v ON v.vault_id = m.vault_id
                     WHERE m.vault_id = ?1
                     ORDER BY m.updated_at_ms DESC",
                )
                .map_err(map_sql_err)?;
            let rows = stmt
                .query_map(params![vault_id.to_string()], parse_memory_entry_row)
                .map_err(map_sql_err)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r.map_err(map_sql_err)??);
            }
            Ok(out)
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_memory_entry_content_and_state(
        &self,
        memory_id: MemoryId,
        kind: MemoryKind,
        title: &str,
        tags: &[String],
        trust_state: MemoryTrustState,
        current_revision: &SourceRevision,
        approved_revision: Option<&SourceRevision>,
        human_locked: bool,
        superseded_by: Option<MemoryId>,
    ) -> Result<MemoryEntrySummary, CoreError> {
        let now = now_unix_ms();
        let tags_json = serde_json::to_string(tags).unwrap_or_else(|_| "[]".to_string());
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE memory_entries
                 SET kind = ?1, title = ?2, tags_json = ?3, trust_state = ?4,
                     current_revision = ?5, approved_revision = ?6, human_locked = ?7,
                     superseded_by = ?8, updated_at_ms = ?9
                 WHERE memory_id = ?10",
                params![
                    kind.as_str(),
                    title,
                    tags_json,
                    trust_state.as_str(),
                    current_revision.as_str(),
                    approved_revision.map(|r| r.as_str()),
                    if human_locked { 1 } else { 0 },
                    superseded_by.map(|id| id.to_string()),
                    now,
                    memory_id.to_string(),
                ],
            )
            .map_err(map_sql_err)?;
            Ok(())
        })?;
        self.get_memory_entry_by_id(memory_id)
    }

    pub fn mark_memory_and_rules_pending_review(
        &self,
        memory_id: MemoryId,
        source_id: SourceId,
    ) -> Result<(), CoreError> {
        let now = now_unix_ms();
        self.with_conn(|conn| {
            let tx = conn.unchecked_transaction().map_err(map_sql_err)?;
            tx.execute(
                "UPDATE memory_entries
                 SET trust_state = 'changed_pending_review', updated_at_ms = ?1
                 WHERE memory_id = ?2 AND trust_state IN ('approved', 'active_rule')",
                params![now, memory_id.to_string()],
            )
            .map_err(map_sql_err)?;
            tx.execute(
                "UPDATE rule_bindings
                 SET status = 'changed_pending_review', updated_at_ms = ?1
                 WHERE source_id = ?2 AND status = 'active'",
                params![now, source_id.to_string()],
            )
            .map_err(map_sql_err)?;
            tx.commit().map_err(map_sql_err)?;
            Ok(())
        })
    }

    // ── Evidence ───────────────────────────────────────────────────────────

    #[allow(clippy::too_many_arguments)]
    pub fn insert_memory_evidence(
        &self,
        memory_id: MemoryId,
        source_path: &str,
        line_start: Option<u32>,
        line_end: Option<u32>,
        revision: Option<&str>,
        verification_note: &str,
        model_claimed: bool,
        verified_exists: Option<bool>,
        verified_match: Option<bool>,
    ) -> Result<(), CoreError> {
        let now = now_unix_ms();
        let evidence_id = uuid::Uuid::new_v4().to_string();
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO memory_evidence (
                    evidence_id, memory_id, source_path, line_start, line_end, revision,
                    verification_note, model_claimed, verified_exists, verified_match, created_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    evidence_id,
                    memory_id.to_string(),
                    source_path,
                    line_start.map(|v| v as i64),
                    line_end.map(|v| v as i64),
                    revision,
                    verification_note,
                    if model_claimed { 1 } else { 0 },
                    verified_exists.map(|b| if b { 1 } else { 0 }),
                    verified_match.map(|b| if b { 1 } else { 0 }),
                    now,
                ],
            )
            .map_err(map_sql_err)?;
            Ok(())
        })
    }

    pub fn list_memory_evidence(
        &self,
        memory_id: MemoryId,
    ) -> Result<Vec<MemoryEvidenceRecord>, CoreError> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT evidence_id, source_path, line_start, line_end, revision,
                            verification_note, model_claimed, verified_exists, verified_match, created_at_ms
                     FROM memory_evidence WHERE memory_id = ?1 ORDER BY created_at_ms ASC",
                )
                .map_err(map_sql_err)?;
            let rows = stmt
                .query_map(params![memory_id.to_string()], |row| {
                    Ok(MemoryEvidenceRecord {
                        evidence_id: row.get(0)?,
                        source_path: row.get(1)?,
                        line_start: row.get::<_, Option<i64>>(2)?.map(|v| v.max(0) as u32),
                        line_end: row.get::<_, Option<i64>>(3)?.map(|v| v.max(0) as u32),
                        revision: row.get(4)?,
                        verification_note: row.get(5)?,
                        model_claimed: row.get::<_, i64>(6)? != 0,
                        verified_exists: row.get::<_, Option<i64>>(7)?.map(|v| v != 0),
                        verified_match: row.get::<_, Option<i64>>(8)?.map(|v| v != 0),
                        created_at_ms: row.get(9)?,
                    })
                })
                .map_err(map_sql_err)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r.map_err(map_sql_err)?);
            }
            Ok(out)
        })
    }

    // ── Snapshots (bounded per memory entry) ───────────────────────────────

    #[allow(clippy::too_many_arguments)]
    pub fn insert_memory_snapshot(
        &self,
        memory_id: MemoryId,
        vault_id: VaultId,
        source_id: SourceId,
        revision: &SourceRevision,
        snapshot_path: &str,
        reason: &str,
        max_keep: usize,
    ) -> Result<(MemorySnapshotSummary, Vec<String>), CoreError> {
        let now = now_unix_ms();
        let snapshot_id = SnapshotId::new();
        self.with_conn(|conn| {
            let tx = conn.unchecked_transaction().map_err(map_sql_err)?;
            tx.execute(
                "INSERT INTO memory_snapshots (
                    snapshot_id, memory_id, vault_id, source_id, revision,
                    snapshot_path, reason, created_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    snapshot_id.to_string(),
                    memory_id.to_string(),
                    vault_id.to_string(),
                    source_id.to_string(),
                    revision.as_str(),
                    snapshot_path,
                    reason,
                    now,
                ],
            )
            .map_err(map_sql_err)?;

            let mut stmt = tx
                .prepare(
                    "SELECT snapshot_id, snapshot_path FROM memory_snapshots
                     WHERE memory_id = ?1
                     ORDER BY created_at_ms DESC",
                )
                .map_err(map_sql_err)?;
            let all: Vec<(String, String)> = stmt
                .query_map(params![memory_id.to_string()], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })
                .map_err(map_sql_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql_err)?;
            drop(stmt);

            let mut pruned_paths = Vec::new();
            if all.len() > max_keep {
                for (old_id, old_path) in &all[max_keep..] {
                    tx.execute(
                        "DELETE FROM memory_snapshots WHERE snapshot_id = ?1",
                        params![old_id],
                    )
                    .map_err(map_sql_err)?;
                    pruned_paths.push(old_path.clone());
                }
            }
            tx.commit().map_err(map_sql_err)?;

            Ok((
                MemorySnapshotSummary {
                    snapshot_id,
                    memory_id,
                    vault_id,
                    source_id,
                    revision: revision.clone(),
                    snapshot_path: snapshot_path.to_string(),
                    reason: reason.to_string(),
                    created_at_ms: now,
                },
                pruned_paths,
            ))
        })
    }

    pub fn list_memory_snapshots(
        &self,
        memory_id: MemoryId,
    ) -> Result<Vec<MemorySnapshotSummary>, CoreError> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT snapshot_id, memory_id, vault_id, source_id, revision,
                            snapshot_path, reason, created_at_ms
                     FROM memory_snapshots
                     WHERE memory_id = ?1
                     ORDER BY created_at_ms DESC",
                )
                .map_err(map_sql_err)?;
            let rows = stmt
                .query_map(params![memory_id.to_string()], parse_snapshot_row)
                .map_err(map_sql_err)?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r.map_err(map_sql_err)??);
            }
            Ok(out)
        })
    }

    pub fn get_memory_snapshot(
        &self,
        snapshot_id: SnapshotId,
    ) -> Result<MemorySnapshotSummary, CoreError> {
        self.with_conn(|conn| {
            let row = conn
                .query_row(
                    "SELECT snapshot_id, memory_id, vault_id, source_id, revision,
                            snapshot_path, reason, created_at_ms
                     FROM memory_snapshots WHERE snapshot_id = ?1",
                    params![snapshot_id.to_string()],
                    parse_snapshot_row,
                )
                .optional()
                .map_err(map_sql_err)?;
            match row {
                Some(Ok(s)) => Ok(s),
                Some(Err(err)) => Err(err),
                None => Err(CoreError::new(
                    ErrorCode::NotFound,
                    format!("unknown snapshot_id: {snapshot_id}"),
                )),
            }
        })
    }

    // ── Rule Bindings ──────────────────────────────────────────────────────

    pub fn upsert_rule_binding(
        &self,
        vault_id: VaultId,
        source_id: SourceId,
        project_id: Option<ProjectId>,
        scope_pattern: &str,
        priority: i32,
        approved_revision: &SourceRevision,
    ) -> Result<RuleBindingSummary, CoreError> {
        let now = now_unix_ms();
        self.with_conn(|conn| {
            let existing: Option<(String, i64)> = conn
                .query_row(
                    "SELECT rule_id, created_at_ms FROM rule_bindings
                     WHERE vault_id = ?1 AND source_id = ?2 AND COALESCE(project_id, '') = COALESCE(?3, '')",
                    params![
                        vault_id.to_string(),
                        source_id.to_string(),
                        project_id.map(|p| p.to_string()),
                    ],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()
                .map_err(map_sql_err)?;

            let (rule_id, created_at_ms) = if let Some((rid, created)) = existing {
                let id = RuleId::from_str(&rid)?;
                conn.execute(
                    "UPDATE rule_bindings
                     SET scope_pattern = ?1, priority = ?2, approved_revision = ?3,
                         status = 'active', updated_at_ms = ?4
                     WHERE rule_id = ?5",
                    params![
                        scope_pattern,
                        priority,
                        approved_revision.as_str(),
                        now,
                        rid,
                    ],
                )
                .map_err(map_sql_err)?;
                (id, created)
            } else {
                let id = RuleId::new();
                conn.execute(
                    "INSERT INTO rule_bindings (
                        rule_id, vault_id, source_id, project_id, scope_pattern,
                        priority, approved_revision, status, created_at_ms, updated_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'active', ?8, ?9)",
                    params![
                        id.to_string(),
                        vault_id.to_string(),
                        source_id.to_string(),
                        project_id.map(|p| p.to_string()),
                        scope_pattern,
                        priority,
                        approved_revision.as_str(),
                        now,
                        now,
                    ],
                )
                .map_err(map_sql_err)?;
                (id, now)
            };

            Ok(RuleBindingSummary {
                rule_id,
                vault_id,
                source_id,
                project_id,
                scope_pattern: scope_pattern.to_string(),
                priority,
                approved_revision: approved_revision.clone(),
                status: RuleBindingStatus::Active,
                created_at_ms,
                updated_at_ms: now,
            })
        })
    }

    pub fn get_rule_binding_by_source(
        &self,
        source_id: SourceId,
    ) -> Result<Option<RuleBindingSummary>, CoreError> {
        self.with_conn(|conn| {
            let row = conn
                .query_row(
                    "SELECT rule_id, vault_id, source_id, project_id, scope_pattern,
                            priority, approved_revision, status, created_at_ms, updated_at_ms
                     FROM rule_bindings
                     WHERE source_id = ?1
                     ORDER BY updated_at_ms DESC LIMIT 1",
                    params![source_id.to_string()],
                    parse_rule_binding_row,
                )
                .optional()
                .map_err(map_sql_err)?;
            match row {
                Some(Ok(r)) => Ok(Some(r)),
                Some(Err(err)) => Err(err),
                None => Ok(None),
            }
        })
    }

    pub fn list_active_rule_bindings_for_vault(
        &self,
        vault_id: VaultId,
        project_id: Option<ProjectId>,
    ) -> Result<Vec<RuleBindingSummary>, CoreError> {
        self.with_conn(|conn| {
            let mut out = Vec::new();
            if let Some(pid) = project_id {
                let mut stmt = conn
                    .prepare(
                        "SELECT rule_id, vault_id, source_id, project_id, scope_pattern,
                                priority, approved_revision, status, created_at_ms, updated_at_ms
                         FROM rule_bindings
                         WHERE vault_id = ?1 AND (project_id = ?2 OR project_id IS NULL) AND status = 'active'
                         ORDER BY priority DESC, rule_id ASC",
                    )
                    .map_err(map_sql_err)?;
                let rows = stmt
                    .query_map(
                        params![vault_id.to_string(), pid.to_string()],
                        parse_rule_binding_row,
                    )
                    .map_err(map_sql_err)?;
                for r in rows {
                    out.push(r.map_err(map_sql_err)??);
                }
            } else {
                let mut stmt = conn
                    .prepare(
                        "SELECT rule_id, vault_id, source_id, project_id, scope_pattern,
                                priority, approved_revision, status, created_at_ms, updated_at_ms
                         FROM rule_bindings
                         WHERE vault_id = ?1 AND project_id IS NULL AND status = 'active'
                         ORDER BY priority DESC, rule_id ASC",
                    )
                    .map_err(map_sql_err)?;
                let rows = stmt
                    .query_map(params![vault_id.to_string()], parse_rule_binding_row)
                    .map_err(map_sql_err)?;
                for r in rows {
                    out.push(r.map_err(map_sql_err)??);
                }
            }
            Ok(out)
        })
    }

    pub fn set_rule_binding_status(
        &self,
        rule_id: RuleId,
        status: RuleBindingStatus,
    ) -> Result<RuleBindingSummary, CoreError> {
        let now = now_unix_ms();
        self.with_conn(|conn| {
            let changed = conn
                .execute(
                    "UPDATE rule_bindings SET status = ?1, updated_at_ms = ?2 WHERE rule_id = ?3",
                    params![status.as_str(), now, rule_id.to_string()],
                )
                .map_err(map_sql_err)?;
            if changed == 0 {
                return Err(CoreError::new(
                    ErrorCode::NotFound,
                    format!("unknown rule_id: {rule_id}"),
                ));
            }
            let row = conn
                .query_row(
                    "SELECT rule_id, vault_id, source_id, project_id, scope_pattern,
                            priority, approved_revision, status, created_at_ms, updated_at_ms
                     FROM rule_bindings WHERE rule_id = ?1",
                    params![rule_id.to_string()],
                    parse_rule_binding_row,
                )
                .map_err(map_sql_err)??;
            Ok(row)
        })
    }

    // ── Idempotency Receipts ───────────────────────────────────────────────

    pub fn lookup_idempotency_receipt(
        &self,
        binding_scope_key: &str,
        idempotency_key: &str,
    ) -> Result<Option<IdempotencyReceipt>, CoreError> {
        self.with_conn(|conn| {
            let row = conn
                .query_row(
                    "SELECT binding_id, idempotency_key, request_fingerprint, memory_id, response_json
                     FROM memory_idempotency_receipts
                     WHERE binding_id = ?1 AND idempotency_key = ?2",
                    params![binding_scope_key, idempotency_key],
                    |row| {
                        let bid: String = row.get(0)?;
                        let key: String = row.get(1)?;
                        let fp: String = row.get(2)?;
                        let mid: String = row.get(3)?;
                        let json: String = row.get(4)?;
                        Ok((|| -> Result<IdempotencyReceipt, CoreError> {
                            Ok(IdempotencyReceipt {
                                binding_id: bid,
                                idempotency_key: key,
                                request_fingerprint: fp,
                                memory_id: MemoryId::from_str(&mid)?,
                                response_json: json,
                            })
                        })())
                    },
                )
                .optional()
                .map_err(map_sql_err)?;
            match row {
                Some(Ok(r)) => Ok(Some(r)),
                Some(Err(err)) => Err(err),
                None => Ok(None),
            }
        })
    }

    pub fn record_idempotency_receipt(
        &self,
        binding_scope_key: &str,
        idempotency_key: &str,
        request_fingerprint: &str,
        memory_id: MemoryId,
        response_json: &str,
    ) -> Result<(), CoreError> {
        let now = now_unix_ms();
        self.with_conn(|conn| {
            conn.execute(
                "INSERT OR REPLACE INTO memory_idempotency_receipts (
                    binding_id, idempotency_key, request_fingerprint, memory_id, response_json, created_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    binding_scope_key,
                    idempotency_key,
                    request_fingerprint,
                    memory_id.to_string(),
                    response_json,
                    now,
                ],
            )
            .map_err(map_sql_err)?;
            Ok(())
        })
    }

    // ── Structured Audit Log (never stores body or secrets) ────────────────

    #[allow(clippy::too_many_arguments)]
    pub fn record_memory_audit(
        &self,
        actor_kind: &str,
        binding_id: Option<BindingId>,
        project_id: Option<ProjectId>,
        vault_id: Option<VaultId>,
        source_id: Option<SourceId>,
        memory_id: Option<MemoryId>,
        action: &str,
        outcome: &str,
        detail_code: Option<&str>,
        latency_ms: i64,
        item_count: i64,
    ) -> Result<(), CoreError> {
        let audit_id = uuid::Uuid::new_v4().to_string();
        let now = now_unix_ms();
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO memory_audit_log (
                    audit_id, timestamp_ms, actor_kind, binding_id, project_id, vault_id,
                    source_id, memory_id, action, outcome, detail_code, latency_ms, item_count
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                params![
                    audit_id,
                    now,
                    actor_kind,
                    binding_id.map(|id| id.to_string()),
                    project_id.map(|id| id.to_string()),
                    vault_id.map(|id| id.to_string()),
                    source_id.map(|id| id.to_string()),
                    memory_id.map(|id| id.to_string()),
                    action,
                    outcome,
                    detail_code,
                    latency_ms,
                    item_count,
                ],
            )
            .map_err(map_sql_err)?;
            Ok(())
        })
    }

    pub fn list_memory_audit_log(
        &self,
        project_id: Option<ProjectId>,
        limit: usize,
    ) -> Result<Vec<MemoryAuditEntry>, CoreError> {
        let cap = limit.clamp(1, 500) as i64;
        self.with_conn(|conn| {
            let mut out = Vec::new();
            if let Some(pid) = project_id {
                let mut stmt = conn
                    .prepare(
                        "SELECT audit_id, timestamp_ms, actor_kind, binding_id, project_id,
                                vault_id, source_id, memory_id, action, outcome, detail_code,
                                latency_ms, item_count
                         FROM memory_audit_log
                         WHERE project_id = ?1
                         ORDER BY timestamp_ms DESC
                         LIMIT ?2",
                    )
                    .map_err(map_sql_err)?;
                let rows = stmt
                    .query_map(params![pid.to_string(), cap], parse_audit_row)
                    .map_err(map_sql_err)?;
                for r in rows {
                    out.push(r.map_err(map_sql_err)??);
                }
            } else {
                let mut stmt = conn
                    .prepare(
                        "SELECT audit_id, timestamp_ms, actor_kind, binding_id, project_id,
                                vault_id, source_id, memory_id, action, outcome, detail_code,
                                latency_ms, item_count
                         FROM memory_audit_log
                         ORDER BY timestamp_ms DESC
                         LIMIT ?1",
                    )
                    .map_err(map_sql_err)?;
                let rows = stmt
                    .query_map(params![cap], parse_audit_row)
                    .map_err(map_sql_err)?;
                for r in rows {
                    out.push(r.map_err(map_sql_err)??);
                }
            }
            Ok(out)
        })
    }
}

fn parse_project_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<ProjectSummary, CoreError>> {
    let pid: String = row.get(0)?;
    let name: String = row.get(1)?;
    let code_root: String = row.get(2)?;
    let pmv: String = row.get(3)?;
    let gmv: Option<String> = row.get(4)?;
    let status: String = row.get(5)?;
    let cfg_ver: i64 = row.get(6)?;
    let created: i64 = row.get(7)?;
    let updated: i64 = row.get(8)?;
    Ok((|| -> Result<ProjectSummary, CoreError> {
        Ok(ProjectSummary {
            project_id: ProjectId::from_str(&pid)?,
            name,
            code_root_path: code_root,
            project_memory_vault_id: VaultId::from_str(&pmv)?,
            global_memory_vault_id: gmv.as_deref().map(VaultId::from_str).transpose()?,
            active: status == "active",
            config_version: cfg_ver.max(1) as u64,
            created_at_ms: created,
            updated_at_ms: updated,
        })
    })())
}

fn parse_write_policy(raw: Option<&str>, allow_project_write_legacy: bool) -> MemoryWritePolicy {
    raw.and_then(|s| MemoryWritePolicy::from_str(s).ok())
        .unwrap_or(if allow_project_write_legacy {
            MemoryWritePolicy::ProjectOnly
        } else {
            MemoryWritePolicy::ReadOnly
        })
}

fn parse_binding_summary_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<ClientBindingSummary, CoreError>> {
    let bid: String = row.get(0)?;
    let pid: String = row.get(1)?;
    let display_name: String = row.get(2)?;
    let allow_write: i64 = row.get(3)?;
    let allow_global: i64 = row.get(4)?;
    let policy_opt: Option<String> = row.get(5)?;
    let tools_json: String = row.get(6)?;
    let max_bytes: i64 = row.get(7)?;
    let status_str: String = row.get(8)?;
    let created: i64 = row.get(9)?;
    let updated: i64 = row.get(10)?;
    let revoked: Option<i64> = row.get(11)?;
    Ok((|| -> Result<ClientBindingSummary, CoreError> {
        let write_policy = parse_write_policy(policy_opt.as_deref(), allow_write != 0);
        Ok(ClientBindingSummary {
            binding_id: BindingId::from_str(&bid)?,
            project_id: ProjectId::from_str(&pid)?,
            display_name,
            allow_project_write: write_policy.allows_project_write(),
            allow_global_read: allow_global != 0 || write_policy.allows_global_write(),
            write_policy,
            allowed_tools: serde_json::from_str(&tools_json).unwrap_or_default(),
            max_output_bytes: max_bytes.max(1024) as usize,
            status: BindingStatus::from_str(&status_str)?,
            created_at_ms: created,
            updated_at_ms: updated,
            revoked_at_ms: revoked,
        })
    })())
}

fn parse_memory_entry_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<MemoryEntrySummary, CoreError>> {
    let mid: String = row.get(0)?;
    let vid: String = row.get(1)?;
    let scope_opt: Option<String> = row.get(2)?;
    let sid: String = row.get(3)?;
    let rel_path: String = row.get(4)?;
    let kind_str: String = row.get(5)?;
    let title: String = row.get(6)?;
    let tags_json: String = row.get(7)?;
    let trust_str: String = row.get(8)?;
    let author_str: String = row.get(9)?;
    let binding_opt: Option<String> = row.get(10)?;
    let cur_rev: String = row.get(11)?;
    let app_rev: Option<String> = row.get(12)?;
    let locked: i64 = row.get(13)?;
    let sup: Option<String> = row.get(14)?;
    let created: i64 = row.get(15)?;
    let updated: i64 = row.get(16)?;
    Ok((|| -> Result<MemoryEntrySummary, CoreError> {
        let scope = match scope_opt.as_deref() {
            Some(s) => MemoryScope::from_str(s)?,
            None => MemoryScope::Project,
        };
        Ok(MemoryEntrySummary {
            memory_id: MemoryId::from_str(&mid)?,
            vault_id: VaultId::from_str(&vid)?,
            scope,
            source_id: SourceId::from_str(&sid)?,
            relative_path: rel_path,
            kind: MemoryKind::from_str(&kind_str)?,
            title,
            tags: serde_json::from_str(&tags_json).unwrap_or_default(),
            trust_state: MemoryTrustState::from_str(&trust_str)?,
            author_kind: MemoryAuthorKind::from_str(&author_str)?,
            source_binding_id: binding_opt
                .as_deref()
                .map(BindingId::from_str)
                .transpose()?,
            current_revision: SourceRevision::parse(cur_rev)?,
            approved_revision: app_rev.map(SourceRevision::parse).transpose()?,
            human_locked: locked != 0,
            superseded_by: sup.as_deref().map(MemoryId::from_str).transpose()?,
            created_at_ms: created,
            updated_at_ms: updated,
        })
    })())
}

fn parse_snapshot_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<MemorySnapshotSummary, CoreError>> {
    let snap_id: String = row.get(0)?;
    let mid: String = row.get(1)?;
    let vid: String = row.get(2)?;
    let sid: String = row.get(3)?;
    let rev: String = row.get(4)?;
    let path: String = row.get(5)?;
    let reason: String = row.get(6)?;
    let created: i64 = row.get(7)?;
    Ok((|| -> Result<MemorySnapshotSummary, CoreError> {
        Ok(MemorySnapshotSummary {
            snapshot_id: SnapshotId::from_str(&snap_id)?,
            memory_id: MemoryId::from_str(&mid)?,
            vault_id: VaultId::from_str(&vid)?,
            source_id: SourceId::from_str(&sid)?,
            revision: SourceRevision::parse(rev)?,
            snapshot_path: path,
            reason,
            created_at_ms: created,
        })
    })())
}

fn parse_rule_binding_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<RuleBindingSummary, CoreError>> {
    let rid: String = row.get(0)?;
    let vid: String = row.get(1)?;
    let sid: String = row.get(2)?;
    let pid: Option<String> = row.get(3)?;
    let pattern: String = row.get(4)?;
    let priority: i32 = row.get(5)?;
    let rev: String = row.get(6)?;
    let status_str: String = row.get(7)?;
    let created: i64 = row.get(8)?;
    let updated: i64 = row.get(9)?;
    Ok((|| -> Result<RuleBindingSummary, CoreError> {
        Ok(RuleBindingSummary {
            rule_id: RuleId::from_str(&rid)?,
            vault_id: VaultId::from_str(&vid)?,
            source_id: SourceId::from_str(&sid)?,
            project_id: pid.as_deref().map(ProjectId::from_str).transpose()?,
            scope_pattern: pattern,
            priority,
            approved_revision: SourceRevision::parse(rev)?,
            status: RuleBindingStatus::from_str(&status_str)?,
            created_at_ms: created,
            updated_at_ms: updated,
        })
    })())
}

fn parse_audit_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<MemoryAuditEntry, CoreError>> {
    let audit_id: String = row.get(0)?;
    let timestamp_ms: i64 = row.get(1)?;
    let actor_kind: String = row.get(2)?;
    let bid: Option<String> = row.get(3)?;
    let pid: Option<String> = row.get(4)?;
    let vid: Option<String> = row.get(5)?;
    let sid: Option<String> = row.get(6)?;
    let mid: Option<String> = row.get(7)?;
    let action: String = row.get(8)?;
    let outcome: String = row.get(9)?;
    let detail_code: Option<String> = row.get(10)?;
    let latency_ms: i64 = row.get(11)?;
    let item_count: i64 = row.get(12)?;
    Ok((|| -> Result<MemoryAuditEntry, CoreError> {
        Ok(MemoryAuditEntry {
            audit_id,
            timestamp_ms,
            actor_kind,
            binding_id: bid.as_deref().map(BindingId::from_str).transpose()?,
            project_id: pid.as_deref().map(ProjectId::from_str).transpose()?,
            vault_id: vid.as_deref().map(VaultId::from_str).transpose()?,
            source_id: sid.as_deref().map(SourceId::from_str).transpose()?,
            memory_id: mid.as_deref().map(MemoryId::from_str).transpose()?,
            action,
            outcome,
            detail_code,
            latency_ms,
            item_count,
        })
    })())
}

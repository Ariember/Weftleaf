use std::str::FromStr;

use rusqlite::{OptionalExtension, params};
use weftleaf_core::{
    ActivityId, AiClientPreset, AiClientStatus, AiClientSummary, ClientId, CoreError, ErrorCode,
    MAX_MEMORY_ACTIVITIES_RETAINED, MemoryActivityAction, MemoryActivityEntry, MemoryAuthorKind,
    MemoryEntrySummary, MemoryId, MemoryScope, MemorySnapshotSummary, MemoryStatus, ProjectId,
    ProjectSummary, SnapshotId, SourceId, SourceRevision, VaultId, generate_short_memory_id,
};

use crate::state_db::StateDb;

#[derive(Debug, Clone)]
pub struct AiClientRow {
    pub summary: AiClientSummary,
    pub token_hash: String,
}

#[derive(Debug, Clone)]
pub struct MemoryActivityRow {
    pub entry: MemoryActivityEntry,
    pub from_vault_id: Option<VaultId>,
    pub to_vault_id: Option<VaultId>,
    pub from_relative_path: Option<String>,
    pub to_relative_path: Option<String>,
    pub before_snapshot_path: Option<String>,
    pub after_revision: Option<SourceRevision>,
}

#[derive(Debug, Clone)]
pub struct InsertActivityParams<'a> {
    pub memory_id: MemoryId,
    pub short_id: &'a str,
    pub title: &'a str,
    pub action: MemoryActivityAction,
    pub actor_kind: MemoryAuthorKind,
    pub client_id: Option<ClientId>,
    pub client_name: Option<&'a str>,
    pub from_vault_id: Option<VaultId>,
    pub to_vault_id: Option<VaultId>,
    pub from_scope: Option<MemoryScope>,
    pub to_scope: Option<MemoryScope>,
    pub from_project_name: Option<&'a str>,
    pub to_project_name: Option<&'a str>,
    pub from_relative_path: Option<&'a str>,
    pub to_relative_path: Option<&'a str>,
    pub before_snapshot_path: Option<&'a str>,
    pub after_revision: Option<&'a SourceRevision>,
    pub summary_zh: &'a str,
}

impl StateDb {
    // ── Projects ─────────────────────────────────────────────────────────────

    pub fn insert_project(
        &self,
        project_id: ProjectId,
        name: &str,
        code_root_path: &str,
        git_common_dir: Option<&str>,
        project_memory_vault_id: VaultId,
    ) -> Result<ProjectSummary, CoreError> {
        let now = now_unix_ms();
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO projects (
                    project_id, name, code_root_path, git_common_dir,
                    project_memory_vault_id, global_memory_vault_id,
                    status, config_version, created_at_ms, updated_at_ms
                ) VALUES (?1, ?2, ?3, ?4, ?5, NULL, 'active', 1, ?6, ?6)",
                params![
                    project_id.to_string(),
                    name,
                    code_root_path,
                    git_common_dir,
                    project_memory_vault_id.to_string(),
                    now
                ],
            )
            .map_err(map_sql_err)?;
            Ok(ProjectSummary {
                project_id,
                name: name.to_string(),
                code_root_path: code_root_path.to_string(),
                git_common_dir: git_common_dir.map(ToString::to_string),
                project_memory_vault_id,
                entry_count: 0,
                created_at_ms: now,
                updated_at_ms: now,
            })
        })
    }

    pub fn get_project(&self, project_id: ProjectId) -> Result<ProjectSummary, CoreError> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT p.project_id, p.name, p.code_root_path, p.git_common_dir,
                        p.project_memory_vault_id, p.created_at_ms, p.updated_at_ms,
                        (SELECT COUNT(*) FROM memory_entries m
                         WHERE m.vault_id = p.project_memory_vault_id AND m.status = 'active')
                 FROM projects p
                 WHERE p.project_id = ?1 AND p.status = 'active'",
                params![project_id.to_string()],
                parse_project_row,
            )
            .optional()
            .map_err(map_sql_err)?
            .ok_or_else(|| {
                CoreError::new(
                    ErrorCode::NotFound,
                    format!("project {project_id} not found"),
                )
            })
        })
    }

    pub fn find_project_by_code_root(
        &self,
        normalized_code_root: &str,
    ) -> Result<Option<ProjectSummary>, CoreError> {
        let projects = self.list_projects()?;
        Ok(projects
            .into_iter()
            .find(|p| normalize_win_path_key(&p.code_root_path) == normalized_code_root))
    }

    pub fn find_project_by_git_common_dir(
        &self,
        normalized_git_common_dir: &str,
    ) -> Result<Option<ProjectSummary>, CoreError> {
        let projects = self.list_projects()?;
        Ok(projects.into_iter().find(|p| {
            p.git_common_dir
                .as_deref()
                .is_some_and(|d| normalize_win_path_key(d) == normalized_git_common_dir)
        }))
    }

    pub fn find_project_by_memory_vault(
        &self,
        vault_id: VaultId,
    ) -> Result<Option<ProjectSummary>, CoreError> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT p.project_id, p.name, p.code_root_path, p.git_common_dir,
                        p.project_memory_vault_id, p.created_at_ms, p.updated_at_ms,
                        (SELECT COUNT(*) FROM memory_entries m
                         WHERE m.vault_id = p.project_memory_vault_id AND m.status = 'active')
                 FROM projects p
                 WHERE p.project_memory_vault_id = ?1 AND p.status = 'active'
                 LIMIT 1",
                params![vault_id.to_string()],
                parse_project_row,
            )
            .optional()
            .map_err(map_sql_err)
        })
    }

    pub fn relocate_project(
        &self,
        project_id: ProjectId,
        new_code_root_path: &str,
        new_git_common_dir: Option<&str>,
        new_name: Option<&str>,
    ) -> Result<ProjectSummary, CoreError> {
        let existing = self.get_project(project_id)?;
        let name = new_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&existing.name)
            .to_string();
        let now = now_unix_ms();
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE projects
                 SET name = ?1, code_root_path = ?2, git_common_dir = ?3, updated_at_ms = ?4
                 WHERE project_id = ?5",
                params![
                    name,
                    new_code_root_path,
                    new_git_common_dir,
                    now,
                    project_id.to_string()
                ],
            )
            .map_err(map_sql_err)?;
            Ok(())
        })?;
        self.get_project(project_id)
    }

    pub fn list_projects(&self) -> Result<Vec<ProjectSummary>, CoreError> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT p.project_id, p.name, p.code_root_path, p.git_common_dir,
                            p.project_memory_vault_id, p.created_at_ms, p.updated_at_ms,
                            (SELECT COUNT(*) FROM memory_entries m
                             WHERE m.vault_id = p.project_memory_vault_id AND m.status = 'active')
                     FROM projects p
                     JOIN vaults v ON v.vault_id = p.project_memory_vault_id
                     WHERE p.status = 'active' AND v.status = 'active'
                     ORDER BY p.updated_at_ms DESC, p.name ASC",
                )
                .map_err(map_sql_err)?;
            let rows = stmt.query_map([], parse_project_row).map_err(map_sql_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(map_sql_err)?);
            }
            Ok(out)
        })
    }

    // ── AI Clients ───────────────────────────────────────────────────────────

    pub fn insert_ai_client(
        &self,
        client_id: ClientId,
        slug: &str,
        display_name: &str,
        preset: AiClientPreset,
        token_hash: &str,
    ) -> Result<AiClientSummary, CoreError> {
        let now = now_unix_ms();
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO ai_clients (
                    client_id, slug, display_name, preset, token_hash,
                    status, last_project_id, last_tool_call_at_ms, created_at_ms, revoked_at_ms
                ) VALUES (?1, ?2, ?3, ?4, ?5, 'active', NULL, NULL, ?6, NULL)",
                params![
                    client_id.to_string(),
                    slug,
                    display_name,
                    preset.as_str(),
                    token_hash,
                    now
                ],
            )
            .map_err(|err| match err {
                rusqlite::Error::SqliteFailure(e, _)
                    if e.code == rusqlite::ErrorCode::ConstraintViolation =>
                {
                    CoreError::new(
                        ErrorCode::RevisionConflict,
                        format!("AI client slug `{slug}` already exists"),
                    )
                }
                other => map_sql_err(other),
            })?;
            Ok(AiClientSummary {
                client_id,
                slug: slug.to_string(),
                display_name: display_name.to_string(),
                preset,
                status: AiClientStatus::Active,
                last_project_id: None,
                last_project_name: None,
                last_tool_call_at_ms: None,
                created_at_ms: now,
                revoked_at_ms: None,
            })
        })
    }

    pub fn get_ai_client_row_by_slug(&self, slug: &str) -> Result<Option<AiClientRow>, CoreError> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT c.client_id, c.slug, c.display_name, c.preset, c.token_hash,
                        c.status, c.last_project_id, p.name, c.last_tool_call_at_ms,
                        c.created_at_ms, c.revoked_at_ms
                 FROM ai_clients c
                 LEFT JOIN projects p ON p.project_id = c.last_project_id
                 WHERE c.slug = ?1",
                params![slug],
                parse_ai_client_row,
            )
            .optional()
            .map_err(map_sql_err)
        })
    }

    pub fn get_ai_client_row_by_id(
        &self,
        client_id: ClientId,
    ) -> Result<Option<AiClientRow>, CoreError> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT c.client_id, c.slug, c.display_name, c.preset, c.token_hash,
                        c.status, c.last_project_id, p.name, c.last_tool_call_at_ms,
                        c.created_at_ms, c.revoked_at_ms
                 FROM ai_clients c
                 LEFT JOIN projects p ON p.project_id = c.last_project_id
                 WHERE c.client_id = ?1",
                params![client_id.to_string()],
                parse_ai_client_row,
            )
            .optional()
            .map_err(map_sql_err)
        })
    }

    pub fn revoke_ai_client(&self, client_id: ClientId) -> Result<AiClientSummary, CoreError> {
        let now = now_unix_ms();
        self.with_conn(|conn| {
            let changed = conn
                .execute(
                    "UPDATE ai_clients
                     SET status = 'revoked', revoked_at_ms = COALESCE(revoked_at_ms, ?1)
                     WHERE client_id = ?2",
                    params![now, client_id.to_string()],
                )
                .map_err(map_sql_err)?;
            if changed == 0 {
                return Err(CoreError::new(
                    ErrorCode::NotFound,
                    format!("AI client {client_id} not found"),
                ));
            }
            Ok(())
        })?;
        self.get_ai_client_row_by_id(client_id)?
            .map(|r| r.summary)
            .ok_or_else(|| CoreError::new(ErrorCode::NotFound, "AI client not found"))
    }

    pub fn list_ai_clients(&self) -> Result<Vec<AiClientSummary>, CoreError> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT c.client_id, c.slug, c.display_name, c.preset, c.token_hash,
                            c.status, c.last_project_id, p.name, c.last_tool_call_at_ms,
                            c.created_at_ms, c.revoked_at_ms
                     FROM ai_clients c
                     LEFT JOIN projects p ON p.project_id = c.last_project_id
                     ORDER BY CASE WHEN c.status = 'active' THEN 0 ELSE 1 END, c.created_at_ms DESC",
                )
                .map_err(map_sql_err)?;
            let rows = stmt
                .query_map([], parse_ai_client_row)
                .map_err(map_sql_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(map_sql_err)?.summary);
            }
            Ok(out)
        })
    }

    pub fn touch_ai_client_activity(
        &self,
        client_id: ClientId,
        project_id: Option<ProjectId>,
    ) -> Result<(), CoreError> {
        let now = now_unix_ms();
        self.with_conn(|conn| {
            if let Some(pid) = project_id {
                conn.execute(
                    "UPDATE ai_clients
                     SET last_project_id = ?1, last_tool_call_at_ms = ?2
                     WHERE client_id = ?3",
                    params![pid.to_string(), now, client_id.to_string()],
                )
                .map_err(map_sql_err)?;
            } else {
                conn.execute(
                    "UPDATE ai_clients
                     SET last_tool_call_at_ms = ?1
                     WHERE client_id = ?2",
                    params![now, client_id.to_string()],
                )
                .map_err(map_sql_err)?;
            }
            Ok(())
        })
    }

    // ── Memory Entries ───────────────────────────────────────────────────────

    pub fn allocate_unique_short_id(&self) -> Result<String, CoreError> {
        self.with_conn(|conn| {
            for _ in 0..32 {
                let candidate = generate_short_memory_id();
                let exists: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM memory_entries WHERE short_id = ?1",
                        params![&candidate],
                        |r| r.get(0),
                    )
                    .map_err(map_sql_err)?;
                if exists == 0 {
                    return Ok(candidate);
                }
            }
            Err(CoreError::new(
                ErrorCode::Internal,
                "failed to allocate unique short memory id",
            ))
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn insert_memory_entry(
        &self,
        memory_id: MemoryId,
        short_id: &str,
        vault_id: VaultId,
        source_id: SourceId,
        relative_path: &str,
        title: &str,
        description: &str,
        protected: bool,
        author_kind: MemoryAuthorKind,
        source_client_id: Option<ClientId>,
        current_revision: &SourceRevision,
    ) -> Result<MemoryEntrySummary, CoreError> {
        let now = now_unix_ms();
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO memory_entries (
                    memory_id, short_id, vault_id, source_id, relative_path,
                    kind, title, description, tags_json, trust_state,
                    status, protected, author_kind, source_binding_id, source_client_id,
                    current_revision, approved_revision, human_locked, superseded_by,
                    created_at_ms, updated_at_ms, trashed_at_ms
                ) VALUES (
                    ?1, ?2, ?3, ?4, ?5,
                    'reference', ?6, ?7, '[]', 'approved',
                    'active', ?8, ?9, NULL, ?10,
                    ?11, NULL, 0, NULL,
                    ?12, ?12, NULL
                )",
                params![
                    memory_id.to_string(),
                    short_id,
                    vault_id.to_string(),
                    source_id.to_string(),
                    relative_path,
                    title,
                    description,
                    if protected { 1i64 } else { 0i64 },
                    author_kind.as_str(),
                    source_client_id.map(|c| c.to_string()),
                    current_revision.as_str(),
                    now
                ],
            )
            .map_err(map_sql_err)?;
            Ok(())
        })?;
        self.get_memory_entry_by_id(memory_id)?
            .ok_or_else(|| CoreError::new(ErrorCode::Internal, "inserted memory entry missing"))
    }

    pub fn get_memory_entry_by_id(
        &self,
        memory_id: MemoryId,
    ) -> Result<Option<MemoryEntrySummary>, CoreError> {
        self.with_conn(|conn| {
            conn.query_row(
                &format!("{MEMORY_ENTRY_SELECT} WHERE m.memory_id = ?1"),
                params![memory_id.to_string()],
                parse_memory_entry_row,
            )
            .optional()
            .map_err(map_sql_err)
        })
    }

    pub fn get_memory_entry_by_short_id(
        &self,
        short_id: &str,
    ) -> Result<Option<MemoryEntrySummary>, CoreError> {
        self.with_conn(|conn| {
            conn.query_row(
                &format!("{MEMORY_ENTRY_SELECT} WHERE m.short_id = ?1"),
                params![short_id],
                parse_memory_entry_row,
            )
            .optional()
            .map_err(map_sql_err)
        })
    }

    pub fn get_memory_entry_by_source(
        &self,
        source_id: SourceId,
    ) -> Result<Option<MemoryEntrySummary>, CoreError> {
        self.with_conn(|conn| {
            conn.query_row(
                &format!("{MEMORY_ENTRY_SELECT} WHERE m.source_id = ?1"),
                params![source_id.to_string()],
                parse_memory_entry_row,
            )
            .optional()
            .map_err(map_sql_err)
        })
    }

    pub fn get_memory_title_by_path(
        &self,
        vault_id: VaultId,
        relative_path: &str,
    ) -> Result<Option<String>, CoreError> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT title FROM memory_entries
                 WHERE vault_id = ?1 AND relative_path = ?2 AND status = 'active'
                 LIMIT 1",
                params![vault_id.to_string(), relative_path],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(map_sql_err)
        })
    }

    pub fn get_memory_entry_by_path(
        &self,
        vault_id: VaultId,
        relative_path: &str,
    ) -> Result<Option<MemoryEntrySummary>, CoreError> {
        self.with_conn(|conn| {
            conn.query_row(
                &format!(
                    "{MEMORY_ENTRY_SELECT}
                     WHERE m.vault_id = ?1 AND m.relative_path = ?2 AND m.status = 'active'
                     LIMIT 1"
                ),
                params![vault_id.to_string(), relative_path],
                parse_memory_entry_row,
            )
            .optional()
            .map_err(map_sql_err)
        })
    }

    pub fn count_active_memory_entries(&self, vault_id: VaultId) -> Result<usize, CoreError> {
        self.with_conn(|conn| {
            let count: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM memory_entries WHERE vault_id = ?1 AND status = 'active'",
                    params![vault_id.to_string()],
                    |row| row.get(0),
                )
                .map_err(map_sql_err)?;
            Ok(count.max(0) as usize)
        })
    }

    pub fn list_memory_entries_for_vault(
        &self,
        vault_id: VaultId,
        include_trashed: bool,
        only_trashed: bool,
    ) -> Result<Vec<MemoryEntrySummary>, CoreError> {
        let status_clause = if only_trashed {
            "AND m.status = 'trashed'"
        } else if include_trashed {
            ""
        } else {
            "AND m.status = 'active'"
        };
        let sql = format!(
            "{MEMORY_ENTRY_SELECT}
             WHERE m.vault_id = ?1 {status_clause}
             ORDER BY m.updated_at_ms DESC, m.short_id ASC"
        );
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(&sql).map_err(map_sql_err)?;
            let rows = stmt
                .query_map(params![vault_id.to_string()], parse_memory_entry_row)
                .map_err(map_sql_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(map_sql_err)?);
            }
            Ok(out)
        })
    }

    pub fn list_all_memory_entries(
        &self,
        scope: Option<MemoryScope>,
        include_trashed: bool,
        only_trashed: bool,
    ) -> Result<Vec<MemoryEntrySummary>, CoreError> {
        let status_clause = if only_trashed {
            "m.status = 'trashed'"
        } else if include_trashed {
            "1 = 1"
        } else {
            "m.status = 'active'"
        };
        let scope_clause = match scope {
            Some(MemoryScope::Global) => "AND v.memory_scope = 'global'",
            Some(MemoryScope::Project) => "AND v.memory_scope = 'project'",
            None => "",
        };
        let sql = format!(
            "{MEMORY_ENTRY_SELECT}
             WHERE v.status = 'active' AND {status_clause} {scope_clause}
             ORDER BY m.updated_at_ms DESC, m.short_id ASC"
        );
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(&sql).map_err(map_sql_err)?;
            let rows = stmt
                .query_map([], parse_memory_entry_row)
                .map_err(map_sql_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(map_sql_err)?);
            }
            Ok(out)
        })
    }

    pub fn update_memory_entry_content(
        &self,
        memory_id: MemoryId,
        title: &str,
        description: &str,
        author_kind: MemoryAuthorKind,
        source_client_id: Option<ClientId>,
        current_revision: &SourceRevision,
    ) -> Result<MemoryEntrySummary, CoreError> {
        let now = now_unix_ms();
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE memory_entries
                 SET title = ?1, description = ?2, author_kind = ?3,
                     source_client_id = ?4, current_revision = ?5, updated_at_ms = ?6
                 WHERE memory_id = ?7",
                params![
                    title,
                    description,
                    author_kind.as_str(),
                    source_client_id.map(|c| c.to_string()),
                    current_revision.as_str(),
                    now,
                    memory_id.to_string()
                ],
            )
            .map_err(map_sql_err)?;
            Ok(())
        })?;
        self.get_memory_entry_by_id(memory_id)?
            .ok_or_else(|| CoreError::new(ErrorCode::NotFound, "memory entry not found"))
    }

    pub fn rename_memory_entry(
        &self,
        memory_id: MemoryId,
        new_relative_path: &str,
        new_title: &str,
        new_description: Option<&str>,
        current_revision: &SourceRevision,
    ) -> Result<MemoryEntrySummary, CoreError> {
        let now = now_unix_ms();
        self.with_conn(|conn| {
            if let Some(desc) = new_description {
                conn.execute(
                    "UPDATE memory_entries
                     SET relative_path = ?1, title = ?2, description = ?3,
                         author_kind = ?4, source_client_id = NULL,
                         current_revision = ?5, updated_at_ms = ?6
                     WHERE memory_id = ?7",
                    params![
                        new_relative_path,
                        new_title,
                        desc,
                        MemoryAuthorKind::Human.as_str(),
                        current_revision.as_str(),
                        now,
                        memory_id.to_string()
                    ],
                )
                .map_err(map_sql_err)?;
            } else {
                conn.execute(
                    "UPDATE memory_entries
                     SET relative_path = ?1, title = ?2,
                         author_kind = ?3, source_client_id = NULL,
                         current_revision = ?4, updated_at_ms = ?5
                     WHERE memory_id = ?6",
                    params![
                        new_relative_path,
                        new_title,
                        MemoryAuthorKind::Human.as_str(),
                        current_revision.as_str(),
                        now,
                        memory_id.to_string()
                    ],
                )
                .map_err(map_sql_err)?;
            }
            Ok(())
        })?;
        self.get_memory_entry_by_id(memory_id)?
            .ok_or_else(|| CoreError::new(ErrorCode::NotFound, "memory entry not found"))
    }

    pub fn set_memory_entry_protected(
        &self,
        memory_id: MemoryId,
        protected: bool,
    ) -> Result<MemoryEntrySummary, CoreError> {
        let now = now_unix_ms();
        self.with_conn(|conn| {
            let changed = conn
                .execute(
                    "UPDATE memory_entries SET protected = ?1, updated_at_ms = ?2 WHERE memory_id = ?3",
                    params![if protected { 1i64 } else { 0i64 }, now, memory_id.to_string()],
                )
                .map_err(map_sql_err)?;
            if changed == 0 {
                return Err(CoreError::new(
                    ErrorCode::NotFound,
                    format!("memory entry {memory_id} not found"),
                ));
            }
            Ok(())
        })?;
        self.get_memory_entry_by_id(memory_id)?
            .ok_or_else(|| CoreError::new(ErrorCode::NotFound, "memory entry not found"))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn move_memory_entry(
        &self,
        memory_id: MemoryId,
        new_vault_id: VaultId,
        new_source_id: SourceId,
        new_relative_path: &str,
        title: &str,
        description: &str,
        author_kind: MemoryAuthorKind,
        source_client_id: Option<ClientId>,
        current_revision: &SourceRevision,
    ) -> Result<MemoryEntrySummary, CoreError> {
        let now = now_unix_ms();
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE memory_entries
                 SET vault_id = ?1, source_id = ?2, relative_path = ?3,
                     title = ?4, description = ?5, author_kind = ?6,
                     source_client_id = ?7, current_revision = ?8, updated_at_ms = ?9
                 WHERE memory_id = ?10",
                params![
                    new_vault_id.to_string(),
                    new_source_id.to_string(),
                    new_relative_path,
                    title,
                    description,
                    author_kind.as_str(),
                    source_client_id.map(|c| c.to_string()),
                    current_revision.as_str(),
                    now,
                    memory_id.to_string()
                ],
            )
            .map_err(map_sql_err)?;
            Ok(())
        })?;
        self.get_memory_entry_by_id(memory_id)?
            .ok_or_else(|| CoreError::new(ErrorCode::NotFound, "memory entry not found"))
    }

    pub fn mark_memory_trashed(
        &self,
        memory_id: MemoryId,
        author_kind: MemoryAuthorKind,
        source_client_id: Option<ClientId>,
    ) -> Result<MemoryEntrySummary, CoreError> {
        let now = now_unix_ms();
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE memory_entries
                 SET status = 'trashed', trashed_at_ms = ?1,
                     author_kind = ?2, source_client_id = ?3, updated_at_ms = ?1
                 WHERE memory_id = ?4",
                params![
                    now,
                    author_kind.as_str(),
                    source_client_id.map(|c| c.to_string()),
                    memory_id.to_string()
                ],
            )
            .map_err(map_sql_err)?;
            Ok(())
        })?;
        self.get_memory_entry_by_id(memory_id)?
            .ok_or_else(|| CoreError::new(ErrorCode::NotFound, "memory entry not found"))
    }

    pub fn mark_memory_restored(
        &self,
        memory_id: MemoryId,
        new_source_id: SourceId,
        relative_path: &str,
        current_revision: &SourceRevision,
    ) -> Result<MemoryEntrySummary, CoreError> {
        let now = now_unix_ms();
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE memory_entries
                 SET status = 'active', trashed_at_ms = NULL,
                     source_id = ?1, relative_path = ?2, current_revision = ?3, updated_at_ms = ?4
                 WHERE memory_id = ?5",
                params![
                    new_source_id.to_string(),
                    relative_path,
                    current_revision.as_str(),
                    now,
                    memory_id.to_string()
                ],
            )
            .map_err(map_sql_err)?;
            Ok(())
        })?;
        self.get_memory_entry_by_id(memory_id)?
            .ok_or_else(|| CoreError::new(ErrorCode::NotFound, "memory entry not found"))
    }

    pub fn purge_memory_entry(&self, memory_id: MemoryId) -> Result<Vec<String>, CoreError> {
        self.with_conn(|conn| {
            let mut snap_stmt = conn
                .prepare("SELECT snapshot_path FROM memory_snapshots WHERE memory_id = ?1")
                .map_err(map_sql_err)?;
            let paths = snap_stmt
                .query_map(params![memory_id.to_string()], |r| r.get::<_, String>(0))
                .map_err(map_sql_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql_err)?;
            drop(snap_stmt);

            conn.execute(
                "DELETE FROM memory_snapshots WHERE memory_id = ?1",
                params![memory_id.to_string()],
            )
            .map_err(map_sql_err)?;
            conn.execute(
                "DELETE FROM memory_entries WHERE memory_id = ?1",
                params![memory_id.to_string()],
            )
            .map_err(map_sql_err)?;
            Ok(paths)
        })
    }

    // ── Snapshots ────────────────────────────────────────────────────────────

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
        let snapshot_id = SnapshotId::new();
        let now = now_unix_ms();
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO memory_snapshots (
                    snapshot_id, memory_id, vault_id, source_id, revision, snapshot_path, reason, created_at_ms
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    snapshot_id.to_string(),
                    memory_id.to_string(),
                    vault_id.to_string(),
                    source_id.to_string(),
                    revision.as_str(),
                    snapshot_path,
                    reason,
                    now
                ],
            )
            .map_err(map_sql_err)?;

            let mut stmt = conn
                .prepare(
                    "SELECT snapshot_id, snapshot_path
                     FROM memory_snapshots
                     WHERE memory_id = ?1
                     ORDER BY created_at_ms DESC",
                )
                .map_err(map_sql_err)?;
            let all: Vec<(String, String)> = stmt
                .query_map(params![memory_id.to_string()], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })
                .map_err(map_sql_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql_err)?;
            drop(stmt);

            let mut pruned = Vec::new();
            for (old_id, old_path) in all.into_iter().skip(max_keep) {
                conn.execute(
                    "DELETE FROM memory_snapshots WHERE snapshot_id = ?1",
                    params![old_id],
                )
                .map_err(map_sql_err)?;
                pruned.push(old_path);
            }

            Ok((
                MemorySnapshotSummary {
                    snapshot_id,
                    memory_id,
                    vault_id,
                    source_id,
                    revision: revision.clone(),
                    reason: reason.to_string(),
                    created_at_ms: now,
                },
                pruned,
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
                    "SELECT snapshot_id, memory_id, vault_id, source_id, revision, reason, created_at_ms
                     FROM memory_snapshots
                     WHERE memory_id = ?1
                     ORDER BY created_at_ms DESC",
                )
                .map_err(map_sql_err)?;
            let rows = stmt
                .query_map(params![memory_id.to_string()], parse_snapshot_row)
                .map_err(map_sql_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(map_sql_err)?);
            }
            Ok(out)
        })
    }

    pub fn get_memory_snapshot(
        &self,
        snapshot_id: SnapshotId,
    ) -> Result<Option<(MemorySnapshotSummary, String)>, CoreError> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT snapshot_id, memory_id, vault_id, source_id, revision, reason, created_at_ms, snapshot_path
                 FROM memory_snapshots
                 WHERE snapshot_id = ?1",
                params![snapshot_id.to_string()],
                |row| {
                    let summary = parse_snapshot_row(row)?;
                    let path: String = row.get(7)?;
                    Ok((summary, path))
                },
            )
            .optional()
            .map_err(map_sql_err)
        })
    }

    // ── Activities & Undo ────────────────────────────────────────────────────

    pub fn insert_memory_activity(
        &self,
        p: InsertActivityParams<'_>,
    ) -> Result<ActivityId, CoreError> {
        let activity_id = ActivityId::new();
        let now = now_unix_ms();
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO memory_activities (
                    activity_id, memory_id, short_id, title, action, actor_kind,
                    client_id, client_name, from_vault_id, to_vault_id,
                    from_scope, to_scope, from_project_name, to_project_name,
                    from_relative_path, to_relative_path, before_snapshot_path,
                    after_revision, summary_zh, undone_at_ms, created_at_ms
                ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, ?6,
                    ?7, ?8, ?9, ?10,
                    ?11, ?12, ?13, ?14,
                    ?15, ?16, ?17,
                    ?18, ?19, NULL, ?20
                )",
                params![
                    activity_id.to_string(),
                    p.memory_id.to_string(),
                    p.short_id,
                    p.title,
                    p.action.as_str(),
                    p.actor_kind.as_str(),
                    p.client_id.map(|c| c.to_string()),
                    p.client_name,
                    p.from_vault_id.map(|v| v.to_string()),
                    p.to_vault_id.map(|v| v.to_string()),
                    p.from_scope.map(|s| s.as_str()),
                    p.to_scope.map(|s| s.as_str()),
                    p.from_project_name,
                    p.to_project_name,
                    p.from_relative_path,
                    p.to_relative_path,
                    p.before_snapshot_path,
                    p.after_revision.map(|r| r.as_str()),
                    p.summary_zh,
                    now
                ],
            )
            .map_err(map_sql_err)?;

            conn.execute(
                "DELETE FROM memory_activities
                 WHERE activity_id NOT IN (
                     SELECT activity_id FROM memory_activities
                     ORDER BY created_at_ms DESC
                     LIMIT ?1
                 )",
                params![MAX_MEMORY_ACTIVITIES_RETAINED as i64],
            )
            .map_err(map_sql_err)?;
            Ok(activity_id)
        })
    }

    pub fn list_memory_activities(
        &self,
        client_id: Option<ClientId>,
        limit: usize,
    ) -> Result<Vec<MemoryActivityRow>, CoreError> {
        let cap = limit.clamp(1, 200) as i64;
        self.with_conn(|conn| {
            let mut out = Vec::new();
            if let Some(cid) = client_id {
                let mut stmt = conn
                    .prepare(
                        "SELECT activity_id, memory_id, short_id, title, action, actor_kind,
                                client_id, client_name, from_vault_id, to_vault_id,
                                from_scope, to_scope, from_project_name, to_project_name,
                                from_relative_path, to_relative_path, before_snapshot_path,
                                after_revision, summary_zh, undone_at_ms, created_at_ms
                         FROM memory_activities
                         WHERE client_id = ?1
                         ORDER BY created_at_ms DESC
                         LIMIT ?2",
                    )
                    .map_err(map_sql_err)?;
                let rows = stmt
                    .query_map(params![cid.to_string(), cap], parse_activity_row)
                    .map_err(map_sql_err)?;
                for row in rows {
                    out.push(row.map_err(map_sql_err)?);
                }
            } else {
                let mut stmt = conn
                    .prepare(
                        "SELECT activity_id, memory_id, short_id, title, action, actor_kind,
                                client_id, client_name, from_vault_id, to_vault_id,
                                from_scope, to_scope, from_project_name, to_project_name,
                                from_relative_path, to_relative_path, before_snapshot_path,
                                after_revision, summary_zh, undone_at_ms, created_at_ms
                         FROM memory_activities
                         ORDER BY created_at_ms DESC
                         LIMIT ?1",
                    )
                    .map_err(map_sql_err)?;
                let rows = stmt
                    .query_map(params![cap], parse_activity_row)
                    .map_err(map_sql_err)?;
                for row in rows {
                    out.push(row.map_err(map_sql_err)?);
                }
            }
            Ok(out)
        })
    }

    pub fn get_memory_activity(
        &self,
        activity_id: ActivityId,
    ) -> Result<Option<MemoryActivityRow>, CoreError> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT activity_id, memory_id, short_id, title, action, actor_kind,
                        client_id, client_name, from_vault_id, to_vault_id,
                        from_scope, to_scope, from_project_name, to_project_name,
                        from_relative_path, to_relative_path, before_snapshot_path,
                        after_revision, summary_zh, undone_at_ms, created_at_ms
                 FROM memory_activities
                 WHERE activity_id = ?1",
                params![activity_id.to_string()],
                parse_activity_row,
            )
            .optional()
            .map_err(map_sql_err)
        })
    }

    pub fn mark_memory_activity_undone(&self, activity_id: ActivityId) -> Result<(), CoreError> {
        let now = now_unix_ms();
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE memory_activities SET undone_at_ms = ?1 WHERE activity_id = ?2",
                params![now, activity_id.to_string()],
            )
            .map_err(map_sql_err)?;
            Ok(())
        })
    }

    // ── Transport-level Op Idempotency Receipts ──────────────────────────────

    pub fn lookup_op_receipt(
        &self,
        client_id: ClientId,
        op_id: &str,
    ) -> Result<Option<String>, CoreError> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT response_json FROM memory_op_receipts
                 WHERE client_id = ?1 AND op_id = ?2",
                params![client_id.to_string(), op_id],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(map_sql_err)
        })
    }

    pub fn record_op_receipt(
        &self,
        client_id: ClientId,
        op_id: &str,
        response_json: &str,
    ) -> Result<(), CoreError> {
        let now = now_unix_ms();
        self.with_conn(|conn| {
            conn.execute(
                "INSERT OR REPLACE INTO memory_op_receipts (client_id, op_id, response_json, created_at_ms)
                 VALUES (?1, ?2, ?3, ?4)",
                params![client_id.to_string(), op_id, response_json, now],
            )
            .map_err(map_sql_err)?;
            // Keep receipts bounded to recent 500 entries per client.
            conn.execute(
                "DELETE FROM memory_op_receipts
                 WHERE client_id = ?1 AND op_id NOT IN (
                     SELECT op_id FROM memory_op_receipts
                     WHERE client_id = ?1
                     ORDER BY created_at_ms DESC
                     LIMIT 500
                 )",
                params![client_id.to_string()],
            )
            .map_err(map_sql_err)?;
            Ok(())
        })
    }
}

// ── Row Parsers & SQL Helpers ────────────────────────────────────────────────

const MEMORY_ENTRY_SELECT: &str = "
SELECT m.memory_id, m.short_id, m.vault_id, v.memory_scope,
       p.project_id, p.name,
       m.source_id, m.relative_path, m.title, m.description,
       m.status, m.protected, m.author_kind, m.source_client_id, c.display_name,
       m.current_revision, m.created_at_ms, m.updated_at_ms, m.trashed_at_ms
FROM memory_entries m
JOIN vaults v ON v.vault_id = m.vault_id
LEFT JOIN projects p ON p.project_memory_vault_id = m.vault_id AND p.status = 'active'
LEFT JOIN ai_clients c ON c.client_id = m.source_client_id
";

fn parse_project_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ProjectSummary> {
    let pid: String = row.get(0)?;
    let vid: String = row.get(4)?;
    let count: i64 = row.get(7)?;
    Ok(ProjectSummary {
        project_id: ProjectId::from_str(&pid).map_err(to_sql_parse_err)?,
        name: row.get(1)?,
        code_root_path: row.get(2)?,
        git_common_dir: row.get(3)?,
        project_memory_vault_id: VaultId::from_str(&vid).map_err(to_sql_parse_err)?,
        entry_count: count.max(0) as usize,
        created_at_ms: row.get(5)?,
        updated_at_ms: row.get(6)?,
    })
}

fn parse_ai_client_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<AiClientRow> {
    let cid: String = row.get(0)?;
    let preset_raw: String = row.get(3)?;
    let status_raw: String = row.get(5)?;
    let last_pid: Option<String> = row.get(6)?;
    Ok(AiClientRow {
        summary: AiClientSummary {
            client_id: ClientId::from_str(&cid).map_err(to_sql_parse_err)?,
            slug: row.get(1)?,
            display_name: row.get(2)?,
            preset: AiClientPreset::from_str(&preset_raw).unwrap_or(AiClientPreset::Generic),
            status: AiClientStatus::from_str(&status_raw).unwrap_or(AiClientStatus::Active),
            last_project_id: last_pid
                .as_deref()
                .and_then(|s| ProjectId::from_str(s).ok()),
            last_project_name: row.get(7)?,
            last_tool_call_at_ms: row.get(8)?,
            created_at_ms: row.get(9)?,
            revoked_at_ms: row.get(10)?,
        },
        token_hash: row.get(4)?,
    })
}

fn parse_memory_entry_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<MemoryEntrySummary> {
    let mid: String = row.get(0)?;
    let short_id: Option<String> = row.get(1)?;
    let vid: String = row.get(2)?;
    let scope_raw: Option<String> = row.get(3)?;
    let pid: Option<String> = row.get(4)?;
    let sid: String = row.get(6)?;
    let status_raw: String = row.get(10)?;
    let protected: i64 = row.get(11)?;
    let author_raw: String = row.get(12)?;
    let cid: Option<String> = row.get(13)?;
    let rev_raw: String = row.get(15)?;

    let scope = match scope_raw.as_deref() {
        Some("global") => MemoryScope::Global,
        _ => MemoryScope::Project,
    };

    Ok(MemoryEntrySummary {
        memory_id: MemoryId::from_str(&mid).map_err(to_sql_parse_err)?,
        short_id: short_id.unwrap_or_else(|| format!("m_{}", &mid[..8])),
        vault_id: VaultId::from_str(&vid).map_err(to_sql_parse_err)?,
        scope,
        project_id: pid.as_deref().and_then(|s| ProjectId::from_str(s).ok()),
        project_name: row.get(5)?,
        source_id: SourceId::from_str(&sid).map_err(to_sql_parse_err)?,
        relative_path: row.get(7)?,
        title: row.get(8)?,
        description: row.get(9)?,
        status: MemoryStatus::from_str(&status_raw).unwrap_or(MemoryStatus::Active),
        protected: protected != 0,
        author_kind: MemoryAuthorKind::from_str(&author_raw).unwrap_or(MemoryAuthorKind::Human),
        source_client_id: cid.as_deref().and_then(|s| ClientId::from_str(s).ok()),
        source_client_name: row.get(14)?,
        current_revision: SourceRevision::parse(rev_raw).map_err(to_sql_parse_err)?,
        created_at_ms: row.get(16)?,
        updated_at_ms: row.get(17)?,
        trashed_at_ms: row.get(18)?,
    })
}

fn parse_snapshot_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<MemorySnapshotSummary> {
    let snap_id: String = row.get(0)?;
    let mid: String = row.get(1)?;
    let vid: String = row.get(2)?;
    let sid: String = row.get(3)?;
    let rev_raw: String = row.get(4)?;
    Ok(MemorySnapshotSummary {
        snapshot_id: SnapshotId::from_str(&snap_id).map_err(to_sql_parse_err)?,
        memory_id: MemoryId::from_str(&mid).map_err(to_sql_parse_err)?,
        vault_id: VaultId::from_str(&vid).map_err(to_sql_parse_err)?,
        source_id: SourceId::from_str(&sid).map_err(to_sql_parse_err)?,
        revision: SourceRevision::parse(rev_raw).map_err(to_sql_parse_err)?,
        reason: row.get(5)?,
        created_at_ms: row.get(6)?,
    })
}

fn parse_activity_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<MemoryActivityRow> {
    let aid: String = row.get(0)?;
    let mid: String = row.get(1)?;
    let action_raw: String = row.get(4)?;
    let actor_raw: String = row.get(5)?;
    let cid: Option<String> = row.get(6)?;
    let from_vid: Option<String> = row.get(8)?;
    let to_vid: Option<String> = row.get(9)?;
    let from_scope_raw: Option<String> = row.get(10)?;
    let to_scope_raw: Option<String> = row.get(11)?;
    let after_rev_raw: Option<String> = row.get(17)?;
    let undone_at_ms: Option<i64> = row.get(19)?;
    let action =
        MemoryActivityAction::from_str(&action_raw).unwrap_or(MemoryActivityAction::Update);

    let parse_scope = |s: &str| match s {
        "global" => Some(MemoryScope::Global),
        "project" => Some(MemoryScope::Project),
        _ => None,
    };

    Ok(MemoryActivityRow {
        entry: MemoryActivityEntry {
            activity_id: ActivityId::from_str(&aid).map_err(to_sql_parse_err)?,
            memory_id: MemoryId::from_str(&mid).map_err(to_sql_parse_err)?,
            short_id: row.get(2)?,
            title: row.get(3)?,
            action,
            actor_kind: MemoryAuthorKind::from_str(&actor_raw).unwrap_or(MemoryAuthorKind::Human),
            client_id: cid.as_deref().and_then(|s| ClientId::from_str(s).ok()),
            client_name: row.get(7)?,
            from_scope: from_scope_raw.as_deref().and_then(parse_scope),
            to_scope: to_scope_raw.as_deref().and_then(parse_scope),
            from_project_name: row.get(12)?,
            to_project_name: row.get(13)?,
            summary_zh: row.get(18)?,
            can_undo: undone_at_ms.is_none()
                && matches!(
                    action,
                    MemoryActivityAction::Remember
                        | MemoryActivityAction::Update
                        | MemoryActivityAction::Move
                        | MemoryActivityAction::Forget
                        | MemoryActivityAction::HumanEdit
                ),
            undone_at_ms,
            created_at_ms: row.get(20)?,
        },
        from_vault_id: from_vid.as_deref().and_then(|s| VaultId::from_str(s).ok()),
        to_vault_id: to_vid.as_deref().and_then(|s| VaultId::from_str(s).ok()),
        from_relative_path: row.get(14)?,
        to_relative_path: row.get(15)?,
        before_snapshot_path: row.get(16)?,
        after_revision: after_rev_raw
            .as_deref()
            .and_then(|s| SourceRevision::parse(s).ok()),
    })
}

pub(crate) fn normalize_win_path_key(raw: &str) -> String {
    let trimmed = raw.trim().strip_prefix(r"\\?\").unwrap_or(raw.trim());
    let slashes = trimmed.replace('\\', "/");
    let no_trail = slashes.trim_end_matches('/');
    #[cfg(windows)]
    {
        no_trail.to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        no_trail.to_string()
    }
}

fn to_sql_parse_err(err: CoreError) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(
        0,
        rusqlite::types::Type::Text,
        Box::new(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            err.message,
        )),
    )
}

fn map_sql_err(err: rusqlite::Error) -> CoreError {
    CoreError::new(ErrorCode::Internal, format!("state database error: {err}"))
}

fn now_unix_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

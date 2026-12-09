//! Derived SQLite index store (`profile/index.sqlite`) with FTS5 full-text search,
//! link/backlink resolution, and bounded read/write connections (spec sections 10.2, 11, 12, 19.5).
//!
//! Strictly separated from `profile/state.sqlite` (ADR-004): deleting or rebuilding `index.sqlite`
//! NEVER touches persistent vaults, source identities, operation journals, or recovery records.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use tracing::warn;
use weftleaf_core::markdown::{
    ExtractedLinkContext, MarkdownChunk, is_external_url, slugify_heading,
};
use weftleaf_core::tokenizer::{
    build_verified_snippet, extract_symbol_tokens, normalize_query, tokenize_for_index,
};
use weftleaf_core::{
    BacklinkEntry, CoreError, ErrorCode, ExtractedLink, GraphEdge, GraphNode, GraphNodeKind,
    HeadingEntry, IndexGeneration, IndexState, IndexStatus, LinkKind, LinkResolutionStatus,
    NoteMetadata, QuickOpenItem, QuickOpenRequest, ResolveLinkRequest, ResolvedLink,
    ResolvedLinkTarget, SearchHit, SearchNotesRequest, SearchNotesResponse, SourceId, SourceRange,
    SourceRevision, TagSummary, VaultGraph, VaultGraphRequest, VaultId,
};

use crate::path_security::{resolve_within_vault, validate_relative_path};
use crate::state_db::now_unix_ms;

pub const INDEX_SCHEMA_VERSION: u32 = 3;
pub const INDEX_PARSER_VERSION: u32 = 1;
const READ_POOL_SIZE: usize = 2;
const SNIPPET_MAX_CHARS: usize = 220;

#[derive(Debug, Clone)]
pub struct IndexedFingerprint {
    pub source_id: SourceId,
    pub revision: SourceRevision,
    pub file_size: u64,
    pub modified_at_ms: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct PreparedChunk {
    pub chunk: MarkdownChunk,
    pub heading_path_json: String,
    pub heading_tokens: String,
    pub symbol_tokens: String,
    pub body_tokens: String,
}

/// CPU-prepared, identity-independent derived payload built off the SQLite writer and generation lock.
#[derive(Debug, Clone)]
pub struct PreparedSourcePayload {
    pub vault_id: VaultId,
    pub relative_path: String,
    pub filename_lower: String,
    pub stem_lower: String,
    pub title: String,
    pub title_tokens: String,
    pub path_tokens: String,
    pub revision: SourceRevision,
    pub file_size: u64,
    pub modified_at_ms: Option<i64>,
    pub headings: Vec<HeadingEntry>,
    pub heading_path_jsons: Vec<String>,
    pub tags: Vec<String>,
    pub tags_lower: Vec<(String, String)>,
    pub tag_fts_tokens: String,
    pub links: Vec<ExtractedLinkContext>,
    pub link_heading_path_jsons: Vec<String>,
    pub chunks: Vec<PreparedChunk>,
}

impl PreparedSourcePayload {
    pub fn attach_source_id(self, source_id: SourceId) -> PreparedSourceIndex {
        PreparedSourceIndex {
            source_id,
            vault_id: self.vault_id,
            relative_path: self.relative_path,
            filename_lower: self.filename_lower,
            stem_lower: self.stem_lower,
            title: self.title,
            title_tokens: self.title_tokens,
            path_tokens: self.path_tokens,
            revision: self.revision,
            file_size: self.file_size,
            modified_at_ms: self.modified_at_ms,
            headings: self.headings,
            heading_path_jsons: self.heading_path_jsons,
            tags: self.tags,
            tags_lower: self.tags_lower,
            tag_fts_tokens: self.tag_fts_tokens,
            links: self.links,
            link_heading_path_jsons: self.link_heading_path_jsons,
            chunks: self.chunks,
        }
    }
}

#[derive(Debug, Clone)]
pub struct PreparedSourceIndex {
    pub source_id: SourceId,
    pub vault_id: VaultId,
    pub relative_path: String,
    pub filename_lower: String,
    pub stem_lower: String,
    pub title: String,
    pub title_tokens: String,
    pub path_tokens: String,
    pub revision: SourceRevision,
    pub file_size: u64,
    pub modified_at_ms: Option<i64>,
    pub headings: Vec<HeadingEntry>,
    pub heading_path_jsons: Vec<String>,
    pub tags: Vec<String>,
    pub tags_lower: Vec<(String, String)>,
    pub tag_fts_tokens: String,
    pub links: Vec<ExtractedLinkContext>,
    pub link_heading_path_jsons: Vec<String>,
    pub chunks: Vec<PreparedChunk>,
}

pub struct IndexDb {
    _db_path: PathBuf,
    writer: Mutex<Connection>,
    readers: Vec<Mutex<Connection>>,
    next_reader: AtomicUsize,
    startup_warnings: Vec<String>,
}

impl IndexDb {
    /// Opens or initializes `profile/index.sqlite`.
    /// Because `index.sqlite` holds exclusively rebuildable derived data (ADR-004), an incompatible
    /// schema/parser version or corrupt index file is cleanly recreated without touching `state.sqlite`.
    pub fn open(db_path: &Path) -> Result<Self, CoreError> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent).map_err(|err| {
                CoreError::new(
                    ErrorCode::PermissionDenied,
                    format!("failed to create index database directory: {err}"),
                )
            })?;
        }

        let mut warnings = Vec::new();
        let writer = match open_and_init_writer(db_path) {
            Ok((conn, recreated_reason)) => {
                if let Some(reason) = recreated_reason {
                    warnings.push(reason);
                }
                conn
            }
            Err(first_err) => {
                warn!(error = %first_err, "index.sqlite open failed; recreating rebuildable derived index");
                remove_sqlite_files(db_path);
                let (conn, _) = open_and_init_writer(db_path).map_err(|err| {
                    CoreError::new(
                        ErrorCode::IndexUnavailable,
                        format!("failed to initialize derived index database: {err}"),
                    )
                })?;
                warnings.push(format!(
                    "derived index.sqlite was recreated after open error ({first_err}); full rescan required"
                ));
                conn
            }
        };

        // Open bounded read-only pool (<= 2 connections per spec section 19.5).
        let mut readers = Vec::with_capacity(READ_POOL_SIZE);
        for _ in 0..READ_POOL_SIZE {
            let rconn = Connection::open_with_flags(
                db_path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
            .map_err(map_index_sql_err)?;
            configure_reader_connection(&rconn)?;
            readers.push(Mutex::new(rconn));
        }

        Ok(Self {
            _db_path: db_path.to_path_buf(),
            writer: Mutex::new(writer),
            readers,
            next_reader: AtomicUsize::new(0),
            startup_warnings: warnings,
        })
    }

    pub fn schema_version(&self) -> u32 {
        INDEX_SCHEMA_VERSION
    }

    pub fn startup_warnings(&self) -> Vec<String> {
        self.startup_warnings.clone()
    }

    fn lock_writer(&self) -> Result<std::sync::MutexGuard<'_, Connection>, CoreError> {
        self.writer
            .lock()
            .map_err(|_| CoreError::new(ErrorCode::Internal, "index writer mutex poisoned"))
    }

    fn lock_reader(&self) -> Result<std::sync::MutexGuard<'_, Connection>, CoreError> {
        let idx = self.next_reader.fetch_add(1, Ordering::Relaxed) % self.readers.len();
        self.readers[idx]
            .lock()
            .map_err(|_| CoreError::new(ErrorCode::Internal, "index reader mutex poisoned"))
    }

    pub fn current_generation(&self) -> Result<IndexGeneration, CoreError> {
        let conn = self.lock_reader()?;
        read_generation(&conn)
    }

    pub fn status(
        &self,
        vault_id: Option<VaultId>,
        state: IndexState,
        pending_jobs: u64,
        last_error: Option<String>,
    ) -> Result<IndexStatus, CoreError> {
        let conn = self.lock_reader()?;
        let generation = read_generation(&conn)?;
        let (indexed_sources, total_chunks, total_links, total_tags, last_indexed_at_ms) =
            if let Some(vid) = vault_id {
                let v = vid.to_string();
                let sources: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM sources WHERE vault_id = ?1",
                        params![&v],
                        |r| r.get(0),
                    )
                    .map_err(map_index_sql_err)?;
                let chunks: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM chunks WHERE vault_id = ?1",
                        params![&v],
                        |r| r.get(0),
                    )
                    .map_err(map_index_sql_err)?;
                let links: i64 = conn
                    .query_row(
                        "SELECT COUNT(*) FROM links WHERE vault_id = ?1",
                        params![&v],
                        |r| r.get(0),
                    )
                    .map_err(map_index_sql_err)?;
                let tags: i64 = conn
                    .query_row(
                        "SELECT COUNT(DISTINCT tag_lower) FROM tags WHERE vault_id = ?1",
                        params![&v],
                        |r| r.get(0),
                    )
                    .map_err(map_index_sql_err)?;
                let last_ts: Option<i64> = conn
                    .query_row(
                        "SELECT MAX(indexed_at_ms) FROM sources WHERE vault_id = ?1",
                        params![&v],
                        |r| r.get(0),
                    )
                    .map_err(map_index_sql_err)?;
                (sources, chunks, links, tags, last_ts)
            } else {
                let sources: i64 = conn
                    .query_row("SELECT COUNT(*) FROM sources", [], |r| r.get(0))
                    .map_err(map_index_sql_err)?;
                let chunks: i64 = conn
                    .query_row("SELECT COUNT(*) FROM chunks", [], |r| r.get(0))
                    .map_err(map_index_sql_err)?;
                let links: i64 = conn
                    .query_row("SELECT COUNT(*) FROM links", [], |r| r.get(0))
                    .map_err(map_index_sql_err)?;
                let tags: i64 = conn
                    .query_row("SELECT COUNT(DISTINCT tag_lower) FROM tags", [], |r| {
                        r.get(0)
                    })
                    .map_err(map_index_sql_err)?;
                let last_ts: Option<i64> = conn
                    .query_row("SELECT MAX(indexed_at_ms) FROM sources", [], |r| r.get(0))
                    .map_err(map_index_sql_err)?;
                (sources, chunks, links, tags, last_ts)
            };

        Ok(IndexStatus {
            state,
            generation,
            index_schema_version: INDEX_SCHEMA_VERSION,
            indexed_sources: indexed_sources.max(0) as u64,
            total_chunks: total_chunks.max(0) as u64,
            total_links: total_links.max(0) as u64,
            total_tags: total_tags.max(0) as u64,
            pending_jobs,
            last_error,
            last_indexed_at_ms,
        })
    }

    pub fn list_fingerprints(
        &self,
        vault_id: VaultId,
    ) -> Result<HashMap<String, IndexedFingerprint>, CoreError> {
        let conn = self.lock_reader()?;
        let mut stmt = conn
            .prepare(
                "SELECT relative_path, source_id, revision, file_size, modified_at_ms
                 FROM sources WHERE vault_id = ?1",
            )
            .map_err(map_index_sql_err)?;
        let rows = stmt
            .query_map(params![vault_id.to_string()], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, Option<i64>>(4)?,
                ))
            })
            .map_err(map_index_sql_err)?;

        let mut map = HashMap::new();
        for r in rows {
            let (rel, sid_s, rev_s, size, mtime) = r.map_err(map_index_sql_err)?;
            if let (Ok(source_id), Ok(revision)) =
                (SourceId::from_str(&sid_s), SourceRevision::parse(rev_s))
            {
                map.insert(
                    rel,
                    IndexedFingerprint {
                        source_id,
                        revision,
                        file_size: size.max(0) as u64,
                        modified_at_ms: mtime,
                    },
                );
            }
        }
        Ok(map)
    }

    /// Atomically replaces derived index records (sources, chunks, headings, tags, links, FTS5)
    /// for a batch of sources and bumps `index_generation`.
    pub fn upsert_source_batch(
        &self,
        batch: &[PreparedSourceIndex],
    ) -> Result<IndexGeneration, CoreError> {
        self.upsert_source_batch_with_mode(batch, false)
    }

    /// Atomically writes derived index records for a batch of sources. When `assume_clean_vault`
    /// is true (during an exclusive `force_rebuild` right after `clear_vault`), skips redundant
    /// per-file existence `SELECT`s while keeping `WAL + NORMAL` durability and FK checks intact.
    pub fn upsert_source_batch_with_mode(
        &self,
        batch: &[PreparedSourceIndex],
        assume_clean_vault: bool,
    ) -> Result<IndexGeneration, CoreError> {
        if batch.is_empty() {
            return self.current_generation();
        }
        let conn = self.lock_writer()?;
        let tx = conn.unchecked_transaction().map_err(map_index_sql_err)?;
        let now = now_unix_ms();

        {
            let mut del_fts = tx
                .prepare_cached(
                    "DELETE FROM fts_chunks WHERE rowid IN (SELECT chunk_id FROM chunks WHERE source_id = ?1)",
                )
                .map_err(map_index_sql_err)?;
            let mut find_source_by_path = tx
                .prepare_cached(
                    "SELECT source_id FROM sources WHERE vault_id = ?1 AND relative_path = ?2",
                )
                .map_err(map_index_sql_err)?;
            let mut source_exists_by_id = tx
                .prepare_cached("SELECT 1 FROM sources WHERE source_id = ?1")
                .map_err(map_index_sql_err)?;
            let mut del_source = tx
                .prepare_cached("DELETE FROM sources WHERE source_id = ?1")
                .map_err(map_index_sql_err)?;
            let mut ins_source = tx
                .prepare_cached(
                    "INSERT INTO sources (
                        source_id, vault_id, relative_path, filename_lower, stem_lower,
                        title, revision, file_size, modified_at_ms, indexed_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                )
                .map_err(map_index_sql_err)?;
            let mut ins_heading = tx
                .prepare_cached(
                    "INSERT INTO headings (
                        source_id, vault_id, ordinal, level, text, slug,
                        heading_path_json, start_byte, end_byte, start_line, end_line
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                )
                .map_err(map_index_sql_err)?;
            let mut ins_tag = tx
                .prepare_cached(
                    "INSERT OR IGNORE INTO tags (source_id, vault_id, tag, tag_lower)
                     VALUES (?1, ?2, ?3, ?4)",
                )
                .map_err(map_index_sql_err)?;
            let mut ins_link = tx
                .prepare_cached(
                    "INSERT INTO links (
                        source_id, vault_id, kind, raw_target, target_path, target_heading,
                        alias, start_byte, end_byte, start_line, end_line, heading_path_json, snippet
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                )
                .map_err(map_index_sql_err)?;
            let mut ins_chunk = tx
                .prepare_cached(
                    "INSERT INTO chunks (
                        source_id, vault_id, chunk_index, kind, heading_path_json,
                        start_byte, end_byte, start_line, end_line, raw_text, truncated
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                )
                .map_err(map_index_sql_err)?;
            let mut ins_fts = tx
                .prepare_cached(
                    "INSERT INTO fts_chunks (
                        rowid, vault_tok, tag_tokens, title_tokens, path_tokens,
                        heading_tokens, symbol_tokens, body_tokens
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                )
                .map_err(map_index_sql_err)?;

            let mut cached_vid: Option<(VaultId, String, String)> = None;

            for item in batch {
                let sid = item.source_id.to_string();
                let (vid, vtok) = match &cached_vid {
                    Some((cv, vs, vt)) if *cv == item.vault_id => (vs.as_str(), vt.as_str()),
                    _ => {
                        let vs = item.vault_id.to_string();
                        let vt = vault_fts_token(item.vault_id);
                        cached_vid = Some((item.vault_id, vs, vt));
                        let Some((_, vs, vt)) = cached_vid.as_ref() else {
                            unreachable!("just populated cached_vid");
                        };
                        (vs.as_str(), vt.as_str())
                    }
                };
                let tag_toks = item.tag_fts_tokens.as_str();

                if !assume_clean_vault {
                    let existing_by_path: Option<String> = find_source_by_path
                        .query_row(params![vid, &item.relative_path], |r| r.get::<_, String>(0))
                        .optional()
                        .map_err(map_index_sql_err)?;
                    if let Some(old_sid) = existing_by_path.as_deref() {
                        del_fts
                            .execute(params![old_sid])
                            .map_err(map_index_sql_err)?;
                        del_source
                            .execute(params![old_sid])
                            .map_err(map_index_sql_err)?;
                    }

                    if existing_by_path.as_deref() != Some(sid.as_str())
                        && source_exists_by_id
                            .query_row(params![&sid], |r| r.get::<_, i64>(0))
                            .optional()
                            .map_err(map_index_sql_err)?
                            .is_some()
                    {
                        del_fts.execute(params![&sid]).map_err(map_index_sql_err)?;
                        del_source
                            .execute(params![&sid])
                            .map_err(map_index_sql_err)?;
                    }
                }

                ins_source
                    .execute(params![
                        &sid,
                        vid,
                        &item.relative_path,
                        &item.filename_lower,
                        &item.stem_lower,
                        &item.title,
                        item.revision.as_str(),
                        item.file_size as i64,
                        item.modified_at_ms,
                        now
                    ])
                    .map_err(map_index_sql_err)?;

                for (ord, h) in item.headings.iter().enumerate() {
                    let hp_json = item
                        .heading_path_jsons
                        .get(ord)
                        .map(String::as_str)
                        .unwrap_or("[]");
                    ins_heading
                        .execute(params![
                            &sid,
                            vid,
                            ord as i64,
                            h.level as i64,
                            &h.text,
                            &h.slug,
                            hp_json,
                            h.range.start_byte as i64,
                            h.range.end_byte as i64,
                            h.range.start_line as i64,
                            h.range.end_line as i64,
                        ])
                        .map_err(map_index_sql_err)?;
                }

                for (tag, tag_lower) in &item.tags_lower {
                    ins_tag
                        .execute(params![&sid, vid, tag, tag_lower])
                        .map_err(map_index_sql_err)?;
                }

                for (idx, lctx) in item.links.iter().enumerate() {
                    let hp_json = item
                        .link_heading_path_jsons
                        .get(idx)
                        .map(String::as_str)
                        .unwrap_or("[]");
                    ins_link
                        .execute(params![
                            &sid,
                            vid,
                            link_kind_to_str(lctx.link.kind),
                            &lctx.link.raw_target,
                            &lctx.link.target_path,
                            &lctx.link.target_heading,
                            &lctx.link.alias,
                            lctx.link.range.start_byte as i64,
                            lctx.link.range.end_byte as i64,
                            lctx.link.range.start_line as i64,
                            lctx.link.range.end_line as i64,
                            hp_json,
                            &lctx.snippet,
                        ])
                        .map_err(map_index_sql_err)?;
                }

                if item.chunks.is_empty() {
                    ins_chunk
                        .execute(params![
                            &sid,
                            vid,
                            0i64,
                            "paragraph",
                            "[]",
                            0i64,
                            0i64,
                            1i64,
                            1i64,
                            &item.title,
                            0i64,
                        ])
                        .map_err(map_index_sql_err)?;
                    let chunk_id = tx.last_insert_rowid();
                    ins_fts
                        .execute(params![
                            chunk_id,
                            vtok,
                            tag_toks,
                            &item.title_tokens,
                            &item.path_tokens,
                            "",
                            "",
                            &item.title_tokens,
                        ])
                        .map_err(map_index_sql_err)?;
                } else {
                    for (idx, pc) in item.chunks.iter().enumerate() {
                        ins_chunk
                            .execute(params![
                                &sid,
                                vid,
                                idx as i64,
                                pc.chunk.kind.as_str(),
                                &pc.heading_path_json,
                                pc.chunk.range.start_byte as i64,
                                pc.chunk.range.end_byte as i64,
                                pc.chunk.range.start_line as i64,
                                pc.chunk.range.end_line as i64,
                                &pc.chunk.raw_text,
                                i64::from(pc.chunk.truncated),
                            ])
                            .map_err(map_index_sql_err)?;
                        let chunk_id = tx.last_insert_rowid();
                        let title_toks = if idx == 0 {
                            item.title_tokens.as_str()
                        } else {
                            ""
                        };
                        let path_toks = if idx == 0 {
                            item.path_tokens.as_str()
                        } else {
                            ""
                        };
                        ins_fts
                            .execute(params![
                                chunk_id,
                                vtok,
                                tag_toks,
                                title_toks,
                                path_toks,
                                &pc.heading_tokens,
                                &pc.symbol_tokens,
                                &pc.body_tokens,
                            ])
                            .map_err(map_index_sql_err)?;
                    }
                }
            }
        }

        let new_gen = bump_generation(&tx)?;
        tx.commit().map_err(map_index_sql_err)?;
        Ok(new_gen)
    }

    /// Removes derived index entries for a deleted or moved-away file path in a vault.
    pub fn remove_source_by_path(
        &self,
        vault_id: VaultId,
        relative_path: &str,
    ) -> Result<bool, CoreError> {
        let conn = self.lock_writer()?;
        let tx = conn.unchecked_transaction().map_err(map_index_sql_err)?;
        let vid = vault_id.to_string();

        let existing: Option<String> = tx
            .query_row(
                "SELECT source_id FROM sources WHERE vault_id = ?1 AND relative_path = ?2",
                params![&vid, relative_path],
                |r| r.get(0),
            )
            .optional()
            .map_err(map_index_sql_err)?;

        let Some(sid) = existing else {
            return Ok(false);
        };

        tx.execute(
            "DELETE FROM fts_chunks WHERE rowid IN (SELECT chunk_id FROM chunks WHERE source_id = ?1)",
            params![&sid],
        )
        .map_err(map_index_sql_err)?;
        tx.execute("DELETE FROM sources WHERE source_id = ?1", params![&sid])
            .map_err(map_index_sql_err)?;
        bump_generation(&tx)?;
        tx.commit().map_err(map_index_sql_err)?;
        Ok(true)
    }

    /// Removes all indexed paths for `vault_id` that are NOT in `live_paths`.
    pub fn prune_missing_paths(
        &self,
        vault_id: VaultId,
        live_paths: &HashSet<String>,
    ) -> Result<Vec<String>, CoreError> {
        let conn = self.lock_writer()?;
        let tx = conn.unchecked_transaction().map_err(map_index_sql_err)?;
        let vid = vault_id.to_string();

        let existing: Vec<(String, String)> = {
            let mut stmt = tx
                .prepare("SELECT source_id, relative_path FROM sources WHERE vault_id = ?1")
                .map_err(map_index_sql_err)?;
            let rows = stmt
                .query_map(params![&vid], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })
                .map_err(map_index_sql_err)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(map_index_sql_err)?);
            }
            out
        };

        let mut removed = Vec::new();
        for (sid, rel) in existing {
            if !live_paths.contains(&rel) {
                tx.execute(
                    "DELETE FROM fts_chunks WHERE rowid IN (SELECT chunk_id FROM chunks WHERE source_id = ?1)",
                    params![&sid],
                )
                .map_err(map_index_sql_err)?;
                tx.execute("DELETE FROM sources WHERE source_id = ?1", params![&sid])
                    .map_err(map_index_sql_err)?;
                removed.push(rel);
            }
        }

        if !removed.is_empty() {
            bump_generation(&tx)?;
        }
        tx.commit().map_err(map_index_sql_err)?;
        Ok(removed)
    }

    /// Clears all derived index rows for a single vault prior to a clean rebuild.
    pub fn clear_vault(&self, vault_id: VaultId) -> Result<IndexGeneration, CoreError> {
        let conn = self.lock_writer()?;
        let tx = conn.unchecked_transaction().map_err(map_index_sql_err)?;
        let vid = vault_id.to_string();
        if has_other_vaults(&tx, &vid)? {
            tx.execute(
                "DELETE FROM fts_chunks WHERE rowid IN (SELECT chunk_id FROM chunks WHERE vault_id = ?1)",
                params![&vid],
            )
            .map_err(map_index_sql_err)?;
        } else {
            tx.execute(
                "INSERT INTO fts_chunks(fts_chunks) VALUES('delete-all')",
                [],
            )
            .map_err(map_index_sql_err)?;
        }
        tx.execute("DELETE FROM sources WHERE vault_id = ?1", params![&vid])
            .map_err(map_index_sql_err)?;
        let generation = bump_generation(&tx)?;
        tx.commit().map_err(map_index_sql_err)?;
        Ok(generation)
    }

    /// Temporarily expands the writer's page cache and defers FTS5 background merges during a
    /// bulk rebuild while preserving `WAL + NORMAL` crash safety and `foreign_keys = ON`.
    pub fn begin_bulk_rebuild(&self) -> Result<(), CoreError> {
        let conn = self.lock_writer()?;
        conn.execute_batch(
            "PRAGMA cache_size = -32768;
             PRAGMA temp_store = MEMORY;
             INSERT INTO fts_chunks(fts_chunks, rank) VALUES('automerge', 0);",
        )
        .map_err(map_index_sql_err)?;
        Ok(())
    }

    /// Restores steady-state low-memory pragmas and default FTS5 automerge after a bulk rebuild,
    /// optionally merging FTS5 inverted-index segments while the larger cache is still warm.
    pub fn end_bulk_rebuild(&self, optimize: bool) -> Result<(), CoreError> {
        let conn = self.lock_writer()?;
        let opt_res = if optimize {
            conn.execute("INSERT INTO fts_chunks(fts_chunks) VALUES('optimize')", [])
                .map_err(map_index_sql_err)
        } else {
            Ok(0)
        };
        let restore_res = conn
            .execute_batch(
                "INSERT INTO fts_chunks(fts_chunks, rank) VALUES('automerge', 4);
                 PRAGMA cache_size = -4096;
                 PRAGMA temp_store = DEFAULT;
                 PRAGMA shrink_memory;",
            )
            .map_err(map_index_sql_err);
        opt_res?;
        restore_res?;
        Ok(())
    }

    /// Merges FTS5 inverted-index segments after a full rebuild for tighter disk footprint and faster queries.
    pub fn optimize_fts(&self) -> Result<(), CoreError> {
        let conn = self.lock_writer()?;
        conn.execute("INSERT INTO fts_chunks(fts_chunks) VALUES('optimize')", [])
            .map_err(map_index_sql_err)?;
        Ok(())
    }

    /// Records a job summary in `index_jobs` for diagnostics.
    #[allow(clippy::too_many_arguments)]
    pub fn record_job(
        &self,
        vault_id: VaultId,
        kind: &str,
        status: &str,
        processed: u64,
        failed: u64,
        started_at_ms: i64,
        error_message: Option<&str>,
    ) -> Result<(), CoreError> {
        let conn = self.lock_writer()?;
        conn.execute(
            "INSERT INTO index_jobs (
                job_id, vault_id, kind, status, processed, failed,
                started_at_ms, finished_at_ms, error_message
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                uuid::Uuid::new_v4().to_string(),
                vault_id.to_string(),
                kind,
                status,
                processed as i64,
                failed as i64,
                started_at_ms,
                now_unix_ms(),
                error_message,
            ],
        )
        .map_err(map_index_sql_err)?;
        Ok(())
    }

    /// Executes scoped FTS5 + CJK/symbol lexical search with cursor authorization and original-text verification.
    pub fn search_notes(
        &self,
        req: &SearchNotesRequest,
        freshness: IndexState,
    ) -> Result<SearchNotesResponse, CoreError> {
        let conn = self.lock_reader()?;
        let generation = read_generation(&conn)?;
        let limit = req.effective_limit();
        let tag_filter_norm = req
            .tag_filter
            .as_deref()
            .map(|t| t.trim().trim_start_matches('#').to_lowercase())
            .filter(|t| !t.is_empty());

        let offset = if let Some(cursor_str) = &req.cursor {
            verify_search_cursor(
                cursor_str,
                req.vault_id,
                &req.query,
                tag_filter_norm.as_deref(),
                generation,
            )?
        } else {
            0usize
        };

        let normalized = normalize_query(&req.query);
        let vid = req.vault_id.to_string();

        if normalized.raw.is_empty() {
            return search_by_tag_or_recent(
                &conn,
                req,
                &vid,
                tag_filter_norm.as_deref(),
                generation,
                freshness,
                offset,
                limit,
            );
        }

        let cand_limit = (offset + limit * 5 + 80).clamp(120, 400);
        let candidates = if let Some(fts_expr) = &normalized.fts_match {
            let mut clauses = Vec::with_capacity(3);
            if has_other_vaults(&conn, &vid)? {
                clauses.push(format!("vault_tok : \"{}\"", vault_fts_token(req.vault_id)));
            }
            if let Some(tf) = tag_filter_norm.as_deref() {
                clauses.push(format!("tag_tokens : \"{}\"", tag_fts_token(tf)));
            }
            let scoped_fts = if clauses.is_empty() {
                fts_expr.clone()
            } else {
                clauses.push(format!("({fts_expr})"));
                clauses.join(" AND ")
            };
            query_fts_candidates(
                &conn,
                &vid,
                &scoped_fts,
                tag_filter_norm.as_deref(),
                cand_limit,
            )?
        } else {
            query_literal_fallback_candidates(
                &conn,
                &vid,
                &normalized.raw,
                tag_filter_norm.as_deref(),
                200,
            )?
        };

        let mut scored_hits: Vec<SearchHit> = Vec::new();
        let raw_lower = normalized.raw.to_lowercase();

        for cand in candidates {
            let (snippet, highlight_ranges, verified_match, snippet_truncated) =
                build_verified_snippet(&cand.raw_text, &normalized, SNIPPET_MAX_CHARS);

            if !normalized.exact_phrases.is_empty() {
                let title_l = cand.title.to_lowercase();
                let path_l = cand.relative_path.to_lowercase();
                let raw_chunk_l = cand.raw_text.to_lowercase();
                let all_phrases_ok = normalized.exact_phrases.iter().all(|p| {
                    let pl = p.to_lowercase();
                    raw_chunk_l.contains(&pl) || title_l.contains(&pl) || path_l.contains(&pl)
                });
                if !all_phrases_ok {
                    continue;
                }
            }

            let mut score = (-cand.bm25_rank).max(0.01);
            let title_lower = cand.title.to_lowercase();
            let path_lower = cand.relative_path.to_lowercase();
            if title_lower == raw_lower {
                score += 50.0;
            } else if title_lower.contains(&raw_lower) {
                score += 20.0;
            }
            if path_lower.contains(&raw_lower) {
                score += 12.0;
            }
            if verified_match {
                score += 5.0;
            }
            if cand.raw_text.to_lowercase().contains(&raw_lower) {
                score += 8.0;
            }

            scored_hits.push(SearchHit {
                source_id: cand.source_id,
                source_kind: "note".to_string(),
                title: cand.title,
                display_source: cand.relative_path.clone(),
                relative_path: cand.relative_path,
                revision: cand.revision,
                heading_path: cand.heading_path,
                range: cand.range,
                snippet,
                highlight_ranges,
                score,
                project_id: None,
                docpack_id: None,
                doc_version: None,
                freshness,
                truncated: cand.chunk_truncated || snippet_truncated,
            });
        }

        scored_hits.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.relative_path.cmp(&b.relative_path))
                .then_with(|| a.range.start_line.cmp(&b.range.start_line))
        });

        // Keep the highest-scoring chunk per source note so a long file never crowds out other matching notes.
        let mut seen_sources: HashSet<SourceId> = HashSet::new();
        scored_hits.retain(|hit| seen_sources.insert(hit.source_id));

        let total_hits = scored_hits.len() as u64;
        let page: Vec<SearchHit> = scored_hits.into_iter().skip(offset).take(limit).collect();
        let has_more = (offset + page.len()) < (total_hits as usize);
        let next_cursor = if has_more {
            Some(encode_search_cursor(
                req.vault_id,
                &req.query,
                tag_filter_norm.as_deref(),
                generation,
                offset + page.len(),
            ))
        } else {
            None
        };

        Ok(SearchNotesResponse {
            vault_id: req.vault_id,
            query: req.query.clone(),
            index_generation: generation,
            freshness,
            total_hits,
            hits: page,
            next_cursor,
            truncated: has_more,
        })
    }

    /// Fast ranked quick-open lookup across indexed notes and headings in `vault_id`.
    pub fn quick_open(&self, req: &QuickOpenRequest) -> Result<Vec<QuickOpenItem>, CoreError> {
        let conn = self.lock_reader()?;
        let vid = req.vault_id.to_string();
        let limit = req.effective_limit();
        let query_lower = req.query.trim().to_lowercase();
        let query_parts: Vec<&str> = query_lower.split_whitespace().collect();
        let tag_filter_norm = req
            .tag_filter
            .as_deref()
            .map(|t| t.trim().trim_start_matches('#').to_lowercase())
            .filter(|t| !t.is_empty());

        let mut tags_by_source: HashMap<String, Vec<String>> = HashMap::new();
        {
            let mut stmt = conn
                .prepare("SELECT source_id, tag FROM tags WHERE vault_id = ?1 ORDER BY tag ASC")
                .map_err(map_index_sql_err)?;
            let rows = stmt
                .query_map(params![&vid], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })
                .map_err(map_index_sql_err)?;
            for r in rows {
                let (sid, tag) = r.map_err(map_index_sql_err)?;
                tags_by_source.entry(sid).or_default().push(tag);
            }
        }

        let mut items: Vec<QuickOpenItem> = Vec::new();
        {
            let mut stmt = conn
                .prepare(
                    "SELECT source_id, relative_path, title, revision, stem_lower, filename_lower
                     FROM sources WHERE vault_id = ?1 ORDER BY indexed_at_ms DESC",
                )
                .map_err(map_index_sql_err)?;
            let rows = stmt
                .query_map(params![&vid], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                    ))
                })
                .map_err(map_index_sql_err)?;

            for r in rows {
                let (sid_s, rel, title, rev_s, stem_l, fname_l) = r.map_err(map_index_sql_err)?;
                let tags = tags_by_source.get(&sid_s).cloned().unwrap_or_default();
                if let Some(tf) = &tag_filter_norm
                    && !tags.iter().any(|t| t.eq_ignore_ascii_case(tf))
                {
                    continue;
                }

                let rel_l = rel.to_lowercase();
                let title_l = title.to_lowercase();
                let score = if query_parts.is_empty() {
                    1.0
                } else {
                    let all_match = query_parts.iter().all(|part| {
                        title_l.contains(part)
                            || rel_l.contains(part)
                            || tags.iter().any(|t| t.to_lowercase().contains(part))
                    });
                    if !all_match {
                        continue;
                    }
                    let mut s = 5.0;
                    if stem_l == query_lower || title_l == query_lower {
                        s += 100.0;
                    } else if stem_l.starts_with(&query_lower) || title_l.starts_with(&query_lower)
                    {
                        s += 40.0;
                    } else if fname_l.contains(&query_lower) || title_l.contains(&query_lower) {
                        s += 20.0;
                    }
                    s
                };

                if let (Ok(source_id), Ok(revision)) =
                    (SourceId::from_str(&sid_s), SourceRevision::parse(rev_s))
                {
                    items.push(QuickOpenItem {
                        source_id,
                        relative_path: rel,
                        title,
                        revision,
                        matched_heading: None,
                        matched_line: None,
                        tags,
                        score,
                    });
                }
            }
        }

        if !query_lower.is_empty() && items.len() < limit {
            let mut stmt = conn
                .prepare(
                    "SELECT h.source_id, s.relative_path, s.title, s.revision, h.text, h.start_line
                     FROM headings h
                     JOIN sources s ON s.source_id = h.source_id
                     WHERE h.vault_id = ?1
                     LIMIT 500",
                )
                .map_err(map_index_sql_err)?;
            let rows = stmt
                .query_map(params![&vid], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, i64>(5)?,
                    ))
                })
                .map_err(map_index_sql_err)?;

            let existing_sources: HashSet<SourceId> = items.iter().map(|i| i.source_id).collect();
            for r in rows {
                let (sid_s, rel, title, rev_s, htext, hline) = r.map_err(map_index_sql_err)?;
                let h_lower = htext.to_lowercase();
                if !query_parts.iter().all(|p| h_lower.contains(p)) {
                    continue;
                }
                let tags = tags_by_source.get(&sid_s).cloned().unwrap_or_default();
                if let Some(tf) = &tag_filter_norm
                    && !tags.iter().any(|t| t.eq_ignore_ascii_case(tf))
                {
                    continue;
                }
                if let (Ok(source_id), Ok(revision)) =
                    (SourceId::from_str(&sid_s), SourceRevision::parse(rev_s))
                {
                    if existing_sources.contains(&source_id) {
                        continue;
                    }
                    items.push(QuickOpenItem {
                        source_id,
                        relative_path: rel,
                        title,
                        revision,
                        matched_heading: Some(htext),
                        matched_line: Some(hline.max(1) as u32),
                        tags,
                        score: 12.0,
                    });
                }
            }
        }

        items.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.relative_path.cmp(&b.relative_path))
        });
        items.truncate(limit);
        Ok(items)
    }

    pub fn list_tags(&self, vault_id: VaultId) -> Result<Vec<TagSummary>, CoreError> {
        let conn = self.lock_reader()?;
        let mut stmt = conn
            .prepare(
                "SELECT MIN(tag) AS display_tag, COUNT(DISTINCT source_id) AS cnt
                 FROM tags
                 WHERE vault_id = ?1
                 GROUP BY tag_lower
                 ORDER BY cnt DESC, display_tag ASC",
            )
            .map_err(map_index_sql_err)?;
        let rows = stmt
            .query_map(params![vault_id.to_string()], |r| {
                Ok(TagSummary {
                    tag: r.get(0)?,
                    note_count: r.get::<_, i64>(1)?.max(0) as u64,
                })
            })
            .map_err(map_index_sql_err)?;

        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(map_index_sql_err)?);
        }
        Ok(out)
    }

    pub fn resolve_link(
        &self,
        vault_root: &Path,
        req: &ResolveLinkRequest,
    ) -> Result<ResolvedLink, CoreError> {
        let conn = self.lock_reader()?;
        let (target_path, target_heading, alias) = match req.kind {
            LinkKind::WikiLink | LinkKind::WikiEmbed => {
                weftleaf_core::markdown::parse_wikilink_inner(&req.raw_target)
            }
            LinkKind::MarkdownLink | LinkKind::MarkdownImage => {
                let (p, h) = match req.raw_target.split_once('#') {
                    Some((p, h)) => (
                        p.trim().to_string(),
                        (!h.trim().is_empty()).then(|| h.trim().to_string()),
                    ),
                    None => (req.raw_target.trim().to_string(), None),
                };
                (p, h, None)
            }
        };
        let extracted = ExtractedLink {
            kind: req.kind,
            raw_target: req.raw_target.clone(),
            target_path,
            target_heading,
            alias,
            range: SourceRange::default(),
        };
        resolve_extracted_link(
            &conn,
            req.vault_id,
            vault_root,
            &req.from_relative_path,
            extracted,
        )
    }

    pub fn get_backlinks(
        &self,
        vault_id: VaultId,
        vault_root: &Path,
        target_source_id: SourceId,
    ) -> Result<Vec<BacklinkEntry>, CoreError> {
        let conn = self.lock_reader()?;
        compute_backlinks(&conn, vault_id, vault_root, target_source_id)
    }

    pub fn get_note_metadata(
        &self,
        vault_id: VaultId,
        vault_root: &Path,
        source_id: SourceId,
        index_state: IndexState,
    ) -> Result<NoteMetadata, CoreError> {
        let conn = self.lock_reader()?;
        let generation = read_generation(&conn)?;
        let sid = source_id.to_string();
        let vid = vault_id.to_string();

        let source_row = conn
            .query_row(
                "SELECT relative_path, title, revision FROM sources
                 WHERE vault_id = ?1 AND source_id = ?2",
                params![&vid, &sid],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()
            .map_err(map_index_sql_err)?;

        let Some((relative_path, title, rev_str)) = source_row else {
            return Err(CoreError::new(
                ErrorCode::NotFound,
                format!("note {source_id} is not present in derived index"),
            ));
        };
        let revision = SourceRevision::parse(rev_str)?;

        let mut headings = Vec::new();
        {
            let mut stmt = conn
                .prepare(
                    "SELECT level, text, slug, heading_path_json, start_byte, end_byte, start_line, end_line
                     FROM headings WHERE source_id = ?1 ORDER BY ordinal ASC",
                )
                .map_err(map_index_sql_err)?;
            let rows = stmt
                .query_map(params![&sid], |r| {
                    let hp_json: String = r.get(3)?;
                    let heading_path: Vec<String> =
                        serde_json::from_str(&hp_json).unwrap_or_default();
                    Ok(HeadingEntry {
                        level: r.get::<_, i64>(0)? as u8,
                        text: r.get(1)?,
                        slug: r.get(2)?,
                        heading_path,
                        range: SourceRange {
                            start_byte: r.get::<_, i64>(4)?.max(0) as usize,
                            end_byte: r.get::<_, i64>(5)?.max(0) as usize,
                            start_line: r.get::<_, i64>(6)?.max(1) as u32,
                            end_line: r.get::<_, i64>(7)?.max(1) as u32,
                        },
                    })
                })
                .map_err(map_index_sql_err)?;
            for row in rows {
                headings.push(row.map_err(map_index_sql_err)?);
            }
        }

        let mut tags = Vec::new();
        {
            let mut stmt = conn
                .prepare("SELECT tag FROM tags WHERE source_id = ?1 ORDER BY tag ASC")
                .map_err(map_index_sql_err)?;
            let rows = stmt
                .query_map(params![&sid], |r| r.get::<_, String>(0))
                .map_err(map_index_sql_err)?;
            for row in rows {
                tags.push(row.map_err(map_index_sql_err)?);
            }
        }

        let mut raw_links = Vec::new();
        {
            let mut stmt = conn
                .prepare(
                    "SELECT kind, raw_target, target_path, target_heading, alias,
                            start_byte, end_byte, start_line, end_line
                     FROM links WHERE source_id = ?1 ORDER BY start_byte ASC",
                )
                .map_err(map_index_sql_err)?;
            let rows = stmt
                .query_map(params![&sid], |r| {
                    Ok(ExtractedLink {
                        kind: str_to_link_kind(&r.get::<_, String>(0)?),
                        raw_target: r.get(1)?,
                        target_path: r.get(2)?,
                        target_heading: r.get(3)?,
                        alias: r.get(4)?,
                        range: SourceRange {
                            start_byte: r.get::<_, i64>(5)?.max(0) as usize,
                            end_byte: r.get::<_, i64>(6)?.max(0) as usize,
                            start_line: r.get::<_, i64>(7)?.max(1) as u32,
                            end_line: r.get::<_, i64>(8)?.max(1) as u32,
                        },
                    })
                })
                .map_err(map_index_sql_err)?;
            for row in rows {
                raw_links.push(row.map_err(map_index_sql_err)?);
            }
        }

        let mut outgoing_links = Vec::with_capacity(raw_links.len());
        for link in raw_links {
            outgoing_links.push(resolve_extracted_link(
                &conn,
                vault_id,
                vault_root,
                &relative_path,
                link,
            )?);
        }

        let backlinks = compute_backlinks(&conn, vault_id, vault_root, source_id)?;

        Ok(NoteMetadata {
            vault_id,
            source_id,
            relative_path,
            title,
            revision,
            index_generation: generation,
            index_state,
            headings,
            tags,
            outgoing_links,
            backlinks,
        })
    }

    /// Builds a bounded read-only relationship graph for a single authorized vault in two SQL passes.
    pub fn get_vault_graph(
        &self,
        req: &VaultGraphRequest,
        index_state: IndexState,
    ) -> Result<VaultGraph, CoreError> {
        struct NoteRow {
            source_id: SourceId,
            source_id_str: String,
            relative_path: String,
            stem: String,
            stem_lower: String,
            title: String,
        }

        struct GhostEntry {
            id: String,
            label: String,
            suggested_path: String,
        }

        let conn = self.lock_reader()?;
        let generation = read_generation(&conn)?;
        let vid = req.vault_id.to_string();

        let mut notes = Vec::new();
        let mut by_source_id: HashMap<String, usize> = HashMap::new();
        let mut by_path_lower: HashMap<String, usize> = HashMap::new();
        let mut by_bare_name: HashMap<String, Vec<usize>> = HashMap::new();
        let mut stem_counts: HashMap<String, usize> = HashMap::new();

        {
            let mut stmt = conn
                .prepare(
                    "SELECT source_id, relative_path, filename_lower, stem_lower, title
                     FROM sources
                     WHERE vault_id = ?1
                     ORDER BY relative_path ASC",
                )
                .map_err(map_index_sql_err)?;
            let rows = stmt
                .query_map(params![&vid], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                    ))
                })
                .map_err(map_index_sql_err)?;

            for row in rows {
                let (sid_str, relative_path, filename_lower, stem_lower, title) =
                    row.map_err(map_index_sql_err)?;
                let source_id = SourceId::from_str(&sid_str)?;
                let filename = relative_path.rsplit('/').next().unwrap_or(&relative_path);
                let stem = strip_markdown_extension(filename).to_string();
                let idx = notes.len();
                by_source_id.insert(sid_str.clone(), idx);
                by_path_lower.insert(relative_path.to_lowercase(), idx);
                *stem_counts.entry(stem_lower.clone()).or_insert(0) += 1;
                by_bare_name
                    .entry(stem_lower.clone())
                    .or_default()
                    .push(idx);
                if filename_lower != stem_lower {
                    by_bare_name.entry(filename_lower).or_default().push(idx);
                }
                notes.push(NoteRow {
                    source_id,
                    source_id_str: sid_str,
                    relative_path,
                    stem,
                    stem_lower,
                    title,
                });
            }
        }

        let total_notes = notes.len() as u64;
        let mut note_tags: Vec<Vec<String>> = vec![Vec::new(); notes.len()];
        let mut note_attachments: Vec<Vec<String>> = vec![Vec::new(); notes.len()];

        {
            let mut stmt = conn
                .prepare(
                    "SELECT source_id, tag
                     FROM tags
                     WHERE vault_id = ?1
                     ORDER BY tag_lower ASC",
                )
                .map_err(map_index_sql_err)?;
            let rows = stmt
                .query_map(params![&vid], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })
                .map_err(map_index_sql_err)?;
            for row in rows {
                let (sid, tag) = row.map_err(map_index_sql_err)?;
                if let Some(&src_idx) = by_source_id.get(&sid) {
                    note_tags[src_idx].push(tag);
                }
            }
        }

        let mut ghosts: HashMap<String, GhostEntry> = HashMap::new();
        // Canonical undirected key -> (forward_count for key.0->key.1, reverse_count for key.1->key.0)
        let mut edge_counts: HashMap<(String, String), (u32, u32)> = HashMap::new();

        let mut add_edge = |src: &str, dst: &str| {
            if src == dst {
                return;
            }
            if src < dst {
                let entry = edge_counts
                    .entry((src.to_string(), dst.to_string()))
                    .or_insert((0, 0));
                entry.0 += 1;
            } else {
                let entry = edge_counts
                    .entry((dst.to_string(), src.to_string()))
                    .or_insert((0, 0));
                entry.1 += 1;
            }
        };

        let mut record_attachment = |src_idx: usize, path: String| {
            if !note_attachments[src_idx]
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(&path))
            {
                note_attachments[src_idx].push(path);
            }
        };

        {
            let mut stmt = conn
                .prepare(
                    "SELECT source_id, kind, raw_target, target_path
                     FROM links
                     WHERE vault_id = ?1",
                )
                .map_err(map_index_sql_err)?;
            let rows = stmt
                .query_map(params![&vid], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                })
                .map_err(map_index_sql_err)?;

            for row in rows {
                let (src_sid, kind_str, raw_target, target_path) =
                    row.map_err(map_index_sql_err)?;
                let Some(&src_idx) = by_source_id.get(&src_sid) else {
                    continue;
                };
                let kind = str_to_link_kind(&kind_str);
                if is_external_url(&raw_target) || is_external_url(&target_path) {
                    continue;
                }
                let trimmed_path = target_path.trim();
                if trimmed_path.is_empty() {
                    continue;
                }

                let src_rel = &notes[src_idx].relative_path;
                let src_id = &notes[src_idx].source_id_str;

                match kind {
                    LinkKind::MarkdownImage => {
                        if let Ok(candidate_rel) = resolve_relative_path_from(src_rel, trimmed_path)
                            && validate_relative_path(&candidate_rel, false).is_ok()
                        {
                            record_attachment(src_idx, candidate_rel);
                        }
                    }
                    LinkKind::MarkdownLink => {
                        let Ok(candidate_rel) = resolve_relative_path_from(src_rel, trimmed_path)
                        else {
                            continue;
                        };
                        if let Some(dst_idx) =
                            lookup_in_memory_path_with_md(&by_path_lower, &candidate_rel)
                        {
                            add_edge(src_id, &notes[dst_idx].source_id_str);
                        } else if !looks_like_note_target(&candidate_rel) {
                            if validate_relative_path(&candidate_rel, false).is_ok() {
                                record_attachment(src_idx, candidate_rel);
                            }
                        } else if req.include_unresolved {
                            let ghost_key = strip_markdown_extension(&candidate_rel).to_lowercase();
                            let ghost_id = format!("unresolved:{ghost_key}");
                            let suggested = ensure_markdown_extension(&candidate_rel);
                            if validate_relative_path(&suggested, false).is_ok() {
                                let label_stem = strip_markdown_extension(
                                    candidate_rel.rsplit('/').next().unwrap_or(&candidate_rel),
                                )
                                .to_string();
                                ghosts.entry(ghost_key).or_insert(GhostEntry {
                                    id: ghost_id.clone(),
                                    label: if label_stem.is_empty() {
                                        candidate_rel
                                    } else {
                                        label_stem
                                    },
                                    suggested_path: suggested,
                                });
                                add_edge(src_id, &ghost_id);
                            }
                        }
                    }
                    LinkKind::WikiLink => {
                        let cleaned = trimmed_path.replace('\\', "/");
                        let trimmed = cleaned.trim_start_matches('/');
                        if trimmed.is_empty() {
                            continue;
                        }
                        if trimmed.contains('/') {
                            let Ok(validated) = validate_relative_path(trimmed, false) else {
                                continue;
                            };
                            if let Some(dst_idx) =
                                lookup_in_memory_path_with_md(&by_path_lower, &validated)
                            {
                                add_edge(src_id, &notes[dst_idx].source_id_str);
                            } else if !looks_like_note_target(&validated) {
                                record_attachment(src_idx, validated);
                            } else if req.include_unresolved {
                                let ghost_key = strip_markdown_extension(&validated).to_lowercase();
                                let ghost_id = format!("unresolved:{ghost_key}");
                                let suggested = ensure_markdown_extension(&validated);
                                if validate_relative_path(&suggested, false).is_ok() {
                                    let label_stem = strip_markdown_extension(
                                        validated.rsplit('/').next().unwrap_or(&validated),
                                    )
                                    .to_string();
                                    ghosts.entry(ghost_key).or_insert(GhostEntry {
                                        id: ghost_id.clone(),
                                        label: if label_stem.is_empty() {
                                            validated
                                        } else {
                                            label_stem
                                        },
                                        suggested_path: suggested,
                                    });
                                    add_edge(src_id, &ghost_id);
                                }
                            }
                        } else {
                            let key_lower = trimmed.to_lowercase();
                            match by_bare_name.get(&key_lower) {
                                Some(cands) if cands.len() == 1 => {
                                    add_edge(src_id, &notes[cands[0]].source_id_str);
                                }
                                Some(cands) if cands.len() > 1 => {
                                    // Ambiguous wikilink: never pick a random target.
                                }
                                _ => {
                                    if !looks_like_note_target(trimmed) {
                                        if let Ok(validated) =
                                            validate_relative_path(trimmed, false)
                                        {
                                            record_attachment(src_idx, validated);
                                        }
                                    } else if req.include_unresolved {
                                        let label_stem =
                                            strip_markdown_extension(trimmed).to_string();
                                        let ghost_key = label_stem.to_lowercase();
                                        let ghost_id = format!("unresolved:{ghost_key}");
                                        let suggested = ensure_markdown_extension(trimmed);
                                        if validate_relative_path(&suggested, false).is_ok() {
                                            ghosts.entry(ghost_key).or_insert(GhostEntry {
                                                id: ghost_id.clone(),
                                                label: if label_stem.is_empty() {
                                                    trimmed.to_string()
                                                } else {
                                                    label_stem
                                                },
                                                suggested_path: suggested,
                                            });
                                            add_edge(src_id, &ghost_id);
                                        }
                                    }
                                }
                            }
                        }
                    }
                    LinkKind::WikiEmbed => {
                        let cleaned = trimmed_path.replace('\\', "/");
                        let trimmed = cleaned.trim_start_matches('/');
                        if trimmed.is_empty() {
                            continue;
                        }
                        if let Ok(validated) = validate_relative_path(trimmed, false) {
                            if let Some(dst_idx) =
                                lookup_in_memory_path_with_md(&by_path_lower, &validated)
                            {
                                add_edge(src_id, &notes[dst_idx].source_id_str);
                            } else if !validated.contains('/')
                                && let Some(cands) = by_bare_name.get(&validated.to_lowercase())
                                && cands.len() == 1
                            {
                                add_edge(src_id, &notes[cands[0]].source_id_str);
                            } else if !looks_like_note_target(&validated) {
                                record_attachment(src_idx, validated);
                            }
                        }
                    }
                }
            }
        }

        let mut degrees: HashMap<String, u32> = HashMap::new();
        for (a, b) in edge_counts.keys() {
            *degrees.entry(a.clone()).or_insert(0) += 1;
            *degrees.entry(b.clone()).or_insert(0) += 1;
        }

        let mut nodes: Vec<GraphNode> = Vec::with_capacity(notes.len() + ghosts.len());
        for (idx, note) in notes.into_iter().enumerate() {
            let duplicate_stem = stem_counts.get(&note.stem_lower).copied().unwrap_or(0) > 1;
            let label = if duplicate_stem {
                strip_markdown_extension(&note.relative_path).to_string()
            } else {
                note.stem
            };
            let degree = degrees.get(&note.source_id_str).copied().unwrap_or(0);
            let mut attachments = std::mem::take(&mut note_attachments[idx]);
            attachments.sort();
            nodes.push(GraphNode {
                id: note.source_id_str,
                kind: GraphNodeKind::Note,
                label,
                title: Some(note.title),
                source_id: Some(note.source_id),
                relative_path: Some(note.relative_path),
                degree,
                tags: std::mem::take(&mut note_tags[idx]),
                attachments,
            });
        }
        for ghost in ghosts.into_values() {
            let degree = degrees.get(&ghost.id).copied().unwrap_or(0);
            if degree == 0 {
                continue;
            }
            nodes.push(GraphNode {
                id: ghost.id,
                kind: GraphNodeKind::Unresolved,
                label: ghost.label,
                title: None,
                source_id: None,
                relative_path: Some(ghost.suggested_path),
                degree,
                tags: Vec::new(),
                attachments: Vec::new(),
            });
        }

        let max_nodes = req.effective_max_nodes();
        let truncated = nodes.len() > max_nodes;
        if truncated {
            nodes.sort_by(|a, b| {
                let a_is_note = a.kind == GraphNodeKind::Note;
                let b_is_note = b.kind == GraphNodeKind::Note;
                b_is_note
                    .cmp(&a_is_note)
                    .then_with(|| b.degree.cmp(&a.degree))
                    .then_with(|| a.label.cmp(&b.label))
                    .then_with(|| a.id.cmp(&b.id))
            });
            nodes.truncate(max_nodes);
        } else {
            nodes.sort_by(|a, b| {
                let a_is_ghost = a.kind == GraphNodeKind::Unresolved;
                let b_is_ghost = b.kind == GraphNodeKind::Unresolved;
                a_is_ghost
                    .cmp(&b_is_ghost)
                    .then_with(|| a.label.cmp(&b.label))
                    .then_with(|| a.id.cmp(&b.id))
            });
        }

        let kept_ids: HashSet<&str> = nodes.iter().map(|n| n.id.as_str()).collect();
        let mut edges: Vec<GraphEdge> = edge_counts
            .into_iter()
            .filter(|((a, b), _)| kept_ids.contains(a.as_str()) && kept_ids.contains(b.as_str()))
            .map(|((a, b), (fwd, rev))| {
                let weight = fwd + rev;
                let bidirectional = fwd > 0 && rev > 0;
                let (source, target) = if fwd == 0 && rev > 0 { (b, a) } else { (a, b) };
                GraphEdge {
                    source,
                    target,
                    weight,
                    bidirectional,
                }
            })
            .collect();
        edges.sort_by(|a, b| {
            a.source
                .cmp(&b.source)
                .then_with(|| a.target.cmp(&b.target))
        });

        if truncated {
            let mut filtered_degrees: HashMap<&str, u32> = HashMap::new();
            for e in &edges {
                *filtered_degrees.entry(e.source.as_str()).or_insert(0) += 1;
                *filtered_degrees.entry(e.target.as_str()).or_insert(0) += 1;
            }
            for node in &mut nodes {
                node.degree = filtered_degrees.get(node.id.as_str()).copied().unwrap_or(0);
            }
        }

        Ok(VaultGraph {
            vault_id: req.vault_id,
            index_generation: generation,
            index_state,
            nodes,
            edges,
            total_notes,
            truncated,
        })
    }
}

struct FtsCandidate {
    source_id: SourceId,
    relative_path: String,
    title: String,
    revision: SourceRevision,
    heading_path: Vec<String>,
    range: SourceRange,
    raw_text: String,
    chunk_truncated: bool,
    bm25_rank: f64,
}

fn query_fts_candidates(
    conn: &Connection,
    vault_id: &str,
    fts_expr: &str,
    tag_filter_lower: Option<&str>,
    max_candidates: usize,
) -> Result<Vec<FtsCandidate>, CoreError> {
    // Breaking ties by rowid lets SQLite apply LIMIT during the sort.
    let sql = if tag_filter_lower.is_some() {
        "WITH top_hits AS MATERIALIZED (
            SELECT rowid AS chunk_id, rank
            FROM fts_chunks
            WHERE fts_chunks MATCH ?1
            ORDER BY rank, rowid
            LIMIT ?4
         )
         SELECT s.source_id, s.relative_path, s.title, s.revision,
                c.heading_path_json, c.start_byte, c.end_byte, c.start_line, c.end_line,
                c.raw_text, c.truncated, top_hits.rank
         FROM top_hits
         CROSS JOIN chunks c ON c.chunk_id = top_hits.chunk_id
         CROSS JOIN sources s ON s.source_id = c.source_id
         WHERE c.vault_id = ?2
           AND EXISTS (
               SELECT 1 FROM tags t
               WHERE t.source_id = s.source_id AND t.vault_id = ?2 AND t.tag_lower = ?3
           )
         ORDER BY top_hits.rank ASC"
    } else {
        "WITH top_hits AS MATERIALIZED (
            SELECT rowid AS chunk_id, rank
            FROM fts_chunks
            WHERE fts_chunks MATCH ?1
            ORDER BY rank, rowid
            LIMIT ?3
         )
         SELECT s.source_id, s.relative_path, s.title, s.revision,
                c.heading_path_json, c.start_byte, c.end_byte, c.start_line, c.end_line,
                c.raw_text, c.truncated, top_hits.rank
         FROM top_hits
         CROSS JOIN chunks c ON c.chunk_id = top_hits.chunk_id
         CROSS JOIN sources s ON s.source_id = c.source_id
         WHERE c.vault_id = ?2
         ORDER BY top_hits.rank ASC"
    };

    let mut stmt = conn.prepare(sql).map_err(map_index_sql_err)?;
    let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<Option<FtsCandidate>> {
        let sid_s: String = r.get(0)?;
        let rel: String = r.get(1)?;
        let title: String = r.get(2)?;
        let rev_s: String = r.get(3)?;
        let hp_json: String = r.get(4)?;
        let sb: i64 = r.get(5)?;
        let eb: i64 = r.get(6)?;
        let sl: i64 = r.get(7)?;
        let el: i64 = r.get(8)?;
        let raw_text: String = r.get(9)?;
        let trunc: i64 = r.get(10)?;
        let bm25_rank: f64 = r.get(11)?;

        let Ok(source_id) = SourceId::from_str(&sid_s) else {
            return Ok(None);
        };
        let Ok(revision) = SourceRevision::parse(rev_s) else {
            return Ok(None);
        };
        let heading_path: Vec<String> = serde_json::from_str(&hp_json).unwrap_or_default();
        Ok(Some(FtsCandidate {
            source_id,
            relative_path: rel,
            title,
            revision,
            heading_path,
            range: SourceRange {
                start_byte: sb.max(0) as usize,
                end_byte: eb.max(0) as usize,
                start_line: sl.max(1) as u32,
                end_line: el.max(1) as u32,
            },
            raw_text,
            chunk_truncated: trunc != 0,
            bm25_rank,
        }))
    };

    let mut out = Vec::new();
    if let Some(tf) = tag_filter_lower {
        let rows = stmt
            .query_map(
                params![fts_expr, vault_id, tf, max_candidates as i64],
                map_row,
            )
            .map_err(map_index_sql_err)?;
        for r in rows {
            if let Some(c) = r.map_err(map_index_sql_err)? {
                out.push(c);
            }
        }
    } else {
        let rows = stmt
            .query_map(params![fts_expr, vault_id, max_candidates as i64], map_row)
            .map_err(map_index_sql_err)?;
        for r in rows {
            if let Some(c) = r.map_err(map_index_sql_err)? {
                out.push(c);
            }
        }
    }
    Ok(out)
}

fn query_literal_fallback_candidates(
    conn: &Connection,
    vault_id: &str,
    raw_needle: &str,
    tag_filter_lower: Option<&str>,
    max_candidates: usize,
) -> Result<Vec<FtsCandidate>, CoreError> {
    let escaped = raw_needle
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    let like_pat = format!("%{escaped}%");

    let sql = if tag_filter_lower.is_some() {
        "SELECT s.source_id, s.relative_path, s.title, s.revision,
                c.heading_path_json, c.start_byte, c.end_byte, c.start_line, c.end_line,
                c.raw_text, c.truncated
         FROM chunks c
         JOIN sources s ON s.source_id = c.source_id
         WHERE c.vault_id = ?1
           AND c.raw_text LIKE ?2 ESCAPE '\\'
           AND EXISTS (
               SELECT 1 FROM tags t
               WHERE t.source_id = s.source_id AND t.vault_id = ?1 AND t.tag_lower = ?3
           )
         LIMIT ?4"
    } else {
        "SELECT s.source_id, s.relative_path, s.title, s.revision,
                c.heading_path_json, c.start_byte, c.end_byte, c.start_line, c.end_line,
                c.raw_text, c.truncated
         FROM chunks c
         JOIN sources s ON s.source_id = c.source_id
         WHERE c.vault_id = ?1
           AND c.raw_text LIKE ?2 ESCAPE '\\'
         LIMIT ?3"
    };

    let mut stmt = conn.prepare(sql).map_err(map_index_sql_err)?;
    let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<Option<FtsCandidate>> {
        let sid_s: String = r.get(0)?;
        let rel: String = r.get(1)?;
        let title: String = r.get(2)?;
        let rev_s: String = r.get(3)?;
        let hp_json: String = r.get(4)?;
        let Ok(source_id) = SourceId::from_str(&sid_s) else {
            return Ok(None);
        };
        let Ok(revision) = SourceRevision::parse(rev_s) else {
            return Ok(None);
        };
        Ok(Some(FtsCandidate {
            source_id,
            relative_path: rel,
            title,
            revision,
            heading_path: serde_json::from_str(&hp_json).unwrap_or_default(),
            range: SourceRange {
                start_byte: r.get::<_, i64>(5)?.max(0) as usize,
                end_byte: r.get::<_, i64>(6)?.max(0) as usize,
                start_line: r.get::<_, i64>(7)?.max(1) as u32,
                end_line: r.get::<_, i64>(8)?.max(1) as u32,
            },
            raw_text: r.get(9)?,
            chunk_truncated: r.get::<_, i64>(10)? != 0,
            bm25_rank: -1.0,
        }))
    };

    let mut out = Vec::new();
    if let Some(tf) = tag_filter_lower {
        let rows = stmt
            .query_map(
                params![vault_id, &like_pat, tf, max_candidates as i64],
                map_row,
            )
            .map_err(map_index_sql_err)?;
        for r in rows {
            if let Some(c) = r.map_err(map_index_sql_err)? {
                out.push(c);
            }
        }
    } else {
        let rows = stmt
            .query_map(params![vault_id, &like_pat, max_candidates as i64], map_row)
            .map_err(map_index_sql_err)?;
        for r in rows {
            if let Some(c) = r.map_err(map_index_sql_err)? {
                out.push(c);
            }
        }
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn search_by_tag_or_recent(
    conn: &Connection,
    req: &SearchNotesRequest,
    vault_id: &str,
    tag_filter_lower: Option<&str>,
    generation: IndexGeneration,
    freshness: IndexState,
    offset: usize,
    limit: usize,
) -> Result<SearchNotesResponse, CoreError> {
    let (total_hits, rows_data): (u64, Vec<(String, String, String, String)>) =
        if let Some(tf) = tag_filter_lower {
            let total: i64 = conn
                .query_row(
                    "SELECT COUNT(DISTINCT s.source_id)
                     FROM sources s
                     JOIN tags t ON t.source_id = s.source_id
                     WHERE s.vault_id = ?1 AND t.tag_lower = ?2",
                    params![vault_id, tf],
                    |r| r.get(0),
                )
                .map_err(map_index_sql_err)?;
            let mut stmt = conn
                .prepare(
                    "SELECT DISTINCT s.source_id, s.relative_path, s.title, s.revision
                     FROM sources s
                     JOIN tags t ON t.source_id = s.source_id
                     WHERE s.vault_id = ?1 AND t.tag_lower = ?2
                     ORDER BY s.relative_path ASC
                     LIMIT ?3 OFFSET ?4",
                )
                .map_err(map_index_sql_err)?;
            let mut list = Vec::new();
            let mapped = stmt
                .query_map(params![vault_id, tf, limit as i64, offset as i64], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                })
                .map_err(map_index_sql_err)?;
            for row in mapped {
                list.push(row.map_err(map_index_sql_err)?);
            }
            (total.max(0) as u64, list)
        } else {
            let total: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sources WHERE vault_id = ?1",
                    params![vault_id],
                    |r| r.get(0),
                )
                .map_err(map_index_sql_err)?;
            let mut stmt = conn
                .prepare(
                    "SELECT source_id, relative_path, title, revision
                     FROM sources
                     WHERE vault_id = ?1
                     ORDER BY relative_path ASC
                     LIMIT ?2 OFFSET ?3",
                )
                .map_err(map_index_sql_err)?;
            let mut list = Vec::new();
            let mapped = stmt
                .query_map(params![vault_id, limit as i64, offset as i64], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                })
                .map_err(map_index_sql_err)?;
            for row in mapped {
                list.push(row.map_err(map_index_sql_err)?);
            }
            (total.max(0) as u64, list)
        };

    let mut hits = Vec::with_capacity(rows_data.len());
    for (sid_s, rel, title, rev_s) in rows_data {
        if let (Ok(source_id), Ok(revision)) =
            (SourceId::from_str(&sid_s), SourceRevision::parse(rev_s))
        {
            hits.push(SearchHit {
                source_id,
                source_kind: "note".to_string(),
                title: title.clone(),
                display_source: rel.clone(),
                relative_path: rel,
                revision,
                heading_path: Vec::new(),
                range: SourceRange {
                    start_byte: 0,
                    end_byte: 0,
                    start_line: 1,
                    end_line: 1,
                },
                snippet: title,
                highlight_ranges: Vec::new(),
                score: 1.0,
                project_id: None,
                docpack_id: None,
                doc_version: None,
                freshness,
                truncated: false,
            });
        }
    }

    let has_more = (offset + hits.len()) < (total_hits as usize);
    let next_cursor = if has_more {
        Some(encode_search_cursor(
            req.vault_id,
            &req.query,
            tag_filter_lower,
            generation,
            offset + hits.len(),
        ))
    } else {
        None
    };

    Ok(SearchNotesResponse {
        vault_id: req.vault_id,
        query: req.query.clone(),
        index_generation: generation,
        freshness,
        total_hits,
        hits,
        next_cursor,
        truncated: has_more,
    })
}

fn resolve_extracted_link(
    conn: &Connection,
    vault_id: VaultId,
    vault_root: &Path,
    from_relative_path: &str,
    link: ExtractedLink,
) -> Result<ResolvedLink, CoreError> {
    if is_external_url(&link.raw_target) || is_external_url(&link.target_path) {
        return Ok(ResolvedLink {
            link,
            status: LinkResolutionStatus::External,
            resolved: None,
            candidates: Vec::new(),
            reason: None,
        });
    }

    let vid = vault_id.to_string();

    if link.target_path.is_empty() && link.target_heading.is_some() {
        if let Some(target) = lookup_source_by_exact_path(
            conn,
            &vid,
            from_relative_path,
            link.target_heading.as_deref(),
        )? {
            return Ok(ResolvedLink {
                link,
                status: LinkResolutionStatus::Resolved,
                resolved: Some(target),
                candidates: Vec::new(),
                reason: None,
            });
        }
        return Ok(ResolvedLink {
            link,
            status: LinkResolutionStatus::Unresolved,
            resolved: None,
            candidates: Vec::new(),
            reason: Some("current note is not yet indexed".to_string()),
        });
    }

    match link.kind {
        LinkKind::MarkdownLink | LinkKind::MarkdownImage => {
            let candidate_rel =
                match resolve_relative_path_from(from_relative_path, &link.target_path) {
                    Ok(rel) => rel,
                    Err(err) => {
                        return Ok(ResolvedLink {
                            link,
                            status: LinkResolutionStatus::Blocked,
                            resolved: None,
                            candidates: Vec::new(),
                            reason: Some(err.message),
                        });
                    }
                };

            if let Some(target) = lookup_source_with_md_fallback(
                conn,
                &vid,
                &candidate_rel,
                link.target_heading.as_deref(),
            )? {
                return Ok(ResolvedLink {
                    link,
                    status: LinkResolutionStatus::Resolved,
                    resolved: Some(target),
                    candidates: Vec::new(),
                    reason: None,
                });
            }

            if let Ok(abs) = resolve_within_vault(vault_root, &candidate_rel, true)
                && abs.is_file()
            {
                return Ok(ResolvedLink {
                    link,
                    status: LinkResolutionStatus::Resolved,
                    resolved: Some(ResolvedLinkTarget {
                        source_id: None,
                        relative_path: candidate_rel,
                        title: None,
                        heading_matched: None,
                        heading_line: None,
                    }),
                    candidates: Vec::new(),
                    reason: None,
                });
            }

            Ok(ResolvedLink {
                link,
                status: LinkResolutionStatus::Unresolved,
                resolved: None,
                candidates: Vec::new(),
                reason: Some(format!("target not found: {candidate_rel}")),
            })
        }
        LinkKind::WikiLink => {
            let cleaned_target = link.target_path.trim().replace('\\', "/");
            let trimmed = cleaned_target.trim_start_matches('/');
            if trimmed.is_empty() {
                return Ok(ResolvedLink {
                    link,
                    status: LinkResolutionStatus::Unresolved,
                    resolved: None,
                    candidates: Vec::new(),
                    reason: Some("empty wikilink target".to_string()),
                });
            }

            if trimmed.contains('/') {
                let validated = match validate_relative_path(trimmed, false) {
                    Ok(v) => v,
                    Err(err) => {
                        return Ok(ResolvedLink {
                            link,
                            status: LinkResolutionStatus::Blocked,
                            resolved: None,
                            candidates: Vec::new(),
                            reason: Some(err.message),
                        });
                    }
                };
                if let Some(target) = lookup_source_with_md_fallback(
                    conn,
                    &vid,
                    &validated,
                    link.target_heading.as_deref(),
                )? {
                    return Ok(ResolvedLink {
                        link,
                        status: LinkResolutionStatus::Resolved,
                        resolved: Some(target),
                        candidates: Vec::new(),
                        reason: None,
                    });
                }
                return Ok(ResolvedLink {
                    link,
                    status: LinkResolutionStatus::Unresolved,
                    resolved: None,
                    candidates: Vec::new(),
                    reason: Some(format!("note not found at path `{validated}`")),
                });
            }

            let key_lower = trimmed.to_lowercase();
            let candidates = lookup_sources_by_bare_name(
                conn,
                &vid,
                &key_lower,
                link.target_heading.as_deref(),
            )?;
            match candidates.len() {
                0 => Ok(ResolvedLink {
                    link,
                    status: LinkResolutionStatus::Unresolved,
                    resolved: None,
                    candidates: Vec::new(),
                    reason: Some(format!("no note named `{trimmed}`")),
                }),
                1 => Ok(ResolvedLink {
                    link,
                    status: LinkResolutionStatus::Resolved,
                    resolved: candidates.into_iter().next(),
                    candidates: Vec::new(),
                    reason: None,
                }),
                n => Ok(ResolvedLink {
                    link,
                    status: LinkResolutionStatus::Ambiguous,
                    resolved: None,
                    candidates,
                    reason: Some(format!(
                        "{n} notes match `[[{trimmed}]]`; explicit choice required"
                    )),
                }),
            }
        }
        LinkKind::WikiEmbed => {
            let trimmed = link.target_path.trim().replace('\\', "/");
            if let Ok(validated) = validate_relative_path(&trimmed, false) {
                if let Some(target) = lookup_source_with_md_fallback(conn, &vid, &validated, None)?
                {
                    return Ok(ResolvedLink {
                        link,
                        status: LinkResolutionStatus::Resolved,
                        resolved: Some(target),
                        candidates: Vec::new(),
                        reason: None,
                    });
                }
                let mut candidates_paths = Vec::new();
                if let Ok(rel_from) = resolve_relative_path_from(from_relative_path, &trimmed) {
                    candidates_paths.push(rel_from);
                }
                candidates_paths.push(validated.clone());
                if !validated.contains('/') {
                    candidates_paths.push(format!("assets/{validated}"));
                }
                for cand in candidates_paths {
                    if let Ok(abs) = resolve_within_vault(vault_root, &cand, true)
                        && abs.is_file()
                    {
                        return Ok(ResolvedLink {
                            link,
                            status: LinkResolutionStatus::Resolved,
                            resolved: Some(ResolvedLinkTarget {
                                source_id: None,
                                relative_path: cand,
                                title: None,
                                heading_matched: None,
                                heading_line: None,
                            }),
                            candidates: Vec::new(),
                            reason: None,
                        });
                    }
                }
            } else {
                return Ok(ResolvedLink {
                    link,
                    status: LinkResolutionStatus::Blocked,
                    resolved: None,
                    candidates: Vec::new(),
                    reason: Some("embed path violates vault boundary".to_string()),
                });
            }

            Ok(ResolvedLink {
                link,
                status: LinkResolutionStatus::Unresolved,
                resolved: None,
                candidates: Vec::new(),
                reason: Some(format!("embedded attachment not found: {trimmed}")),
            })
        }
    }
}

fn compute_backlinks(
    conn: &Connection,
    vault_id: VaultId,
    vault_root: &Path,
    target_source_id: SourceId,
) -> Result<Vec<BacklinkEntry>, CoreError> {
    let vid = vault_id.to_string();
    let tid = target_source_id.to_string();

    let target_row = conn
        .query_row(
            "SELECT relative_path, filename_lower, stem_lower FROM sources
             WHERE vault_id = ?1 AND source_id = ?2",
            params![&vid, &tid],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )
        .optional()
        .map_err(map_index_sql_err)?;

    let Some((target_rel, target_fname, target_stem)) = target_row else {
        return Ok(Vec::new());
    };
    let target_rel_lower = target_rel.to_lowercase();

    let mut stmt = conn
        .prepare(
            "SELECT l.source_id, s.relative_path, s.title, s.revision,
                    l.kind, l.raw_target, l.target_path, l.target_heading, l.alias,
                    l.start_byte, l.end_byte, l.start_line, l.end_line,
                    l.heading_path_json, l.snippet
             FROM links l
             JOIN sources s ON s.source_id = l.source_id
             WHERE l.vault_id = ?1 AND l.source_id != ?2
             ORDER BY s.relative_path ASC, l.start_line ASC",
        )
        .map_err(map_index_sql_err)?;

    let rows = stmt
        .query_map(params![&vid, &tid], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, Option<String>>(7)?,
                r.get::<_, Option<String>>(8)?,
                r.get::<_, i64>(9)?,
                r.get::<_, i64>(10)?,
                r.get::<_, i64>(11)?,
                r.get::<_, i64>(12)?,
                r.get::<_, String>(13)?,
                r.get::<_, String>(14)?,
            ))
        })
        .map_err(map_index_sql_err)?;

    let mut backlinks = Vec::new();
    for row in rows {
        let (
            src_sid_s,
            src_rel,
            src_title,
            src_rev_s,
            kind_s,
            raw_target,
            target_path,
            target_heading,
            alias,
            sb,
            eb,
            sl,
            el,
            hp_json,
            snippet,
        ) = row.map_err(map_index_sql_err)?;

        let tp_lower = target_path.to_lowercase();
        if tp_lower.is_empty() || is_external_url(&tp_lower) {
            continue;
        }
        if !tp_lower.contains(&target_stem)
            && !tp_lower.contains(&target_fname)
            && !target_rel_lower.ends_with(&tp_lower)
        {
            continue;
        }

        let range = SourceRange {
            start_byte: sb.max(0) as usize,
            end_byte: eb.max(0) as usize,
            start_line: sl.max(1) as u32,
            end_line: el.max(1) as u32,
        };
        let kind = str_to_link_kind(&kind_s);
        let extracted = ExtractedLink {
            kind,
            raw_target: raw_target.clone(),
            target_path,
            target_heading: target_heading.clone(),
            alias,
            range,
        };
        let resolved = resolve_extracted_link(conn, vault_id, vault_root, &src_rel, extracted)?;
        let points_to_target = resolved.status == LinkResolutionStatus::Resolved
            && resolved.resolved.as_ref().and_then(|t| t.source_id) == Some(target_source_id);

        if points_to_target
            && let (Ok(source_id), Ok(source_revision)) = (
                SourceId::from_str(&src_sid_s),
                SourceRevision::parse(src_rev_s),
            )
        {
            backlinks.push(BacklinkEntry {
                source_id,
                source_relative_path: src_rel,
                source_title: src_title,
                source_revision,
                kind,
                raw_target,
                target_heading,
                heading_path: serde_json::from_str(&hp_json).unwrap_or_default(),
                range,
                snippet,
            });
        }
    }

    Ok(backlinks)
}

fn lookup_source_with_md_fallback(
    conn: &Connection,
    vault_id: &str,
    rel_path: &str,
    heading: Option<&str>,
) -> Result<Option<ResolvedLinkTarget>, CoreError> {
    if let Some(hit) = lookup_source_by_exact_path(conn, vault_id, rel_path, heading)? {
        return Ok(Some(hit));
    }
    let lower = rel_path.to_ascii_lowercase();
    if !lower.ends_with(".md") && !lower.ends_with(".markdown") {
        if let Some(hit) =
            lookup_source_by_exact_path(conn, vault_id, &format!("{rel_path}.md"), heading)?
        {
            return Ok(Some(hit));
        }
        if let Some(hit) =
            lookup_source_by_exact_path(conn, vault_id, &format!("{rel_path}.markdown"), heading)?
        {
            return Ok(Some(hit));
        }
    }
    Ok(None)
}

fn lookup_source_by_exact_path(
    conn: &Connection,
    vault_id: &str,
    rel_path: &str,
    heading: Option<&str>,
) -> Result<Option<ResolvedLinkTarget>, CoreError> {
    let row = conn
        .query_row(
            "SELECT source_id, relative_path, title FROM sources
             WHERE vault_id = ?1 AND LOWER(relative_path) = LOWER(?2)
             LIMIT 1",
            params![vault_id, rel_path],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )
        .optional()
        .map_err(map_index_sql_err)?;

    let Some((sid_s, rel, title)) = row else {
        return Ok(None);
    };
    let source_id = SourceId::from_str(&sid_s)?;
    let (heading_matched, heading_line) = resolve_heading_anchor(conn, &sid_s, heading)?;

    Ok(Some(ResolvedLinkTarget {
        source_id: Some(source_id),
        relative_path: rel,
        title: Some(title),
        heading_matched,
        heading_line,
    }))
}

fn lookup_sources_by_bare_name(
    conn: &Connection,
    vault_id: &str,
    name_lower: &str,
    heading: Option<&str>,
) -> Result<Vec<ResolvedLinkTarget>, CoreError> {
    let mut stmt = conn
        .prepare(
            "SELECT source_id, relative_path, title FROM sources
             WHERE vault_id = ?1 AND (stem_lower = ?2 OR filename_lower = ?2)
             ORDER BY relative_path ASC",
        )
        .map_err(map_index_sql_err)?;
    let rows = stmt
        .query_map(params![vault_id, name_lower], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .map_err(map_index_sql_err)?;

    let mut out = Vec::new();
    for row in rows {
        let (sid_s, rel, title) = row.map_err(map_index_sql_err)?;
        let source_id = SourceId::from_str(&sid_s)?;
        let (heading_matched, heading_line) = resolve_heading_anchor(conn, &sid_s, heading)?;
        out.push(ResolvedLinkTarget {
            source_id: Some(source_id),
            relative_path: rel,
            title: Some(title),
            heading_matched,
            heading_line,
        });
    }
    Ok(out)
}

fn resolve_heading_anchor(
    conn: &Connection,
    source_id: &str,
    heading: Option<&str>,
) -> Result<(Option<bool>, Option<u32>), CoreError> {
    let Some(h) = heading.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok((None, None));
    };
    let wanted_slug = slugify_heading(h);
    let wanted_lower = h.to_lowercase();

    let mut stmt = conn
        .prepare(
            "SELECT text, slug, start_line FROM headings WHERE source_id = ?1 ORDER BY ordinal ASC",
        )
        .map_err(map_index_sql_err)?;
    let rows = stmt
        .query_map(params![source_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })
        .map_err(map_index_sql_err)?;

    for row in rows {
        let (text, slug, line) = row.map_err(map_index_sql_err)?;
        if text.to_lowercase() == wanted_lower || (!wanted_slug.is_empty() && slug == wanted_slug) {
            return Ok((Some(true), Some(line.max(1) as u32)));
        }
    }
    Ok((Some(false), None))
}

fn lookup_in_memory_path_with_md(
    by_path_lower: &HashMap<String, usize>,
    rel_path: &str,
) -> Option<usize> {
    let lower = rel_path.to_lowercase();
    if let Some(&idx) = by_path_lower.get(&lower) {
        return Some(idx);
    }
    if !lower.ends_with(".md") && !lower.ends_with(".markdown") {
        if let Some(&idx) = by_path_lower.get(&format!("{lower}.md")) {
            return Some(idx);
        }
        if let Some(&idx) = by_path_lower.get(&format!("{lower}.markdown")) {
            return Some(idx);
        }
    }
    None
}

fn strip_markdown_extension(name: &str) -> &str {
    name.strip_suffix(".md")
        .or_else(|| name.strip_suffix(".MD"))
        .or_else(|| name.strip_suffix(".markdown"))
        .or_else(|| name.strip_suffix(".MARKDOWN"))
        .filter(|stem| !stem.is_empty())
        .unwrap_or(name)
}

fn ensure_markdown_extension(path: &str) -> String {
    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".md") || lower.ends_with(".markdown") {
        path.to_string()
    } else {
        format!("{path}.md")
    }
}

fn looks_like_note_target(target: &str) -> bool {
    let filename = target.rsplit('/').next().unwrap_or(target);
    let Some((_, ext)) = filename.rsplit_once('.') else {
        return true;
    };
    let ext_lower = ext.to_ascii_lowercase();
    if ext_lower == "md" || ext_lower == "markdown" {
        return true;
    }
    !matches!(
        ext_lower.as_str(),
        "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "webp"
            | "bmp"
            | "svg"
            | "ico"
            | "pdf"
            | "mp3"
            | "mp4"
            | "wav"
            | "webm"
            | "zip"
            | "tar"
            | "gz"
            | "7z"
            | "rar"
            | "exe"
            | "dll"
            | "csv"
            | "json"
            | "toml"
            | "yaml"
            | "yml"
            | "xml"
            | "html"
            | "css"
            | "js"
            | "ts"
            | "rs"
            | "py"
            | "txt"
    )
}

fn resolve_relative_path_from(from_relative_path: &str, target: &str) -> Result<String, CoreError> {
    let normalized_target = target.trim().replace('\\', "/");
    if normalized_target.is_empty() {
        return Err(CoreError::new(
            ErrorCode::InvalidPath,
            "empty relative link target",
        ));
    }
    if normalized_target.starts_with('/') {
        return validate_relative_path(normalized_target.trim_start_matches('/'), false);
    }

    let clean_from = validate_relative_path(from_relative_path, true)?;
    let mut parts: Vec<String> = clean_from
        .split('/')
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect();
    if !parts.is_empty() {
        parts.pop();
    }
    for seg in normalized_target.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    return Err(CoreError::new(
                        ErrorCode::PermissionDenied,
                        "relative link escapes authorized vault boundary",
                    ));
                }
            }
            other => parts.push(other.to_string()),
        }
    }
    validate_relative_path(&parts.join("/"), false)
}

fn encode_search_cursor(
    vault_id: VaultId,
    query: &str,
    tag_filter_lower: Option<&str>,
    generation: IndexGeneration,
    offset: usize,
) -> String {
    let tag = compute_cursor_mac(vault_id, query, tag_filter_lower, generation, offset);
    format!("v1:{vault_id}:{}:{offset}:{tag}", generation.value())
}

fn verify_search_cursor(
    cursor: &str,
    expected_vault: VaultId,
    query: &str,
    tag_filter_lower: Option<&str>,
    current_generation: IndexGeneration,
) -> Result<usize, CoreError> {
    let parts: Vec<&str> = cursor.split(':').collect();
    if parts.len() != 5 || parts[0] != "v1" {
        return Err(CoreError::new(
            ErrorCode::InvalidPath,
            "malformed search cursor; please re-run search",
        ));
    }
    let cursor_vault = VaultId::from_str(parts[1]).map_err(|_| {
        CoreError::new(
            ErrorCode::PermissionDenied,
            "invalid vault binding in search cursor",
        )
    })?;
    if cursor_vault != expected_vault {
        return Err(CoreError::new(
            ErrorCode::PermissionDenied,
            "search cursor is bound to a different vault and cannot be reused across scopes",
        ));
    }
    let cursor_gen: u64 = parts[2].parse().map_err(|_| {
        CoreError::new(
            ErrorCode::InvalidPath,
            "invalid generation in search cursor",
        )
    })?;
    let offset: usize = parts[3]
        .parse()
        .map_err(|_| CoreError::new(ErrorCode::InvalidPath, "invalid offset in search cursor"))?;

    if cursor_gen != current_generation.value() {
        return Err(CoreError::new(
            ErrorCode::StaleRevision,
            format!(
                "search cursor expired (cursor gen {cursor_gen}, current index gen {}); please re-run search",
                current_generation.value()
            ),
        ));
    }

    let expected_mac = compute_cursor_mac(
        expected_vault,
        query,
        tag_filter_lower,
        current_generation,
        offset,
    );
    if parts[4] != expected_mac {
        return Err(CoreError::new(
            ErrorCode::PermissionDenied,
            "search cursor scope mismatch (query or filter changed); please re-run search",
        ));
    }

    Ok(offset)
}

fn compute_cursor_mac(
    vault_id: VaultId,
    query: &str,
    tag_filter_lower: Option<&str>,
    generation: IndexGeneration,
    offset: usize,
) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"weftleaf-search-cursor-v1\0");
    hasher.update(vault_id.to_string().as_bytes());
    hasher.update(b"\0");
    hasher.update(query.trim().as_bytes());
    hasher.update(b"\0");
    if let Some(tf) = tag_filter_lower {
        hasher.update(tf.as_bytes());
    }
    hasher.update(b"\0");
    hasher.update(&generation.value().to_le_bytes());
    hasher.update(&(offset as u64).to_le_bytes());
    hasher.finalize().to_hex()[..16].to_string()
}

pub fn prepare_source_payload(
    vault_id: VaultId,
    relative_path: String,
    revision: SourceRevision,
    file_size: u64,
    modified_at_ms: Option<i64>,
    parsed: weftleaf_core::markdown::ParsedMarkdown,
) -> PreparedSourcePayload {
    let filename = relative_path
        .rsplit('/')
        .next()
        .unwrap_or(&relative_path)
        .to_string();
    let filename_lower = filename.to_lowercase();
    let stem = filename
        .strip_suffix(".md")
        .or_else(|| filename.strip_suffix(".MD"))
        .or_else(|| filename.strip_suffix(".markdown"))
        .or_else(|| filename.strip_suffix(".MARKDOWN"))
        .unwrap_or(&filename)
        .to_string();
    let stem_lower = stem.to_lowercase();

    let title = parsed.inferred_title.unwrap_or_else(|| stem.clone());
    let title_tokens = tokenize_for_index(&title);
    let path_tokens = tokenize_for_index(&relative_path);

    let heading_path_jsons: Vec<String> = parsed
        .headings
        .iter()
        .map(|h| serde_json::to_string(&h.heading_path).unwrap_or_else(|_| "[]".into()))
        .collect();
    let link_heading_path_jsons: Vec<String> = parsed
        .links
        .iter()
        .map(|l| serde_json::to_string(&l.heading_path).unwrap_or_else(|_| "[]".into()))
        .collect();
    let tags_lower: Vec<(String, String)> = parsed
        .tags
        .iter()
        .map(|t| (t.clone(), t.to_lowercase()))
        .collect();
    let tag_fts_tokens = join_tag_fts_tokens(&parsed.tags);

    let mut last_hp: Option<Vec<String>> = None;
    let mut last_hp_json = String::from("[]");
    let mut last_hp_tokens = String::new();

    let chunks = parsed
        .chunks
        .into_iter()
        .map(|chunk| {
            let (heading_path_json, heading_tokens) =
                if last_hp.as_ref() == Some(&chunk.heading_path) {
                    (last_hp_json.clone(), last_hp_tokens.clone())
                } else {
                    let json =
                        serde_json::to_string(&chunk.heading_path).unwrap_or_else(|_| "[]".into());
                    let tokens = if chunk.heading_path.is_empty() {
                        String::new()
                    } else {
                        tokenize_for_index(&chunk.heading_path.join(" "))
                    };
                    last_hp = Some(chunk.heading_path.clone());
                    last_hp_json = json.clone();
                    last_hp_tokens = tokens.clone();
                    (json, tokens)
                };
            let symbol_tokens = extract_symbol_tokens(&chunk.raw_text);
            let body_tokens = tokenize_for_index(&chunk.raw_text);
            PreparedChunk {
                chunk,
                heading_path_json,
                heading_tokens,
                symbol_tokens,
                body_tokens,
            }
        })
        .collect();

    PreparedSourcePayload {
        vault_id,
        relative_path,
        filename_lower,
        stem_lower,
        title,
        title_tokens,
        path_tokens,
        revision,
        file_size,
        modified_at_ms,
        headings: parsed.headings,
        heading_path_jsons,
        tags: parsed.tags,
        tags_lower,
        tag_fts_tokens,
        links: parsed.links,
        link_heading_path_jsons,
        chunks,
    }
}

pub fn prepare_source_index(
    vault_id: VaultId,
    source_id: SourceId,
    relative_path: String,
    revision: SourceRevision,
    file_size: u64,
    modified_at_ms: Option<i64>,
    parsed: weftleaf_core::markdown::ParsedMarkdown,
) -> PreparedSourceIndex {
    prepare_source_payload(
        vault_id,
        relative_path,
        revision,
        file_size,
        modified_at_ms,
        parsed,
    )
    .attach_source_id(source_id)
}

fn open_and_init_writer(db_path: &Path) -> Result<(Connection, Option<String>), CoreError> {
    let conn = Connection::open(db_path).map_err(map_index_sql_err)?;
    configure_writer_connection(&conn)?;

    let has_meta: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='index_meta')",
            [],
            |r| r.get::<_, i64>(0).map(|v| v != 0),
        )
        .map_err(map_index_sql_err)?;

    if has_meta {
        let schema_v: Option<String> = conn
            .query_row(
                "SELECT value FROM index_meta WHERE key = 'schema_version'",
                [],
                |r| r.get(0),
            )
            .optional()
            .map_err(map_index_sql_err)?;
        let parser_v: Option<String> = conn
            .query_row(
                "SELECT value FROM index_meta WHERE key = 'parser_version'",
                [],
                |r| r.get(0),
            )
            .optional()
            .map_err(map_index_sql_err)?;

        let matches = schema_v.as_deref() == Some(&INDEX_SCHEMA_VERSION.to_string())
            && parser_v.as_deref() == Some(&INDEX_PARSER_VERSION.to_string());
        if matches && verify_fts5_table(&conn).is_ok() {
            return Ok((conn, None));
        }

        drop(conn);
        remove_sqlite_files(db_path);
        let fresh = Connection::open(db_path).map_err(map_index_sql_err)?;
        configure_writer_connection(&fresh)?;
        create_index_schema(&fresh)?;
        return Ok((
            fresh,
            Some(format!(
                "derived index.sqlite upgraded to schema v{INDEX_SCHEMA_VERSION}/parser v{INDEX_PARSER_VERSION}; rebuild triggered"
            )),
        ));
    }

    create_index_schema(&conn)?;
    Ok((conn, None))
}

fn configure_writer_connection(conn: &Connection) -> Result<(), CoreError> {
    conn.execute_batch(
        "PRAGMA page_size = 8192;
         PRAGMA foreign_keys = ON;
         PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA busy_timeout = 5000;
         PRAGMA cache_size = -4096;",
    )
    .map_err(map_index_sql_err)?;

    // Keep automatic WAL checkpoints at the same byte interval for old and new indexes.
    let page_size: u32 = conn
        .query_row("PRAGMA page_size", [], |r| r.get(0))
        .map_err(map_index_sql_err)?;
    conn.pragma_update(None, "wal_autocheckpoint", 4_096_000 / page_size)
        .map_err(map_index_sql_err)?;

    let fk: i64 = conn
        .query_row("PRAGMA foreign_keys;", [], |r| r.get(0))
        .map_err(map_index_sql_err)?;
    if fk != 1 {
        return Err(CoreError::new(
            ErrorCode::IndexUnavailable,
            "index.sqlite failed to enable foreign_keys pragma",
        ));
    }
    Ok(())
}

fn configure_reader_connection(conn: &Connection) -> Result<(), CoreError> {
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;
         PRAGMA cache_size = -4096;",
    )
    .map_err(map_index_sql_err)?;
    Ok(())
}

fn create_index_schema(conn: &Connection) -> Result<(), CoreError> {
    let tx = conn.unchecked_transaction().map_err(map_index_sql_err)?;
    tx.execute_batch(
        "CREATE TABLE index_meta (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );

        CREATE TABLE sources (
            source_id TEXT PRIMARY KEY,
            vault_id TEXT NOT NULL,
            relative_path TEXT NOT NULL,
            filename_lower TEXT NOT NULL,
            stem_lower TEXT NOT NULL,
            title TEXT NOT NULL,
            revision TEXT NOT NULL,
            file_size INTEGER NOT NULL,
            modified_at_ms INTEGER,
            indexed_at_ms INTEGER NOT NULL,
            UNIQUE(vault_id, relative_path)
        );

        CREATE TABLE chunks (
            chunk_id INTEGER PRIMARY KEY AUTOINCREMENT,
            source_id TEXT NOT NULL REFERENCES sources(source_id) ON DELETE CASCADE,
            vault_id TEXT NOT NULL,
            chunk_index INTEGER NOT NULL,
            kind TEXT NOT NULL,
            heading_path_json TEXT NOT NULL,
            start_byte INTEGER NOT NULL,
            end_byte INTEGER NOT NULL,
            start_line INTEGER NOT NULL,
            end_line INTEGER NOT NULL,
            raw_text TEXT NOT NULL,
            truncated INTEGER NOT NULL DEFAULT 0
        );

        CREATE TABLE headings (
            heading_id INTEGER PRIMARY KEY AUTOINCREMENT,
            source_id TEXT NOT NULL REFERENCES sources(source_id) ON DELETE CASCADE,
            vault_id TEXT NOT NULL,
            ordinal INTEGER NOT NULL,
            level INTEGER NOT NULL,
            text TEXT NOT NULL,
            slug TEXT NOT NULL,
            heading_path_json TEXT NOT NULL,
            start_byte INTEGER NOT NULL,
            end_byte INTEGER NOT NULL,
            start_line INTEGER NOT NULL,
            end_line INTEGER NOT NULL
        );

        CREATE TABLE tags (
            tag_id INTEGER PRIMARY KEY AUTOINCREMENT,
            source_id TEXT NOT NULL REFERENCES sources(source_id) ON DELETE CASCADE,
            vault_id TEXT NOT NULL,
            tag TEXT NOT NULL,
            tag_lower TEXT NOT NULL,
            UNIQUE(source_id, tag_lower)
        );

        CREATE TABLE links (
            link_id INTEGER PRIMARY KEY AUTOINCREMENT,
            source_id TEXT NOT NULL REFERENCES sources(source_id) ON DELETE CASCADE,
            vault_id TEXT NOT NULL,
            kind TEXT NOT NULL,
            raw_target TEXT NOT NULL,
            target_path TEXT NOT NULL,
            target_heading TEXT,
            alias TEXT,
            start_byte INTEGER NOT NULL,
            end_byte INTEGER NOT NULL,
            start_line INTEGER NOT NULL,
            end_line INTEGER NOT NULL,
            heading_path_json TEXT NOT NULL,
            snippet TEXT NOT NULL
        );

        CREATE VIRTUAL TABLE fts_chunks USING fts5(
            vault_tok,
            tag_tokens,
            title_tokens,
            path_tokens,
            heading_tokens,
            symbol_tokens,
            body_tokens,
            content='',
            contentless_delete=1,
            detail=column,
            tokenize = 'ascii tokenchars ''_'''
        );

        INSERT INTO fts_chunks(fts_chunks, rank)
        VALUES('rank', 'bm25(0.0, 0.0, 8.0, 6.0, 4.0, 5.0, 1.0)');

        CREATE TABLE index_jobs (
            job_id TEXT PRIMARY KEY,
            vault_id TEXT NOT NULL,
            kind TEXT NOT NULL,
            status TEXT NOT NULL,
            processed INTEGER NOT NULL,
            failed INTEGER NOT NULL,
            started_at_ms INTEGER NOT NULL,
            finished_at_ms INTEGER,
            error_message TEXT
        );

        CREATE INDEX idx_sources_vault_path ON sources(vault_id, relative_path);
        CREATE INDEX idx_sources_vault_stem ON sources(vault_id, stem_lower);
        CREATE INDEX idx_sources_vault_filename ON sources(vault_id, filename_lower);
        CREATE INDEX idx_chunks_source ON chunks(source_id);
        CREATE INDEX idx_chunks_vault ON chunks(vault_id);
        CREATE INDEX idx_headings_source ON headings(source_id, ordinal);
        CREATE INDEX idx_headings_vault ON headings(vault_id);
        CREATE INDEX idx_tags_vault_tag ON tags(vault_id, tag_lower);
        CREATE INDEX idx_links_vault ON links(vault_id);
        CREATE INDEX idx_links_source ON links(source_id);",
    )
    .map_err(map_index_sql_err)?;

    tx.execute(
        "INSERT INTO index_meta (key, value) VALUES ('schema_version', ?1)",
        params![INDEX_SCHEMA_VERSION.to_string()],
    )
    .map_err(map_index_sql_err)?;
    tx.execute(
        "INSERT INTO index_meta (key, value) VALUES ('parser_version', ?1)",
        params![INDEX_PARSER_VERSION.to_string()],
    )
    .map_err(map_index_sql_err)?;
    tx.execute(
        "INSERT INTO index_meta (key, value) VALUES ('generation', '0')",
        [],
    )
    .map_err(map_index_sql_err)?;

    tx.commit().map_err(map_index_sql_err)?;
    verify_fts5_table(conn)?;
    Ok(())
}

fn verify_fts5_table(conn: &Connection) -> Result<(), CoreError> {
    let _: i64 = conn
        .query_row("SELECT COUNT(*) FROM fts_chunks", [], |r| r.get(0))
        .map_err(map_index_sql_err)?;
    Ok(())
}

fn has_other_vaults(conn: &Connection, vault_id: &str) -> Result<bool, CoreError> {
    // Two index seeks also bound the common case where every source is in this vault.
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sources WHERE vault_id < ?1)
             OR EXISTS(SELECT 1 FROM sources WHERE vault_id > ?1)",
        [vault_id],
        |r| r.get(0),
    )
    .map_err(map_index_sql_err)
}

fn read_generation(conn: &Connection) -> Result<IndexGeneration, CoreError> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT value FROM index_meta WHERE key = 'generation'",
            [],
            |r| r.get(0),
        )
        .optional()
        .map_err(map_index_sql_err)?;
    let v = raw.and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    Ok(IndexGeneration::new(v))
}

fn bump_generation(tx: &rusqlite::Transaction<'_>) -> Result<IndexGeneration, CoreError> {
    let cur = read_generation(tx)?;
    let next = cur.next();
    tx.execute(
        "INSERT INTO index_meta (key, value) VALUES ('generation', ?1)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![next.value().to_string()],
    )
    .map_err(map_index_sql_err)?;
    Ok(next)
}

fn remove_sqlite_files(db_path: &Path) {
    let _ = std::fs::remove_file(db_path);
    let mut wal = db_path.as_os_str().to_os_string();
    wal.push("-wal");
    let _ = std::fs::remove_file(wal);
    let mut shm = db_path.as_os_str().to_os_string();
    shm.push("-shm");
    let _ = std::fs::remove_file(shm);
}

fn vault_fts_token(vault_id: VaultId) -> String {
    format!("v_{}", vault_id.as_uuid().simple())
}

fn tag_fts_token(tag_lower: &str) -> String {
    let hash = blake3::hash(tag_lower.as_bytes());
    let hex = hash.to_hex();
    format!("tg_{}", &hex.as_str()[..16])
}

fn join_tag_fts_tokens(tags: &[String]) -> String {
    if tags.is_empty() {
        return String::new();
    }
    let mut seen = HashSet::with_capacity(tags.len());
    let mut out = String::with_capacity(tags.len() * 20);
    for t in tags {
        let lower = t.to_lowercase();
        if seen.insert(lower.clone()) {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(&tag_fts_token(&lower));
        }
    }
    out
}

fn link_kind_to_str(kind: LinkKind) -> &'static str {
    match kind {
        LinkKind::WikiLink => "wiki_link",
        LinkKind::WikiEmbed => "wiki_embed",
        LinkKind::MarkdownLink => "markdown_link",
        LinkKind::MarkdownImage => "markdown_image",
    }
}

fn str_to_link_kind(s: &str) -> LinkKind {
    match s {
        "wiki_embed" => LinkKind::WikiEmbed,
        "markdown_link" => LinkKind::MarkdownLink,
        "markdown_image" => LinkKind::MarkdownImage,
        _ => LinkKind::WikiLink,
    }
}

fn map_index_sql_err(err: rusqlite::Error) -> CoreError {
    CoreError::new(
        ErrorCode::IndexUnavailable,
        format!("derived index database error: {err}"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use weftleaf_core::markdown::parse_markdown;

    #[test]
    fn reopening_an_existing_index_preserves_its_generation_and_page_size() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("index.sqlite");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch("PRAGMA page_size = 4096").unwrap();
        create_index_schema(&conn).unwrap();
        conn.execute(
            "UPDATE index_meta SET value = '7' WHERE key = 'generation'",
            [],
        )
        .unwrap();
        drop(conn);

        let index = IndexDb::open(&path).unwrap();
        let conn = index.lock_writer().unwrap();
        assert_eq!(read_generation(&conn).unwrap().value(), 7);
        let page_size: u32 = conn
            .query_row("PRAGMA page_size", [], |r| r.get(0))
            .unwrap();
        assert_eq!(page_size, 4096);
    }

    #[test]
    fn fts_candidate_limit_keeps_first_chunks_with_equal_rank() {
        let dir = tempfile::tempdir().unwrap();
        let index = IndexDb::open(&dir.path().join("index.sqlite")).unwrap();
        let vault_id = VaultId::new();
        let text = "---\ntags: [rust]\n---\n\n索引\n";
        let batch = ["z.md", "a.md", "b.md"].map(|path| {
            prepare_source_index(
                vault_id,
                SourceId::new(),
                path.into(),
                SourceRevision::from_bytes(text.as_bytes()),
                text.len() as u64,
                None,
                parse_markdown(text),
            )
        });
        index.upsert_source_batch(&batch).unwrap();

        let conn = index.lock_reader().unwrap();
        let tagged_query = format!("tag_tokens : \"{}\" \"索引\"", tag_fts_token("rust"));
        for (query, tag_filter) in [("\"索引\"", None), (tagged_query.as_str(), Some("rust"))] {
            let candidates =
                query_fts_candidates(&conn, &vault_id.to_string(), query, tag_filter, 2).unwrap();
            let paths: Vec<_> = candidates
                .iter()
                .map(|c| c.relative_path.as_str())
                .collect();
            assert_eq!(paths, ["z.md", "a.md"]);
        }
    }
}

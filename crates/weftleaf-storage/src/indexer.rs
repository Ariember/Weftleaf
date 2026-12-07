//! Incremental vault scanner, rebuildable derived indexer, and source revision verifier
//! implementing `VaultIndexPort` (spec sections 10.3, 11.2, 11.5, 20.1–20.3).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Instant, UNIX_EPOCH};

use tracing::{info, warn};
use weftleaf_core::markdown::{parse_markdown_bytes, slugify_heading};
use weftleaf_core::{
    BacklinkEntry, CoreError, ErrorCode, IndexRebuildReport, IndexState, IndexStatus,
    LocateSourceRequest, LocateSourceResponse, NoteMetadata, QuickOpenItem, QuickOpenRequest,
    READ_ONLY_HARD_MAX_BYTES, ResolveLinkRequest, ResolvedLink, SearchNotesRequest,
    SearchNotesResponse, SourceId, SourceRevision, TagSummary, VaultGraph, VaultGraphRequest,
    VaultId, VaultIndexPort,
};

use crate::index_db::{
    IndexDb, PreparedSourceIndex, PreparedSourcePayload, prepare_source_payload,
};
use crate::path_security::{
    is_reparse_or_symlink, path_is_within_root, resolve_within_canonical_vault,
    resolve_within_vault, strip_verbatim_prefix, validate_relative_path,
};
use crate::state_db::{StateDb, now_unix_ms};

const INDEX_BATCH_SIZE: usize = 256;
const INDEX_BATCH_MAX_BYTES: usize = 4 * 1024 * 1024;
const PARALLEL_SCAN_MIN_FILES: usize = 32;
const WORKER_SLICE_SIZE: usize = 16;

const EXCLUDED_DIRS: &[&str] = &[
    ".git",
    ".weftleaf",
    ".obsidian",
    "node_modules",
    "target",
    ".venv",
    "__pycache__",
];

#[derive(Debug, Clone)]
struct VaultRuntimeState {
    state: IndexState,
    active_jobs: u64,
    last_error: Option<String>,
}

impl Default for VaultRuntimeState {
    fn default() -> Self {
        Self {
            state: IndexState::Stale,
            active_jobs: 0,
            last_error: None,
        }
    }
}

/// Implements `VaultIndexPort` over `profile/index.sqlite` while referencing `state.sqlite`
/// only for authorized vault roots and stable `SourceId` mappings.
pub struct LocalVaultIndex {
    state_db: Arc<StateDb>,
    index_db: Arc<IndexDb>,
    runtime: RwLock<HashMap<VaultId, VaultRuntimeState>>,
    vault_index_gates: Mutex<HashMap<VaultId, Arc<RwLock<()>>>>,
    /// Monotonic per-path write generation guard so stale background scan reads NEVER overwrite
    /// newer single-path save updates (spec section 11.2 step 4).
    path_gen_seq: AtomicU64,
    path_latest_gen: Mutex<HashMap<(VaultId, String), u64>>,
}

impl LocalVaultIndex {
    pub fn open(state_db: Arc<StateDb>, index_db_path: &Path) -> Result<Self, CoreError> {
        let index_db = Arc::new(IndexDb::open(index_db_path)?);
        Ok(Self {
            state_db,
            index_db,
            runtime: RwLock::new(HashMap::new()),
            vault_index_gates: Mutex::new(HashMap::new()),
            path_gen_seq: AtomicU64::new(1),
            path_latest_gen: Mutex::new(HashMap::new()),
        })
    }

    pub fn startup_warnings(&self) -> Vec<String> {
        self.index_db.startup_warnings()
    }

    fn vault_index_gate(&self, vault_id: VaultId) -> Result<Arc<RwLock<()>>, CoreError> {
        let mut gates = self
            .vault_index_gates
            .lock()
            .map_err(|_| CoreError::new(ErrorCode::Internal, "vault index gate map poisoned"))?;
        Ok(Arc::clone(gates.entry(vault_id).or_default()))
    }

    pub fn index_source_id(&self, vault_id: VaultId, source_id: SourceId) -> Result<(), CoreError> {
        let relative_path = self.source_relative_path(vault_id, source_id)?;
        self.index_single_path(vault_id, &relative_path)
    }

    pub fn source_relative_path(
        &self,
        vault_id: VaultId,
        source_id: SourceId,
    ) -> Result<String, CoreError> {
        Ok(self
            .state_db
            .get_source_identity(vault_id, source_id)?
            .relative_path)
    }

    pub fn mark_vault_stale(&self, vault_id: VaultId) {
        if let Ok(mut guard) = self.runtime.write() {
            let entry = guard.entry(vault_id).or_default();
            if entry.active_jobs == 0 {
                entry.state = IndexState::Stale;
            }
        }
    }

    /// Removes derived index entries and runtime state for a vault being unregistered.
    pub fn clear_vault_index(&self, vault_id: VaultId) -> Result<(), CoreError> {
        let gate = self.vault_index_gate(vault_id)?;
        let _exclusive = gate
            .write()
            .map_err(|_| CoreError::new(ErrorCode::Internal, "vault index gate poisoned"))?;
        let _ = self.index_db.clear_vault(vault_id)?;
        if let Ok(mut guard) = self.runtime.write() {
            guard.remove(&vault_id);
        }
        if let Ok(mut guard) = self.path_latest_gen.lock() {
            guard.retain(|(vid, _), _| *vid != vault_id);
        }
        Ok(())
    }

    fn begin_job(&self, vault_id: VaultId) {
        if let Ok(mut guard) = self.runtime.write() {
            let entry = guard.entry(vault_id).or_default();
            entry.active_jobs = entry.active_jobs.saturating_add(1);
            entry.state = IndexState::Indexing;
        }
    }

    fn finish_job(&self, vault_id: VaultId, err: Option<String>) {
        if let Ok(mut guard) = self.runtime.write() {
            let entry = guard.entry(vault_id).or_default();
            entry.active_jobs = entry.active_jobs.saturating_sub(1);
            if let Some(msg) = err {
                entry.last_error = Some(msg);
                if entry.active_jobs == 0 {
                    entry.state = IndexState::Stale;
                }
            } else {
                entry.last_error = None;
                if entry.active_jobs == 0 {
                    entry.state = IndexState::Ready;
                }
            }
        }
    }

    fn current_vault_state(&self, vault_id: Option<VaultId>) -> (IndexState, u64, Option<String>) {
        let Ok(guard) = self.runtime.read() else {
            return (
                IndexState::Unavailable,
                0,
                Some("index runtime lock poisoned".into()),
            );
        };
        if let Some(vid) = vault_id {
            if let Some(rt) = guard.get(&vid) {
                return (rt.state, rt.active_jobs, rt.last_error.clone());
            }
            return (IndexState::Stale, 0, None);
        }

        if guard.is_empty() {
            // No vault opened yet in this daemon session; index DB itself is ready.
            return (IndexState::Ready, 0, None);
        }

        let mut total_jobs = 0u64;
        let mut any_stale = false;
        let mut last_err = None;
        for rt in guard.values() {
            total_jobs = total_jobs.saturating_add(rt.active_jobs);
            if rt.state == IndexState::Stale {
                any_stale = true;
            }
            if rt.last_error.is_some() {
                last_err = rt.last_error.clone();
            }
        }
        let state = if total_jobs > 0 {
            IndexState::Indexing
        } else if any_stale {
            IndexState::Stale
        } else {
            IndexState::Ready
        };
        (state, total_jobs, last_err)
    }

    fn claim_path_generation(
        &self,
        vault_id: VaultId,
        relative_path: &str,
    ) -> Result<u64, CoreError> {
        let mut map = self.path_latest_gen.lock().map_err(|_| {
            CoreError::new(ErrorCode::Internal, "index path generation lock poisoned")
        })?;
        let generation = self.path_gen_seq.fetch_add(1, Ordering::SeqCst);
        map.insert((vault_id, relative_path.to_lowercase()), generation);
        Ok(generation)
    }

    fn claim_path_generations_batch(
        &self,
        vault_id: VaultId,
        files: &[DiscoveredFile],
    ) -> Result<Vec<u64>, CoreError> {
        let mut map = self.path_latest_gen.lock().map_err(|_| {
            CoreError::new(ErrorCode::Internal, "index path generation lock poisoned")
        })?;
        let mut gens = Vec::with_capacity(files.len());
        let base = self
            .path_gen_seq
            .fetch_add(files.len() as u64, Ordering::SeqCst);
        for (offset, file) in files.iter().enumerate() {
            let generation = base + offset as u64;
            map.insert((vault_id, file.relative_path.to_lowercase()), generation);
            gens.push(generation);
        }
        Ok(gens)
    }

    fn is_path_generation_current(
        generations: &HashMap<(VaultId, String), u64>,
        vault_id: VaultId,
        relative_path: &str,
        generation: u64,
    ) -> bool {
        generations
            .get(&(vault_id, relative_path.to_lowercase()))
            .is_none_or(|&latest| latest <= generation)
    }

    fn run_vault_scan(
        &self,
        vault_id: VaultId,
        force_rebuild: bool,
        cancel: &AtomicBool,
    ) -> Result<IndexRebuildReport, CoreError> {
        let started = Instant::now();
        let started_ms = now_unix_ms();
        let vault = self.state_db.get_vault(vault_id)?;
        let kind = if force_rebuild { "rebuild" } else { "scan" };

        self.begin_job(vault_id);

        let result = (|| -> Result<IndexRebuildReport, CoreError> {
            // Discovery and its final sweep form one exclusive mutation of this vault's index.
            let gate = self.vault_index_gate(vault_id)?;
            let _exclusive = gate
                .write()
                .map_err(|_| CoreError::new(ErrorCode::Internal, "vault index gate poisoned"))?;
            let (vault_root_canon, discovered, traversal_error) =
                walk_vault_markdown_files(&vault.root_path, cancel)?;
            #[cfg(test)]
            tests::after_scan_discovery();
            if cancel.load(Ordering::Relaxed) {
                return Err(CoreError::new(
                    ErrorCode::Cancelled,
                    "indexing scan cancelled",
                ));
            }

            let clean_vault_rebuild = force_rebuild && traversal_error.is_none();
            if clean_vault_rebuild {
                self.index_db.clear_vault(vault_id)?;
            }

            let mut bulk_guard = if clean_vault_rebuild {
                self.index_db.begin_bulk_rebuild()?;
                Some(BulkRebuildGuard::new(&self.index_db))
            } else {
                None
            };

            let existing = if force_rebuild {
                HashMap::new()
            } else {
                self.index_db.list_fingerprints(vault_id)?
            };

            let live_paths: HashSet<String> =
                discovered.iter().map(|f| f.relative_path.clone()).collect();
            let task_gens = self.claim_path_generations_batch(vault_id, &discovered)?;

            let mut ready_batch: Vec<PreparedPendingFile> = Vec::with_capacity(INDEX_BATCH_SIZE);
            let mut batch_bytes = 0usize;
            let mut indexed_files = 0u64;
            let mut skipped_files = 0u64;
            let mut failed_files = 0u64;

            if discovered.len() < PARALLEL_SCAN_MIN_FILES {
                for (file, task_gen) in discovered.iter().zip(task_gens.iter().copied()) {
                    if cancel.load(Ordering::Relaxed) {
                        return Err(CoreError::new(
                            ErrorCode::Cancelled,
                            "indexing scan cancelled",
                        ));
                    }
                    match read_and_prepare_file(
                        vault_id,
                        &vault_root_canon,
                        &file.relative_path,
                        file.file_size,
                        file.modified_at_ms,
                        existing.get(&file.relative_path).map(|fp| &fp.revision),
                    ) {
                        Ok(Some(payload)) => {
                            batch_bytes = batch_bytes.saturating_add(payload.file_size as usize);
                            ready_batch.push(PreparedPendingFile { task_gen, payload });
                            if ready_batch.len() >= INDEX_BATCH_SIZE
                                || batch_bytes >= INDEX_BATCH_MAX_BYTES
                            {
                                verify_vault_root_unchanged(&vault.root_path, &vault_root_canon)?;
                                indexed_files += self.resolve_and_commit_batch(
                                    vault_id,
                                    &mut ready_batch,
                                    clean_vault_rebuild,
                                )?;
                                batch_bytes = 0;
                                std::thread::yield_now();
                            }
                        }
                        Ok(None) => skipped_files += 1,
                        Err(err) => {
                            warn!(
                                vault_id = %vault_id,
                                path = %file.relative_path,
                                error = %err,
                                "skipping unreadable or invalid UTF-8 file during indexing"
                            );
                            failed_files += 1;
                        }
                    }
                }
            } else {
                // Bounded producer pool overlaps file I/O, parsing, and tokenization behind
                // the single SQLite writer without holding `path_latest_gen` or starving UI threads.
                let worker_count = std::thread::available_parallelism()
                    .map(|n| n.get() / 2)
                    .unwrap_or(2)
                    .clamp(2, 6);
                let next_idx = AtomicUsize::new(0);
                let local_abort = AtomicBool::new(false);
                let discovered_ref = &discovered;
                let task_gens_ref = &task_gens;
                let existing_ref = &existing;
                let vault_root_canon_ref = &vault_root_canon;

                let pipeline_res: Result<(), CoreError> = std::thread::scope(|scope| {
                    let (tx, rx) = std::sync::mpsc::sync_channel::<WorkerChunkOutcome>(4);

                    for _ in 0..worker_count {
                        let tx_w = tx.clone();
                        let next_ref = &next_idx;
                        let abort_ref = &local_abort;
                        scope.spawn(move || {
                            loop {
                                if cancel.load(Ordering::Relaxed)
                                    || abort_ref.load(Ordering::Relaxed)
                                {
                                    break;
                                }
                                let start = next_ref.fetch_add(WORKER_SLICE_SIZE, Ordering::Relaxed);
                                if start >= discovered_ref.len() {
                                    break;
                                }
                                let end = (start + WORKER_SLICE_SIZE).min(discovered_ref.len());
                                let mut prepared_items = Vec::with_capacity(end - start);
                                let mut local_skipped = 0u64;
                                let mut local_failed = 0u64;

                                for i in start..end {
                                    if cancel.load(Ordering::Relaxed)
                                        || abort_ref.load(Ordering::Relaxed)
                                    {
                                        break;
                                    }
                                    let file = &discovered_ref[i];
                                    let task_gen = task_gens_ref[i];
                                    match read_and_prepare_file(
                                        vault_id,
                                        vault_root_canon_ref,
                                        &file.relative_path,
                                        file.file_size,
                                        file.modified_at_ms,
                                        existing_ref.get(&file.relative_path).map(|fp| &fp.revision),
                                    ) {
                                        Ok(Some(payload)) => {
                                            prepared_items.push(PreparedPendingFile {
                                                task_gen,
                                                payload,
                                            });
                                        }
                                        Ok(None) => local_skipped += 1,
                                        Err(err) => {
                                            warn!(
                                                vault_id = %vault_id,
                                                path = %file.relative_path,
                                                error = %err,
                                                "skipping unreadable or invalid UTF-8 file during indexing"
                                            );
                                            local_failed += 1;
                                        }
                                    }
                                }

                                if tx_w
                                    .send(WorkerChunkOutcome {
                                        items: prepared_items,
                                        skipped: local_skipped,
                                        failed: local_failed,
                                    })
                                    .is_err()
                                {
                                    break;
                                }
                            }
                        });
                    }
                    drop(tx);

                    let consumer_res = (|| -> Result<(), CoreError> {
                        for chunk in &rx {
                            if cancel.load(Ordering::Relaxed) {
                                return Err(CoreError::new(
                                    ErrorCode::Cancelled,
                                    "indexing scan cancelled",
                                ));
                            }
                            skipped_files += chunk.skipped;
                            failed_files += chunk.failed;
                            for item in chunk.items {
                                batch_bytes =
                                    batch_bytes.saturating_add(item.payload.file_size as usize);
                                ready_batch.push(item);
                                if ready_batch.len() >= INDEX_BATCH_SIZE
                                    || batch_bytes >= INDEX_BATCH_MAX_BYTES
                                {
                                    verify_vault_root_unchanged(
                                        &vault.root_path,
                                        &vault_root_canon,
                                    )?;
                                    indexed_files += self.resolve_and_commit_batch(
                                        vault_id,
                                        &mut ready_batch,
                                        clean_vault_rebuild,
                                    )?;
                                    batch_bytes = 0;
                                    std::thread::yield_now();
                                }
                            }
                        }
                        if cancel.load(Ordering::Relaxed) {
                            return Err(CoreError::new(
                                ErrorCode::Cancelled,
                                "indexing scan cancelled",
                            ));
                        }
                        Ok(())
                    })();

                    // Always drop receiver before scope joins workers so no producer can block on send.
                    drop(rx);
                    if consumer_res.is_err() {
                        local_abort.store(true, Ordering::Relaxed);
                    }
                    consumer_res
                });
                pipeline_res?;
            }

            if !ready_batch.is_empty() {
                verify_vault_root_unchanged(&vault.root_path, &vault_root_canon)?;
                let flushed =
                    self.resolve_and_commit_batch(vault_id, &mut ready_batch, clean_vault_rebuild)?;
                indexed_files += flushed;
            }

            // Reachable files still converge, but missing paths are uncertain after traversal errors.
            if let Some(err) = traversal_error {
                return Err(err);
            }
            let removed = self.index_db.prune_missing_paths(vault_id, &live_paths)?;
            for rel in &removed {
                let _ = self.state_db.mark_source_deleted_by_path(vault_id, rel);
            }
            if let Some(guard) = bulk_guard.take() {
                let _ = guard.finish(true);
            } else if force_rebuild {
                let _ = self.index_db.optimize_fts();
            }

            let status = self
                .index_db
                .status(Some(vault_id), IndexState::Ready, 0, None)?;
            let elapsed_ms = started.elapsed().as_millis() as u64;
            let _ = self.index_db.record_job(
                vault_id,
                kind,
                "completed",
                indexed_files,
                failed_files,
                started_ms,
                None,
            );

            info!(
                vault_id = %vault_id,
                kind,
                indexed_files,
                skipped_files,
                failed_files,
                removed = removed.len(),
                generation = %status.generation,
                elapsed_ms,
                "vault index job completed"
            );

            Ok(IndexRebuildReport {
                vault_id,
                generation: status.generation,
                indexed_files,
                skipped_files,
                failed_files,
                total_chunks: status.total_chunks,
                total_links: status.total_links,
                total_tags: status.total_tags,
                elapsed_ms,
            })
        })();

        match &result {
            Ok(_) => self.finish_job(vault_id, None),
            Err(err) => {
                let _ = self.index_db.record_job(
                    vault_id,
                    kind,
                    if err.code == ErrorCode::Cancelled {
                        "cancelled"
                    } else {
                        "failed"
                    },
                    0,
                    1,
                    started_ms,
                    Some(&err.message),
                );
                self.finish_job(vault_id, Some(err.message.clone()));
            }
        }

        result
    }

    fn resolve_and_commit_batch(
        &self,
        vault_id: VaultId,
        ready_batch: &mut Vec<PreparedPendingFile>,
        assume_clean_vault: bool,
    ) -> Result<u64, CoreError> {
        // Keep generation verification and state/index commits atomic while tokenization already ran lock-free.
        let generations = self.path_latest_gen.lock().map_err(|_| {
            CoreError::new(ErrorCode::Internal, "index path generation lock poisoned")
        })?;
        let drained = std::mem::take(ready_batch);
        let current_items: Vec<PreparedPendingFile> = drained
            .into_iter()
            .filter(|p| {
                Self::is_path_generation_current(
                    &generations,
                    vault_id,
                    &p.payload.relative_path,
                    p.task_gen,
                )
            })
            .collect();
        if current_items.is_empty() {
            return Ok(0);
        }

        let id_reqs: Vec<(String, SourceRevision)> = current_items
            .iter()
            .map(|p| (p.payload.relative_path.clone(), p.payload.revision.clone()))
            .collect();
        let source_ids = self
            .state_db
            .get_or_create_source_identities_batch(vault_id, &id_reqs)?;

        let prepared: Vec<PreparedSourceIndex> = current_items
            .into_iter()
            .zip(source_ids)
            .map(|(p, source_id)| p.payload.attach_source_id(source_id))
            .collect();
        let count = prepared.len() as u64;
        self.index_db
            .upsert_source_batch_with_mode(&prepared, assume_clean_vault)?;
        Ok(count)
    }
}

impl VaultIndexPort for LocalVaultIndex {
    fn index_db_schema_version(&self) -> u32 {
        self.index_db.schema_version()
    }

    fn index_status(&self, vault_id: Option<VaultId>) -> Result<IndexStatus, CoreError> {
        let (state, pending, err) = self.current_vault_state(vault_id);
        self.index_db.status(vault_id, state, pending, err)
    }

    fn index_single_path(&self, vault_id: VaultId, relative_path: &str) -> Result<(), CoreError> {
        let vault = self.state_db.get_vault(vault_id)?;
        let clean_rel = validate_relative_path(relative_path, false)?;
        if !is_markdown_path(&clean_rel) {
            return Ok(());
        }

        let gate = self.vault_index_gate(vault_id)?;
        let _shared = gate
            .read()
            .map_err(|_| CoreError::new(ErrorCode::Internal, "vault index gate poisoned"))?;
        let task_gen = self.claim_path_generation(vault_id, &clean_rel)?;
        let abs = match resolve_within_vault(&vault.root_path, &clean_rel, true) {
            Ok(p) if p.is_file() => p,
            Ok(_)
            | Err(CoreError {
                code: ErrorCode::NotFound,
                ..
            }) => {
                // File was removed or renamed away -> purge derived records immediately (spec section 11.2).
                let generations = self.path_latest_gen.lock().map_err(|_| {
                    CoreError::new(ErrorCode::Internal, "index path generation lock poisoned")
                })?;
                if Self::is_path_generation_current(&generations, vault_id, &clean_rel, task_gen) {
                    self.index_db.remove_source_by_path(vault_id, &clean_rel)?;
                    let _ = self
                        .state_db
                        .mark_source_deleted_by_path(vault_id, &clean_rel);
                }
                return Ok(());
            }
            Err(err) => return Err(err),
        };

        let meta = std::fs::metadata(&abs).map_err(|err| {
            CoreError::new(
                ErrorCode::SourceUnreadable,
                format!("cannot stat file for indexing: {err}"),
            )
        })?;
        let modified_at_ms = meta_modified_ms(&meta);
        if let Some(payload) = read_and_prepare_file_from_root(
            vault_id,
            &vault.root_path,
            &clean_rel,
            meta.len(),
            modified_at_ms,
            None,
        )? {
            let generations = self.path_latest_gen.lock().map_err(|_| {
                CoreError::new(ErrorCode::Internal, "index path generation lock poisoned")
            })?;
            if !Self::is_path_generation_current(&generations, vault_id, &clean_rel, task_gen) {
                return Ok(());
            }
            let identity = self.state_db.get_or_create_source_identity(
                vault_id,
                &clean_rel,
                Some(&payload.revision),
            )?;
            let prepared = payload.attach_source_id(identity.source_id);
            self.index_db.upsert_source_batch(&[prepared])?;
            drop(generations);
            if let Ok(mut guard) = self.runtime.write() {
                let entry = guard.entry(vault_id).or_default();
                if entry.active_jobs == 0 {
                    entry.state = IndexState::Ready;
                }
            }
        }

        Ok(())
    }

    fn scan_vault_incremental(
        &self,
        vault_id: VaultId,
        cancel: &AtomicBool,
    ) -> Result<IndexRebuildReport, CoreError> {
        self.run_vault_scan(vault_id, false, cancel)
    }

    fn rebuild_vault_index(
        &self,
        vault_id: VaultId,
        cancel: &AtomicBool,
    ) -> Result<IndexRebuildReport, CoreError> {
        self.run_vault_scan(vault_id, true, cancel)
    }

    fn search_notes(&self, req: &SearchNotesRequest) -> Result<SearchNotesResponse, CoreError> {
        let _ = self.state_db.get_vault(req.vault_id)?;
        let (state, _, _) = self.current_vault_state(Some(req.vault_id));
        self.index_db.search_notes(req, state)
    }

    fn quick_open(&self, req: &QuickOpenRequest) -> Result<Vec<QuickOpenItem>, CoreError> {
        let _ = self.state_db.get_vault(req.vault_id)?;
        self.index_db.quick_open(req)
    }

    fn list_tags(&self, vault_id: VaultId) -> Result<Vec<TagSummary>, CoreError> {
        let _ = self.state_db.get_vault(vault_id)?;
        self.index_db.list_tags(vault_id)
    }

    fn get_note_metadata(
        &self,
        vault_id: VaultId,
        source_id: SourceId,
    ) -> Result<NoteMetadata, CoreError> {
        let vault = self.state_db.get_vault(vault_id)?;
        let (state, _, _) = self.current_vault_state(Some(vault_id));
        self.index_db
            .get_note_metadata(vault_id, &vault.root_path, source_id, state)
    }

    fn get_backlinks(
        &self,
        vault_id: VaultId,
        source_id: SourceId,
    ) -> Result<Vec<BacklinkEntry>, CoreError> {
        let vault = self.state_db.get_vault(vault_id)?;
        self.index_db
            .get_backlinks(vault_id, &vault.root_path, source_id)
    }

    fn resolve_link(&self, req: &ResolveLinkRequest) -> Result<ResolvedLink, CoreError> {
        let vault = self.state_db.get_vault(req.vault_id)?;
        self.index_db.resolve_link(&vault.root_path, req)
    }

    fn get_vault_graph(&self, req: &VaultGraphRequest) -> Result<VaultGraph, CoreError> {
        let _ = self.state_db.get_vault(req.vault_id)?;
        let (state, _, _) = self.current_vault_state(Some(req.vault_id));
        self.index_db.get_vault_graph(req, state)
    }

    fn locate_source(&self, req: &LocateSourceRequest) -> Result<LocateSourceResponse, CoreError> {
        let vault = self.state_db.get_vault(req.vault_id)?;
        let identity = self
            .state_db
            .get_source_identity(req.vault_id, req.source_id)?;
        let abs = match resolve_within_vault(&vault.root_path, &identity.relative_path, true) {
            Ok(p) => p,
            Err(CoreError {
                code: ErrorCode::NotFound,
                ..
            }) => {
                return Ok(LocateSourceResponse::StaleRevision {
                    source_id: req.source_id,
                    relative_path: identity.relative_path,
                    expected_revision: req.expected_revision.clone(),
                    current_revision: None,
                    deleted: true,
                    relocated_range: None,
                    reason: "原文件已被删除或移动，无法按旧引用定位".to_string(),
                });
            }
            Err(err) => return Err(err),
        };

        let bytes = match std::fs::read(&abs) {
            Ok(b) => b,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(LocateSourceResponse::StaleRevision {
                    source_id: req.source_id,
                    relative_path: identity.relative_path,
                    expected_revision: req.expected_revision.clone(),
                    current_revision: None,
                    deleted: true,
                    relocated_range: None,
                    reason: "原文件已被删除，无法定位旧片段".to_string(),
                });
            }
            Err(err) => {
                return Err(CoreError::new(
                    ErrorCode::SourceUnreadable,
                    format!("failed to read source for verification: {err}"),
                ));
            }
        };

        let observed = SourceRevision::from_bytes(&bytes);
        if observed == req.expected_revision {
            let excerpt =
                extract_verified_excerpt(&bytes, req.range.start_byte, req.range.end_byte);
            return Ok(LocateSourceResponse::Current {
                source_id: req.source_id,
                relative_path: identity.relative_path,
                revision: observed,
                range: req.range,
                excerpt,
            });
        }

        // Source changed on disk since index snapshot: attempt best-effort heading relocation
        // while strictly returning StaleRevision (spec sections 10.3 & 11.5).
        let relocated_range = req.expected_heading.as_deref().and_then(|wanted| {
            let parsed = parse_markdown_bytes(&bytes).ok()?;
            let wanted_lower = wanted.trim().to_lowercase();
            let wanted_slug = slugify_heading(wanted);
            parsed
                .headings
                .into_iter()
                .find(|h| {
                    h.text.to_lowercase() == wanted_lower
                        || (!wanted_slug.is_empty() && h.slug == wanted_slug)
                })
                .map(|h| h.range)
        });

        Ok(LocateSourceResponse::StaleRevision {
            source_id: req.source_id,
            relative_path: identity.relative_path,
            expected_revision: req.expected_revision.clone(),
            current_revision: Some(observed),
            deleted: false,
            relocated_range,
            reason: "文件自上次索引后已在磁盘发生变化，旧位置引用已过期".to_string(),
        })
    }
}

struct DiscoveredFile {
    relative_path: String,
    file_size: u64,
    modified_at_ms: Option<i64>,
}

fn walk_vault_markdown_files(
    vault_root: &Path,
    cancel: &AtomicBool,
) -> Result<(PathBuf, Vec<DiscoveredFile>, Option<CoreError>), CoreError> {
    let vault_root_canon =
        strip_verbatim_prefix(std::fs::canonicalize(vault_root).map_err(|err| {
            CoreError::new(
                ErrorCode::PermissionDenied,
                format!("cannot access vault root for scan: {err}"),
            )
        })?);

    let mut stack: Vec<(std::path::PathBuf, String)> =
        vec![(vault_root_canon.clone(), String::new())];
    let mut discovered = Vec::new();
    let mut first_error = None;

    while let Some((dir_path, rel_prefix)) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let scan_error = |err| {
            CoreError::new(
                ErrorCode::SourceUnreadable,
                format!(
                    "incomplete index traversal in `{}`: {err}",
                    dir_path.display()
                ),
            )
        };
        let read_dir = match std::fs::read_dir(&dir_path) {
            Ok(read_dir) => read_dir,
            Err(err) => {
                first_error.get_or_insert_with(|| scan_error(err));
                continue;
            }
        };

        for entry_res in read_dir {
            let entry = match entry_res {
                Ok(entry) => entry,
                Err(err) => {
                    first_error.get_or_insert_with(|| scan_error(err));
                    continue;
                }
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            if should_ignore_entry_name(&name) {
                continue;
            }

            let entry_path = entry.path();
            // Directory enumeration already carries this metadata on Windows. Reopening
            // every file here races a concurrent ReplaceFileW of that same entry.
            let link_meta = match entry.metadata() {
                Ok(meta) => meta,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(err) => {
                    first_error.get_or_insert_with(|| scan_error(err));
                    continue;
                }
            };

            let meta = if is_reparse_or_symlink(&link_meta) {
                let canon = match std::fs::canonicalize(&entry_path) {
                    Ok(canon) => canon,
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(err) => {
                        first_error.get_or_insert_with(|| scan_error(err));
                        continue;
                    }
                };
                if !path_is_within_root(&strip_verbatim_prefix(canon), &vault_root_canon) {
                    continue;
                }
                match std::fs::metadata(&entry_path) {
                    Ok(meta) => meta,
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(err) => {
                        first_error.get_or_insert_with(|| scan_error(err));
                        continue;
                    }
                }
            } else {
                link_meta
            };

            let rel_path = if rel_prefix.is_empty() {
                name.clone()
            } else {
                format!("{rel_prefix}/{name}")
            };

            if meta.is_dir() {
                stack.push((entry_path, rel_path));
            } else if meta.is_file()
                && is_markdown_path(&name)
                && let Ok(clean_rel) = validate_relative_path(&rel_path, false)
            {
                discovered.push(DiscoveredFile {
                    relative_path: clean_rel,
                    file_size: meta.len(),
                    modified_at_ms: meta_modified_ms(&meta),
                });
            }
        }
    }

    discovered.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
    Ok((vault_root_canon, discovered, first_error))
}

struct BulkRebuildGuard<'a> {
    index_db: &'a IndexDb,
    finished: bool,
}

impl<'a> BulkRebuildGuard<'a> {
    fn new(index_db: &'a IndexDb) -> Self {
        Self {
            index_db,
            finished: false,
        }
    }

    fn finish(mut self, optimize: bool) -> Result<(), CoreError> {
        self.finished = true;
        self.index_db.end_bulk_rebuild(optimize)
    }
}

impl Drop for BulkRebuildGuard<'_> {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.index_db.end_bulk_rebuild(false);
        }
    }
}

struct PreparedPendingFile {
    task_gen: u64,
    payload: PreparedSourcePayload,
}

struct WorkerChunkOutcome {
    items: Vec<PreparedPendingFile>,
    skipped: u64,
    failed: u64,
}

fn verify_vault_root_unchanged(vault_root: &Path, expected_canon: &Path) -> Result<(), CoreError> {
    let current = strip_verbatim_prefix(std::fs::canonicalize(vault_root).map_err(|err| {
        CoreError::new(
            ErrorCode::PermissionDenied,
            format!("vault root is no longer accessible during scan: {err}"),
        )
    })?);
    if current != expected_canon {
        return Err(CoreError::new(
            ErrorCode::PermissionDenied,
            "vault root changed during indexing scan",
        ));
    }
    Ok(())
}

fn read_and_prepare_file_from_root(
    vault_id: VaultId,
    vault_root: &Path,
    relative_path: &str,
    file_size: u64,
    modified_at_ms: Option<i64>,
    indexed_revision: Option<&SourceRevision>,
) -> Result<Option<PreparedSourcePayload>, CoreError> {
    let abs = resolve_within_vault(vault_root, relative_path, true)?;
    read_and_prepare_abs_file(
        vault_id,
        &abs,
        relative_path,
        file_size,
        modified_at_ms,
        indexed_revision,
    )
}

fn read_and_prepare_file(
    vault_id: VaultId,
    vault_root_canon: &Path,
    relative_path: &str,
    file_size: u64,
    modified_at_ms: Option<i64>,
    indexed_revision: Option<&SourceRevision>,
) -> Result<Option<PreparedSourcePayload>, CoreError> {
    let abs = resolve_within_canonical_vault(vault_root_canon, relative_path, true)?;
    read_and_prepare_abs_file(
        vault_id,
        &abs,
        relative_path,
        file_size,
        modified_at_ms,
        indexed_revision,
    )
}

fn read_and_prepare_abs_file(
    vault_id: VaultId,
    abs: &Path,
    relative_path: &str,
    file_size: u64,
    modified_at_ms: Option<i64>,
    indexed_revision: Option<&SourceRevision>,
) -> Result<Option<PreparedSourcePayload>, CoreError> {
    if file_size > READ_ONLY_HARD_MAX_BYTES {
        return Err(CoreError::new(
            ErrorCode::TooLarge,
            format!("file `{relative_path}` exceeds {READ_ONLY_HARD_MAX_BYTES} byte index cap"),
        ));
    }

    let bytes = std::fs::read(abs).map_err(|err| {
        CoreError::new(
            ErrorCode::SourceUnreadable,
            format!("failed to read `{relative_path}`: {err}"),
        )
    })?;
    if bytes.len() as u64 > READ_ONLY_HARD_MAX_BYTES {
        return Err(CoreError::new(
            ErrorCode::TooLarge,
            format!("file `{relative_path}` exceeds {READ_ONLY_HARD_MAX_BYTES} byte index cap"),
        ));
    }
    let revision = SourceRevision::from_bytes(&bytes);
    if indexed_revision == Some(&revision) {
        return Ok(None);
    }
    let parsed = parse_markdown_bytes(&bytes).map_err(|err| {
        CoreError::new(
            ErrorCode::UnsupportedEncoding,
            format!(
                "invalid UTF-8 in `{relative_path}` at byte {}: skipping index",
                err.valid_up_to()
            ),
        )
    })?;

    Ok(Some(prepare_source_payload(
        vault_id,
        relative_path.to_string(),
        revision,
        bytes.len() as u64,
        modified_at_ms,
        parsed,
    )))
}

fn extract_verified_excerpt(bytes: &[u8], start_byte: usize, end_byte: usize) -> String {
    let body = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let bom_len = bytes.len() - body.len();
    let Ok(text) = std::str::from_utf8(body) else {
        return String::new();
    };
    let s = start_byte.saturating_sub(bom_len).min(text.len());
    let e = end_byte.saturating_sub(bom_len).min(text.len()).max(s);
    if text.is_char_boundary(s) && text.is_char_boundary(e) {
        text[s..e].trim().to_string()
    } else {
        String::new()
    }
}

pub(crate) fn should_ignore_entry_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    EXCLUDED_DIRS.contains(&lower.as_str())
        || lower.starts_with(".weftleaf-tmp-")
        || lower.starts_with(".weftleaf-bak-")
}

pub(crate) fn is_markdown_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".md") || lower.ends_with(".markdown")
}

fn meta_modified_ms(meta: &std::fs::Metadata) -> Option<i64> {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::LocalVaultStorage;
    use std::cell::RefCell;
    use std::sync::mpsc;
    use std::time::Duration;
    use weftleaf_core::{
        BufferRevision, CreateDocumentRequest, DocumentWriteOptions, LinkKind,
        LinkResolutionStatus, OperationId, RecoveryDraftRequest, SaveDocumentOutcome,
        SaveDocumentRequest, VaultStoragePort,
    };

    thread_local! {
        static AFTER_SCAN_DISCOVERY: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
    }

    pub(super) fn after_scan_discovery() {
        AFTER_SCAN_DISCOVERY.with(|slot| {
            let hook = slot.borrow_mut().take();
            if let Some(hook) = hook {
                hook();
            }
        });
    }

    fn setup_storage_and_index() -> (
        tempfile::TempDir,
        LocalVaultStorage,
        LocalVaultIndex,
        std::path::PathBuf,
        std::path::PathBuf,
    ) {
        let tmp = tempfile::tempdir().unwrap();
        let state_path = tmp.path().join("profile").join("state.sqlite");
        let index_path = tmp.path().join("profile").join("index.sqlite");
        let cfg_path = tmp.path().join("profile").join("config.toml");
        let vault_dir = tmp.path().join("vault");
        std::fs::create_dir_all(&vault_dir).unwrap();

        let storage = LocalVaultStorage::open(&state_path, cfg_path).unwrap();
        let index = LocalVaultIndex::open(storage.state_db(), &index_path).unwrap();
        (tmp, storage, index, vault_dir, index_path)
    }

    #[test]
    fn scans_preserve_creates_and_saves_after_discovery() {
        for rebuild in [false, true] {
            let (_tmp, storage, index, vault_dir, _) = setup_storage_and_index();
            let index = Arc::new(index);
            std::fs::write(vault_dir.join("existing.md"), "initial existing").unwrap();
            let vault_id = storage.open_vault(&vault_dir).unwrap().vault_id;
            index
                .scan_vault_incremental(vault_id, &AtomicBool::new(false))
                .unwrap();
            let existing = storage.open_document(vault_id, "existing.md").unwrap();
            let (discovered_tx, discovered_rx) = mpsc::channel();
            let (resume_tx, resume_rx) = mpsc::channel();
            let scan_index = Arc::clone(&index);
            let scan = std::thread::spawn(move || {
                AFTER_SCAN_DISCOVERY.with(|slot| {
                    *slot.borrow_mut() = Some(Box::new(move || {
                        discovered_tx.send(()).unwrap();
                        resume_rx.recv_timeout(Duration::from_secs(10)).unwrap();
                    }));
                });
                scan_index.run_vault_scan(vault_id, rebuild, &AtomicBool::new(false))
            });
            discovered_rx.recv_timeout(Duration::from_secs(10)).unwrap();
            let gate = index.vault_index_gate(vault_id).unwrap();
            assert!(gate.try_read().is_err());

            // Interactive disk I/O stays available while the scan holds its index snapshot.
            let created = storage
                .create_document(CreateDocumentRequest {
                    vault_id,
                    relative_path: "created.md".into(),
                    content: "initial created".into(),
                    operation_id: OperationId::new(),
                    auto_rename_on_conflict: false,
                })
                .unwrap();
            let (started_tx, started_rx) = mpsc::channel();
            let mut path_jobs = Vec::new();
            let mut expected = Vec::new();
            for (doc, content) in [
                (existing, "ExistingDuringScanToken"),
                (created, "CreatedDuringScanToken"),
            ] {
                let outcome = storage
                    .save_document(SaveDocumentRequest {
                        vault_id,
                        source_id: doc.source_id,
                        expected_revision: doc.revision,
                        content: content.into(),
                        encoding: doc.encoding,
                        operation_id: OperationId::new(),
                        options: DocumentWriteOptions::default(),
                    })
                    .unwrap();
                assert!(matches!(outcome, SaveDocumentOutcome::Saved { .. }));
                let reopened = storage.open_document(vault_id, &doc.relative_path).unwrap();
                assert_eq!(reopened.content, content);
                expected.push((content, reopened.revision));
                let path_index = Arc::clone(&index);
                let started_tx = started_tx.clone();
                path_jobs.push(std::thread::spawn(move || {
                    started_tx.send(()).unwrap();
                    path_index.index_single_path(vault_id, &doc.relative_path)
                }));
            }
            for _ in 0..2 {
                started_rx.recv_timeout(Duration::from_secs(10)).unwrap();
            }
            resume_tx.send(()).unwrap();
            scan.join().unwrap().unwrap();
            for job in path_jobs {
                job.join().unwrap().unwrap();
            }
            for (query, revision) in expected {
                let result = index
                    .search_notes(&SearchNotesRequest {
                        vault_id,
                        query: query.into(),
                        tag_filter: None,
                        limit: None,
                        cursor: None,
                    })
                    .unwrap();
                assert_eq!(result.hits.len(), 1);
                assert_eq!(result.hits[0].revision, revision);
            }
        }
    }

    #[test]
    fn ordinary_path_jobs_share_the_vault_index_gate() {
        let (_tmp, storage, index, vault_dir, _) = setup_storage_and_index();
        let index = Arc::new(index);
        let vault_id = storage.open_vault(&vault_dir).unwrap().vault_id;
        let gate = index.vault_index_gate(vault_id).unwrap();
        let shared = gate.read().unwrap();
        let (done_tx, done_rx) = mpsc::channel();
        let mut jobs = Vec::new();
        for path in ["first.md", "second.md"] {
            std::fs::write(vault_dir.join(path), "body").unwrap();
            let path_index = Arc::clone(&index);
            let done_tx = done_tx.clone();
            jobs.push(std::thread::spawn(move || {
                done_tx
                    .send(path_index.index_single_path(vault_id, path))
                    .unwrap();
            }));
        }
        let first = done_rx.recv_timeout(Duration::from_secs(10));
        let second = done_rx.recv_timeout(Duration::from_secs(10));
        drop(shared);
        for job in jobs {
            job.join().unwrap();
        }
        first.unwrap().unwrap();
        second.unwrap().unwrap();
        assert_eq!(
            index.index_status(Some(vault_id)).unwrap().indexed_sources,
            2
        );
    }

    #[test]
    fn stale_parsed_batch_cannot_replace_newer_index_or_source_revision() {
        let (_tmp, storage, index, vault_dir, _) = setup_storage_and_index();
        std::fs::write(vault_dir.join("note.md"), "old").unwrap();
        let vault_id = storage.open_vault(&vault_dir).unwrap().vault_id;
        let task_gen = index.claim_path_generation(vault_id, "note.md").unwrap();
        let payload =
            read_and_prepare_file_from_root(vault_id, &vault_dir, "note.md", 3, None, None)
                .unwrap()
                .unwrap();
        let mut stale_batch = vec![PreparedPendingFile { task_gen, payload }];
        std::fs::write(vault_dir.join("note.md"), "new").unwrap();
        index.index_single_path(vault_id, "note.md").unwrap();
        assert_eq!(
            index
                .resolve_and_commit_batch(vault_id, &mut stale_batch, false)
                .unwrap(),
            0
        );
        let fingerprints = index.index_db.list_fingerprints(vault_id).unwrap();
        let fingerprint = &fingerprints["note.md"];
        let revision = SourceRevision::from_bytes(b"new");
        assert_eq!(fingerprint.revision, revision);
        assert_eq!(
            storage
                .state_db()
                .get_source_identity(vault_id, fingerprint.source_id)
                .unwrap()
                .last_known_revision,
            Some(revision)
        );
    }

    #[test]
    fn single_path_restore_reactivates_unchanged_source_identity() {
        let (tmp, storage, index, vault_dir, _) = setup_storage_and_index();
        let path = vault_dir.join("note.md");
        std::fs::write(&path, "same content").unwrap();
        let vault_id = storage.open_vault(&vault_dir).unwrap().vault_id;
        index.index_single_path(vault_id, "note.md").unwrap();
        let source_id = index.index_db.list_fingerprints(vault_id).unwrap()["note.md"].source_id;
        std::fs::remove_file(&path).unwrap();
        index.index_single_path(vault_id, "note.md").unwrap();
        std::fs::write(&path, "same content").unwrap();
        index.index_single_path(vault_id, "note.md").unwrap();
        assert_eq!(
            index.index_db.list_fingerprints(vault_id).unwrap()["note.md"].source_id,
            source_id
        );
        let conn = rusqlite::Connection::open(tmp.path().join("profile/state.sqlite")).unwrap();
        let status: String = conn
            .query_row(
                "SELECT status FROM source_identity WHERE source_id = ?1",
                [source_id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(status, "active");
    }

    #[test]
    fn incremental_scan_checks_content_with_unchanged_size_and_mtime() {
        let (_tmp, storage, index, vault_dir, _) = setup_storage_and_index();
        let path = vault_dir.join("note.md");
        std::fs::write(&path, "apple").unwrap();
        let original_metadata = std::fs::metadata(&path).unwrap();
        let vault = storage.open_vault(&vault_dir).unwrap();
        let cancel = AtomicBool::new(false);
        index
            .scan_vault_incremental(vault.vault_id, &cancel)
            .unwrap();

        std::fs::write(&path, "peach").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(
                std::fs::FileTimes::new().set_modified(original_metadata.modified().unwrap()),
            )
            .unwrap();
        let metadata = std::fs::metadata(&path).unwrap();
        assert_eq!(metadata.len(), original_metadata.len());
        assert_eq!(
            metadata.modified().unwrap(),
            original_metadata.modified().unwrap()
        );

        let report = index
            .scan_vault_incremental(vault.vault_id, &cancel)
            .unwrap();
        assert_eq!(report.indexed_files, 1);
        for (query, expected) in [("apple", 0), ("peach", 1)] {
            let results = index
                .search_notes(&SearchNotesRequest {
                    vault_id: vault.vault_id,
                    query: query.into(),
                    tag_filter: None,
                    limit: None,
                    cursor: None,
                })
                .unwrap();
            assert_eq!(results.hits.len(), expected);
        }
        let unchanged = index
            .scan_vault_incremental(vault.vault_id, &cancel)
            .unwrap();
        assert_eq!(unchanged.skipped_files, 1);
        assert_eq!(unchanged.indexed_files, 0);
        assert_eq!(unchanged.generation, report.generation);

        std::fs::remove_file(path).unwrap();
        index
            .scan_vault_incremental(vault.vault_id, &cancel)
            .unwrap();
        assert_eq!(
            index
                .index_status(Some(vault.vault_id))
                .unwrap()
                .indexed_sources,
            0
        );
    }

    #[test]
    fn failed_directory_walk_preserves_index_and_source_identity() {
        let (tmp, storage, index, vault_dir, _) = setup_storage_and_index();
        std::fs::create_dir(vault_dir.join("notes")).unwrap();
        std::fs::write(vault_dir.join("notes/note.md"), "apple").unwrap();
        let vault = storage.open_vault(&vault_dir).unwrap();
        let cancel = AtomicBool::new(false);
        index
            .scan_vault_incremental(vault.vault_id, &cancel)
            .unwrap();
        let generation = index.index_status(Some(vault.vault_id)).unwrap().generation;

        // Replace the root with a file to force read_dir to fail on every supported platform.
        std::fs::rename(&vault_dir, tmp.path().join("inaccessible-vault")).unwrap();
        std::fs::write(&vault_dir, "temporarily inaccessible").unwrap();
        for rebuild in [false, true] {
            let error = index
                .run_vault_scan(vault.vault_id, rebuild, &cancel)
                .unwrap_err();
            assert_eq!(error.code, ErrorCode::SourceUnreadable);
            let status = index.index_status(Some(vault.vault_id)).unwrap();
            assert_eq!(status.indexed_sources, 1);
            assert_eq!(status.generation, generation);
            assert_eq!(status.state, IndexState::Stale);
            assert!(
                status
                    .last_error
                    .unwrap()
                    .contains("incomplete index traversal")
            );
            let conn = rusqlite::Connection::open(tmp.path().join("profile/state.sqlite")).unwrap();
            let source_status: String = conn.query_row(
                "SELECT status FROM source_identity WHERE vault_id = ?1 AND relative_path = 'notes/note.md'",
                [vault.vault_id.to_string()], |row| row.get(0),
            ).unwrap();
            assert_eq!(source_status, "active");
        }
    }

    #[cfg(windows)]
    #[test]
    fn incomplete_scan_updates_reachable_files_without_pruning_or_clearing() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;

        let (tmp, storage, index, vault_dir, _) = setup_storage_and_index();
        let blocked_dir = vault_dir.join("blocked");
        std::fs::create_dir(&blocked_dir).unwrap();
        std::fs::write(blocked_dir.join("hidden.md"), "hidden").unwrap();
        std::fs::write(vault_dir.join("reachable.md"), "apple").unwrap();
        std::fs::write(vault_dir.join("deleted.md"), "deleted").unwrap();
        let vault = storage.open_vault(&vault_dir).unwrap();
        let cancel = AtomicBool::new(false);
        index
            .scan_vault_incremental(vault.vault_id, &cancel)
            .unwrap();
        std::fs::remove_file(vault_dir.join("deleted.md")).unwrap();
        let directory_lock = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(&blocked_dir)
            .unwrap();
        assert!(std::fs::read_dir(&blocked_dir).is_err());

        for (rebuild, body) in [(false, "peach"), (true, "melon")] {
            std::fs::write(vault_dir.join("reachable.md"), body).unwrap();
            let error = index
                .run_vault_scan(vault.vault_id, rebuild, &cancel)
                .unwrap_err();
            assert_eq!(error.code, ErrorCode::SourceUnreadable);
            let fingerprints = index.index_db.list_fingerprints(vault.vault_id).unwrap();
            assert_eq!(fingerprints.len(), 3);
            assert_eq!(
                fingerprints["reachable.md"].revision,
                SourceRevision::from_bytes(body.as_bytes())
            );
            let hits = index
                .search_notes(&SearchNotesRequest {
                    vault_id: vault.vault_id,
                    query: body.into(),
                    tag_filter: None,
                    limit: None,
                    cursor: None,
                })
                .unwrap();
            assert_eq!(hits.hits.len(), 1);
            let conn = rusqlite::Connection::open(tmp.path().join("profile/state.sqlite")).unwrap();
            let deleted_count: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM source_identity WHERE status = 'deleted'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(deleted_count, 0);
        }
        drop(directory_lock);
        index
            .scan_vault_incremental(vault.vault_id, &cancel)
            .unwrap();
        assert_eq!(
            index
                .index_status(Some(vault.vault_id))
                .unwrap()
                .indexed_sources,
            2
        );
    }

    #[test]
    fn fts5_cjk_code_symbols_pagination_and_cross_vault_cursor_isolation() {
        let (_tmp, storage, index, vault_dir, _) = setup_storage_and_index();
        let vault_b_dir = _tmp.path().join("vault_b");
        std::fs::create_dir_all(&vault_b_dir).unwrap();

        std::fs::write(
            vault_dir.join("笺织索引.md"),
            "---\ntitle: 笺织全文检索指南\ntags: [架构, rust]\n---\n\n# 笺织全文检索指南\n\n支持单字「笺」与双字「索引」以及 `get_project_context`、`SourceRevision`、C++ 运算符。\n",
        )
        .unwrap();
        std::fs::write(
            vault_dir.join("notes.md"),
            "# 第二篇笔记\n\n这里讨论 `SourceRevision` 与 #rust 标签。\n",
        )
        .unwrap();
        std::fs::write(
            vault_b_dir.join("secret_b.md"),
            "# 另一个库\n\n只属于 Vault B 的机密词 笺织全文检索。\n",
        )
        .unwrap();

        let vault_a = storage.open_vault(&vault_dir).unwrap();
        let vault_b = storage.open_vault(&vault_b_dir).unwrap();
        let cancel = AtomicBool::new(false);

        let rep_a = index
            .scan_vault_incremental(vault_a.vault_id, &cancel)
            .unwrap();
        assert_eq!(rep_a.indexed_files, 2);
        let rep_b = index
            .scan_vault_incremental(vault_b.vault_id, &cancel)
            .unwrap();
        assert_eq!(rep_b.indexed_files, 1);

        // 1-char CJK search
        let r1 = index
            .search_notes(&SearchNotesRequest {
                vault_id: vault_a.vault_id,
                query: "笺".into(),
                tag_filter: None,
                limit: None,
                cursor: None,
            })
            .unwrap();
        assert!(!r1.hits.is_empty());
        assert!(r1.hits.iter().all(|h| h.relative_path != "secret_b.md"));

        // 2-char CJK search
        let r2 = index
            .search_notes(&SearchNotesRequest {
                vault_id: vault_a.vault_id,
                query: "索引".into(),
                tag_filter: None,
                limit: None,
                cursor: None,
            })
            .unwrap();
        assert_eq!(r2.hits[0].relative_path, "笺织索引.md");
        assert!(!r2.hits[0].highlight_ranges.is_empty());

        // Code symbols & snake_case / PascalCase + C++
        let r_code = index
            .search_notes(&SearchNotesRequest {
                vault_id: vault_a.vault_id,
                query: "get_project_context C++".into(),
                tag_filter: None,
                limit: None,
                cursor: None,
            })
            .unwrap();
        assert_eq!(r_code.hits.len(), 1);

        // Operator-like query does NOT fail FTS5 parsing
        let r_special = index
            .search_notes(&SearchNotesRequest {
                vault_id: vault_a.vault_id,
                query: "NOT OR \"SourceRevision\" * -bad".into(),
                tag_filter: None,
                limit: None,
                cursor: None,
            })
            .unwrap();
        let _ = r_special;

        // Pagination cursor works within Vault A, but is REJECTED for Vault B!
        let page1 = index
            .search_notes(&SearchNotesRequest {
                vault_id: vault_a.vault_id,
                query: "SourceRevision".into(),
                tag_filter: None,
                limit: Some(1),
                cursor: None,
            })
            .unwrap();
        assert_eq!(page1.hits.len(), 1);
        let cursor = page1.next_cursor.expect("expected next_cursor for page 2");

        let cross_err = index
            .search_notes(&SearchNotesRequest {
                vault_id: vault_b.vault_id,
                query: "SourceRevision".into(),
                tag_filter: None,
                limit: Some(1),
                cursor: Some(cursor.clone()),
            })
            .unwrap_err();
        assert_eq!(cross_err.code, ErrorCode::PermissionDenied);

        let page2 = index
            .search_notes(&SearchNotesRequest {
                vault_id: vault_a.vault_id,
                query: "SourceRevision".into(),
                tag_filter: None,
                limit: Some(1),
                cursor: Some(cursor.clone()),
            })
            .unwrap();
        assert_eq!(page2.hits.len(), 1);
        assert_ne!(page1.hits[0].relative_path, page2.hits[0].relative_path);

        // Mutating index advances generation -> old cursor returns StaleRevision!
        std::fs::write(vault_dir.join("extra.md"), "# Extra\nSourceRevision\n").unwrap();
        index
            .index_single_path(vault_a.vault_id, "extra.md")
            .unwrap();
        let stale_err = index
            .search_notes(&SearchNotesRequest {
                vault_id: vault_a.vault_id,
                query: "SourceRevision".into(),
                tag_filter: None,
                limit: Some(1),
                cursor: Some(cursor),
            })
            .unwrap_err();
        assert_eq!(stale_err.code, ErrorCode::StaleRevision);
    }

    #[test]
    fn wikilink_ambiguity_backlinks_delete_rename_and_stale_locate() {
        let (_tmp, storage, index, vault_dir, _) = setup_storage_and_index();
        std::fs::create_dir_all(vault_dir.join("notes")).unwrap();
        std::fs::create_dir_all(vault_dir.join("archive")).unwrap();

        std::fs::write(
            vault_dir.join("notes/架构.md"),
            "# 现代架构\n\n## 存储层\n详细内容。\n",
        )
        .unwrap();
        std::fs::write(vault_dir.join("archive/架构.md"), "# 历史架构\n").unwrap();
        std::fs::write(
            vault_dir.join("唯一目标.md"),
            "# 唯一目标\n\n## 锚点标题\n正文\n",
        )
        .unwrap();
        std::fs::write(
            vault_dir.join("入口.md"),
            "# 入口\n\n- 歧义：[[架构]]\n- 明确：[[notes/架构#存储层|存储说明]]\n- 唯一：[[唯一目标#锚点标题]]\n- 缺失：[[尚未创建]]\n- 越界：[bad](../../outside.md)\n",
        )
        .unwrap();

        let vault = storage.open_vault(&vault_dir).unwrap();
        let cancel = AtomicBool::new(false);
        index
            .scan_vault_incremental(vault.vault_id, &cancel)
            .unwrap();

        // Ambiguous bare wikilink MUST return Ambiguous with both candidates!
        let amb = index
            .resolve_link(&ResolveLinkRequest {
                vault_id: vault.vault_id,
                from_relative_path: "入口.md".into(),
                kind: LinkKind::WikiLink,
                raw_target: "架构".into(),
            })
            .unwrap();
        assert_eq!(amb.status, LinkResolutionStatus::Ambiguous);
        assert_eq!(amb.candidates.len(), 2);

        // Explicit path + heading anchor resolves cleanly to exact heading line!
        let explicit = index
            .resolve_link(&ResolveLinkRequest {
                vault_id: vault.vault_id,
                from_relative_path: "入口.md".into(),
                kind: LinkKind::WikiLink,
                raw_target: "notes/架构#存储层|存储说明".into(),
            })
            .unwrap();
        assert_eq!(explicit.status, LinkResolutionStatus::Resolved);
        let target = explicit.resolved.unwrap();
        assert_eq!(target.relative_path, "notes/架构.md");
        assert_eq!(target.heading_matched, Some(true));
        assert_eq!(target.heading_line, Some(3));

        // Vault escape link is Blocked!
        let blocked = index
            .resolve_link(&ResolveLinkRequest {
                vault_id: vault.vault_id,
                from_relative_path: "入口.md".into(),
                kind: LinkKind::MarkdownLink,
                raw_target: "../../outside.md".into(),
            })
            .unwrap();
        assert_eq!(blocked.status, LinkResolutionStatus::Blocked);

        // Backlinks for `唯一目标.md` include `入口.md`
        let uniq_doc = storage
            .open_document(vault.vault_id, "唯一目标.md")
            .unwrap();
        let bl = index
            .get_backlinks(vault.vault_id, uniq_doc.source_id)
            .unwrap();
        assert_eq!(bl.len(), 1);
        assert_eq!(bl[0].source_relative_path, "入口.md");

        // Locate source: current matches, then after external edit returns StaleRevision with relocated heading!
        let loc_ok = index
            .locate_source(&LocateSourceRequest {
                vault_id: vault.vault_id,
                source_id: uniq_doc.source_id,
                expected_revision: uniq_doc.revision.clone(),
                range: weftleaf_core::SourceRange {
                    start_byte: 0,
                    end_byte: 14,
                    start_line: 1,
                    end_line: 1,
                },
                expected_heading: Some("锚点标题".into()),
            })
            .unwrap();
        assert!(matches!(loc_ok, LocateSourceResponse::Current { .. }));

        std::fs::write(
            vault_dir.join("唯一目标.md"),
            "# 唯一目标\n\n新增两行\n\n## 锚点标题\n更新后正文\n",
        )
        .unwrap();
        let loc_stale = index
            .locate_source(&LocateSourceRequest {
                vault_id: vault.vault_id,
                source_id: uniq_doc.source_id,
                expected_revision: uniq_doc.revision,
                range: weftleaf_core::SourceRange {
                    start_byte: 0,
                    end_byte: 14,
                    start_line: 1,
                    end_line: 1,
                },
                expected_heading: Some("锚点标题".into()),
            })
            .unwrap();
        match loc_stale {
            LocateSourceResponse::StaleRevision {
                deleted,
                current_revision,
                relocated_range,
                ..
            } => {
                assert!(!deleted);
                assert!(current_revision.is_some());
                assert_eq!(relocated_range.unwrap().start_line, 5);
            }
            other => panic!("expected StaleRevision, got {other:?}"),
        }

        // Delete `入口.md` -> reindex -> search & backlinks converge to zero!
        std::fs::remove_file(vault_dir.join("入口.md")).unwrap();
        index.index_single_path(vault.vault_id, "入口.md").unwrap();
        let bl_after = index
            .get_backlinks(vault.vault_id, uniq_doc.source_id)
            .unwrap();
        assert!(bl_after.is_empty());
    }

    #[test]
    fn deleting_and_rebuilding_index_sqlite_preserves_state_sqlite_and_recoveries() {
        let (_tmp, storage, index, vault_dir, index_path) = setup_storage_and_index();
        std::fs::write(
            vault_dir.join("important.md"),
            "# 重要文档\n包含持久状态校验词。\n",
        )
        .unwrap();
        let vault = storage.open_vault(&vault_dir).unwrap();
        let doc = storage
            .open_document(vault.vault_id, "important.md")
            .unwrap();

        // Write a recovery draft & a committed save so state.sqlite has persistent records.
        storage
            .save_recovery_draft(RecoveryDraftRequest {
                vault_id: vault.vault_id,
                source_id: doc.source_id,
                relative_path: doc.relative_path.clone(),
                base_revision: doc.revision.clone(),
                buffer_revision: BufferRevision::new(2),
                content: "# 未保存草稿\n".into(),
            })
            .unwrap();

        let _ = storage
            .save_document(SaveDocumentRequest {
                vault_id: vault.vault_id,
                source_id: doc.source_id,
                expected_revision: SourceRevision::from_bytes(b"stale-revision"),
                content: "# 冲突副本内容\n".into(),
                encoding: doc.encoding,
                operation_id: OperationId::new(),
                options: Default::default(),
            })
            .unwrap();

        let recoveries_before = storage.list_recoveries(vault.vault_id).unwrap();
        assert!(!recoveries_before.is_empty());

        let cancel = AtomicBool::new(false);
        index.rebuild_vault_index(vault.vault_id, &cancel).unwrap();

        // Physically destroy index.sqlite and re-open index cleanly -> rebuild recovers search, state.sqlite untouched!
        drop(index);
        let _ = std::fs::remove_file(&index_path);
        let _ = std::fs::remove_file(format!("{}-wal", index_path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", index_path.display()));

        let reopened_index = LocalVaultIndex::open(storage.state_db(), &index_path).unwrap();
        let report = reopened_index
            .rebuild_vault_index(vault.vault_id, &cancel)
            .unwrap();
        assert_eq!(report.indexed_files, 1);

        let search = reopened_index
            .search_notes(&SearchNotesRequest {
                vault_id: vault.vault_id,
                query: "持久状态校验词".into(),
                tag_filter: None,
                limit: None,
                cursor: None,
            })
            .unwrap();
        assert_eq!(search.hits.len(), 1);
        assert_eq!(search.hits[0].source_id, doc.source_id);

        // Persistent state & unresolved conflict/recovery records MUST be 100% preserved!
        let recoveries_after = storage.list_recoveries(vault.vault_id).unwrap();
        assert_eq!(recoveries_after.len(), recoveries_before.len());
    }

    #[test]
    fn vault_graph_resolves_links_ghosts_ambiguity_and_enforces_vault_isolation() {
        let (_tmp, storage, index, vault_root, _index_path) = setup_storage_and_index();
        let other_tmp = tempfile::tempdir().unwrap();
        let other_root = other_tmp.path().join("other-vault");
        std::fs::create_dir_all(&other_root).unwrap();
        std::fs::write(other_root.join("机密笔记.md"), "# 机密笔记\n").unwrap();

        std::fs::create_dir_all(vault_root.join("notes")).unwrap();
        std::fs::create_dir_all(vault_root.join("archive")).unwrap();
        std::fs::write(
            vault_root.join("中心导航.md"),
            concat!(
                "# 中心导航\n\n",
                "- 明确路径：[[notes/架构#索引]]\n",
                "- 同名歧义（不应随机连线）：[[架构]]\n",
                "- 相对链接：[概念笔记](概念笔记.md)\n",
                "- 未创建目标：[[联合自信息量]]\n",
                "- 外部链接：[Rust](https://www.rust-lang.org)\n",
                "- 图片嵌入（不进入笔记图谱）：![[assets/logo.png]]\n",
                "- 越界相对链接：[逃逸](../outside.md)\n",
            ),
        )
        .unwrap();
        std::fs::write(
            vault_root.join("概念笔记.md"),
            "# 概念笔记\n\n反向引用 [[中心导航]]，也引用 [[联合自信息量]]。\n",
        )
        .unwrap();
        std::fs::write(vault_root.join("notes/架构.md"), "# 现代架构\n\n## 索引\n").unwrap();
        std::fs::write(vault_root.join("archive/架构.md"), "# 历史架构\n").unwrap();
        std::fs::write(vault_root.join("孤立笔记.md"), "# 孤立笔记\n").unwrap();

        let vault = storage.open_vault(&vault_root).unwrap();
        let other_vault = storage.open_vault(&other_root).unwrap();
        let cancel = AtomicBool::new(false);
        index.rebuild_vault_index(vault.vault_id, &cancel).unwrap();
        index
            .rebuild_vault_index(other_vault.vault_id, &cancel)
            .unwrap();

        let graph = index
            .get_vault_graph(&VaultGraphRequest {
                vault_id: vault.vault_id,
                include_unresolved: true,
                max_nodes: None,
            })
            .unwrap();

        assert_eq!(graph.total_notes, 5);
        assert!(!graph.truncated);
        // 5 real notes + 1 ghost ("联合自信息量"); no external URL, image, escaped path, or other vault note.
        assert_eq!(graph.nodes.len(), 6);
        assert!(graph.nodes.iter().all(|n| n.label != "机密笔记"));
        assert!(graph.nodes.iter().all(|n| !n.label.contains("logo")));
        assert!(graph.nodes.iter().all(|n| !n.label.contains("outside")));

        // Duplicate stems ("notes/架构" and "archive/架构") get disambiguated labels.
        assert!(graph.nodes.iter().any(|n| n.label == "notes/架构"));
        assert!(graph.nodes.iter().any(|n| n.label == "archive/架构"));

        let ghost = graph
            .nodes
            .iter()
            .find(|n| n.kind == weftleaf_core::GraphNodeKind::Unresolved)
            .expect("expected unresolved ghost node");
        assert_eq!(ghost.label, "联合自信息量");
        assert_eq!(ghost.relative_path.as_deref(), Some("联合自信息量.md"));
        assert_eq!(ghost.degree, 2);

        // Mutual link between 中心导航 and 概念笔记 is deduplicated into one edge with weight 2.
        let hub = graph.nodes.iter().find(|n| n.label == "中心导航").unwrap();
        let concept = graph.nodes.iter().find(|n| n.label == "概念笔记").unwrap();
        let mutual_edge = graph
            .edges
            .iter()
            .find(|e| {
                (e.source == hub.id && e.target == concept.id)
                    || (e.source == concept.id && e.target == hub.id)
            })
            .expect("expected deduplicated mutual edge");
        assert_eq!(mutual_edge.weight, 2);

        // archive/架构 has degree 0 because ambiguous [[架构]] must NOT guess a random target.
        let archive_arch = graph
            .nodes
            .iter()
            .find(|n| n.label == "archive/架构")
            .unwrap();
        assert_eq!(archive_arch.degree, 0);

        // Excluding unresolved removes ghost nodes and updates degrees.
        let without_ghosts = index
            .get_vault_graph(&VaultGraphRequest {
                vault_id: vault.vault_id,
                include_unresolved: false,
                max_nodes: None,
            })
            .unwrap();
        assert_eq!(without_ghosts.nodes.len(), 5);
        assert!(
            without_ghosts
                .nodes
                .iter()
                .all(|n| n.kind == weftleaf_core::GraphNodeKind::Note)
        );

        // max_nodes truncation keeps highest-degree notes and recomputes edge degrees consistently.
        let truncated = index
            .get_vault_graph(&VaultGraphRequest {
                vault_id: vault.vault_id,
                include_unresolved: true,
                max_nodes: Some(2),
            })
            .unwrap();
        assert!(truncated.truncated);
        assert_eq!(truncated.nodes.len(), 2);
        assert_eq!(truncated.total_notes, 5);
    }

    #[test]
    fn parallel_rebuild_indexes_cjk_symbols_diacritics_and_handles_cancel() {
        let (_tmp, storage, index, vault_dir, _) = setup_storage_and_index();
        for i in 0..96 {
            let content = if i == 42 {
                "---\ntags: [架构, café]\n---\n# Café Naïve 笔记\n\n包含单字「笺」、短语「本地笔记架构」、符号 `SourceRevision` 与 `C++`。\n"
                    .to_string()
            } else {
                format!(
                    "# 并行测试笔记 {i}\n\n正文段落 {i}，关联 [[note_0042]] 与标识 `worker_item_{i}`。\n"
                )
            };
            std::fs::write(vault_dir.join(format!("note_{i:04}.md")), content).unwrap();
        }

        let vault_id = storage.open_vault(&vault_dir).unwrap().vault_id;
        let cancel = AtomicBool::new(false);
        let report = index.rebuild_vault_index(vault_id, &cancel).unwrap();
        assert_eq!(report.indexed_files, 96);
        assert_eq!(report.failed_files, 0);

        // Verify CJK, code symbols, and Latin diacritic folding across ascii FTS5 tokenizer.
        for q in [
            "笺",
            "本地笔记架构",
            "SourceRevision",
            "C++",
            "cafe",
            "café",
            "naive",
        ] {
            let res = index
                .search_notes(&SearchNotesRequest {
                    vault_id,
                    query: q.into(),
                    tag_filter: None,
                    limit: Some(10),
                    cursor: None,
                })
                .unwrap();
            assert!(
                res.hits.iter().any(|h| h.relative_path == "note_0042.md"),
                "expected note_0042.md for query `{q}`, got {:?}",
                res.hits
                    .iter()
                    .map(|h| &h.relative_path)
                    .collect::<Vec<_>>()
            );
        }

        // Incremental scan skips all 96 unchanged notes cleanly.
        let inc = index.scan_vault_incremental(vault_id, &cancel).unwrap();
        assert_eq!(inc.indexed_files, 0);
        assert_eq!(inc.skipped_files, 96);

        // Pre-cancelled parallel rebuild terminates cleanly without deadlock.
        let cancelled = AtomicBool::new(true);
        let err = index
            .rebuild_vault_index(vault_id, &cancelled)
            .expect_err("cancelled rebuild should return Cancelled");
        assert_eq!(err.code, ErrorCode::Cancelled);
    }
}

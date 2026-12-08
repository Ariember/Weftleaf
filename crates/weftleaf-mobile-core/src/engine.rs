//! UniFFI-exported `MobileEngine` and `MobileCancelToken` facade (v0.1).
//!
//! Exposes local Vault management, source-first Markdown read/write with optimistic locking &
//! recovery, dictionary-free CJK FTS5 search/quick-open/locate, offline quick-note capture,
//! and dual-zone sandbox storage inspection/eviction.

use std::path::Path;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tracing::warn;
use weftleaf_core::{
    BufferRevision, CreateDocumentRequest, CreateVaultRequest, DeleteDocumentRequest,
    DocumentWriteOptions, IndexState, LocateSourceRequest, OperationId, QuickOpenRequest,
    RecoveryDraftRequest, RenameDocumentRequest, SaveDocumentOutcome, SaveDocumentRequest,
    SearchNotesRequest, SourceId, SourceRevision, VaultId, VaultIndexPort, VaultKind,
    VaultStoragePort,
};
use weftleaf_storage::{LocalVaultIndex, LocalVaultStorage};

use crate::error::MobileError;
use crate::layout::SandboxLayout;
use crate::memory_view::{
    ListMemoryCardsInput, MemoryCardDetailDto, MemoryCardPageDto, ensure_notes_vault_writable,
    execute_list_memory_cards, execute_read_memory_card,
};
use crate::quick_note::{execute_capture_quick_note, execute_list_inbox_notes};
use crate::sync::MobileSyncCoordinator;
use crate::sync_types::{
    AttachmentGovernanceInput, AttachmentGovernanceReportDto, AttachmentMetaDto,
    BindVaultSyncInput, ClearSyncCacheResultDto, DownloadAttachmentInput,
    DownloadAttachmentResultDto, ImportLocalFileInput, OutboxScanSummaryDto, PairDeviceInput,
    PairDeviceOutcome, PairingQrInfo, RecoveryPreviewDto, ResolveConflictInput,
    ResolveConflictOutcome, RunSyncPassInput, SyncOutboxEntryDto, SyncPassSummaryDto,
    UnbindVaultSyncInput, UnpinAttachmentInput, VaultSyncStatusDto,
};
use crate::types::{
    CreateDocumentInput, DeleteDocumentInput, DeleteDocumentResult, DocumentView, EntryKindDto,
    EntryPage, EntrySortOrder, ExternalStateResult, ImportedAttachmentDto, InboxNotesPageDto,
    IndexRebuildReportDto, IndexStatusDto, ListEntriesRequest, ListInboxNotesInput, LocateOutcome,
    LocateSourceInput, MobileEngineConfig, MobileEngineInfo, MobileVaultSummary, NoteMetadataDto,
    QuickNoteInput, QuickNoteResult, QuickOpenInput, QuickOpenItemDto, RecoveryDraftInput,
    RecoveryItem, RenameDocumentInput, RenameDocumentResult, SaveDocumentInput, SaveDocumentResult,
    SearchPage, SearchVaultRequest, StorageBreakdownDto, SyncBadgeDto, TagSummaryDto,
    VaultEntryItem,
};
use crate::vault_archive::{
    ExportVaultZipInput, ExportVaultZipResult, ImportVaultDirectoryInput, ImportVaultResult,
    ImportVaultZipInput, execute_export_vault_to_zip, execute_import_vault_from_directory,
    execute_import_vault_from_zip,
};

const DEFAULT_LIST_LIMIT: usize = 100;
const MAX_LIST_LIMIT: usize = 500;
const DIRECTORY_SCAN_BATCH_LIMIT: usize = 1_000;
const MAX_SORTABLE_DIRECTORY_ENTRIES: usize = 20_000;

/// Reusable cancellation flag passed into long-running FFI calls (index scans / rebuilds).
#[derive(Debug, Default, uniffi::Object)]
pub struct MobileCancelToken {
    flag: AtomicBool,
}

#[uniffi::export]
impl MobileCancelToken {
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            flag: AtomicBool::new(false),
        })
    }

    pub fn cancel(&self) {
        self.flag.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }
}

impl MobileCancelToken {
    pub(crate) fn as_atomic(&self) -> &AtomicBool {
        &self.flag
    }
}

/// Process-level mobile core engine backed by `weftleaf-storage` (`state.sqlite` + FTS5 `index.sqlite`)
/// and `weftleaf-sync` (Sync Protocol v1).
#[derive(uniffi::Object)]
pub struct MobileEngine {
    layout: SandboxLayout,
    storage: Arc<LocalVaultStorage>,
    index: LocalVaultIndex,
    sync: MobileSyncCoordinator,
    shutdown: AtomicBool,
    _event_throttle_ms: u64,
}

#[uniffi::export]
impl MobileEngine {
    /// Initializes the dual-zone sandbox layout, opens `profile/state.sqlite` in `filesDir`,
    /// opens the rebuildable FTS5 `index/index.sqlite` in `cacheDir`, and starts the bounded
    /// mobile sync runtime.
    #[uniffi::constructor]
    pub fn open(config: MobileEngineConfig) -> Result<Arc<Self>, MobileError> {
        let layout =
            SandboxLayout::initialize(&config.persistent_files_dir, &config.evictable_cache_dir)?;
        let storage = Arc::new(LocalVaultStorage::open(
            &layout.state_db_path,
            layout.config_path.clone(),
        )?);
        let index = LocalVaultIndex::open(storage.state_db(), &layout.index_db_path)?;
        let sync = MobileSyncCoordinator::new(
            Arc::clone(&storage),
            layout.clone(),
            config.tokio_worker_threads,
            config.tokio_max_blocking_threads,
        )?;

        Ok(Arc::new(Self {
            layout,
            storage,
            index,
            sync,
            shutdown: AtomicBool::new(false),
            _event_throttle_ms: config.event_throttle_ms.clamp(50, 5_000),
        }))
    }

    /// Marks the engine closed and cancels active sync passes so subsequent FFI operations fail
    /// cleanly with `MobileError::Busy`.
    pub fn shutdown(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
        self.sync.shutdown_all();
    }

    /// Returns schema versions, paths, startup warnings, and honest capability flags.
    pub fn engine_info(&self) -> Result<MobileEngineInfo, MobileError> {
        self.ensure_open()?;
        let mut warnings = self.storage.startup_warnings();
        warnings.extend(self.index.startup_warnings());
        Ok(MobileEngineInfo {
            core_version: env!("CARGO_PKG_VERSION").to_string(),
            state_db_schema_version: self.storage.state_db_schema_version(),
            index_db_schema_version: self.index.index_db_schema_version(),
            persistent_files_dir: self.layout.persistent_root.to_string_lossy().into_owned(),
            evictable_cache_dir: self.layout.cache_root.to_string_lossy().into_owned(),
            state_db_path: self.layout.state_db_path.to_string_lossy().into_owned(),
            index_db_path: self.layout.index_db_path.to_string_lossy().into_owned(),
            startup_warnings: warnings,
            sync_available: true,
        })
    }

    // ── Vault Lifecycle & Paginated Directory Listing ─────────────────────────

    pub fn list_vaults(&self) -> Result<Vec<MobileVaultSummary>, MobileError> {
        self.ensure_open()?;
        Ok(self
            .storage
            .list_vaults()?
            .into_iter()
            .map(MobileVaultSummary::from)
            .collect())
    }

    /// Creates a new local Notes vault inside `<persistent_files_dir>/vaults/<name>`.
    pub fn create_local_vault(&self, name: String) -> Result<MobileVaultSummary, MobileError> {
        self.ensure_open()?;
        let summary = self.storage.create_vault(&CreateVaultRequest {
            parent_dir: self.layout.vaults_dir.to_string_lossy().into_owned(),
            name,
            kind: VaultKind::Notes,
            memory_scope: None,
        })?;
        Ok(MobileVaultSummary::from(summary))
    }

    /// Registers and opens an existing local vault folder on disk (creating `.weftleaf/vault.json` if needed).
    pub fn open_vault(&self, root_path: String) -> Result<MobileVaultSummary, MobileError> {
        self.ensure_open()?;
        let summary = self.storage.open_vault(Path::new(root_path.trim()))?;
        Ok(MobileVaultSummary::from(summary))
    }

    /// Unregisters a vault from `state.sqlite` and clears its derived index without deleting user files.
    pub fn remove_vault(&self, vault_id: String) -> Result<(), MobileError> {
        self.ensure_open()?;
        let vid = parse_vault_id(&vault_id)?;
        self.sync.clear_vault_auth(vid);
        let _ = self.index.clear_vault_index(vid);
        self.storage.remove_vault(vid)?;
        Ok(())
    }

    /// Lists entries inside a vault directory with sorting and cursor-based pagination.
    pub fn list_entries(&self, req: ListEntriesRequest) -> Result<EntryPage, MobileError> {
        self.ensure_open()?;
        let vid = parse_vault_id(&req.vault_id)?;
        let sort = req.sort.unwrap_or_default();
        let offset = usize::try_from(req.cursor.unwrap_or(0))
            .map_err(|_| MobileError::invalid_input("cursor exceeds platform usize range"))?;
        let limit = req
            .limit
            .map(|l| (l as usize).clamp(1, MAX_LIST_LIMIT))
            .unwrap_or(DEFAULT_LIST_LIMIT);

        let (folder_path, total_count, page_entries, next_offset) =
            if sort == EntrySortOrder::NameAsc {
                let listing = self
                    .storage
                    .list_directory(vid, &req.folder_path, offset, limit)?;
                (
                    listing.relative_dir,
                    listing.total_count,
                    listing.entries,
                    listing.next_offset,
                )
            } else {
                let mut all_entries = Vec::new();
                let mut batch_offset = 0usize;
                let clean_dir;
                loop {
                    let listing = self.storage.list_directory(
                        vid,
                        &req.folder_path,
                        batch_offset,
                        DIRECTORY_SCAN_BATCH_LIMIT,
                    )?;
                    let current_dir = listing.relative_dir;
                    all_entries.extend(listing.entries);
                    let Some(next) = listing.next_offset else {
                        clean_dir = current_dir;
                        break;
                    };
                    if all_entries.len() >= MAX_SORTABLE_DIRECTORY_ENTRIES {
                        clean_dir = current_dir;
                        break;
                    }
                    batch_offset = next;
                }

                sort_directory_entries(&mut all_entries, sort);
                let total = all_entries.len();
                let sliced: Vec<_> = all_entries.into_iter().skip(offset).take(limit).collect();
                let next = (offset + sliced.len() < total).then_some(offset + sliced.len());
                (clean_dir, total, sliced, next)
            };

        let mut items = Vec::with_capacity(page_entries.len());
        for entry in page_entries {
            let source_id = if entry.kind != weftleaf_core::DirectoryEntryKind::Directory {
                self.storage
                    .state_db()
                    .find_source_identity_by_path(vid, &entry.relative_path)
                    .ok()
                    .flatten()
                    .map(|id| id.source_id.to_string())
            } else {
                None
            };
            items.push(VaultEntryItem {
                relative_path: entry.relative_path,
                name: entry.name,
                kind: EntryKindDto::from(entry.kind),
                size_bytes: entry.size_bytes,
                modified_unix_ms: entry.modified_unix_ms,
                created_unix_ms: entry.created_unix_ms,
                source_id,
                display_title: entry.display_title,
            });
        }

        Ok(EntryPage {
            vault_id: vid.to_string(),
            folder_path,
            entries: items,
            total_count: total_count as u64,
            next_cursor: next_offset.map(|n| n as u64),
        })
    }

    // ── Local Document Read / Write / Rename / Delete / Recovery ──────────────

    /// Opens a Markdown document by vault-relative path, preserving original BOM/newline metadata.
    pub fn open_document(
        &self,
        vault_id: String,
        relative_path: String,
    ) -> Result<DocumentView, MobileError> {
        self.ensure_open()?;
        let vid = parse_vault_id(&vault_id)?;
        let opened = self.storage.open_document(vid, &relative_path)?;
        Ok(self.enrich_document_view(vid, opened))
    }

    /// Opens a Markdown document by its stable `source_id` (ANDROID_SPEC §03.2).
    pub fn read_document(
        &self,
        vault_id: String,
        source_id: String,
    ) -> Result<DocumentView, MobileError> {
        self.ensure_open()?;
        let vid = parse_vault_id(&vault_id)?;
        let sid = parse_source_id(&source_id)?;
        let identity = self.storage.state_db().get_source_identity(vid, sid)?;
        let opened = self.storage.open_document(vid, &identity.relative_path)?;
        Ok(self.enrich_document_view(vid, opened))
    }

    /// Creates a new Markdown note safely (never overwriting existing files), indexes it in FTS5,
    /// and stages it to `sync_outbox` immediately when the vault is bound for cloud sync.
    pub fn create_document(&self, req: CreateDocumentInput) -> Result<DocumentView, MobileError> {
        self.ensure_open()?;
        let vid = parse_vault_id(&req.vault_id)?;
        ensure_notes_vault_writable(&self.storage, vid, "create_document")?;
        let op_id = parse_optional_operation_id(req.operation_id.as_deref())?;

        let opened = self.storage.create_document(CreateDocumentRequest {
            vault_id: vid,
            relative_path: req.target_path,
            content: req.initial_text,
            operation_id: op_id,
            auto_rename_on_conflict: req.auto_rename_on_conflict,
        })?;
        self.refresh_single_path_best_effort(vid, &opened.relative_path);
        self.sync.enqueue_local_put_if_bound(
            vid,
            opened.source_id,
            &opened.relative_path,
            Some(op_id),
        );
        Ok(self.enrich_document_view(vid, opened))
    }

    /// Saves a document using optimistic concurrency (`expected_revision`), crash-safe replacement,
    /// idempotent `operation_id`, immediate FTS5 index refresh, and immediate offline `sync_outbox` staging.
    pub fn save_document(&self, req: SaveDocumentInput) -> Result<SaveDocumentResult, MobileError> {
        self.ensure_open()?;
        let vid = parse_vault_id(&req.vault_id)?;
        ensure_notes_vault_writable(&self.storage, vid, "save_document")?;
        let sid = parse_source_id(&req.source_id)?;
        let expected_revision = SourceRevision::parse(req.expected_revision)?;
        let op_id = parse_optional_operation_id(req.operation_id.as_deref())?;

        let old_relative_path = self
            .storage
            .state_db()
            .get_source_identity(vid, sid)
            .ok()
            .map(|id| id.relative_path);

        let outcome = self.storage.save_document(SaveDocumentRequest {
            vault_id: vid,
            source_id: sid,
            expected_revision,
            content: req.new_text,
            encoding: req.encoding.into(),
            operation_id: op_id,
            options: DocumentWriteOptions {
                line_ending_override: req.line_ending_override.map(Into::into),
                sync_filename_with_title: req.sync_filename_with_title,
            },
        })?;

        let (index_state, sync_badge) = match &outcome {
            SaveDocumentOutcome::Saved {
                new_revision,
                new_relative_path,
                ..
            } => {
                let effective_path = new_relative_path
                    .as_deref()
                    .or(old_relative_path.as_deref())
                    .map(ToOwned::to_owned)
                    .or_else(|| {
                        self.storage
                            .state_db()
                            .get_source_identity(vid, sid)
                            .ok()
                            .map(|id| id.relative_path)
                    });
                let idx = if let Some(new_path) = new_relative_path {
                    if let Some(ref old_path) = old_relative_path
                        && old_path != new_path
                    {
                        self.refresh_single_path_best_effort(vid, old_path);
                    }
                    self.refresh_single_path_best_effort(vid, new_path)
                } else {
                    self.refresh_source_id_best_effort(vid, sid)
                };
                let badge = if let Some(ref rel) = effective_path {
                    self.sync
                        .enqueue_local_put_if_bound(vid, sid, rel, Some(op_id));
                    self.sync.compute_document_sync_badge(
                        vid,
                        sid,
                        rel,
                        new_revision.as_str(),
                        false,
                    )
                } else {
                    SyncBadgeDto::SavedLocal
                };
                (idx, badge)
            }
            SaveDocumentOutcome::CommittedWithConflict { .. } => {
                if let Ok(id) = self.storage.state_db().get_source_identity(vid, sid) {
                    self.sync
                        .enqueue_local_put_if_bound(vid, sid, &id.relative_path, Some(op_id));
                }
                (
                    self.refresh_source_id_best_effort(vid, sid),
                    SyncBadgeDto::Conflict,
                )
            }
            SaveDocumentOutcome::Conflict { .. } => (IndexState::Ready, SyncBadgeDto::Conflict),
        };

        Ok(SaveDocumentResult::from_core(
            outcome,
            index_state,
            sync_badge,
        ))
    }

    /// Renames a file inside the vault (optionally synchronizing the primary H1 heading),
    /// updates the derived FTS5 index, and stages the rename into `sync_outbox` when bound.
    pub fn rename_document(
        &self,
        req: RenameDocumentInput,
    ) -> Result<RenameDocumentResult, MobileError> {
        self.ensure_open()?;
        let vid = parse_vault_id(&req.vault_id)?;
        ensure_notes_vault_writable(&self.storage, vid, "rename_document")?;
        let expected_revision = match req.expected_revision {
            Some(raw) => Some(SourceRevision::parse(raw)?),
            None => None,
        };
        let op_id = parse_optional_operation_id(req.operation_id.as_deref())?;

        let resp = self.storage.rename_document(RenameDocumentRequest {
            vault_id: vid,
            relative_path: req.relative_path,
            new_name: req.new_name,
            sync_primary_heading: req.sync_primary_heading,
            expected_revision,
            operation_id: op_id,
        })?;

        self.refresh_single_path_best_effort(vid, &resp.old_relative_path);
        self.refresh_single_path_best_effort(vid, &resp.new_relative_path);
        if let Some(sid) = resp.source_id {
            self.sync
                .enqueue_local_put_if_bound(vid, sid, &resp.new_relative_path, Some(op_id));
        }
        Ok(RenameDocumentResult::from(resp))
    }

    /// Deletes a file inside the vault, purges its derived FTS5 index entries immediately,
    /// and stages a tombstone into `sync_outbox` when bound.
    pub fn delete_document(
        &self,
        req: DeleteDocumentInput,
    ) -> Result<DeleteDocumentResult, MobileError> {
        self.ensure_open()?;
        let vid = parse_vault_id(&req.vault_id)?;
        ensure_notes_vault_writable(&self.storage, vid, "delete_document")?;
        let op_id = parse_optional_operation_id(req.operation_id.as_deref())?;

        let resp = self.storage.delete_document(DeleteDocumentRequest {
            vault_id: vid,
            relative_path: req.relative_path,
            move_to_trash: req.move_to_trash,
            operation_id: op_id,
        })?;

        self.refresh_single_path_best_effort(vid, &resp.relative_path);
        if let Some(sid) = resp.source_id {
            self.sync
                .enqueue_local_delete_if_bound(vid, sid, Some(op_id));
        }
        Ok(DeleteDocumentResult {
            source_id: resp.source_id.map(|id| id.to_string()),
            relative_path: resp.relative_path,
            moved_to_trash: resp.moved_to_trash,
        })
    }

    /// Persists an uncommitted recovery draft into `<vault>/.weftleaf/recovery/` (e.g. when Android
    /// moves to background while IME is still in composing state).
    pub fn save_recovery_draft(
        &self,
        req: RecoveryDraftInput,
    ) -> Result<RecoveryItem, MobileError> {
        self.ensure_open()?;
        let vid = parse_vault_id(&req.vault_id)?;
        let sid = parse_source_id(&req.source_id)?;
        let base_revision = SourceRevision::parse(req.base_revision)?;

        let rec = self.storage.save_recovery_draft(RecoveryDraftRequest {
            vault_id: vid,
            source_id: sid,
            relative_path: req.relative_path,
            base_revision,
            buffer_revision: BufferRevision::new(req.buffer_revision),
            content: req.content,
        })?;
        Ok(RecoveryItem::from(rec))
    }

    pub fn list_recoveries(&self, vault_id: String) -> Result<Vec<RecoveryItem>, MobileError> {
        self.ensure_open()?;
        let vid = parse_vault_id(&vault_id)?;
        Ok(self
            .storage
            .list_recoveries(vid)?
            .into_iter()
            .map(RecoveryItem::from)
            .collect())
    }

    pub fn resolve_recoveries(
        &self,
        vault_id: String,
        recovery_id: Option<String>,
    ) -> Result<u64, MobileError> {
        self.ensure_open()?;
        let vid = parse_vault_id(&vault_id)?;
        let count = self
            .storage
            .resolve_recoveries(vid, recovery_id.as_deref())?;
        Ok(count as u64)
    }

    pub fn check_document_state(
        &self,
        vault_id: String,
        source_id: String,
        known_revision: String,
    ) -> Result<ExternalStateResult, MobileError> {
        self.ensure_open()?;
        let vid = parse_vault_id(&vault_id)?;
        let sid = parse_source_id(&source_id)?;
        let rev = SourceRevision::parse(known_revision)?;
        let state = self.storage.check_document_state(vid, sid, &rev)?;
        Ok(ExternalStateResult::from(state))
    }

    // ── FTS5 Search, Quick Open, Indexing & Stale-Safe Locate ────────────────

    pub fn index_status(&self, vault_id: Option<String>) -> Result<IndexStatusDto, MobileError> {
        self.ensure_open()?;
        let vid = match vault_id {
            Some(raw) => Some(parse_vault_id(&raw)?),
            None => None,
        };
        Ok(IndexStatusDto::from(self.index.index_status(vid)?))
    }

    /// Incrementally scans a vault to reconcile created, modified, or removed Markdown files into FTS5.
    pub fn scan_vault_incremental(
        &self,
        vault_id: String,
        cancel: Option<Arc<MobileCancelToken>>,
    ) -> Result<IndexRebuildReportDto, MobileError> {
        self.ensure_open()?;
        let vid = parse_vault_id(&vault_id)?;
        let fallback_cancel = AtomicBool::new(false);
        let flag = cancel
            .as_deref()
            .map(MobileCancelToken::as_atomic)
            .unwrap_or(&fallback_cancel);
        let report = self.index.scan_vault_incremental(vid, flag)?;
        Ok(IndexRebuildReportDto::from(report))
    }

    /// Rebuilds a vault's derived FTS5 index from scratch without touching `state.sqlite` or notes.
    pub fn rebuild_vault_index(
        &self,
        vault_id: String,
        cancel: Option<Arc<MobileCancelToken>>,
    ) -> Result<IndexRebuildReportDto, MobileError> {
        self.ensure_open()?;
        let vid = parse_vault_id(&vault_id)?;
        let fallback_cancel = AtomicBool::new(false);
        let flag = cancel
            .as_deref()
            .map(MobileCancelToken::as_atomic)
            .unwrap_or(&fallback_cancel);
        let report = self.index.rebuild_vault_index(vid, flag)?;
        Ok(IndexRebuildReportDto::from(report))
    }

    /// Executes paginated dictionary-free CJK/code FTS5 search within a vault.
    pub fn search_vault(&self, req: SearchVaultRequest) -> Result<SearchPage, MobileError> {
        self.ensure_open()?;
        let vid = parse_vault_id(&req.vault_id)?;
        let resp = self.index.search_notes(&SearchNotesRequest {
            vault_id: vid,
            query: req.query,
            tag_filter: req.tag_filter,
            limit: req.limit.map(|v| v as usize),
            cursor: req.cursor,
        })?;
        Ok(SearchPage::from(resp))
    }

    /// Fast title/path/heading lookup for mobile quick-open sheet.
    pub fn quick_open(&self, req: QuickOpenInput) -> Result<Vec<QuickOpenItemDto>, MobileError> {
        self.ensure_open()?;
        let vid = parse_vault_id(&req.vault_id)?;
        let items = self.index.quick_open(&QuickOpenRequest {
            vault_id: vid,
            query: req.query,
            tag_filter: req.tag_filter,
            limit: req.limit.map(|v| v as usize),
        })?;
        Ok(items.into_iter().map(QuickOpenItemDto::from).collect())
    }

    pub fn list_tags(&self, vault_id: String) -> Result<Vec<TagSummaryDto>, MobileError> {
        self.ensure_open()?;
        let vid = parse_vault_id(&vault_id)?;
        Ok(self
            .index
            .list_tags(vid)?
            .into_iter()
            .map(TagSummaryDto::from)
            .collect())
    }

    /// Verifies a search/backlink source reference against live bytes on disk.
    pub fn locate_source(&self, req: LocateSourceInput) -> Result<LocateOutcome, MobileError> {
        self.ensure_open()?;
        let vid = parse_vault_id(&req.vault_id)?;
        let sid = parse_source_id(&req.source_id)?;
        let expected_revision = SourceRevision::parse(req.expected_revision)?;
        let range = req.range.try_into()?;

        let resp = self.index.locate_source(&LocateSourceRequest {
            vault_id: vid,
            source_id: sid,
            expected_revision,
            range,
            expected_heading: req.expected_heading,
        })?;
        Ok(LocateOutcome::from(resp))
    }

    /// Returns indexed headings, tags, outgoing links, and backlinks for a note.
    pub fn get_note_metadata(
        &self,
        vault_id: String,
        source_id: String,
    ) -> Result<NoteMetadataDto, MobileError> {
        self.ensure_open()?;
        let vid = parse_vault_id(&vault_id)?;
        let sid = parse_source_id(&source_id)?;
        Ok(NoteMetadataDto::from(
            self.index.get_note_metadata(vid, sid)?,
        ))
    }

    // ── Offline Quick-Note Capture (离线闪念) ─────────────────────────────────

    /// Captures an offline quick note (text, optional URL, tags, and staged local attachment paths)
    /// into `<inbox_folder>` atomically, indexes it immediately in FTS5, stages it to `sync_outbox`
    /// when bound, and supports `operation_id` idempotent retry across process kills.
    pub fn capture_quick_note(&self, req: QuickNoteInput) -> Result<QuickNoteResult, MobileError> {
        self.ensure_open()?;
        let vid = parse_vault_id(&req.vault_id)?;
        ensure_notes_vault_writable(&self.storage, vid, "capture_quick_note")?;
        let op_id = parse_optional_operation_id(req.operation_id.as_deref())?;
        let mut result = execute_capture_quick_note(&self.storage, &self.index, vid, op_id, &req)?;

        if let Ok(doc_sid) = SourceId::from_str(&result.document.source_id) {
            self.sync.enqueue_local_put_if_bound(
                vid,
                doc_sid,
                &result.document.relative_path,
                Some(op_id),
            );
            for att in &result.imported_attachments {
                if let Some(ref sid_str) = att.source_id
                    && let Ok(att_sid) = SourceId::from_str(sid_str)
                {
                    self.sync.enqueue_local_put_if_bound(
                        vid,
                        att_sid,
                        &att.vault_relative_path,
                        None,
                    );
                }
            }
            let badge = self.sync.compute_document_sync_badge(
                vid,
                doc_sid,
                &result.document.relative_path,
                &result.document.revision,
                result.document.has_conflict,
            );
            result.document.sync_badge = badge;
            result.sync_badge = badge;
        }
        Ok(result)
    }

    /// Lists recent fleeting-thought notes inside `<inbox_folder>`, sorted newest-first,
    /// working 100% offline directly from vault storage.
    pub fn list_inbox_notes(
        &self,
        req: ListInboxNotesInput,
    ) -> Result<InboxNotesPageDto, MobileError> {
        self.ensure_open()?;
        let vid = parse_vault_id(&req.vault_id)?;
        execute_list_inbox_notes(&self.storage, vid, &req)
    }

    // ── Cloud Sync, Pairing, Conflict Center & Lazy Attachments (Stage 3) ────

    /// Parses and validates a `weftleaf-server pair --qr` JSON payload.
    pub fn parse_pairing_qr(&self, payload: String) -> Result<PairingQrInfo, MobileError> {
        self.ensure_open()?;
        MobileSyncCoordinator::parse_pairing_qr(&payload)
    }

    /// Exchanges a one-time pairing code for a revocable device token without persisting the token
    /// inside `state.sqlite` (Kotlin must store `device_token` in Android Keystore).
    pub fn pair_device(&self, req: PairDeviceInput) -> Result<PairDeviceOutcome, MobileError> {
        self.ensure_open()?;
        self.sync.pair_device(req)
    }

    /// Binds a local `Notes` vault to a remote vault and loads the Keystore token into memory.
    pub fn bind_vault_sync(
        &self,
        req: BindVaultSyncInput,
    ) -> Result<VaultSyncStatusDto, MobileError> {
        self.ensure_open()?;
        self.sync.bind_vault(req)
    }

    /// Injects a Keystore-managed `device_token` into memory after process startup / WorkManager wake.
    pub fn configure_vault_auth(
        &self,
        vault_id: String,
        device_token: String,
    ) -> Result<(), MobileError> {
        self.ensure_open()?;
        let vid = parse_vault_id(&vault_id)?;
        self.sync.configure_vault_auth(vid, device_token)
    }

    /// Evicts the in-memory `device_token` for `vault_id`.
    pub fn clear_vault_auth(&self, vault_id: String) -> Result<(), MobileError> {
        self.ensure_open()?;
        let vid = parse_vault_id(&vault_id)?;
        self.sync.clear_vault_auth(vid);
        Ok(())
    }

    /// Pauses or resumes cloud sync without discarding the binding or local outbox.
    pub fn set_vault_sync_enabled(
        &self,
        vault_id: String,
        enabled: bool,
    ) -> Result<VaultSyncStatusDto, MobileError> {
        self.ensure_open()?;
        let vid = parse_vault_id(&vault_id)?;
        self.sync.set_sync_enabled(vid, enabled)
    }

    /// Unbinds a vault from cloud sync (optionally revoking the remote device credential).
    /// Never deletes local notes, attachments, or recovery copies.
    pub fn unbind_vault_sync(&self, req: UnbindVaultSyncInput) -> Result<(), MobileError> {
        self.ensure_open()?;
        self.sync.unbind_vault(req)
    }

    /// Returns the live cloud sync status for a vault.
    pub fn get_sync_status(&self, vault_id: String) -> Result<VaultSyncStatusDto, MobileError> {
        self.ensure_open()?;
        let vid = parse_vault_id(&vault_id)?;
        self.sync.get_sync_status(vid)
    }

    /// Lists persisted `sync_outbox` entries for diagnostics and UI status badges.
    pub fn list_sync_outbox(
        &self,
        vault_id: String,
    ) -> Result<Vec<SyncOutboxEntryDto>, MobileError> {
        self.ensure_open()?;
        let vid = parse_vault_id(&vault_id)?;
        self.sync.list_outbox(vid)
    }

    /// Performs an offline local scan to stage any unqueued changes into `sync_outbox`.
    pub fn scan_sync_outbox(&self, vault_id: String) -> Result<OutboxScanSummaryDto, MobileError> {
        self.ensure_open()?;
        let vid = parse_vault_id(&vault_id)?;
        self.sync.scan_outbox(vid)
    }

    /// Subscribes to wake-ups for a foreground vault. Dropping the handle closes the stream.
    pub fn open_sync_events(
        &self,
        vault_id: String,
        allow_insecure_http: bool,
    ) -> Result<Arc<crate::MobileSyncEvents>, MobileError> {
        self.ensure_open()?;
        self.sync
            .open_sync_events(parse_vault_id(&vault_id)?, allow_insecure_http)
    }

    /// Executes a serialized, cancellable, deadline-bounded bidirectional sync pass.
    /// Shared by foreground sync triggers and Android `WorkManager` workers.
    pub fn run_sync_pass(
        &self,
        req: RunSyncPassInput,
        cancel: Option<Arc<MobileCancelToken>>,
    ) -> Result<SyncPassSummaryDto, MobileError> {
        self.ensure_open()?;
        let flag = cancel.as_deref().map(MobileCancelToken::as_atomic);
        self.sync
            .run_sync_pass(req, &self.index, flag, &self.shutdown)
    }

    /// Reads safe preview metadata (and bounded UTF-8 text preview when applicable) for a recovery copy.
    pub fn read_recovery_preview(
        &self,
        vault_id: String,
        recovery_id: String,
        max_bytes: Option<u64>,
    ) -> Result<RecoveryPreviewDto, MobileError> {
        self.ensure_open()?;
        let vid = parse_vault_id(&vault_id)?;
        self.sync
            .read_recovery_preview(vid, &recovery_id, max_bytes)
    }

    /// Resolves a conflict recovery record by keeping current, restoring the recovery copy, or saving as a new copy.
    pub fn resolve_conflict(
        &self,
        req: ResolveConflictInput,
    ) -> Result<ResolveConflictOutcome, MobileError> {
        self.ensure_open()?;
        self.sync.resolve_conflict(req, &self.index)
    }

    /// Inspects a single attachment's materialization state (`RemoteOnly`/`Cached`/`Pinned`/`LocalPending`).
    pub fn inspect_attachment(
        &self,
        vault_id: String,
        source_id: String,
    ) -> Result<AttachmentMetaDto, MobileError> {
        self.ensure_open()?;
        let vid = parse_vault_id(&vault_id)?;
        let sid = parse_source_id(&source_id)?;
        self.sync.inspect_attachment(vid, sid)
    }

    /// Lists all vault attachments (including `RemoteOnly` lazy metadata) without downloading any bytes.
    pub fn list_vault_attachments(
        &self,
        vault_id: String,
    ) -> Result<Vec<AttachmentMetaDto>, MobileError> {
        self.ensure_open()?;
        let vid = parse_vault_id(&vault_id)?;
        self.sync.list_attachments(vid)
    }

    /// Downloads (or resumes downloading via HTTP Range) a remote attachment, verifying full BLAKE3 before publishing.
    pub fn download_attachment(
        &self,
        req: DownloadAttachmentInput,
        cancel: Option<Arc<MobileCancelToken>>,
    ) -> Result<DownloadAttachmentResultDto, MobileError> {
        self.ensure_open()?;
        let flag = cancel.as_deref().map(MobileCancelToken::as_atomic);
        self.sync.download_attachment(req, flag, &self.shutdown)
    }

    /// Safely unpins a synced attachment from persistent `filesDir/vaults/` without triggering remote delete.
    pub fn unpin_attachment(
        &self,
        req: UnpinAttachmentInput,
    ) -> Result<AttachmentMetaDto, MobileError> {
        self.ensure_open()?;
        self.sync.unpin_attachment(req)
    }

    /// Streams a local file by temp path handle into the vault without passing large byte arrays over FFI.
    pub fn import_local_file(
        &self,
        req: ImportLocalFileInput,
    ) -> Result<ImportedAttachmentDto, MobileError> {
        self.ensure_open()?;
        let vid = parse_vault_id(&req.vault_id)?;
        ensure_notes_vault_writable(&self.storage, vid, "import_local_file")?;
        self.sync.import_local_file(req)
    }

    /// Runs the cross-platform shared attachment space governance analyzer (`CLOUD_SYNC_SPEC` §07.3),
    /// strictly separating evictable `cacheDir` files from Vault originals while analyzing duplicates
    /// and Markdown/Canvas reference counts (including 0 B remote-only lazy attachments).
    pub fn inspect_attachment_governance(
        &self,
        req: AttachmentGovernanceInput,
    ) -> Result<AttachmentGovernanceReportDto, MobileError> {
        self.ensure_open()?;
        self.sync.inspect_attachment_governance(req)
    }

    /// Clears only evictable local sync cache files for `vault_id` (`cacheDir/{blobs,thumbnails}`).
    /// Never deletes Vault originals, `state.sqlite`, recovery copies, or pending outbox staging.
    pub fn clear_evictable_sync_cache(
        &self,
        vault_id: String,
    ) -> Result<ClearSyncCacheResultDto, MobileError> {
        self.ensure_open()?;
        let vid = parse_vault_id(&vault_id)?;
        self.sync.clear_evictable_sync_cache(vid)
    }

    // ── Dual-Zone Sandbox Storage Governance ──────────────────────────────────

    /// Returns persistent vs evictable disk usage breakdown (ANDROID_SPEC §02 & §03.2).
    pub fn get_storage_breakdown(
        &self,
        vault_id: Option<String>,
    ) -> Result<StorageBreakdownDto, MobileError> {
        self.ensure_open()?;
        let vault_root = match vault_id {
            Some(raw) => {
                let vid = parse_vault_id(&raw)?;
                let vault = self.storage.state_db().get_vault(vid)?;
                Some(vault.root_path)
            }
            None => None,
        };
        Ok(self.layout.storage_breakdown(vault_root.as_deref()))
    }

    /// Evicts cached files strictly inside `cacheDir/blobs` and `cacheDir/thumbnails` (oldest first).
    /// Never touches vault originals, `state.sqlite`, recovery files, or pending outbox staging.
    pub fn evict_cache(
        &self,
        vault_id: Option<String>,
        target_free_bytes: Option<u64>,
    ) -> Result<u64, MobileError> {
        self.ensure_open()?;
        let sub = match vault_id {
            Some(raw) => Some(parse_vault_id(&raw)?.to_string()),
            None => None,
        };
        self.layout
            .evict_evictable_media_cache(sub.as_deref(), target_free_bytes)
    }

    // ── Sandbox ZIP Export / Local Import (M4) ───────────────────────────────

    /// Exports a sandbox vault (all `.md`, `.canvas`, and materialized/cached attachments)
    /// into a standard UTF-8 ZIP archive via streaming file handles without altering raw bytes.
    pub fn export_vault_to_zip(
        &self,
        req: ExportVaultZipInput,
        cancel: Option<Arc<MobileCancelToken>>,
    ) -> Result<ExportVaultZipResult, MobileError> {
        self.ensure_open()?;
        let vid = parse_vault_id(&req.vault_id)?;
        let fallback_cancel = AtomicBool::new(false);
        let flag = cancel
            .as_deref()
            .map(MobileCancelToken::as_atomic)
            .unwrap_or(&fallback_cancel);
        execute_export_vault_to_zip(&self.storage, &self.layout, vid, &req, flag)
    }

    /// Imports a standard ZIP archive into a new or existing sandbox vault through the sole Rust
    /// writer, preserving raw bytes (BOM/CRLF), preventing Zip Slip/Bomb, registering source
    /// identities, enqueuing cloud sync outbox when bound, and refreshing FTS5 search index.
    pub fn import_vault_from_zip(
        &self,
        req: ImportVaultZipInput,
        cancel: Option<Arc<MobileCancelToken>>,
    ) -> Result<ImportVaultResult, MobileError> {
        self.ensure_open()?;
        let fallback_cancel = AtomicBool::new(false);
        let flag = cancel
            .as_deref()
            .map(MobileCancelToken::as_atomic)
            .unwrap_or(&fallback_cancel);
        execute_import_vault_from_zip(
            &self.storage,
            &self.index,
            &self.sync,
            &self.layout,
            &req,
            flag,
        )
    }

    /// Imports a staged local directory into a new or existing sandbox vault through the sole Rust
    /// writer with the same safety, conflict policy, outbox, and FTS5 guarantees as ZIP import.
    pub fn import_vault_from_directory(
        &self,
        req: ImportVaultDirectoryInput,
        cancel: Option<Arc<MobileCancelToken>>,
    ) -> Result<ImportVaultResult, MobileError> {
        self.ensure_open()?;
        let fallback_cancel = AtomicBool::new(false);
        let flag = cancel
            .as_deref()
            .map(MobileCancelToken::as_atomic)
            .unwrap_or(&fallback_cancel);
        execute_import_vault_from_directory(
            &self.storage,
            &self.index,
            &self.sync,
            &self.layout,
            &req,
            flag,
        )
    }

    // ── Read-Only Memory Card View (VaultKind::Memory, M4) ───────────────────

    /// Lists paginated read-only memory cards for a `VaultKind::Memory` vault.
    pub fn list_memory_cards(
        &self,
        req: ListMemoryCardsInput,
    ) -> Result<MemoryCardPageDto, MobileError> {
        self.ensure_open()?;
        let vid = parse_vault_id(&req.vault_id)?;
        execute_list_memory_cards(&self.storage, vid, &req)
    }

    /// Reads a single memory card in strictly read-only mode, returning parsed header and body.
    pub fn read_memory_card(
        &self,
        vault_id: String,
        relative_path: String,
    ) -> Result<MemoryCardDetailDto, MobileError> {
        self.ensure_open()?;
        let vid = parse_vault_id(&vault_id)?;
        execute_read_memory_card(&self.storage, vid, &relative_path)
    }
}

impl MobileEngine {
    fn enrich_document_view(
        &self,
        vault_id: VaultId,
        opened: weftleaf_core::OpenedDocument,
    ) -> DocumentView {
        let mut view = DocumentView::from(opened);
        if let Ok(sid) = SourceId::from_str(&view.source_id) {
            view.sync_badge = self.sync.compute_document_sync_badge(
                vault_id,
                sid,
                &view.relative_path,
                &view.revision,
                view.has_conflict,
            );
        }
        view
    }

    fn ensure_open(&self) -> Result<(), MobileError> {
        if self.shutdown.load(Ordering::SeqCst) {
            return Err(MobileError::busy("MobileEngine has been shut down"));
        }
        Ok(())
    }

    fn refresh_single_path_best_effort(
        &self,
        vault_id: VaultId,
        relative_path: &str,
    ) -> IndexState {
        match self.index.index_single_path(vault_id, relative_path) {
            Ok(()) => IndexState::Ready,
            Err(err) => {
                warn!(
                    vault_id = %vault_id,
                    path = %relative_path,
                    error = %err,
                    "single-path FTS5 update failed after local write; marking vault index stale"
                );
                self.index.mark_vault_stale(vault_id);
                IndexState::Stale
            }
        }
    }

    fn refresh_source_id_best_effort(&self, vault_id: VaultId, source_id: SourceId) -> IndexState {
        match self.index.index_source_id(vault_id, source_id) {
            Ok(()) => IndexState::Ready,
            Err(err) => {
                warn!(
                    vault_id = %vault_id,
                    source_id = %source_id,
                    error = %err,
                    "source_id FTS5 update failed after local write; marking vault index stale"
                );
                self.index.mark_vault_stale(vault_id);
                IndexState::Stale
            }
        }
    }
}

fn parse_vault_id(raw: &str) -> Result<VaultId, MobileError> {
    VaultId::from_str(raw.trim()).map_err(MobileError::from)
}

fn parse_source_id(raw: &str) -> Result<SourceId, MobileError> {
    SourceId::from_str(raw.trim()).map_err(MobileError::from)
}

fn parse_optional_operation_id(raw: Option<&str>) -> Result<OperationId, MobileError> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        Some(value) => OperationId::from_str(value).map_err(MobileError::from),
        None => Ok(OperationId::new()),
    }
}

fn sort_directory_entries(entries: &mut [weftleaf_core::DirectoryEntry], sort: EntrySortOrder) {
    let kind_rank = |k: weftleaf_core::DirectoryEntryKind| match k {
        weftleaf_core::DirectoryEntryKind::Directory => 0u8,
        weftleaf_core::DirectoryEntryKind::MarkdownFile => 1u8,
        weftleaf_core::DirectoryEntryKind::OtherFile => 2u8,
    };

    entries.sort_by(|a, b| {
        let base = kind_rank(a.kind).cmp(&kind_rank(b.kind));
        let ordered = match sort {
            EntrySortOrder::NameAsc => a
                .name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then_with(|| a.name.cmp(&b.name)),
            EntrySortOrder::NameDesc => b
                .name
                .to_lowercase()
                .cmp(&a.name.to_lowercase())
                .then_with(|| b.name.cmp(&a.name)),
            EntrySortOrder::ModifiedDesc => b
                .modified_unix_ms
                .unwrap_or(0)
                .cmp(&a.modified_unix_ms.unwrap_or(0))
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())),
            EntrySortOrder::ModifiedAsc => a
                .modified_unix_ms
                .unwrap_or(0)
                .cmp(&b.modified_unix_ms.unwrap_or(0))
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())),
        };
        base.then(ordered)
    });
}

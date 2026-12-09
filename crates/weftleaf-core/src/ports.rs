use std::path::Path;
use std::sync::atomic::AtomicBool;

use crate::config::{ConfigLoadOutcome, UserConfig};
use crate::document::{
    CreateDocumentRequest, CreateDocumentSnapshotRequest, DeleteDocumentRequest,
    DeleteDocumentResponse, DocumentExternalState, DocumentHistoryResponse, DocumentSnapshotDetail,
    DocumentSnapshotSummary, MergeDocumentsRequest, MergeDocumentsResponse, MoveDocumentRequest,
    MoveDocumentResponse, OpenedDocument, RecoveryDraftRequest, RecoveryDraftSummary,
    RenameDocumentRequest, RenameDocumentResponse, RestoreDocumentSnapshotRequest,
    RestoreDocumentSnapshotResponse, SaveDocumentOutcome, SaveDocumentRequest,
};
use crate::error::CoreError;
use crate::file_preview::OpenedFilePreview;
use crate::index::{
    BacklinkEntry, IndexRebuildReport, IndexStatus, LocalImageAsset, LocateSourceRequest,
    LocateSourceResponse, NoteMetadata, QuickOpenItem, QuickOpenRequest, ResolveLinkRequest,
    ResolvedLink, SaveLocalImageRequest, SavedLocalImage, SearchNotesRequest, SearchNotesResponse,
    TagSummary, VaultGraph, VaultGraphRequest,
};
use crate::memory::{
    AiClientAuth, AiClientSummary, AuthContext, ConfigureMemoryStorageRequest,
    CreateAiClientRequest, CreatedAiClient, EnsureMemoryPartitionRequest, ForgetMemoryRequest,
    ForgetMemoryResponse, ListMemoriesRequest, ListMemoriesResponse, ListMemoryEntriesRequest,
    MemoryActivityEntry, MemoryEntryDetail, MemoryEntrySummary, MemoryStorageStatus,
    MoveMemoryRequest, MoveMemoryResponse, ProjectSummary, ReadMemoryRequest, ReadMemoryResponse,
    RelocateProjectRequest, RememberRequest, RememberResponse, ResolveSessionProjectRequest,
    RollbackMemoryRequest, RollbackMemoryResponse, SessionProjectContext,
    SetMemoryProtectedRequest, UndoMemoryActivityResponse, UpdateMemoryRequest,
    UpdateMemoryResponse,
};
use crate::model::{
    ActivityId, ClientId, MemoryId, SnapshotId, SourceId, SourceRevision, VaultId,
};
use crate::vault::{
    CreateVaultRequest, DirectoryListing, ImportFilesRequest, ImportFilesResponse, MemoryScope,
    VaultKind, VaultSummary,
};

/// Core storage port implemented by `weftleaf-storage` and invoked exclusively by `weftleaf-daemon`.
pub trait VaultStoragePort: Send + Sync {
    fn state_db_schema_version(&self) -> u32;
    fn startup_warnings(&self) -> Vec<String>;

    fn open_vault(&self, root_path: &Path) -> Result<VaultSummary, CoreError>;
    fn open_vault_with_kind(
        &self,
        root_path: &Path,
        kind: VaultKind,
        memory_scope: Option<MemoryScope>,
    ) -> Result<VaultSummary, CoreError>;
    fn create_vault(&self, req: &CreateVaultRequest) -> Result<VaultSummary, CoreError>;
    fn remove_vault(&self, vault_id: VaultId) -> Result<(), CoreError>;
    fn list_vaults(&self) -> Result<Vec<VaultSummary>, CoreError>;
    fn list_directory(
        &self,
        vault_id: VaultId,
        relative_dir: &str,
        offset: usize,
        limit: usize,
    ) -> Result<DirectoryListing, CoreError>;
    fn list_vault_directories(&self, vault_id: VaultId) -> Result<Vec<String>, CoreError>;

    fn open_document(
        &self,
        vault_id: VaultId,
        relative_path: &str,
    ) -> Result<OpenedDocument, CoreError>;
    fn create_document(&self, req: CreateDocumentRequest) -> Result<OpenedDocument, CoreError>;
    fn save_document(&self, req: SaveDocumentRequest) -> Result<SaveDocumentOutcome, CoreError>;
    fn rename_document(
        &self,
        req: RenameDocumentRequest,
    ) -> Result<RenameDocumentResponse, CoreError>;
    fn move_document(&self, req: MoveDocumentRequest) -> Result<MoveDocumentResponse, CoreError>;
    fn merge_documents(
        &self,
        req: MergeDocumentsRequest,
    ) -> Result<MergeDocumentsResponse, CoreError>;
    fn delete_document(
        &self,
        req: DeleteDocumentRequest,
    ) -> Result<DeleteDocumentResponse, CoreError>;
    fn list_document_history(
        &self,
        vault_id: VaultId,
        relative_path: &str,
    ) -> Result<DocumentHistoryResponse, CoreError>;
    fn read_document_snapshot(
        &self,
        vault_id: VaultId,
        snapshot_id: SnapshotId,
    ) -> Result<DocumentSnapshotDetail, CoreError>;
    fn create_document_snapshot(
        &self,
        req: CreateDocumentSnapshotRequest,
    ) -> Result<DocumentSnapshotSummary, CoreError>;
    fn restore_document_snapshot(
        &self,
        req: RestoreDocumentSnapshotRequest,
    ) -> Result<RestoreDocumentSnapshotResponse, CoreError>;
    fn save_recovery_draft(
        &self,
        req: RecoveryDraftRequest,
    ) -> Result<RecoveryDraftSummary, CoreError>;
    fn check_document_state(
        &self,
        vault_id: VaultId,
        source_id: SourceId,
        known_revision: &SourceRevision,
    ) -> Result<DocumentExternalState, CoreError>;
    fn list_recoveries(&self, vault_id: VaultId) -> Result<Vec<RecoveryDraftSummary>, CoreError>;
    fn resolve_recoveries(
        &self,
        vault_id: VaultId,
        recovery_id: Option<&str>,
    ) -> Result<usize, CoreError>;
    fn read_local_image(
        &self,
        vault_id: VaultId,
        from_relative_path: &str,
        raw_target: &str,
    ) -> Result<LocalImageAsset, CoreError>;
    fn save_local_image(&self, req: SaveLocalImageRequest) -> Result<SavedLocalImage, CoreError>;
    fn import_files(&self, req: ImportFilesRequest) -> Result<ImportFilesResponse, CoreError>;
    fn open_file_preview(
        &self,
        vault_id: VaultId,
        relative_path: &str,
    ) -> Result<OpenedFilePreview, CoreError>;

    fn load_user_config(&self) -> Result<ConfigLoadOutcome, CoreError>;
    fn save_user_config(&self, config: &UserConfig) -> Result<(), CoreError>;
}

/// Derived index port (`profile/index.sqlite`) strictly separated from persistent state (ADR-004).
pub trait VaultIndexPort: Send + Sync {
    fn index_db_schema_version(&self) -> u32;
    fn index_status(&self, vault_id: Option<VaultId>) -> Result<IndexStatus, CoreError>;

    fn index_single_path(&self, vault_id: VaultId, relative_path: &str) -> Result<(), CoreError>;
    fn scan_vault_incremental(
        &self,
        vault_id: VaultId,
        cancel: &AtomicBool,
    ) -> Result<IndexRebuildReport, CoreError>;
    fn rebuild_vault_index(
        &self,
        vault_id: VaultId,
        cancel: &AtomicBool,
    ) -> Result<IndexRebuildReport, CoreError>;

    fn search_notes(&self, req: &SearchNotesRequest) -> Result<SearchNotesResponse, CoreError>;
    fn quick_open(&self, req: &QuickOpenRequest) -> Result<Vec<QuickOpenItem>, CoreError>;
    fn list_tags(&self, vault_id: VaultId) -> Result<Vec<TagSummary>, CoreError>;
    fn get_note_metadata(
        &self,
        vault_id: VaultId,
        source_id: SourceId,
    ) -> Result<NoteMetadata, CoreError>;
    fn get_backlinks(
        &self,
        vault_id: VaultId,
        source_id: SourceId,
    ) -> Result<Vec<BacklinkEntry>, CoreError>;
    fn resolve_link(&self, req: &ResolveLinkRequest) -> Result<ResolvedLink, CoreError>;
    fn locate_source(&self, req: &LocateSourceRequest) -> Result<LocateSourceResponse, CoreError>;
    fn get_vault_graph(&self, req: &VaultGraphRequest) -> Result<VaultGraph, CoreError>;
}

/// Unified two-layer AI memory port: client auth, session project resolution, 5 AI operations,
/// and human workspace management (protection, move, activity undo, trash).
pub trait VaultMemoryPort: Send + Sync {
    // ── Client Authentication & Session Project Resolution ───────────────────
    fn authenticate_client(
        &self,
        client_slug: &str,
        raw_token: &str,
    ) -> Result<AiClientAuth, CoreError>;
    fn verify_client_active(&self, client_id: ClientId) -> Result<AiClientAuth, CoreError>;
    fn resolve_session_project(
        &self,
        auth: &AuthContext,
        req: &ResolveSessionProjectRequest,
    ) -> Result<SessionProjectContext, CoreError>;

    // ── Settings: Storage Root, Switch, Allowed Dev Roots & Clients ──────────
    fn get_memory_storage_status(&self) -> Result<MemoryStorageStatus, CoreError>;
    fn configure_memory_storage(
        &self,
        req: &ConfigureMemoryStorageRequest,
    ) -> Result<MemoryStorageStatus, CoreError>;
    fn ensure_memory_partition(
        &self,
        req: &EnsureMemoryPartitionRequest,
    ) -> Result<VaultSummary, CoreError>;
    fn list_projects(&self) -> Result<Vec<ProjectSummary>, CoreError>;
    fn relocate_project(&self, req: &RelocateProjectRequest) -> Result<ProjectSummary, CoreError>;
    fn create_ai_client(&self, req: &CreateAiClientRequest) -> Result<CreatedAiClient, CoreError>;
    fn revoke_ai_client(&self, client_id: ClientId) -> Result<AiClientSummary, CoreError>;
    fn list_ai_clients(&self) -> Result<Vec<AiClientSummary>, CoreError>;

    // ── 5 AI Memory Operations (enforcing server-side AuthContext) ───────────
    fn list_memories(
        &self,
        auth: &AuthContext,
        req: &ListMemoriesRequest,
    ) -> Result<ListMemoriesResponse, CoreError>;
    fn read_memory(
        &self,
        auth: &AuthContext,
        req: &ReadMemoryRequest,
    ) -> Result<ReadMemoryResponse, CoreError>;
    fn remember(
        &self,
        auth: &AuthContext,
        req: &RememberRequest,
    ) -> Result<RememberResponse, CoreError>;
    fn update_memory(
        &self,
        auth: &AuthContext,
        req: &UpdateMemoryRequest,
    ) -> Result<UpdateMemoryResponse, CoreError>;
    fn forget_memory(
        &self,
        auth: &AuthContext,
        req: &ForgetMemoryRequest,
    ) -> Result<ForgetMemoryResponse, CoreError>;

    // ── Human Memory Workspace Management (DesktopAdmin only) ────────────────
    fn get_memory_entry(
        &self,
        vault_id: VaultId,
        source_id: SourceId,
    ) -> Result<Option<MemoryEntryDetail>, CoreError>;
    fn get_memory_entry_by_id(&self, memory_id: MemoryId) -> Result<MemoryEntryDetail, CoreError>;
    fn list_memory_entries(
        &self,
        req: &ListMemoryEntriesRequest,
    ) -> Result<Vec<MemoryEntrySummary>, CoreError>;
    fn set_memory_protected(
        &self,
        req: &SetMemoryProtectedRequest,
    ) -> Result<MemoryEntrySummary, CoreError>;
    fn move_memory(&self, req: &MoveMemoryRequest) -> Result<MoveMemoryResponse, CoreError>;
    fn trash_memory(&self, memory_id: MemoryId) -> Result<MemoryEntrySummary, CoreError>;
    fn restore_memory(&self, memory_id: MemoryId) -> Result<MemoryEntrySummary, CoreError>;
    fn purge_memory(&self, memory_id: MemoryId) -> Result<(), CoreError>;
    fn rollback_memory(
        &self,
        req: &RollbackMemoryRequest,
    ) -> Result<RollbackMemoryResponse, CoreError>;
    fn list_memory_activities(
        &self,
        client_id: Option<ClientId>,
        limit: usize,
    ) -> Result<Vec<MemoryActivityEntry>, CoreError>;
    fn undo_memory_activity(
        &self,
        activity_id: ActivityId,
    ) -> Result<UndoMemoryActivityResponse, CoreError>;
}

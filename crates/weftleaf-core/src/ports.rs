use std::path::Path;
use std::sync::atomic::AtomicBool;

use crate::config::{ConfigLoadOutcome, UserConfig};
use crate::document::{
    CreateDocumentRequest, DeleteDocumentRequest, DeleteDocumentResponse, DocumentExternalState,
    OpenedDocument, RecoveryDraftRequest, RecoveryDraftSummary, RenameDocumentRequest,
    RenameDocumentResponse, SaveDocumentOutcome, SaveDocumentRequest,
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
    ActivateRuleRequest, AuthContext, ClientBindingSummary, ConfigureMemoryStorageRequest,
    CreateClientBindingRequest, CreateProjectRequest, CreatedClientBinding, DeactivateRuleRequest,
    EnsureMemoryPartitionRequest, GetProjectContextRequest, GetProjectContextResponse,
    ListMemoryEntriesRequest, MemoryAuditEntry, MemoryEntryDetail, MemoryEntrySummary,
    MemoryStorageStatus, MemoryWriteRequest, MemoryWriteResponse, ProjectSummary,
    PromoteMemoryToGlobalRequest, PromoteMemoryToGlobalResponse, ReadSourceRequest,
    ReadSourceResponse, ReviewMemoryRequest, RollbackMemoryRequest, RollbackMemoryResponse,
    RuleBindingSummary, SearchMemoryRequest, SearchMemoryResponse, UpdateClientBindingRequest,
    UpdateProjectRequest,
};
use crate::model::{BindingId, MemoryId, ProjectId, SourceId, SourceRevision, VaultId};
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
    fn delete_document(
        &self,
        req: DeleteDocumentRequest,
    ) -> Result<DeleteDocumentResponse, CoreError>;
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

/// Dual-domain AI memory, project binding, deterministic rule selection, and governance port (S3).
pub trait VaultMemoryPort: Send + Sync {
    // Authentication & Binding validation
    fn authenticate_binding(
        &self,
        binding_id: BindingId,
        raw_token: &str,
    ) -> Result<AuthContext, CoreError>;
    fn refresh_binding_auth(&self, binding_id: BindingId) -> Result<AuthContext, CoreError>;

    // Unified memory storage root & partition management (DesktopAdmin only)
    fn get_memory_storage_status(&self) -> Result<MemoryStorageStatus, CoreError>;
    fn configure_memory_storage(
        &self,
        req: &ConfigureMemoryStorageRequest,
    ) -> Result<MemoryStorageStatus, CoreError>;
    fn ensure_memory_partition(
        &self,
        req: &EnsureMemoryPartitionRequest,
    ) -> Result<VaultSummary, CoreError>;

    // Project & Client Binding lifecycle (DesktopAdmin only)
    fn create_project(&self, req: &CreateProjectRequest) -> Result<ProjectSummary, CoreError>;
    fn update_project(&self, req: &UpdateProjectRequest) -> Result<ProjectSummary, CoreError>;
    fn list_projects(&self) -> Result<Vec<ProjectSummary>, CoreError>;
    fn create_client_binding(
        &self,
        req: &CreateClientBindingRequest,
    ) -> Result<CreatedClientBinding, CoreError>;
    fn update_client_binding(
        &self,
        req: &UpdateClientBindingRequest,
    ) -> Result<ClientBindingSummary, CoreError>;
    fn revoke_client_binding(
        &self,
        binding_id: BindingId,
    ) -> Result<ClientBindingSummary, CoreError>;
    fn list_client_bindings(
        &self,
        project_id: Option<ProjectId>,
    ) -> Result<Vec<ClientBindingSummary>, CoreError>;

    // Four core memory operations (enforcing server-side AuthContext)
    fn get_project_context(
        &self,
        auth: &AuthContext,
        req: &GetProjectContextRequest,
    ) -> Result<GetProjectContextResponse, CoreError>;
    fn search_memory(
        &self,
        auth: &AuthContext,
        req: &SearchMemoryRequest,
    ) -> Result<SearchMemoryResponse, CoreError>;
    fn read_source(
        &self,
        auth: &AuthContext,
        req: &ReadSourceRequest,
    ) -> Result<ReadSourceResponse, CoreError>;
    fn memory_write(
        &self,
        auth: &AuthContext,
        req: &MemoryWriteRequest,
    ) -> Result<MemoryWriteResponse, CoreError>;

    // Human memory governance & audit (DesktopAdmin only)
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
    fn review_memory(&self, req: &ReviewMemoryRequest) -> Result<MemoryEntrySummary, CoreError>;
    fn activate_rule(&self, req: &ActivateRuleRequest) -> Result<RuleBindingSummary, CoreError>;
    fn deactivate_rule(&self, req: &DeactivateRuleRequest)
    -> Result<RuleBindingSummary, CoreError>;
    fn promote_memory_to_global(
        &self,
        req: &PromoteMemoryToGlobalRequest,
    ) -> Result<PromoteMemoryToGlobalResponse, CoreError>;
    fn rollback_memory(
        &self,
        req: &RollbackMemoryRequest,
    ) -> Result<RollbackMemoryResponse, CoreError>;
    fn list_memory_audit_log(
        &self,
        project_id: Option<ProjectId>,
        limit: usize,
    ) -> Result<Vec<MemoryAuditEntry>, CoreError>;
}

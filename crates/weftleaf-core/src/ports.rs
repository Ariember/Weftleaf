use std::path::Path;
use std::sync::atomic::AtomicBool;

use crate::config::{ConfigLoadOutcome, UserConfig};
use crate::document::{
    CreateDocumentRequest, DocumentExternalState, OpenedDocument, RecoveryDraftRequest,
    RecoveryDraftSummary, SaveDocumentOutcome, SaveDocumentRequest,
};
use crate::error::CoreError;
use crate::file_preview::OpenedFilePreview;
use crate::index::{
    BacklinkEntry, IndexRebuildReport, IndexStatus, LocalImageAsset, LocateSourceRequest,
    LocateSourceResponse, NoteMetadata, QuickOpenItem, QuickOpenRequest, ResolveLinkRequest,
    ResolvedLink, SaveLocalImageRequest, SavedLocalImage, SearchNotesRequest, SearchNotesResponse,
    TagSummary, VaultGraph, VaultGraphRequest,
};
use crate::model::{SourceId, SourceRevision, VaultId};
use crate::vault::{
    CreateVaultRequest, DirectoryListing, ImportFilesRequest, ImportFilesResponse, VaultSummary,
};

/// Core storage port implemented by `weftleaf-storage` and invoked exclusively by `weftleaf-daemon`.
pub trait VaultStoragePort: Send + Sync {
    fn state_db_schema_version(&self) -> u32;
    fn startup_warnings(&self) -> Vec<String>;

    fn open_vault(&self, root_path: &Path) -> Result<VaultSummary, CoreError>;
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

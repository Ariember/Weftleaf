//! `weftleaf-mobile-core` — UniFFI mobile core facade for Android (and future iOS).
//!
//! Shares 100% of Weftleaf's source-first storage, crash-safe file replacement, persistent
//! `state.sqlite`, dictionary-free CJK FTS5 `index.sqlite`, and Sync Protocol v1 (`weftleaf-sync`)
//! engine while keeping desktop-only crates (`gpui-kit`, `weftleaf-pdf`, `notify`, `windows-sys`)
//! completely out of mobile builds.

uniffi::setup_scaffolding!();

pub mod engine;
pub mod error;
pub mod layout;
pub mod memory_view;
mod quick_note;
mod sync;
pub mod sync_types;
pub mod types;
pub mod vault_archive;

pub use engine::{MobileCancelToken, MobileEngine};
pub use error::MobileError;
pub use memory_view::{
    ListMemoryCardsInput, MemoryCardDetailDto, MemoryCardPageDto, MemoryCardSummaryDto,
};
pub use sync::{MobileSyncEvents, RemoteSyncChange};
pub use sync_types::{
    AttachmentGovernanceEntryDto, AttachmentGovernanceFilterDto, AttachmentGovernanceInput,
    AttachmentGovernanceReportDto, AttachmentGovernanceSortDto, AttachmentMetaDto,
    AttachmentStateDto, AttachmentSyncPolicyDto, BindVaultSyncInput, ClearSyncCacheResultDto,
    ConflictResolutionDto, DownloadAttachmentInput, DownloadAttachmentResultDto,
    ImportLocalFileInput, OutboxScanSummaryDto, PairDeviceInput, PairDeviceOutcome, PairingQrInfo,
    RecoveryPreviewDto, RemoteVaultInfo, ResolveConflictInput, ResolveConflictOutcome,
    RunSyncPassInput, SyncOutboxEntryDto, SyncPassSummaryDto, SyncStateDto, SyncTriggerDto,
    UnbindVaultSyncInput, UnpinAttachmentInput, VaultSyncStatusDto,
};
pub use types::{
    BacklinkEntryDto, ByteSpanDto, CreateDocumentInput, DeleteDocumentInput, DeleteDocumentResult,
    DocumentReadModeDto, DocumentView, EntryKindDto, EntryPage, EntrySortOrder,
    ExternalStateResult, ExtractedLinkDto, HeadingEntryDto, ImportedAttachmentDto,
    InboxNoteSummaryDto, InboxNotesPageDto, IndexRebuildReportDto, IndexStateDto, IndexStatusDto,
    LineEndingDto, LinkKindDto, LinkResolutionStatusDto, ListEntriesRequest, ListInboxNotesInput,
    LocateOutcome, LocateSourceInput, MemoryScopeDto, MobileEngineConfig, MobileEngineInfo,
    MobileVaultSummary, NoteMetadataDto, QuickNoteInput, QuickNoteResult, QuickOpenInput,
    QuickOpenItemDto, RecoveryDraftInput, RecoveryItem, RecoveryKindDto, RenameDocumentInput,
    RenameDocumentResult, ResolvedLinkDto, ResolvedLinkTargetDto, SaveDocumentInput,
    SaveDocumentResult, SearchHitDto, SearchPage, SearchVaultRequest, SourceRangeDto,
    StorageBreakdownDto, SyncBadgeDto, TagSummaryDto, TextEncodingDto, VaultEntryItem,
    VaultKindDto,
};
pub use vault_archive::{
    ExportVaultZipInput, ExportVaultZipResult, ImportConflictPolicyDto, ImportVaultDirectoryInput,
    ImportVaultResult, ImportVaultZipInput,
};

//! `weftleaf-mobile-core` v0.1 — UniFFI mobile core facade for Android (and future iOS).
//!
//! Shares 100% of Weftleaf's source-first storage, crash-safe file replacement, persistent
//! `state.sqlite`, and dictionary-free CJK FTS5 `index.sqlite` engine while keeping desktop-only
//! crates (`gpui-kit`, `weftleaf-pdf`, `notify`, `windows-sys`) completely out of mobile builds.

uniffi::setup_scaffolding!();

pub mod engine;
pub mod error;
pub mod layout;
mod quick_note;
pub mod types;

pub use engine::{MobileCancelToken, MobileEngine};
pub use error::MobileError;
pub use types::{
    BacklinkEntryDto, ByteSpanDto, CreateDocumentInput, DeleteDocumentInput, DeleteDocumentResult,
    DocumentReadModeDto, DocumentView, EntryKindDto, EntryPage, EntrySortOrder,
    ExternalStateResult, ExtractedLinkDto, HeadingEntryDto, ImportedAttachmentDto,
    IndexRebuildReportDto, IndexStateDto, IndexStatusDto, LineEndingDto, LinkKindDto,
    LinkResolutionStatusDto, ListEntriesRequest, LocateOutcome, LocateSourceInput,
    MobileEngineConfig, MobileEngineInfo, MobileVaultSummary, NoteMetadataDto, QuickNoteInput,
    QuickNoteResult, QuickOpenInput, QuickOpenItemDto, RecoveryDraftInput, RecoveryItem,
    RecoveryKindDto, RenameDocumentInput, RenameDocumentResult, ResolvedLinkDto,
    ResolvedLinkTargetDto, SaveDocumentInput, SaveDocumentResult, SearchHitDto, SearchPage,
    SearchVaultRequest, SourceRangeDto, StorageBreakdownDto, SyncBadgeDto, TagSummaryDto,
    TextEncodingDto, VaultEntryItem, VaultKindDto,
};

use weftleaf_core::{
    BacklinkEntry, DirectoryEntryKind, DocumentExternalState, DocumentReadMode, ExtractedLink,
    HeadingEntry, IndexRebuildReport, IndexState, IndexStatus, LineEnding, LinkKind,
    LinkResolutionStatus, LocateSourceResponse, MemoryScope, NoteMetadata, OpenedDocument,
    QuickOpenItem, RecoveryDraftSummary, RecoveryKind, RenameDocumentResponse, ResolvedLink,
    ResolvedLinkTarget, SaveDocumentOutcome, SearchHit, SearchNotesResponse, SourceRange,
    TagSummary, TextEncodingInfo, VaultKind, VaultSummary,
};

/// Engine startup configuration matching Android `MobileEngineConfig` (ANDROID_SPEC §03.2).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct MobileEngineConfig {
    /// Persistent app sandbox directory (`context.filesDir`): vaults, `state.sqlite`, recovery, outbox.
    pub persistent_files_dir: String,
    /// Evictable app cache directory (`context.cacheDir`): rebuildable FTS5 `index.sqlite`, thumbnails, blobs.
    pub evictable_cache_dir: String,
    /// Reserved bounded worker thread count for future async sync runtime (clamped 1..=8).
    #[uniffi(default = 2)]
    pub tokio_worker_threads: u32,
    /// Reserved bounded blocking pool cap for future async sync runtime (clamped 1..=16).
    #[uniffi(default = 4)]
    pub tokio_max_blocking_threads: u32,
    /// Minimum progress callback throttle interval in milliseconds (clamped 50..=5000).
    #[uniffi(default = 150)]
    pub event_throttle_ms: u64,
}

/// Diagnostic summary returned by `MobileEngine::engine_info`.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct MobileEngineInfo {
    pub core_version: String,
    pub state_db_schema_version: u32,
    pub index_db_schema_version: u32,
    pub persistent_files_dir: String,
    pub evictable_cache_dir: String,
    pub state_db_path: String,
    pub index_db_path: String,
    pub startup_warnings: Vec<String>,
    pub sync_available: bool,
}

/// Four user-visible document sync states (ANDROID_SPEC §05.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum SyncBadgeDto {
    SavedLocal,
    PendingSync,
    Synced,
    Conflict,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum VaultKindDto {
    Notes,
    Memory,
}

impl From<VaultKind> for VaultKindDto {
    fn from(value: VaultKind) -> Self {
        match value {
            VaultKind::Notes => Self::Notes,
            VaultKind::Memory => Self::Memory,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum MemoryScopeDto {
    Global,
    Project,
}

impl From<MemoryScope> for MemoryScopeDto {
    fn from(value: MemoryScope) -> Self {
        match value {
            MemoryScope::Global => Self::Global,
            MemoryScope::Project => Self::Project,
        }
    }
}

impl From<MemoryScopeDto> for MemoryScope {
    fn from(value: MemoryScopeDto) -> Self {
        match value {
            MemoryScopeDto::Global => Self::Global,
            MemoryScopeDto::Project => Self::Project,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct MobileVaultSummary {
    pub vault_id: String,
    pub root_path: String,
    pub display_name: String,
    pub available: bool,
    pub has_marker: bool,
    pub kind: VaultKindDto,
    pub memory_scope: Option<MemoryScopeDto>,
}

impl From<VaultSummary> for MobileVaultSummary {
    fn from(value: VaultSummary) -> Self {
        Self {
            vault_id: value.vault_id.to_string(),
            root_path: value.root_path,
            display_name: value.display_name,
            available: value.available,
            has_marker: value.has_marker,
            kind: value.kind.into(),
            memory_scope: value.memory_scope.map(Into::into),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum EntryKindDto {
    Directory,
    MarkdownFile,
    OtherFile,
}

impl From<DirectoryEntryKind> for EntryKindDto {
    fn from(value: DirectoryEntryKind) -> Self {
        match value {
            DirectoryEntryKind::Directory => Self::Directory,
            DirectoryEntryKind::MarkdownFile => Self::MarkdownFile,
            DirectoryEntryKind::OtherFile => Self::OtherFile,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, uniffi::Enum)]
pub enum EntrySortOrder {
    #[default]
    NameAsc,
    NameDesc,
    ModifiedDesc,
    ModifiedAsc,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ListEntriesRequest {
    pub vault_id: String,
    /// Vault-relative directory path (`""` for the vault root).
    #[uniffi(default = "")]
    pub folder_path: String,
    #[uniffi(default = None)]
    pub sort: Option<EntrySortOrder>,
    /// Zero-based pagination offset cursor.
    #[uniffi(default = None)]
    pub cursor: Option<u64>,
    /// Page size (default 100, capped at 500).
    #[uniffi(default = None)]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct VaultEntryItem {
    pub relative_path: String,
    pub name: String,
    pub kind: EntryKindDto,
    pub size_bytes: u64,
    pub modified_unix_ms: Option<i64>,
    pub created_unix_ms: Option<i64>,
    pub source_id: Option<String>,
    pub display_title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct EntryPage {
    pub vault_id: String,
    pub folder_path: String,
    pub entries: Vec<VaultEntryItem>,
    pub total_count: u64,
    pub next_cursor: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum LineEndingDto {
    Lf,
    Crlf,
    Mixed,
    None,
}

impl From<LineEnding> for LineEndingDto {
    fn from(value: LineEnding) -> Self {
        match value {
            LineEnding::Lf => Self::Lf,
            LineEnding::Crlf => Self::Crlf,
            LineEnding::Mixed => Self::Mixed,
            LineEnding::None => Self::None,
        }
    }
}

impl From<LineEndingDto> for LineEnding {
    fn from(value: LineEndingDto) -> Self {
        match value {
            LineEndingDto::Lf => Self::Lf,
            LineEndingDto::Crlf => Self::Crlf,
            LineEndingDto::Mixed => Self::Mixed,
            LineEndingDto::None => Self::None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct TextEncodingDto {
    pub has_utf8_bom: bool,
    pub line_ending: LineEndingDto,
    pub trailing_newline: bool,
}

impl From<TextEncodingInfo> for TextEncodingDto {
    fn from(value: TextEncodingInfo) -> Self {
        Self {
            has_utf8_bom: value.has_utf8_bom,
            line_ending: value.line_ending.into(),
            trailing_newline: value.trailing_newline,
        }
    }
}

impl From<TextEncodingDto> for TextEncodingInfo {
    fn from(value: TextEncodingDto) -> Self {
        Self {
            has_utf8_bom: value.has_utf8_bom,
            line_ending: value.line_ending.into(),
            trailing_newline: value.trailing_newline,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum DocumentReadModeDto {
    Editable,
    ReadOnlyLargeFile { size_bytes: u64, reason: String },
    ReadOnlyMixedLineEndings { reason: String },
}

impl From<DocumentReadMode> for DocumentReadModeDto {
    fn from(value: DocumentReadMode) -> Self {
        match value {
            DocumentReadMode::Editable => Self::Editable,
            DocumentReadMode::ReadOnlyLargeFile { size_bytes, reason } => {
                Self::ReadOnlyLargeFile { size_bytes, reason }
            }
            DocumentReadMode::ReadOnlyMixedLineEndings { reason } => {
                Self::ReadOnlyMixedLineEndings { reason }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum RecoveryKindDto {
    Draft,
    ConflictCopy,
    UnfinishedOperation,
}

impl From<RecoveryKind> for RecoveryKindDto {
    fn from(value: RecoveryKind) -> Self {
        match value {
            RecoveryKind::Draft => Self::Draft,
            RecoveryKind::ConflictCopy => Self::ConflictCopy,
            RecoveryKind::UnfinishedOperation => Self::UnfinishedOperation,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct RecoveryItem {
    pub recovery_id: String,
    pub source_id: String,
    pub relative_path: String,
    pub base_revision: String,
    pub buffer_revision: u64,
    pub kind: RecoveryKindDto,
    pub recovery_path: String,
    pub saved_at_unix_ms: i64,
}

impl From<RecoveryDraftSummary> for RecoveryItem {
    fn from(value: RecoveryDraftSummary) -> Self {
        Self {
            recovery_id: value.recovery_id,
            source_id: value.source_id.to_string(),
            relative_path: value.relative_path,
            base_revision: value.base_revision.to_string(),
            buffer_revision: value.buffer_revision.value(),
            kind: value.kind.into(),
            recovery_path: value.recovery_path,
            saved_at_unix_ms: value.saved_at_unix_ms,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct DocumentView {
    pub vault_id: String,
    pub source_id: String,
    pub relative_path: String,
    pub revision: String,
    /// Editor-normalized LF content without leading UTF-8 BOM.
    pub text: String,
    pub encoding: TextEncodingDto,
    pub size_bytes: u64,
    pub read_mode: DocumentReadModeDto,
    pub degraded_notice: Option<String>,
    pub sync_badge: SyncBadgeDto,
    pub has_conflict: bool,
    pub pending_recovery: Option<RecoveryItem>,
}

impl From<OpenedDocument> for DocumentView {
    fn from(value: OpenedDocument) -> Self {
        let pending_recovery = value.pending_recovery.map(RecoveryItem::from);
        let has_conflict = pending_recovery
            .as_ref()
            .is_some_and(|rec| rec.kind == RecoveryKindDto::ConflictCopy);
        let sync_badge = if has_conflict {
            SyncBadgeDto::Conflict
        } else {
            SyncBadgeDto::SavedLocal
        };
        Self {
            vault_id: value.vault_id.to_string(),
            source_id: value.source_id.to_string(),
            relative_path: value.relative_path,
            revision: value.revision.to_string(),
            text: value.content,
            encoding: value.encoding.into(),
            size_bytes: value.size_bytes,
            read_mode: value.read_mode.into(),
            degraded_notice: value.degraded_notice,
            sync_badge,
            has_conflict,
            pending_recovery,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CreateDocumentInput {
    pub vault_id: String,
    pub target_path: String,
    pub initial_text: String,
    /// Optional caller-supplied UUID for idempotent retry across process kills.
    #[uniffi(default = None)]
    pub operation_id: Option<String>,
    #[uniffi(default = false)]
    pub auto_rename_on_conflict: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct SaveDocumentInput {
    pub vault_id: String,
    pub source_id: String,
    pub expected_revision: String,
    pub new_text: String,
    pub encoding: TextEncodingDto,
    /// Optional caller-supplied UUID for idempotent retry across process kills.
    #[uniffi(default = None)]
    pub operation_id: Option<String>,
    #[uniffi(default = None)]
    pub line_ending_override: Option<LineEndingDto>,
    #[uniffi(default = false)]
    pub sync_filename_with_title: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum IndexStateDto {
    Ready,
    Indexing,
    Stale,
    Unavailable,
}

impl From<IndexState> for IndexStateDto {
    fn from(value: IndexState) -> Self {
        match value {
            IndexState::Ready => Self::Ready,
            IndexState::Indexing => Self::Indexing,
            IndexState::Stale => Self::Stale,
            IndexState::Unavailable => Self::Unavailable,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum SaveDocumentResult {
    Saved {
        source_id: String,
        new_revision: String,
        index_state: IndexStateDto,
        new_relative_path: Option<String>,
        sync_badge: SyncBadgeDto,
    },
    Conflict {
        source_id: String,
        expected_revision: String,
        observed_revision: Option<String>,
        recovery_ref: String,
        reason: String,
    },
    CommittedWithConflict {
        source_id: String,
        new_revision: String,
        conflicting_backup_ref: String,
        index_state: IndexStateDto,
        sync_badge: SyncBadgeDto,
    },
}

impl SaveDocumentResult {
    pub fn from_core(
        outcome: SaveDocumentOutcome,
        index_state_override: IndexState,
        sync_badge_override: SyncBadgeDto,
    ) -> Self {
        match outcome {
            SaveDocumentOutcome::Saved {
                source_id,
                new_revision,
                new_relative_path,
                ..
            } => Self::Saved {
                source_id: source_id.to_string(),
                new_revision: new_revision.to_string(),
                index_state: index_state_override.into(),
                new_relative_path,
                sync_badge: sync_badge_override,
            },
            SaveDocumentOutcome::Conflict {
                source_id,
                expected_revision,
                observed_revision,
                recovery_ref,
                reason,
            } => Self::Conflict {
                source_id: source_id.to_string(),
                expected_revision: expected_revision.to_string(),
                observed_revision: observed_revision.map(|r| r.to_string()),
                recovery_ref,
                reason,
            },
            SaveDocumentOutcome::CommittedWithConflict {
                source_id,
                new_revision,
                conflicting_backup_ref,
                ..
            } => Self::CommittedWithConflict {
                source_id: source_id.to_string(),
                new_revision: new_revision.to_string(),
                conflicting_backup_ref,
                index_state: index_state_override.into(),
                sync_badge: SyncBadgeDto::Conflict,
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct RenameDocumentInput {
    pub vault_id: String,
    pub relative_path: String,
    pub new_name: String,
    #[uniffi(default = true)]
    pub sync_primary_heading: bool,
    #[uniffi(default = None)]
    pub expected_revision: Option<String>,
    #[uniffi(default = None)]
    pub operation_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct RenameDocumentResult {
    pub source_id: Option<String>,
    pub old_relative_path: String,
    pub new_relative_path: String,
    pub new_revision: Option<String>,
    pub updated_content: Option<String>,
    pub heading_updated: bool,
}

impl From<RenameDocumentResponse> for RenameDocumentResult {
    fn from(value: RenameDocumentResponse) -> Self {
        Self {
            source_id: value.source_id.map(|id| id.to_string()),
            old_relative_path: value.old_relative_path,
            new_relative_path: value.new_relative_path,
            new_revision: value.new_revision.map(|r| r.to_string()),
            updated_content: value.updated_content,
            heading_updated: value.heading_updated,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct DeleteDocumentInput {
    pub vault_id: String,
    pub relative_path: String,
    #[uniffi(default = false)]
    pub move_to_trash: bool,
    #[uniffi(default = None)]
    pub operation_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct DeleteDocumentResult {
    pub source_id: Option<String>,
    pub relative_path: String,
    pub moved_to_trash: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct RecoveryDraftInput {
    pub vault_id: String,
    pub source_id: String,
    pub relative_path: String,
    pub base_revision: String,
    pub buffer_revision: u64,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum ExternalStateResult {
    Unchanged {
        revision: String,
    },
    ModifiedExternally {
        observed_revision: String,
        size_bytes: u64,
    },
    DeletedExternally,
}

impl From<DocumentExternalState> for ExternalStateResult {
    fn from(value: DocumentExternalState) -> Self {
        match value {
            DocumentExternalState::Unchanged { revision } => Self::Unchanged {
                revision: revision.to_string(),
            },
            DocumentExternalState::ModifiedExternally {
                observed_revision,
                size_bytes,
            } => Self::ModifiedExternally {
                observed_revision: observed_revision.to_string(),
                size_bytes,
            },
            DocumentExternalState::DeletedExternally => Self::DeletedExternally,
        }
    }
}

/// Exact UTF-8 byte range `[start_byte, end_byte)` and 1-based inclusive line span.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct SourceRangeDto {
    pub start_byte: u64,
    pub end_byte: u64,
    pub start_line: u32,
    pub end_line: u32,
}

impl From<SourceRange> for SourceRangeDto {
    fn from(value: SourceRange) -> Self {
        Self {
            start_byte: value.start_byte as u64,
            end_byte: value.end_byte as u64,
            start_line: value.start_line,
            end_line: value.end_line,
        }
    }
}

impl TryFrom<SourceRangeDto> for SourceRange {
    type Error = crate::MobileError;

    fn try_from(value: SourceRangeDto) -> Result<Self, Self::Error> {
        let start_byte = usize::try_from(value.start_byte)
            .map_err(|_| crate::MobileError::invalid_input("start_byte exceeds usize range"))?;
        let end_byte = usize::try_from(value.end_byte)
            .map_err(|_| crate::MobileError::invalid_input("end_byte exceeds usize range"))?;
        Ok(Self {
            start_byte,
            end_byte,
            start_line: value.start_line,
            end_line: value.end_line,
        })
    }
}

/// UTF-8 byte range `[start_byte, end_byte)` inside a search snippet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct ByteSpanDto {
    pub start_byte: u64,
    pub end_byte: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct IndexStatusDto {
    pub state: IndexStateDto,
    pub generation: u64,
    pub index_schema_version: u32,
    pub indexed_sources: u64,
    pub total_chunks: u64,
    pub total_links: u64,
    pub total_tags: u64,
    pub pending_jobs: u64,
    pub last_error: Option<String>,
    pub last_indexed_at_ms: Option<i64>,
}

impl From<IndexStatus> for IndexStatusDto {
    fn from(value: IndexStatus) -> Self {
        Self {
            state: value.state.into(),
            generation: value.generation.value(),
            index_schema_version: value.index_schema_version,
            indexed_sources: value.indexed_sources,
            total_chunks: value.total_chunks,
            total_links: value.total_links,
            total_tags: value.total_tags,
            pending_jobs: value.pending_jobs,
            last_error: value.last_error,
            last_indexed_at_ms: value.last_indexed_at_ms,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct IndexRebuildReportDto {
    pub vault_id: String,
    pub generation: u64,
    pub indexed_files: u64,
    pub skipped_files: u64,
    pub failed_files: u64,
    pub total_chunks: u64,
    pub total_links: u64,
    pub total_tags: u64,
    pub elapsed_ms: u64,
}

impl From<IndexRebuildReport> for IndexRebuildReportDto {
    fn from(value: IndexRebuildReport) -> Self {
        Self {
            vault_id: value.vault_id.to_string(),
            generation: value.generation.value(),
            indexed_files: value.indexed_files,
            skipped_files: value.skipped_files,
            failed_files: value.failed_files,
            total_chunks: value.total_chunks,
            total_links: value.total_links,
            total_tags: value.total_tags,
            elapsed_ms: value.elapsed_ms,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct SearchVaultRequest {
    pub vault_id: String,
    pub query: String,
    #[uniffi(default = None)]
    pub tag_filter: Option<String>,
    #[uniffi(default = None)]
    pub limit: Option<u32>,
    #[uniffi(default = None)]
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct SearchHitDto {
    pub source_id: String,
    pub source_kind: String,
    pub title: String,
    pub display_source: String,
    pub relative_path: String,
    pub revision: String,
    pub heading_path: Vec<String>,
    pub range: SourceRangeDto,
    pub snippet: String,
    pub highlight_ranges: Vec<ByteSpanDto>,
    pub score: f64,
    pub freshness: IndexStateDto,
    pub truncated: bool,
}

impl From<SearchHit> for SearchHitDto {
    fn from(value: SearchHit) -> Self {
        Self {
            source_id: value.source_id.to_string(),
            source_kind: value.source_kind,
            title: value.title,
            display_source: value.display_source,
            relative_path: value.relative_path,
            revision: value.revision.to_string(),
            heading_path: value.heading_path,
            range: value.range.into(),
            snippet: value.snippet,
            highlight_ranges: value
                .highlight_ranges
                .into_iter()
                .map(|(start, end)| ByteSpanDto {
                    start_byte: start as u64,
                    end_byte: end as u64,
                })
                .collect(),
            score: value.score,
            freshness: value.freshness.into(),
            truncated: value.truncated,
        }
    }
}

#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct SearchPage {
    pub vault_id: String,
    pub query: String,
    pub index_generation: u64,
    pub freshness: IndexStateDto,
    pub total_hits: u64,
    pub hits: Vec<SearchHitDto>,
    pub next_cursor: Option<String>,
    pub truncated: bool,
}

impl From<SearchNotesResponse> for SearchPage {
    fn from(value: SearchNotesResponse) -> Self {
        Self {
            vault_id: value.vault_id.to_string(),
            query: value.query,
            index_generation: value.index_generation.value(),
            freshness: value.freshness.into(),
            total_hits: value.total_hits,
            hits: value.hits.into_iter().map(SearchHitDto::from).collect(),
            next_cursor: value.next_cursor,
            truncated: value.truncated,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct QuickOpenInput {
    pub vault_id: String,
    pub query: String,
    #[uniffi(default = None)]
    pub tag_filter: Option<String>,
    #[uniffi(default = None)]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct QuickOpenItemDto {
    pub source_id: String,
    pub relative_path: String,
    pub title: String,
    pub revision: String,
    pub matched_heading: Option<String>,
    pub matched_line: Option<u32>,
    pub tags: Vec<String>,
    pub score: f64,
}

impl From<QuickOpenItem> for QuickOpenItemDto {
    fn from(value: QuickOpenItem) -> Self {
        Self {
            source_id: value.source_id.to_string(),
            relative_path: value.relative_path,
            title: value.title,
            revision: value.revision.to_string(),
            matched_heading: value.matched_heading,
            matched_line: value.matched_line,
            tags: value.tags,
            score: value.score,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct TagSummaryDto {
    pub tag: String,
    pub note_count: u64,
}

impl From<TagSummary> for TagSummaryDto {
    fn from(value: TagSummary) -> Self {
        Self {
            tag: value.tag,
            note_count: value.note_count,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct LocateSourceInput {
    pub vault_id: String,
    pub source_id: String,
    pub expected_revision: String,
    pub range: SourceRangeDto,
    #[uniffi(default = None)]
    pub expected_heading: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum LocateOutcome {
    Current {
        source_id: String,
        relative_path: String,
        revision: String,
        range: SourceRangeDto,
        excerpt: String,
    },
    StaleRevision {
        source_id: String,
        relative_path: String,
        expected_revision: String,
        current_revision: Option<String>,
        deleted: bool,
        relocated_range: Option<SourceRangeDto>,
        reason: String,
    },
}

impl From<LocateSourceResponse> for LocateOutcome {
    fn from(value: LocateSourceResponse) -> Self {
        match value {
            LocateSourceResponse::Current {
                source_id,
                relative_path,
                revision,
                range,
                excerpt,
            } => Self::Current {
                source_id: source_id.to_string(),
                relative_path,
                revision: revision.to_string(),
                range: range.into(),
                excerpt,
            },
            LocateSourceResponse::StaleRevision {
                source_id,
                relative_path,
                expected_revision,
                current_revision,
                deleted,
                relocated_range,
                reason,
            } => Self::StaleRevision {
                source_id: source_id.to_string(),
                relative_path,
                expected_revision: expected_revision.to_string(),
                current_revision: current_revision.map(|r| r.to_string()),
                deleted,
                relocated_range: relocated_range.map(SourceRangeDto::from),
                reason,
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum LinkKindDto {
    WikiLink,
    WikiEmbed,
    MarkdownLink,
    MarkdownImage,
}

impl From<LinkKind> for LinkKindDto {
    fn from(value: LinkKind) -> Self {
        match value {
            LinkKind::WikiLink => Self::WikiLink,
            LinkKind::WikiEmbed => Self::WikiEmbed,
            LinkKind::MarkdownLink => Self::MarkdownLink,
            LinkKind::MarkdownImage => Self::MarkdownImage,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum LinkResolutionStatusDto {
    Resolved,
    Ambiguous,
    Unresolved,
    External,
    Blocked,
}

impl From<LinkResolutionStatus> for LinkResolutionStatusDto {
    fn from(value: LinkResolutionStatus) -> Self {
        match value {
            LinkResolutionStatus::Resolved => Self::Resolved,
            LinkResolutionStatus::Ambiguous => Self::Ambiguous,
            LinkResolutionStatus::Unresolved => Self::Unresolved,
            LinkResolutionStatus::External => Self::External,
            LinkResolutionStatus::Blocked => Self::Blocked,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct HeadingEntryDto {
    pub level: u8,
    pub text: String,
    pub slug: String,
    pub heading_path: Vec<String>,
    pub range: SourceRangeDto,
}

impl From<HeadingEntry> for HeadingEntryDto {
    fn from(value: HeadingEntry) -> Self {
        Self {
            level: value.level,
            text: value.text,
            slug: value.slug,
            heading_path: value.heading_path,
            range: value.range.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ExtractedLinkDto {
    pub kind: LinkKindDto,
    pub raw_target: String,
    pub target_path: String,
    pub target_heading: Option<String>,
    pub alias: Option<String>,
    pub range: SourceRangeDto,
}

impl From<ExtractedLink> for ExtractedLinkDto {
    fn from(value: ExtractedLink) -> Self {
        Self {
            kind: value.kind.into(),
            raw_target: value.raw_target,
            target_path: value.target_path,
            target_heading: value.target_heading,
            alias: value.alias,
            range: value.range.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ResolvedLinkTargetDto {
    pub source_id: Option<String>,
    pub relative_path: String,
    pub title: Option<String>,
    pub heading_matched: Option<bool>,
    pub heading_line: Option<u32>,
}

impl From<ResolvedLinkTarget> for ResolvedLinkTargetDto {
    fn from(value: ResolvedLinkTarget) -> Self {
        Self {
            source_id: value.source_id.map(|id| id.to_string()),
            relative_path: value.relative_path,
            title: value.title,
            heading_matched: value.heading_matched,
            heading_line: value.heading_line,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ResolvedLinkDto {
    pub link: ExtractedLinkDto,
    pub status: LinkResolutionStatusDto,
    pub resolved: Option<ResolvedLinkTargetDto>,
    pub candidates: Vec<ResolvedLinkTargetDto>,
    pub reason: Option<String>,
}

impl From<ResolvedLink> for ResolvedLinkDto {
    fn from(value: ResolvedLink) -> Self {
        Self {
            link: value.link.into(),
            status: value.status.into(),
            resolved: value.resolved.map(ResolvedLinkTargetDto::from),
            candidates: value
                .candidates
                .into_iter()
                .map(ResolvedLinkTargetDto::from)
                .collect(),
            reason: value.reason,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct BacklinkEntryDto {
    pub source_id: String,
    pub source_relative_path: String,
    pub source_title: String,
    pub source_revision: String,
    pub kind: LinkKindDto,
    pub raw_target: String,
    pub target_heading: Option<String>,
    pub heading_path: Vec<String>,
    pub range: SourceRangeDto,
    pub snippet: String,
}

impl From<BacklinkEntry> for BacklinkEntryDto {
    fn from(value: BacklinkEntry) -> Self {
        Self {
            source_id: value.source_id.to_string(),
            source_relative_path: value.source_relative_path,
            source_title: value.source_title,
            source_revision: value.source_revision.to_string(),
            kind: value.kind.into(),
            raw_target: value.raw_target,
            target_heading: value.target_heading,
            heading_path: value.heading_path,
            range: value.range.into(),
            snippet: value.snippet,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NoteMetadataDto {
    pub vault_id: String,
    pub source_id: String,
    pub relative_path: String,
    pub title: String,
    pub revision: String,
    pub index_generation: u64,
    pub index_state: IndexStateDto,
    pub headings: Vec<HeadingEntryDto>,
    pub tags: Vec<String>,
    pub outgoing_links: Vec<ResolvedLinkDto>,
    pub backlinks: Vec<BacklinkEntryDto>,
}

impl From<NoteMetadata> for NoteMetadataDto {
    fn from(value: NoteMetadata) -> Self {
        Self {
            vault_id: value.vault_id.to_string(),
            source_id: value.source_id.to_string(),
            relative_path: value.relative_path,
            title: value.title,
            revision: value.revision.to_string(),
            index_generation: value.index_generation.value(),
            index_state: value.index_state.into(),
            headings: value
                .headings
                .into_iter()
                .map(HeadingEntryDto::from)
                .collect(),
            tags: value.tags,
            outgoing_links: value
                .outgoing_links
                .into_iter()
                .map(ResolvedLinkDto::from)
                .collect(),
            backlinks: value
                .backlinks
                .into_iter()
                .map(BacklinkEntryDto::from)
                .collect(),
        }
    }
}

/// Offline quick-note capture request (Android Share Intent / App Shortcut, ANDROID_SPEC §03.2 & §05.4).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct QuickNoteInput {
    pub vault_id: String,
    /// Target inbox folder relative to vault root (defaults to `"Inbox"` when blank).
    #[uniffi(default = "Inbox")]
    pub inbox_folder: String,
    /// Optional explicit note title; when omitted, derived safely from text/timestamp.
    #[uniffi(default = None)]
    pub title: Option<String>,
    /// Quick-note body text.
    pub text: String,
    /// Optional shared webpage or source URL.
    #[uniffi(default = None)]
    pub source_url: Option<String>,
    /// Optional tags (leading `#` is normalized automatically).
    #[uniffi(default = [])]
    pub tags: Vec<String>,
    /// Local temporary file paths staged by the mobile shell (never raw ByteArrays across FFI).
    #[uniffi(default = [])]
    pub attachment_temp_paths: Vec<String>,
    /// Optional caller-supplied UUID for idempotent retry across process kills.
    #[uniffi(default = None)]
    pub operation_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ImportedAttachmentDto {
    pub source_id: Option<String>,
    pub vault_relative_path: String,
    pub markdown_relative_path: String,
    pub original_name: String,
    pub byte_len: u64,
    pub revision: String,
    pub is_image: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct QuickNoteResult {
    pub document: DocumentView,
    pub imported_attachments: Vec<ImportedAttachmentDto>,
    pub index_state: IndexStateDto,
    pub sync_badge: SyncBadgeDto,
    /// `true` when an identical `operation_id` was already committed earlier and replayed idempotently.
    pub replayed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ListInboxNotesInput {
    pub vault_id: String,
    #[uniffi(default = None)]
    pub inbox_folder: Option<String>,
    #[uniffi(default = None)]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct InboxNoteSummaryDto {
    pub source_id: Option<String>,
    pub relative_path: String,
    pub title: String,
    pub snippet: String,
    pub created_at: Option<String>,
    pub source_url: Option<String>,
    pub tags: Vec<String>,
    pub attachment_count: u64,
    pub modified_unix_ms: Option<i64>,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct InboxNotesPageDto {
    pub vault_id: String,
    pub inbox_folder: String,
    pub notes: Vec<InboxNoteSummaryDto>,
    pub total_count: u64,
}

/// Disk-usage breakdown across persistent vs evictable sandbox zones (ANDROID_SPEC §02 & §03.2).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct StorageBreakdownDto {
    pub persistent_root: String,
    pub cache_root: String,
    pub profile_bytes: u64,
    pub vault_originals_bytes: u64,
    pub pending_outbox_bytes: u64,
    pub index_cache_bytes: u64,
    pub thumbnail_bytes: u64,
    pub evictable_blob_bytes: u64,
    pub total_persistent_bytes: u64,
    pub total_evictable_cache_bytes: u64,
}

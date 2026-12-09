pub mod canvas;
#[cfg(feature = "markdown-parser")]
mod cjk_emphasis;
pub mod config;
pub mod document;
pub mod error;
pub mod file_preview;
pub mod frontmatter;
pub mod index;
#[cfg(feature = "markdown-parser")]
pub mod markdown;
pub mod memory;
pub mod model;
pub mod path_fold;
pub mod ports;
pub mod quick_note;
pub mod shortcuts;
pub mod status;
pub mod sync;
pub mod text;
pub mod tokenizer;
pub mod update;
pub mod vault;
pub mod webdav_backup;

pub use canvas::{
    CANVAS_DEFAULT_FILENAME, CanvasColorPreset, CanvasDocument, CanvasEdge, CanvasNode,
    CanvasNodeKind, CanvasPoint, EdgeEnd, EdgeSide, GroupBackgroundStyle, MAX_CANVAS_EDGES,
    MAX_CANVAS_NODES, ResolvedEdgeEndpoints, generate_canvas_id, is_canvas_path, strip_canvas_ext,
};
pub use config::{
    AUTO_SAVE_DELAY_MS_MAX, AUTO_SAVE_DELAY_MS_MIN, ConfigLoadOutcome, DEFAULT_GRAPH_GROUP_COLOR,
    EDITOR_FONT_SIZE_MAX, EDITOR_FONT_SIZE_MIN, EDITOR_LINE_HEIGHT_MAX, EDITOR_LINE_HEIGHT_MIN,
    EDITOR_TAB_SIZE_MAX, EDITOR_TAB_SIZE_MIN, FavoriteToggleOutcome, GRAPH_CENTER_FORCE_MAX,
    GRAPH_CENTER_FORCE_MIN, GRAPH_LINK_DISTANCE_MAX, GRAPH_LINK_DISTANCE_MIN, GRAPH_LINK_FORCE_MAX,
    GRAPH_LINK_FORCE_MIN, GRAPH_LINK_THICKNESS_MAX, GRAPH_LINK_THICKNESS_MIN,
    GRAPH_MAX_COLOR_GROUPS, GRAPH_NODE_SIZE_MAX, GRAPH_NODE_SIZE_MIN, GRAPH_REPEL_FORCE_MAX,
    GRAPH_REPEL_FORCE_MIN, GRAPH_TEXT_OPACITY_MAX, GRAPH_TEXT_OPACITY_MIN, GraphColorGroup,
    GraphSettings, MAX_FAVORITE_VAULTS, MAX_FAVORITES_PER_VAULT, PREVIEW_FONT_SIZE_MAX,
    PREVIEW_FONT_SIZE_MIN, PREVIEW_LINE_HEIGHT_MAX, PREVIEW_LINE_HEIGHT_MIN, PREVIEW_MAX_WIDTH_MAX,
    PREVIEW_MAX_WIDTH_MIN, UI_FONT_SIZE_MAX, UI_FONT_SIZE_MIN, UI_ZOOM_MAX, UI_ZOOM_MIN,
    UserConfig, normalize_favorite_relative_path,
};
pub use document::{
    ApplyRemoteBytesOutcome, CreateDocumentRequest, CreateDocumentSnapshotRequest,
    DOCUMENT_AUTO_SNAPSHOT_MIN_INTERVAL_MS, DeleteDocumentRequest, DeleteDocumentResponse,
    DocumentExternalState, DocumentHistoryResponse, DocumentReadMode, DocumentSnapshotDetail,
    DocumentSnapshotSummary, DocumentWriteOptions, MAX_DOCUMENT_SNAPSHOTS_PER_SOURCE,
    MergeDocumentsRequest, MergeDocumentsResponse, MoveDocumentRequest, MoveDocumentResponse,
    OpenedDocument, RecoveryDraftRequest, RecoveryDraftSummary, RecoveryKind,
    RenameDocumentRequest, RenameDocumentResponse, RestoreDocumentSnapshotRequest,
    RestoreDocumentSnapshotResponse, SaveDocumentOutcome, SaveDocumentRequest,
    validate_relative_folder_path, validate_user_file_stem,
};
pub use error::{CoreError, ErrorCode};
pub use file_preview::{
    ArchiveEntrySummary, FilePreviewCategory, FilePreviewContent, ImageDimensions,
    MAX_ARCHIVE_PREVIEW_ENTRIES, MAX_IMAGE_DIMENSION, MAX_IMAGE_PIXELS, MAX_PREVIEW_HASH_BYTES,
    MAX_PREVIEW_IMAGE_BYTES, MAX_PREVIEW_TEXT_BYTES, MAX_PREVIEW_TEXT_LINES,
    MAX_PREVIEW_TEXT_SLICE_BYTES, MAX_TABLE_PREVIEW_COLS, MAX_TABLE_PREVIEW_ROWS,
    OpenedFilePreview, TablePreviewData, ZipEocdInfo, can_open_with_system,
    decode_preview_text_bytes, detect_image_format_from_bytes_and_path, detect_image_format_strict,
    extension_lower, format_file_size, inspect_image_dimensions, inspect_pdf_version,
    is_image_path, is_markdown_path, language_label_for_path, mime_hint_for_path,
    parse_delimited_table, parse_zip_central_directory, parse_zip_eocd, truncate_preview_text,
    validate_image_dimensions,
};
pub use frontmatter::{
    ExistingFrontmatterProperty, ExistingPropertyAction, ExistingPropertyShape, FrontmatterEdit,
    MAX_PROPERTY_KEY_CHARS, NotePropertyValue, find_existing_frontmatter_property,
    format_property_yaml_preview, format_yaml_text_scalar, parse_property_list_input,
    plan_upsert_frontmatter_property, validate_property_key, validate_property_number,
};
pub use index::{
    BacklinkEntry, DEFAULT_GRAPH_MAX_NODES, DEFAULT_QUICK_OPEN_LIMIT, DEFAULT_SEARCH_LIMIT,
    ExtractedLink, GraphEdge, GraphNode, GraphNodeKind, HeadingEntry, IndexGeneration,
    IndexRebuildReport, IndexStatus, LinkKind, LinkResolutionStatus, LocalImageAsset,
    LocalImageFormat, LocateSourceRequest, LocateSourceResponse, NoteMetadata, QuickOpenItem,
    QuickOpenRequest, ResolveLinkRequest, ResolvedLink, ResolvedLinkTarget, SaveLocalImageRequest,
    SavedLocalImage, SearchHit, SearchNotesRequest, SearchNotesResponse, SourceRange, TagSummary,
    VaultGraph, VaultGraphRequest,
};
pub use memory::{
    ALL_MEMORY_TOOLS, AiClientAuth, AiClientPreset, AiClientStatus, AiClientSummary, AuthContext,
    ConfigureMemoryStorageRequest, CreateAiClientRequest, CreatedAiClient,
    DEFAULT_MEMORY_LIST_LIMIT, DEFAULT_MEMORY_MAX_OUTPUT_BYTES, EnsureMemoryPartitionRequest,
    ForgetMemoryRequest, ForgetMemoryResponse, ListMemoriesItem, ListMemoriesRequest,
    ListMemoriesResponse, ListMemoryEntriesRequest, MAX_MEMORY_ACTIVITIES_RETAINED,
    MAX_MEMORY_LIST_LIMIT, MAX_MEMORY_OUTPUT_BYTES, MAX_MEMORY_SNAPSHOTS_PER_ENTRY,
    MAX_MEMORY_TAG_DEPTH, MAX_MEMORY_TAG_LEN, MAX_MEMORY_TAGS, MEMORY_BODY_MAX_BYTES,
    MEMORY_DESCRIPTION_MAX_CHARS, MEMORY_ENTRIES_PER_LAYER_LIMIT, MEMORY_LIST_INDEX_MAX_BYTES,
    MEMORY_TITLE_MAX_CHARS, MEMORY_TOOL_FORGET, MEMORY_TOOL_LIST, MEMORY_TOOL_READ,
    MEMORY_TOOL_REMEMBER, MEMORY_TOOL_UPDATE, MemoryActivityAction, MemoryActivityEntry,
    MemoryAuthorKind, MemoryEntryDetail, MemoryEntrySummary, MemorySnapshotSummary, MemoryStatus,
    MemoryStorageStatus, MoveMemoryRequest, MoveMemoryResponse, ParsedMemoryHeader,
    ProjectResolutionSource, ProjectSummary, ReadMemoryRequest, ReadMemoryResponse,
    RelocateProjectRequest, RememberRequest, RememberResponse, ResolveSessionProjectRequest,
    RollbackMemoryRequest, RollbackMemoryResponse, SessionProjectContext,
    SetMemoryProtectedRequest, SimilarMemoryHint, StandardMcpServerConfig,
    UndoMemoryActivityResponse, UpdateMemoryRequest, UpdateMemoryResponse,
    WEFTLEAF_MCP_INSTRUCTIONS, WEFTLEAF_USER_PROMPT_HINT, build_standard_mcp_config,
    compute_rev_token, detect_high_confidence_secret, effective_description, extract_memory_body,
    extract_memory_header, format_client_mcp_snippet, format_standard_mcp_json,
    generate_memory_partition_dir_name, generate_memory_partition_slug, generate_memory_slug,
    generate_short_memory_id, is_valid_short_memory_id, normalize_client_slug, normalize_one_line,
    normalize_tag, normalize_tags, patch_memory_markdown, render_memory_markdown, truncate_chars,
};
pub use model::{
    ActivityId, BufferRevision, ClientId, DaemonInstanceId, IndexState, LineEnding, MemoryId,
    OperationId, ProjectId, RequestId, SnapshotId, SourceId, SourceRevision, TextEncodingInfo,
    VaultId,
};
pub use path_fold::{
    PathFoldCollision, compute_path_fold_key, detect_path_fold_collisions,
    find_distinct_path_fold_conflict, find_path_fold_conflict, paths_fold_collide,
};
pub use ports::{VaultIndexPort, VaultMemoryPort, VaultStoragePort};
pub use quick_note::{
    CaptureQuickNoteRequest, CaptureQuickNoteResponse, DEFAULT_GLOBAL_QUICK_CAPTURE_HOTKEY,
    DEFAULT_INBOX_FOLDER, DEFAULT_INBOX_LIST_LIMIT, DesktopUiIntent, InboxNoteSummary,
    ListInboxNotesRequest, ListInboxNotesResponse, MAX_INBOX_LIST_LIMIT,
    MAX_QUICK_NOTE_INLINE_IMAGES, QuickNoteImportedAttachment, QuickNoteInlineImage,
    normalize_global_hotkey, normalize_inbox_folder,
};
pub use shortcuts::{
    ParsedKeystroke, SHORTCUT_MAX_BINDINGS_PER_COMMAND, SHORTCUT_MAX_OVERRIDE_ENTRIES,
    ShortcutSettings, canonicalize_keystroke, format_keystroke_compact, format_keystroke_display,
    is_function_key_name, is_safe_assignable_keystroke, parse_keystroke,
};
pub use status::{DaemonStatus, DiagnosticsReport, HealthInfo};
pub use sync::{
    AttachmentGovernanceEntry, AttachmentGovernanceFilter, AttachmentGovernanceReport,
    AttachmentGovernanceSort, ClearSyncCacheResponse, MAX_ATTACHMENT_GOVERNANCE_ENTRIES,
    SyncBindingStatus, SyncPairingRequest, SyncSetEnabledRequest, SyncStateKind, SyncTriggerReport,
    SyncUnbindRequest, attachment_entry_matches_filter, filter_attachment_governance_entries,
    sort_attachment_governance_entries,
};
pub use text::{
    DecodedText, FULL_INTERACTIVE_MAX_BYTES, FULL_INTERACTIVE_MAX_LINE_CHARS,
    READ_ONLY_HARD_MAX_BYTES, decode_utf8_document, encode_utf8_document,
};
pub use update::{
    AppVersion, AutoUpdateMode, PreReleaseId, UpdateDownloadSource, format_relative_check_time,
    format_transfer_bytes,
};
pub use vault::{
    CreateVaultRequest, DirectoryEntry, DirectoryEntryKind, DirectoryListing, ImportFilesRequest,
    ImportFilesResponse, ImportedFileEntry, MAX_IMPORT_DEPTH, MAX_IMPORT_FILE_BYTES,
    MAX_IMPORT_SOURCES, MAX_IMPORT_TOTAL_BYTES, MAX_IMPORT_TOTAL_FILES, MemoryScope,
    SkippedImportEntry, VAULT_MANIFEST_FILE, VAULT_MANIFEST_SCHEMA_VERSION, VAULT_MARKER_DIR,
    VaultKind, VaultManifest, VaultStatus, VaultSummary, validate_vault_kind_and_scope,
};
pub use webdav_backup::{
    BACKUP_INTERVAL_MINUTES_DEFAULT, BACKUP_INTERVAL_MINUTES_MAX, BACKUP_INTERVAL_MINUTES_MIN,
    BACKUP_MAX_RETENTION_DEFAULT, BACKUP_MAX_RETENTION_MAX, BACKUP_MAX_RETENTION_MIN,
    BackupConfig, BackupLocation, BackupRecord, BackupRestoreMode, BackupTargetKind,
    BackupTriggerKind, ConfigureBackupRequest, CreateBackupRequest, CreateBackupResponse,
    DeleteBackupRequest, DeleteBackupResponse, ListBackupsRequest, ListBackupsResponse,
    RestoreBackupRequest, RestoreBackupResponse, WEBDAV_SYNC_INTERVAL_SECS_DEFAULT,
    WEBDAV_SYNC_INTERVAL_SECS_MAX, WEBDAV_SYNC_INTERVAL_SECS_MIN, WebDavCredentialScope,
    WebDavSyncConfigureRequest, WebDavSyncSetEnabledRequest, WebDavSyncStatus,
    WebDavSyncTriggerReport, WebDavSyncUnbindRequest, WebDavTestConnectionRequest,
    WebDavTestConnectionResponse, clamp_backup_interval_minutes, clamp_backup_max_retention,
    clamp_webdav_sync_interval_secs, normalize_webdav_remote_path, normalize_webdav_url,
};

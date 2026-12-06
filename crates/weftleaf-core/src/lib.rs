pub mod canvas;
pub mod config;
pub mod document;
pub mod error;
pub mod file_preview;
pub mod index;
#[cfg(feature = "markdown-parser")]
pub mod markdown;
pub mod memory;
pub mod model;
pub mod ports;
pub mod shortcuts;
pub mod status;
pub mod text;
pub mod tokenizer;
pub mod update;
pub mod vault;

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
    CreateDocumentRequest, DeleteDocumentRequest, DeleteDocumentResponse, DocumentExternalState,
    DocumentReadMode, DocumentWriteOptions, OpenedDocument, RecoveryDraftRequest,
    RecoveryDraftSummary, RecoveryKind, RenameDocumentRequest, RenameDocumentResponse,
    SaveDocumentOutcome, SaveDocumentRequest, validate_user_file_stem,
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
pub use index::{
    BacklinkEntry, DEFAULT_GRAPH_MAX_NODES, DEFAULT_QUICK_OPEN_LIMIT, DEFAULT_SEARCH_LIMIT,
    ExtractedLink, GraphEdge, GraphNode, GraphNodeKind, HeadingEntry, IndexGeneration,
    IndexRebuildReport, IndexStatus, LinkKind, LinkResolutionStatus, LocalImageAsset,
    LocalImageFormat, LocateSourceRequest, LocateSourceResponse, MAX_GRAPH_MAX_NODES,
    MAX_QUICK_OPEN_LIMIT, MAX_SEARCH_LIMIT, NoteMetadata, QuickOpenItem, QuickOpenRequest,
    ResolveLinkRequest, ResolvedLink, ResolvedLinkTarget, SaveLocalImageRequest, SavedLocalImage,
    SearchHit, SearchNotesRequest, SearchNotesResponse, SourceRange, TagSummary, VaultGraph,
    VaultGraphRequest,
};
pub use memory::{
    ALL_MEMORY_TOOLS, ActivateRuleRequest, AuthContext, AuthorizedLinkedSource, BindingStatus,
    ClientBindingSummary, ConfigureMemoryStorageRequest, CreateClientBindingRequest,
    CreateProjectRequest, CreatedClientBinding, DEFAULT_MEMORY_MAX_OUTPUT_BYTES,
    DEFAULT_MEMORY_SEARCH_LIMIT, DEFAULT_MEMORY_WRITE_MAX_BYTES, DEFAULT_READ_ONLY_MEMORY_TOOLS,
    DeactivateRuleRequest, EnsureMemoryPartitionRequest, GetProjectContextRequest,
    GetProjectContextResponse, ListMemoryEntriesRequest, MAX_MEMORY_OUTPUT_BYTES,
    MAX_MEMORY_SEARCH_LIMIT, MAX_MEMORY_SNAPSHOTS_PER_ENTRY, MAX_MEMORY_TAG_DEPTH,
    MAX_MEMORY_TAG_LEN, MAX_MEMORY_TAGS, MEMORY_TOOL_GET_PROJECT_CONTEXT, MEMORY_TOOL_MEMORY_WRITE,
    MEMORY_TOOL_READ_SOURCE, MEMORY_TOOL_SEARCH_MEMORY, MemoryAuditEntry, MemoryAuthorKind,
    MemoryEntryDetail, MemoryEntrySummary, MemoryEvidenceInput, MemoryEvidenceRecord, MemoryKind,
    MemorySearchCard, MemorySnapshotSummary, MemoryStorageStatus, MemoryTrustBadge,
    MemoryTrustState, MemoryWriteMode, MemoryWritePolicy, MemoryWriteRequest, MemoryWriteResponse,
    MemoryWriteVisibility, ParsedMemoryHeader, ProjectSummary, PromoteMemoryToGlobalRequest,
    PromoteMemoryToGlobalResponse, ReadSourceRange, ReadSourceRequest, ReadSourceResponse,
    ReviewMemoryAction, ReviewMemoryRequest, RollbackMemoryRequest, RollbackMemoryResponse,
    RuleBindingStatus, RuleBindingSummary, RuleConflictNotice, RuleOriginKind, ScopedBindingAuth,
    SearchMemoryRequest, SearchMemoryResponse, SelectedRule, SimilarMemoryHint,
    UpdateClientBindingRequest, UpdateProjectRequest, WEFTLEAF_MCP_INSTRUCTIONS,
    canonical_memory_write_fingerprint, detect_high_confidence_secret, extract_memory_header,
    format_codex_mcp_add_command, format_codex_mcp_toml_snippet, format_generic_mcp_json_snippet,
    format_thin_agents_md_snippet, generate_memory_partition_slug, generate_memory_slug,
    is_unconditional_scope_pattern, match_rule_scope_pattern, normalize_tag, normalize_tags,
    render_memory_markdown,
};
pub use model::{
    BindingId, BufferRevision, DaemonInstanceId, IndexState, LineEnding, MemoryId, OperationId,
    ProjectId, RequestId, RuleId, SnapshotId, SourceId, SourceRevision, TextEncodingInfo, VaultId,
};
pub use ports::{VaultIndexPort, VaultMemoryPort, VaultStoragePort};
pub use shortcuts::{
    ParsedKeystroke, SHORTCUT_MAX_BINDINGS_PER_COMMAND, SHORTCUT_MAX_OVERRIDE_ENTRIES,
    ShortcutSettings, canonicalize_keystroke, format_keystroke_compact, format_keystroke_display,
    is_function_key_name, is_safe_assignable_keystroke, parse_keystroke,
};
pub use status::{DaemonStatus, DiagnosticsReport, HealthInfo};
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

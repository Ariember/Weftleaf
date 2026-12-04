pub mod config;
pub mod document;
pub mod error;
pub mod file_preview;
pub mod index;
#[cfg(feature = "markdown-parser")]
pub mod markdown;
pub mod model;
pub mod ports;
pub mod status;
pub mod text;
pub mod tokenizer;
pub mod update;
pub mod vault;

pub use config::{
    AUTO_SAVE_DELAY_MS_MAX, AUTO_SAVE_DELAY_MS_MIN, ConfigLoadOutcome, DEFAULT_GRAPH_GROUP_COLOR,
    EDITOR_FONT_SIZE_MAX, EDITOR_FONT_SIZE_MIN, EDITOR_LINE_HEIGHT_MAX, EDITOR_LINE_HEIGHT_MIN,
    EDITOR_TAB_SIZE_MAX, EDITOR_TAB_SIZE_MIN, GRAPH_CENTER_FORCE_MAX, GRAPH_CENTER_FORCE_MIN,
    GRAPH_LINK_DISTANCE_MAX, GRAPH_LINK_DISTANCE_MIN, GRAPH_LINK_FORCE_MAX, GRAPH_LINK_FORCE_MIN,
    GRAPH_LINK_THICKNESS_MAX, GRAPH_LINK_THICKNESS_MIN, GRAPH_MAX_COLOR_GROUPS,
    GRAPH_NODE_SIZE_MAX, GRAPH_NODE_SIZE_MIN, GRAPH_REPEL_FORCE_MAX, GRAPH_REPEL_FORCE_MIN,
    GRAPH_TEXT_OPACITY_MAX, GRAPH_TEXT_OPACITY_MIN, GraphColorGroup, GraphSettings,
    PREVIEW_FONT_SIZE_MAX, PREVIEW_FONT_SIZE_MIN, PREVIEW_LINE_HEIGHT_MAX, PREVIEW_LINE_HEIGHT_MIN,
    PREVIEW_MAX_WIDTH_MAX, PREVIEW_MAX_WIDTH_MIN, UI_FONT_SIZE_MAX, UI_FONT_SIZE_MIN, UI_ZOOM_MAX,
    UI_ZOOM_MIN, UserConfig,
};
pub use document::{
    CreateDocumentRequest, DocumentExternalState, DocumentReadMode, DocumentWriteOptions,
    OpenedDocument, RecoveryDraftRequest, RecoveryDraftSummary, RecoveryKind, SaveDocumentOutcome,
    SaveDocumentRequest,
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
pub use model::{
    BufferRevision, DaemonInstanceId, IndexState, LineEnding, OperationId, RequestId, SourceId,
    SourceRevision, TextEncodingInfo, VaultId,
};
pub use ports::{VaultIndexPort, VaultStoragePort};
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
    MAX_IMPORT_SOURCES, MAX_IMPORT_TOTAL_BYTES, MAX_IMPORT_TOTAL_FILES, SkippedImportEntry,
    VAULT_MANIFEST_FILE, VAULT_MANIFEST_SCHEMA_VERSION, VAULT_MARKER_DIR, VaultManifest,
    VaultSummary,
};

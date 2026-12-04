use std::fmt;

use serde::{Deserialize, Serialize};

use crate::model::{IndexState, SourceId, SourceRevision, VaultId};

pub const DEFAULT_SEARCH_LIMIT: usize = 20;
pub const MAX_SEARCH_LIMIT: usize = 50;
pub const DEFAULT_QUICK_OPEN_LIMIT: usize = 30;
pub const MAX_QUICK_OPEN_LIMIT: usize = 100;
pub const DEFAULT_GRAPH_MAX_NODES: usize = 2_000;
pub const MAX_GRAPH_MAX_NODES: usize = 5_000;

/// Monotonically increasing committed generation of the derived index (`index.sqlite`).
/// Strictly separate from file `SourceRevision` (spec section 6.3).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct IndexGeneration(u64);

impl IndexGeneration {
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    pub const fn value(self) -> u64 {
        self.0
    }

    pub const fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }
}

impl fmt::Display for IndexGeneration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Exact UTF-8 byte range `[start_byte, end_byte)` and 1-based inclusive line span within a source file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct SourceRange {
    pub start_byte: usize,
    pub end_byte: usize,
    pub start_line: u32,
    pub end_line: u32,
}

/// Summary status of the derived index for a vault or daemon instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexStatus {
    pub state: IndexState,
    pub generation: IndexGeneration,
    pub index_schema_version: u32,
    pub indexed_sources: u64,
    pub total_chunks: u64,
    pub total_links: u64,
    pub total_tags: u64,
    pub pending_jobs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_indexed_at_ms: Option<i64>,
}

impl Default for IndexStatus {
    fn default() -> Self {
        Self {
            state: IndexState::Unavailable,
            generation: IndexGeneration::new(0),
            index_schema_version: 0,
            indexed_sources: 0,
            total_chunks: 0,
            total_links: 0,
            total_tags: 0,
            pending_jobs: 0,
            last_error: None,
            last_indexed_at_ms: None,
        }
    }
}

/// Structured Markdown heading entry with hierarchical path and source range.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeadingEntry {
    pub level: u8,
    pub text: String,
    pub slug: String,
    pub heading_path: Vec<String>,
    pub range: SourceRange,
}

/// Aggregated tag summary within an authorized vault.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagSummary {
    pub tag: String,
    pub note_count: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkKind {
    WikiLink,
    WikiEmbed,
    MarkdownLink,
    MarkdownImage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkResolutionStatus {
    Resolved,
    Ambiguous,
    Unresolved,
    External,
    Blocked,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractedLink {
    pub kind: LinkKind,
    pub raw_target: String,
    pub target_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_heading: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
    pub range: SourceRange,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedLinkTarget {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<SourceId>,
    pub relative_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heading_matched: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heading_line: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedLink {
    pub link: ExtractedLink,
    pub status: LinkResolutionStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved: Option<ResolvedLinkTarget>,
    #[serde(default)]
    pub candidates: Vec<ResolvedLinkTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BacklinkEntry {
    pub source_id: SourceId,
    pub source_relative_path: String,
    pub source_title: String,
    pub source_revision: SourceRevision,
    pub kind: LinkKind,
    pub raw_target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_heading: Option<String>,
    #[serde(default)]
    pub heading_path: Vec<String>,
    pub range: SourceRange,
    pub snippet: String,
}

/// Complete indexed metadata for a single note: outline headings, tags, outgoing links, and backlinks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteMetadata {
    pub vault_id: VaultId,
    pub source_id: SourceId,
    pub relative_path: String,
    pub title: String,
    pub revision: SourceRevision,
    pub index_generation: IndexGeneration,
    pub index_state: IndexState,
    pub headings: Vec<HeadingEntry>,
    pub tags: Vec<String>,
    pub outgoing_links: Vec<ResolvedLink>,
    pub backlinks: Vec<BacklinkEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchNotesRequest {
    pub vault_id: VaultId,
    pub query: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag_filter: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

impl SearchNotesRequest {
    pub fn effective_limit(&self) -> usize {
        self.limit
            .unwrap_or(DEFAULT_SEARCH_LIMIT)
            .clamp(1, MAX_SEARCH_LIMIT)
    }
}

/// Structured lexical search hit fulfilling spec section 12.4.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchHit {
    pub source_id: SourceId,
    pub source_kind: String,
    pub title: String,
    pub display_source: String,
    pub relative_path: String,
    pub revision: SourceRevision,
    pub heading_path: Vec<String>,
    pub range: SourceRange,
    pub snippet: String,
    /// UTF-8 byte ranges inside `snippet` corresponding to verified literal matches in original text.
    #[serde(default)]
    pub highlight_ranges: Vec<(usize, usize)>,
    pub score: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docpack_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc_version: Option<String>,
    pub freshness: IndexState,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchNotesResponse {
    pub vault_id: VaultId,
    pub query: String,
    pub index_generation: IndexGeneration,
    pub freshness: IndexState,
    pub total_hits: u64,
    pub hits: Vec<SearchHit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuickOpenRequest {
    pub vault_id: VaultId,
    pub query: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag_filter: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

impl QuickOpenRequest {
    pub fn effective_limit(&self) -> usize {
        self.limit
            .unwrap_or(DEFAULT_QUICK_OPEN_LIMIT)
            .clamp(1, MAX_QUICK_OPEN_LIMIT)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuickOpenItem {
    pub source_id: SourceId,
    pub relative_path: String,
    pub title: String,
    pub revision: SourceRevision,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_heading: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_line: Option<u32>,
    #[serde(default)]
    pub tags: Vec<String>,
    pub score: f64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolveLinkRequest {
    pub vault_id: VaultId,
    pub from_relative_path: String,
    pub kind: LinkKind,
    pub raw_target: String,
}

/// Verifies a previously indexed source reference against the live file on disk (spec sections 10.3 & 11.5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocateSourceRequest {
    pub vault_id: VaultId,
    pub source_id: SourceId,
    pub expected_revision: SourceRevision,
    pub range: SourceRange,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_heading: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum LocateSourceResponse {
    Current {
        source_id: SourceId,
        relative_path: String,
        revision: SourceRevision,
        range: SourceRange,
        excerpt: String,
    },
    StaleRevision {
        source_id: SourceId,
        relative_path: String,
        expected_revision: SourceRevision,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        current_revision: Option<SourceRevision>,
        deleted: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        relocated_range: Option<SourceRange>,
        reason: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalImageFormat {
    Png,
    Jpeg,
    Gif,
    Webp,
    Bmp,
    Svg,
    Ico,
    Tiff,
}

impl LocalImageFormat {
    pub fn label(self) -> &'static str {
        match self {
            Self::Png => "PNG",
            Self::Jpeg => "JPEG",
            Self::Gif => "GIF",
            Self::Webp => "WebP",
            Self::Bmp => "BMP",
            Self::Svg => "SVG",
            Self::Ico => "ICO",
            Self::Tiff => "TIFF",
        }
    }

    /// Canonical lowercase filename extension for saved image attachments.
    pub fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Gif => "gif",
            Self::Webp => "webp",
            Self::Bmp => "bmp",
            Self::Svg => "svg",
            Self::Ico => "ico",
            Self::Tiff => "tiff",
        }
    }
}

/// Authorized local image asset served by daemon for read-only native preview (spec section 10.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalImageAsset {
    pub relative_path: String,
    pub revision: SourceRevision,
    pub format: LocalImageFormat,
    #[serde(with = "crate::file_preview::serde_base64")]
    pub bytes: Vec<u8>,
}

/// Request to persist a pasted image into the sibling `assets/` directory of `from_relative_path`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveLocalImageRequest {
    pub vault_id: VaultId,
    /// Vault-relative path of the referencing note (e.g. `notes/plan.md` or `README.md`).
    pub from_relative_path: String,
    /// Optional suggested filename or stem (sanitized server-side; extension normalized to detected format).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_name: Option<String>,
    /// Optional format hint (used to allow text-based SVG verification alongside magic-byte checks).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format_hint: Option<LocalImageFormat>,
    /// Raw image bytes validated server-side for magic header, byte cap, and dimension bomb safety.
    #[serde(with = "crate::file_preview::serde_base64")]
    pub bytes: Vec<u8>,
}

/// Outcome returned after daemon safely persists a pasted image in the note's sibling `assets/` folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedLocalImage {
    /// Vault-relative path of the created image (e.g. `notes/assets/paste-20261204-224501.png`).
    pub vault_relative_path: String,
    /// Path relative to the referencing note's directory (e.g. `assets/paste-20261204-224501.png`).
    pub markdown_relative_path: String,
    pub format: LocalImageFormat,
    pub revision: SourceRevision,
    pub byte_len: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexRebuildReport {
    pub vault_id: VaultId,
    pub generation: IndexGeneration,
    pub indexed_files: u64,
    pub skipped_files: u64,
    pub failed_files: u64,
    pub total_chunks: u64,
    pub total_links: u64,
    pub total_tags: u64,
    pub elapsed_ms: u64,
}

const fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GraphNodeKind {
    /// Existing indexed Markdown note inside the vault.
    Note,
    /// Unresolved / not-yet-created note target referenced by a wikilink or relative link.
    Unresolved,
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphNode {
    /// Stable node identifier (`source_id` for indexed notes, `unresolved:<key>` for ghost nodes).
    pub id: String,
    pub kind: GraphNodeKind,
    /// Primary display label rendered beneath the node.
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<SourceId>,
    /// Vault-relative path for existing notes, or suggested relative path for unresolved nodes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relative_path: Option<String>,
    /// Number of unique incident edges in the returned graph.
    pub degree: u32,
    /// Normalized tags extracted from this note (empty for unresolved nodes or older daemons).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Validated vault-relative attachment paths referenced by this note (images, embeds, non-note links).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphEdge {
    pub source: String,
    pub target: String,
    pub weight: u32,
    /// True when both `source -> target` and `target -> source` links exist.
    #[serde(default, skip_serializing_if = "is_false")]
    pub bidirectional: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultGraphRequest {
    pub vault_id: VaultId,
    #[serde(default = "default_true")]
    pub include_unresolved: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_nodes: Option<usize>,
}

impl VaultGraphRequest {
    pub fn effective_max_nodes(&self) -> usize {
        self.max_nodes
            .unwrap_or(DEFAULT_GRAPH_MAX_NODES)
            .clamp(1, MAX_GRAPH_MAX_NODES)
    }
}

/// Read-only derived relationship graph snapshot for an authorized vault.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultGraph {
    pub vault_id: VaultId,
    pub index_generation: IndexGeneration,
    pub index_state: IndexState,
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<GraphEdge>,
    pub total_notes: u64,
    pub truncated: bool,
}

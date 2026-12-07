use serde::{Deserialize, Serialize};

use crate::model::{
    BufferRevision, IndexState, LineEnding, OperationId, SnapshotId, SourceId, SourceRevision,
    TextEncodingInfo, VaultId,
};

/// Maximum number of local version-history snapshots retained per document source.
pub const MAX_DOCUMENT_SNAPSHOTS_PER_SOURCE: usize = 50;

/// Minimum interval (ms) between automatic pre-save snapshots once a document already has
/// at least one recorded snapshot. Explicit milestones (first edit, before merge, before
/// restore, manual) are always recorded immediately.
pub const DOCUMENT_AUTO_SNAPSHOT_MIN_INTERVAL_MS: i64 = 15_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum DocumentReadMode {
    Editable,
    ReadOnlyLargeFile { size_bytes: u64, reason: String },
    ReadOnlyMixedLineEndings { reason: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryKind {
    Draft,
    ConflictCopy,
    UnfinishedOperation,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryDraftSummary {
    pub recovery_id: String,
    pub source_id: SourceId,
    pub relative_path: String,
    pub base_revision: SourceRevision,
    pub buffer_revision: BufferRevision,
    pub kind: RecoveryKind,
    pub recovery_path: String,
    pub saved_at_unix_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenedDocument {
    pub vault_id: VaultId,
    pub source_id: SourceId,
    pub relative_path: String,
    pub revision: SourceRevision,
    /// Editor-normalized LF content without leading UTF-8 BOM.
    pub content: String,
    pub encoding: TextEncodingInfo,
    pub size_bytes: u64,
    pub read_mode: DocumentReadMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub degraded_notice: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_recovery: Option<RecoveryDraftSummary>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentWriteOptions {
    /// Explicit user-requested line-ending normalization (required before saving a Mixed-EOL file).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_ending_override: Option<LineEnding>,
    /// When true, synchronize the file name on disk with the document's primary H1 heading after
    /// committing the content (auto-numbering on sibling collision, preserving `SourceId`).
    #[serde(default)]
    pub sync_filename_with_title: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateDocumentRequest {
    pub vault_id: VaultId,
    pub relative_path: String,
    pub content: String,
    pub operation_id: OperationId,
    /// When true, if `relative_path` already exists on disk, automatically allocate the next
    /// available numbered sibling (`<stem> 1.<ext>`, `<stem> 2.<ext>`, ...) and update the
    /// initial `# <stem>` heading to match.
    #[serde(default)]
    pub auto_rename_on_conflict: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveDocumentRequest {
    pub vault_id: VaultId,
    pub source_id: SourceId,
    pub expected_revision: SourceRevision,
    pub content: String,
    pub encoding: TextEncodingInfo,
    pub operation_id: OperationId,
    #[serde(default)]
    pub options: DocumentWriteOptions,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum SaveDocumentOutcome {
    Saved {
        source_id: SourceId,
        new_revision: SourceRevision,
        index_state: IndexState,
        /// Populated when `sync_filename_with_title` renamed the file on disk during this save.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        new_relative_path: Option<String>,
    },
    Conflict {
        source_id: SourceId,
        expected_revision: SourceRevision,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        observed_revision: Option<SourceRevision>,
        recovery_ref: String,
        reason: String,
    },
    CommittedWithConflict {
        source_id: SourceId,
        new_revision: SourceRevision,
        conflicting_backup_ref: String,
        index_state: IndexState,
    },
}

/// Outcome of applying raw remote bytes directly to a vault path (Stage 0 sync downlink entry).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum ApplyRemoteBytesOutcome {
    /// Remote bytes landed cleanly at the exact requested `relative_path`.
    Applied {
        source_id: SourceId,
        relative_path: String,
        new_revision: SourceRevision,
        /// `true` when disk bytes were already identical and no replacement was needed.
        #[serde(default)]
        unchanged: bool,
    },
    /// Local disk or identity state did not match the remote precondition; the local file was
    /// left untouched and the remote candidate bytes were preserved in `.weftleaf/recovery/`.
    Conflict {
        source_id: SourceId,
        relative_path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_revision: Option<SourceRevision>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        observed_revision: Option<SourceRevision>,
        recovery_ref: String,
        reason: String,
    },
    /// Remote bytes landed on disk, but post-commit backup verification detected an external
    /// local write during the commit window; the displaced local bytes were preserved in
    /// `.weftleaf/recovery/`.
    AppliedWithConflict {
        source_id: SourceId,
        relative_path: String,
        new_revision: SourceRevision,
        conflicting_backup_ref: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryDraftRequest {
    pub vault_id: VaultId,
    pub source_id: SourceId,
    pub relative_path: String,
    pub base_revision: SourceRevision,
    pub buffer_revision: BufferRevision,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum DocumentExternalState {
    Unchanged {
        revision: SourceRevision,
    },
    ModifiedExternally {
        observed_revision: SourceRevision,
        size_bytes: u64,
    },
    DeletedExternally,
}

fn default_true() -> bool {
    true
}

/// Request to rename a file within a vault (optionally synchronizing the primary H1 heading for
/// Markdown notes so filename and first heading stay consistent).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenameDocumentRequest {
    pub vault_id: VaultId,
    pub relative_path: String,
    pub new_name: String,
    #[serde(default = "default_true")]
    pub sync_primary_heading: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<SourceRevision>,
    pub operation_id: OperationId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenameDocumentResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<SourceId>,
    pub old_relative_path: String,
    pub new_relative_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_revision: Option<SourceRevision>,
    /// LF-normalized content after synchronizing the primary H1 heading (when updated).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_content: Option<String>,
    #[serde(default)]
    pub heading_updated: bool,
}

/// Request to delete a file within a vault (moving to OS Recycle Bin when `move_to_trash` is true).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteDocumentRequest {
    pub vault_id: VaultId,
    pub relative_path: String,
    #[serde(default = "default_true")]
    pub move_to_trash: bool,
    pub operation_id: OperationId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteDocumentResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<SourceId>,
    pub relative_path: String,
    pub moved_to_trash: bool,
}

/// Request to move a file to another folder inside the same vault without renaming its filename.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MoveDocumentRequest {
    pub vault_id: VaultId,
    pub relative_path: String,
    /// Target vault-relative folder (`""` for vault root, or e.g. `"Notes/2026"`).
    pub target_dir: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<SourceRevision>,
    #[serde(default)]
    pub create_missing_dirs: bool,
    pub operation_id: OperationId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MoveDocumentResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<SourceId>,
    pub old_relative_path: String,
    pub new_relative_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_revision: Option<SourceRevision>,
    #[serde(default)]
    pub created_dir: bool,
}

/// Request to merge a source Markdown note into the end of a target Markdown note.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeDocumentsRequest {
    pub vault_id: VaultId,
    pub source_relative_path: String,
    pub target_relative_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_source_revision: Option<SourceRevision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_target_revision: Option<SourceRevision>,
    /// When true, moves the merged source note to the OS Recycle Bin (or Memory Trash) after
    /// the target note is durably written.
    #[serde(default = "default_true")]
    pub delete_source: bool,
    pub operation_id: OperationId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeDocumentsResponse {
    pub target_source_id: SourceId,
    pub target_relative_path: String,
    pub target_new_revision: SourceRevision,
    /// LF-normalized updated content of the target note so open editors can reload cleanly.
    pub target_updated_content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_source_id: Option<SourceId>,
    pub source_relative_path: String,
    pub source_deleted: bool,
    pub source_moved_to_trash: bool,
}

/// Metadata summary of a persisted local document version snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentSnapshotSummary {
    pub snapshot_id: SnapshotId,
    pub vault_id: VaultId,
    pub source_id: SourceId,
    pub relative_path: String,
    pub revision: SourceRevision,
    pub size_bytes: u64,
    pub reason: String,
    pub created_at_ms: i64,
}

/// Response listing version history snapshots for a single vault document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentHistoryResponse {
    pub vault_id: VaultId,
    pub source_id: SourceId,
    pub relative_path: String,
    pub current_revision: SourceRevision,
    /// Current LF-normalized document text for side-by-side / unified diff comparison.
    pub current_content: String,
    pub current_size_bytes: u64,
    pub read_only: bool,
    pub snapshots: Vec<DocumentSnapshotSummary>,
}

/// Decoded content of a single persisted version snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentSnapshotDetail {
    pub summary: DocumentSnapshotSummary,
    /// LF-normalized snapshot text.
    pub content: String,
}

/// Request to create an explicit manual version snapshot of the current on-disk document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateDocumentSnapshotRequest {
    pub vault_id: VaultId,
    pub relative_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Request to restore a document to a previous local version snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreDocumentSnapshotRequest {
    pub vault_id: VaultId,
    pub relative_path: String,
    pub snapshot_id: SnapshotId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<SourceRevision>,
    pub operation_id: OperationId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreDocumentSnapshotResponse {
    pub source_id: SourceId,
    pub relative_path: String,
    pub new_revision: SourceRevision,
    /// LF-normalized restored document content so open editors can reload cleanly.
    pub restored_content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_snapshot_id: Option<SnapshotId>,
}

const MAX_USER_FILE_STEM_CHARS: usize = 120;

const WINDOWS_RESERVED_STEMS: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Validates a user-entered file name stem (without directory separators) against Windows and
/// cross-platform path safety rules. Returns the trimmed stem or a clear Chinese error message.
pub fn validate_user_file_stem(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("名称不能为空");
    }
    if trimmed.chars().count() > MAX_USER_FILE_STEM_CHARS {
        return Err("名称过长（最多 120 个字符）");
    }
    if trimmed == "." || trimmed == ".." {
        return Err("名称不能为 . 或 ..");
    }
    if trimmed.ends_with('.') {
        return Err("名称不能以句点结尾");
    }
    if trimmed.chars().any(|ch| {
        matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || (ch as u32) < 0x20
    }) {
        return Err("名称不能包含 \\ / : * ? \" < > | 或控制字符");
    }
    let before_dot = trimmed.split('.').next().unwrap_or(trimmed);
    let upper = before_dot.to_ascii_uppercase();
    if WINDOWS_RESERVED_STEMS.contains(&upper.as_str()) {
        return Err("名称不能使用 Windows 系统保留设备名");
    }
    Ok(trimmed.to_string())
}

/// Validates a user-entered vault-relative folder path (e.g. `""`, `"/"`, `"Notes/2026"`).
/// Returns `""` for the vault root, or a normalized `/`-separated relative directory path.
pub fn validate_relative_folder_path(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim().replace('\\', "/");
    let stripped = trimmed.trim_matches('/');
    if stripped.is_empty() || stripped == "." {
        return Ok(String::new());
    }
    let mut parts = Vec::new();
    for seg in stripped.split('/') {
        let seg = seg.trim();
        if seg.is_empty() {
            return Err("目录路径不能包含连续斜杠或空目录名");
        }
        if seg.eq_ignore_ascii_case(".weftleaf") || seg.eq_ignore_ascii_case(".git") {
            return Err("不能移动到内部目录（.weftleaf / .git）");
        }
        let clean = validate_user_file_stem(seg)?;
        parts.push(clean);
    }
    if parts.len() > 24 {
        return Err("目录层级过深（最多 24 层）");
    }
    Ok(parts.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_user_file_stem_accepts_unicode_and_rejects_illegal_names() {
        assert_eq!(
            validate_user_file_stem("  实验报告 副本  ").unwrap(),
            "实验报告 副本"
        );
        assert_eq!(
            validate_user_file_stem("信息论-非平均互信息与链式法则").unwrap(),
            "信息论-非平均互信息与链式法则"
        );
        assert!(validate_user_file_stem("   ").is_err());
        assert!(validate_user_file_stem("a/b").is_err());
        assert!(validate_user_file_stem("a\\b").is_err());
        assert!(validate_user_file_stem("a:b").is_err());
        assert!(validate_user_file_stem("note.").is_err());
        assert!(validate_user_file_stem("..").is_err());
        assert!(validate_user_file_stem("CON").is_err());
        assert!(validate_user_file_stem("nul.txt").is_err());
    }

    #[test]
    fn validate_relative_folder_path_normalizes_and_rejects_unsafe_segments() {
        assert_eq!(validate_relative_folder_path("").unwrap(), "");
        assert_eq!(validate_relative_folder_path(" / ").unwrap(), "");
        assert_eq!(validate_relative_folder_path(".").unwrap(), "");
        assert_eq!(
            validate_relative_folder_path("  Notes\\2026/信息论  ").unwrap(),
            "Notes/2026/信息论"
        );
        assert!(validate_relative_folder_path("../escape").is_err());
        assert!(validate_relative_folder_path(".weftleaf/history").is_err());
        assert!(validate_relative_folder_path(".git/objects").is_err());
        assert!(validate_relative_folder_path("a//b").is_err());
        assert!(validate_relative_folder_path("Notes/CON").is_err());
    }
}

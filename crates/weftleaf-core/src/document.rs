use serde::{Deserialize, Serialize};

use crate::model::{
    BufferRevision, IndexState, LineEnding, OperationId, SourceId, SourceRevision,
    TextEncodingInfo, VaultId,
};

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
}

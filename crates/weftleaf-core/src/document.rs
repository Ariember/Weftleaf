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

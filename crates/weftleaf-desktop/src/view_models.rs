use weftleaf_core::{
    BufferRevision, DocumentReadMode, ErrorCode, LineEnding, OpenedDocument, OperationId,
    RecoveryDraftSummary, SourceId, SourceRevision, TextEncodingInfo, VaultId,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveState {
    Saved,
    Unsaved,
    Saving,
    Conflict {
        expected_revision: SourceRevision,
        observed_revision: Option<SourceRevision>,
        recovery_ref: String,
        reason: String,
    },
    CommittedWithConflict {
        conflicting_backup_ref: String,
    },
    Error {
        code: ErrorCode,
        message: String,
        operation_id: Option<OperationId>,
    },
}

impl SaveState {
    pub fn badge_label(&self) -> &'static str {
        match self {
            Self::Saved => "已保存",
            Self::Unsaved => "未保存",
            Self::Saving => "保存中…",
            Self::Conflict { .. } => "存在冲突",
            Self::CommittedWithConflict { .. } => "已保存（存在竞争副本）",
            Self::Error { .. } => "保存失败",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExternalChangeNotice {
    ModifiedExternally { observed_revision: SourceRevision },
    DeletedExternally,
}

#[derive(Debug, Clone)]
pub struct EditorSession {
    pub vault_id: VaultId,
    pub source_id: SourceId,
    pub relative_path: String,
    pub base_revision: SourceRevision,
    pub buffer_revision: BufferRevision,
    pub encoding: TextEncodingInfo,
    pub read_mode: DocumentReadMode,
    pub degraded_notice: Option<String>,
    pub explicit_eol_override: Option<LineEnding>,
    pub dirty: bool,
    pub save_state: SaveState,
    pub external_notice: Option<ExternalChangeNotice>,
    pub pending_recovery: Option<RecoveryDraftSummary>,
    pub pending_operation_id: Option<OperationId>,
    pub last_recovery_saved_rev: Option<BufferRevision>,
}

impl EditorSession {
    pub fn from_opened(doc: OpenedDocument) -> Self {
        Self {
            vault_id: doc.vault_id,
            source_id: doc.source_id,
            relative_path: doc.relative_path,
            base_revision: doc.revision,
            buffer_revision: BufferRevision::new(1),
            encoding: doc.encoding,
            read_mode: doc.read_mode,
            degraded_notice: doc.degraded_notice,
            explicit_eol_override: None,
            dirty: false,
            save_state: SaveState::Saved,
            external_notice: None,
            pending_recovery: doc.pending_recovery,
            pending_operation_id: None,
            last_recovery_saved_rev: None,
        }
    }

    pub fn is_readonly(&self) -> bool {
        match self.read_mode {
            DocumentReadMode::Editable => false,
            DocumentReadMode::ReadOnlyLargeFile { .. } => true,
            DocumentReadMode::ReadOnlyMixedLineEndings { .. } => {
                self.explicit_eol_override.is_none()
            }
        }
    }

    pub fn short_revision(&self) -> String {
        let s = self.base_revision.as_str();
        if s.len() > 13 {
            format!("{}…", &s[..13])
        } else {
            s.to_string()
        }
    }

    pub fn encoding_badge(&self) -> String {
        let bom = if self.encoding.has_utf8_bom {
            "UTF-8 BOM"
        } else {
            "UTF-8"
        };
        let eol = self
            .explicit_eol_override
            .unwrap_or(self.encoding.line_ending)
            .label();
        format!("{bom} · {eol}")
    }
}

#[derive(Debug, Clone)]
pub enum PendingNavigation {
    OpenDocument(String),
    OpenVault(String),
}

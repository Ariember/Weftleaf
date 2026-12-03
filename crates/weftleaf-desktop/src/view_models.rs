use weftleaf_core::{
    BufferRevision, DocumentReadMode, ErrorCode, LineEnding, OpenedDocument, OperationId,
    RecoveryDraftSummary, ResolvedLinkTarget, SourceId, SourceRevision, TextEncodingInfo, VaultId,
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
    OpenDocument {
        relative_path: String,
        target_line: Option<u32>,
        record_history: bool,
    },
    OpenVault(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ViewMode {
    #[default]
    Source,
    Split,
    Preview,
}

impl ViewMode {
    pub fn cycle(self) -> Self {
        match self {
            Self::Source => Self::Split,
            Self::Split => Self::Preview,
            Self::Preview => Self::Source,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Source => "源码",
            Self::Split => "分栏",
            Self::Preview => "预览",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SidebarTab {
    #[default]
    Files,
    Tags,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InspectorTab {
    #[default]
    Outline,
    Backlinks,
}

#[derive(Debug, Clone)]
pub enum ActiveOverlay {
    QuickOpen,
    GlobalSearch,
    CommandPalette,
    AmbiguousLink {
        raw_target: String,
        candidates: Vec<ResolvedLinkTarget>,
    },
    UnresolvedLink {
        raw_target: String,
        suggested_path: String,
    },
}

#[derive(Debug, Clone)]
pub struct StaleLocateNotice {
    pub relative_path: String,
    pub expected_revision: SourceRevision,
    pub current_revision: Option<SourceRevision>,
    pub deleted: bool,
    pub relocated_line: Option<u32>,
    pub reason: String,
}

/// Bounded in-session navigation history for Back (`Alt+Left`) / Forward (`Alt+Right`).
#[derive(Debug, Default)]
pub struct NavigationHistory {
    back: Vec<String>,
    forward: Vec<String>,
}

impl NavigationHistory {
    const MAX_LEN: usize = 64;

    pub fn push_visit(&mut self, previous_path: String) {
        if self.back.last().is_some_and(|p| p == &previous_path) {
            return;
        }
        self.back.push(previous_path);
        if self.back.len() > Self::MAX_LEN {
            self.back.remove(0);
        }
        self.forward.clear();
    }

    pub fn can_go_back(&self) -> bool {
        !self.back.is_empty()
    }

    pub fn can_go_forward(&self) -> bool {
        !self.forward.is_empty()
    }

    pub fn go_back(&mut self, current_path: Option<String>) -> Option<String> {
        let target = self.back.pop()?;
        if let Some(cur) = current_path {
            self.forward.push(cur);
            if self.forward.len() > Self::MAX_LEN {
                self.forward.remove(0);
            }
        }
        Some(target)
    }

    pub fn go_forward(&mut self, current_path: Option<String>) -> Option<String> {
        let target = self.forward.pop()?;
        if let Some(cur) = current_path {
            self.back.push(cur);
            if self.back.len() > Self::MAX_LEN {
                self.back.remove(0);
            }
        }
        Some(target)
    }

    pub fn clear(&mut self) {
        self.back.clear();
        self.forward.clear();
    }
}

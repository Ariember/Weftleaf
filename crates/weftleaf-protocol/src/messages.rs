use serde::{Deserialize, Serialize};
use weftleaf_core::{
    ActivateRuleRequest, BacklinkEntry, BindingId, ClientBindingSummary, ConfigLoadOutcome,
    ConfigureMemoryStorageRequest, CoreError, CreateClientBindingRequest, CreateDocumentRequest,
    CreateProjectRequest, CreateVaultRequest, CreatedClientBinding, DaemonInstanceId, DaemonStatus,
    DeactivateRuleRequest, DeleteDocumentRequest, DeleteDocumentResponse, DiagnosticsReport,
    DirectoryListing, DocumentExternalState, EnsureMemoryPartitionRequest,
    GetProjectContextRequest, GetProjectContextResponse, HealthInfo, ImportFilesRequest,
    ImportFilesResponse, IndexRebuildReport, IndexStatus, ListMemoryEntriesRequest,
    LocalImageAsset, LocateSourceRequest, LocateSourceResponse, MemoryAuditEntry,
    MemoryEntryDetail, MemoryEntrySummary, MemoryId, MemoryScope, MemoryStorageStatus,
    MemoryWriteRequest, MemoryWriteResponse, NoteMetadata, OpenedDocument, OpenedFilePreview,
    ProjectId, ProjectSummary, PromoteMemoryToGlobalRequest, PromoteMemoryToGlobalResponse,
    QuickOpenItem, QuickOpenRequest, ReadSourceRequest, ReadSourceResponse, RecoveryDraftRequest,
    RecoveryDraftSummary, RenameDocumentRequest, RenameDocumentResponse, RequestId,
    ResolveLinkRequest, ResolvedLink, ReviewMemoryRequest, RollbackMemoryRequest,
    RollbackMemoryResponse, RuleBindingSummary, SaveDocumentOutcome, SaveDocumentRequest,
    SaveLocalImageRequest, SavedLocalImage, SearchMemoryRequest, SearchMemoryResponse,
    SearchNotesRequest, SearchNotesResponse, SourceId, SourceRevision, TagSummary,
    UpdateClientBindingRequest, UpdateProjectRequest, UserConfig, VaultGraph, VaultGraphRequest,
    VaultId, VaultKind, VaultSummary,
};

use crate::PROTOCOL_MAJOR_VERSION;

pub const CAPABILITY_HEALTH: &str = "health";
pub const CAPABILITY_STATUS: &str = "status";
pub const CAPABILITY_DIAGNOSTICS: &str = "diagnostics";
pub const CAPABILITY_VAULT: &str = "vault";
pub const CAPABILITY_VAULT_MANAGE: &str = "vault_manage";
pub const CAPABILITY_DOCUMENTS: &str = "documents";
pub const CAPABILITY_DOCUMENT_MANAGE: &str = "document_manage";
pub const CAPABILITY_RECOVERY: &str = "recovery";
pub const CAPABILITY_CONFIG: &str = "config";
pub const CAPABILITY_INDEX: &str = "index";
pub const CAPABILITY_SEARCH: &str = "search";
pub const CAPABILITY_LINKS: &str = "links";
pub const CAPABILITY_GRAPH: &str = "graph";
pub const CAPABILITY_WATCHER: &str = "watcher";
pub const CAPABILITY_FILE_PREVIEW: &str = "file_preview";
pub const CAPABILITY_ATTACHMENTS: &str = "attachments";
pub const CAPABILITY_IMPORT: &str = "import";
pub const CAPABILITY_MEMORY: &str = "memory";
pub const CAPABILITY_MEMORY_GOVERNANCE: &str = "memory_governance";
pub const CAPABILITY_UNIFIED_MEMORY_STORAGE: &str = "unified_memory_storage";
pub const CAPABILITY_CONNECTION_AUTH: &str = "connection_auth";
pub const CAPABILITY_TRAY_LIFECYCLE: &str = "tray_lifecycle";

/// Complete capability set advertised by a current `weftleafd` build.
pub const DAEMON_CAPABILITIES: &[&str] = &[
    CAPABILITY_HEALTH,
    CAPABILITY_STATUS,
    CAPABILITY_DIAGNOSTICS,
    CAPABILITY_VAULT,
    CAPABILITY_VAULT_MANAGE,
    CAPABILITY_DOCUMENTS,
    CAPABILITY_DOCUMENT_MANAGE,
    CAPABILITY_RECOVERY,
    CAPABILITY_CONFIG,
    CAPABILITY_INDEX,
    CAPABILITY_SEARCH,
    CAPABILITY_LINKS,
    CAPABILITY_GRAPH,
    CAPABILITY_WATCHER,
    CAPABILITY_FILE_PREVIEW,
    CAPABILITY_ATTACHMENTS,
    CAPABILITY_IMPORT,
    CAPABILITY_MEMORY,
    CAPABILITY_MEMORY_GOVERNANCE,
    CAPABILITY_UNIFIED_MEMORY_STORAGE,
    CAPABILITY_CONNECTION_AUTH,
    CAPABILITY_TRAY_LIFECYCLE,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientKind {
    Desktop,
    Cli,
    McpBridge,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandshakeRequest {
    pub client_kind: ClientKind,
    pub client_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding_id: Option<BindingId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_pid: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandshakeResponse {
    pub daemon_instance_id: DaemonInstanceId,
    pub daemon_version: String,
    pub protocol_version: u32,
    pub capabilities: Vec<String>,
}

impl HandshakeResponse {
    pub fn has_capability(&self, capability: &str) -> bool {
        self.capabilities.iter().any(|cap| cap == capability)
    }

    pub fn missing_capabilities<'a>(&self, required: &[&'a str]) -> Vec<&'a str> {
        required
            .iter()
            .copied()
            .filter(|cap| !self.has_capability(cap))
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", content = "data", rename_all = "snake_case")]
pub enum ServiceRequest {
    Health,
    GetStatus,
    GetDiagnostics,
    OpenVault {
        root_path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kind: Option<VaultKind>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        memory_scope: Option<MemoryScope>,
    },
    CreateVault(CreateVaultRequest),
    RemoveVault {
        vault_id: VaultId,
    },
    ListVaults,
    ListDirectory {
        vault_id: VaultId,
        relative_dir: String,
        #[serde(default)]
        offset: usize,
        #[serde(default)]
        limit: usize,
    },
    OpenDocument {
        vault_id: VaultId,
        relative_path: String,
    },
    CreateDocument(CreateDocumentRequest),
    SaveDocument(SaveDocumentRequest),
    RenameDocument(RenameDocumentRequest),
    DeleteDocument(DeleteDocumentRequest),
    SaveRecoveryDraft(RecoveryDraftRequest),
    CheckDocumentState {
        vault_id: VaultId,
        source_id: SourceId,
        known_revision: SourceRevision,
    },
    ListRecoveries {
        vault_id: VaultId,
    },
    ResolveRecoveries {
        vault_id: VaultId,
        recovery_id: Option<String>,
    },
    LoadUserConfig,
    SaveUserConfig(Box<UserConfig>),
    // S2 derived index, search, links, and local preview assets
    GetIndexStatus {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        vault_id: Option<VaultId>,
    },
    TriggerIndexScan {
        vault_id: VaultId,
    },
    RebuildIndex {
        vault_id: VaultId,
    },
    SearchNotes(SearchNotesRequest),
    QuickOpen(QuickOpenRequest),
    ListTags {
        vault_id: VaultId,
    },
    GetNoteMetadata {
        vault_id: VaultId,
        source_id: SourceId,
    },
    GetBacklinks {
        vault_id: VaultId,
        source_id: SourceId,
    },
    ResolveLink(ResolveLinkRequest),
    LocateSource(LocateSourceRequest),
    ReadLocalImage {
        vault_id: VaultId,
        from_relative_path: String,
        raw_target: String,
    },
    SaveLocalImage(SaveLocalImageRequest),
    ImportFiles(ImportFilesRequest),
    OpenFilePreview {
        vault_id: VaultId,
        relative_path: String,
    },
    GetVaultGraph(VaultGraphRequest),
    // Unified memory storage root & partition management (DesktopAdmin only)
    GetMemoryStorageStatus,
    ConfigureMemoryStorage(ConfigureMemoryStorageRequest),
    EnsureMemoryPartition(EnsureMemoryPartitionRequest),
    // S3 dual-domain memory bank, project/binding lifecycle, deterministic rules & governance
    CreateProject(CreateProjectRequest),
    UpdateProject(UpdateProjectRequest),
    ListProjects,
    CreateClientBinding(CreateClientBindingRequest),
    UpdateClientBinding(UpdateClientBindingRequest),
    RevokeClientBinding {
        binding_id: BindingId,
    },
    ListClientBindings {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_id: Option<ProjectId>,
    },
    GetProjectContext(GetProjectContextRequest),
    SearchMemory(SearchMemoryRequest),
    ReadSource(ReadSourceRequest),
    MemoryWrite(MemoryWriteRequest),
    GetMemoryEntry {
        vault_id: VaultId,
        source_id: SourceId,
    },
    GetMemoryEntryById {
        memory_id: MemoryId,
    },
    ListMemoryEntries(ListMemoryEntriesRequest),
    ReviewMemory(ReviewMemoryRequest),
    ActivateRule(ActivateRuleRequest),
    DeactivateRule(DeactivateRuleRequest),
    PromoteMemoryToGlobal(PromoteMemoryToGlobalRequest),
    RollbackMemory(RollbackMemoryRequest),
    ListMemoryAuditLog {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_id: Option<ProjectId>,
        #[serde(default)]
        limit: usize,
    },
    // Tray resident & explicit daemon lifecycle (DesktopAdmin only)
    SetTrayMode {
        enabled: bool,
    },
    ShutdownDaemon,
}

impl ServiceRequest {
    /// Strict whitelist of requests a `ScopedBinding` connection may invoke (spec section 17.1).
    /// All administrative, notes, vault-management, config, and governance requests are hard-rejected.
    pub fn is_allowed_for_scoped_binding(&self) -> bool {
        matches!(
            self,
            Self::Health
                | Self::GetProjectContext(_)
                | Self::SearchMemory(_)
                | Self::ReadSource(_)
                | Self::MemoryWrite(_)
        )
    }

    /// Returns the daemon handshake capability required to serve this request.
    pub fn required_capability(&self) -> &'static str {
        match self {
            Self::Health => CAPABILITY_HEALTH,
            Self::GetStatus => CAPABILITY_STATUS,
            Self::GetDiagnostics => CAPABILITY_DIAGNOSTICS,
            Self::OpenVault { .. } | Self::ListVaults | Self::ListDirectory { .. } => {
                CAPABILITY_VAULT
            }
            Self::CreateVault(_) | Self::RemoveVault { .. } => CAPABILITY_VAULT_MANAGE,
            Self::OpenDocument { .. }
            | Self::CreateDocument(_)
            | Self::SaveDocument(_)
            | Self::CheckDocumentState { .. }
            | Self::ReadLocalImage { .. } => CAPABILITY_DOCUMENTS,
            Self::RenameDocument(_) | Self::DeleteDocument(_) => CAPABILITY_DOCUMENT_MANAGE,
            Self::SaveRecoveryDraft(_)
            | Self::ListRecoveries { .. }
            | Self::ResolveRecoveries { .. } => CAPABILITY_RECOVERY,
            Self::LoadUserConfig | Self::SaveUserConfig(_) => CAPABILITY_CONFIG,
            Self::GetIndexStatus { .. }
            | Self::TriggerIndexScan { .. }
            | Self::RebuildIndex { .. }
            | Self::ListTags { .. }
            | Self::GetNoteMetadata { .. }
            | Self::LocateSource(_) => CAPABILITY_INDEX,
            Self::SearchNotes(_) | Self::QuickOpen(_) => CAPABILITY_SEARCH,
            Self::GetBacklinks { .. } | Self::ResolveLink(_) => CAPABILITY_LINKS,
            Self::OpenFilePreview { .. } => CAPABILITY_FILE_PREVIEW,
            Self::SaveLocalImage(_) => CAPABILITY_ATTACHMENTS,
            Self::ImportFiles(_) => CAPABILITY_IMPORT,
            Self::GetVaultGraph(_) => CAPABILITY_GRAPH,
            Self::GetProjectContext(_)
            | Self::SearchMemory(_)
            | Self::ReadSource(_)
            | Self::MemoryWrite(_) => CAPABILITY_MEMORY,
            Self::GetMemoryStorageStatus
            | Self::ConfigureMemoryStorage(_)
            | Self::EnsureMemoryPartition(_) => CAPABILITY_UNIFIED_MEMORY_STORAGE,
            Self::CreateProject(_)
            | Self::UpdateProject(_)
            | Self::ListProjects
            | Self::CreateClientBinding(_)
            | Self::UpdateClientBinding(_)
            | Self::RevokeClientBinding { .. }
            | Self::ListClientBindings { .. }
            | Self::GetMemoryEntry { .. }
            | Self::GetMemoryEntryById { .. }
            | Self::ListMemoryEntries(_)
            | Self::ReviewMemory(_)
            | Self::ActivateRule(_)
            | Self::DeactivateRule(_)
            | Self::PromoteMemoryToGlobal(_)
            | Self::RollbackMemory(_)
            | Self::ListMemoryAuditLog { .. } => CAPABILITY_MEMORY_GOVERNANCE,
            Self::SetTrayMode { .. } | Self::ShutdownDaemon => CAPABILITY_TRAY_LIFECYCLE,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", content = "data", rename_all = "snake_case")]
pub enum ServiceResponse {
    Health(HealthInfo),
    Status(Box<DaemonStatus>),
    Diagnostics(Box<DiagnosticsReport>),
    VaultOpened(VaultSummary),
    VaultCreated(VaultSummary),
    VaultRemoved { vault_id: VaultId },
    VaultsListed(Vec<VaultSummary>),
    DirectoryListed(DirectoryListing),
    DocumentOpened(Box<OpenedDocument>),
    DocumentCreated(Box<OpenedDocument>),
    DocumentSaved(SaveDocumentOutcome),
    DocumentRenamed(Box<RenameDocumentResponse>),
    DocumentDeleted(DeleteDocumentResponse),
    RecoveryDraftSaved(RecoveryDraftSummary),
    DocumentStateChecked(DocumentExternalState),
    RecoveriesListed(Vec<RecoveryDraftSummary>),
    RecoveriesResolved { resolved_count: usize },
    UserConfigLoaded(Box<ConfigLoadOutcome>),
    UserConfigSaved,
    IndexStatus(Box<IndexStatus>),
    IndexScanQueued { vault_id: VaultId },
    IndexRebuilt(IndexRebuildReport),
    NotesSearched(SearchNotesResponse),
    QuickOpenListed(Vec<QuickOpenItem>),
    TagsListed(Vec<TagSummary>),
    NoteMetadata(Box<NoteMetadata>),
    BacklinksListed(Vec<BacklinkEntry>),
    LinkResolved(ResolvedLink),
    SourceLocated(LocateSourceResponse),
    LocalImageLoaded(LocalImageAsset),
    LocalImageSaved(SavedLocalImage),
    FilesImported(ImportFilesResponse),
    FilePreviewOpened(Box<OpenedFilePreview>),
    VaultGraphLoaded(Box<VaultGraph>),
    // Unified memory storage responses
    MemoryStorageStatusLoaded(MemoryStorageStatus),
    MemoryPartitionEnsured(VaultSummary),
    // S3 memory responses
    ProjectCreated(ProjectSummary),
    ProjectUpdated(ProjectSummary),
    ProjectsListed(Vec<ProjectSummary>),
    ClientBindingCreated(Box<CreatedClientBinding>),
    ClientBindingUpdated(ClientBindingSummary),
    ClientBindingRevoked(ClientBindingSummary),
    ClientBindingsListed(Vec<ClientBindingSummary>),
    ProjectContextLoaded(Box<GetProjectContextResponse>),
    MemorySearched(SearchMemoryResponse),
    SourceRead(Box<ReadSourceResponse>),
    MemoryWritten(Box<MemoryWriteResponse>),
    MemoryEntryLoaded(Option<Box<MemoryEntryDetail>>),
    MemoryEntriesListed(Vec<MemoryEntrySummary>),
    MemoryReviewed(MemoryEntrySummary),
    RuleActivated(RuleBindingSummary),
    RuleDeactivated(RuleBindingSummary),
    MemoryPromotedToGlobal(PromoteMemoryToGlobalResponse),
    MemoryRolledBack(RollbackMemoryResponse),
    MemoryAuditLogListed(Vec<MemoryAuditEntry>),
    TrayModeUpdated { tray_active: bool },
    ShutdownScheduled,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "body", rename_all = "snake_case")]
pub enum MessagePayload {
    HandshakeRequest(HandshakeRequest),
    HandshakeResponse(HandshakeResponse),
    Request(ServiceRequest),
    Response(ServiceResponse),
    Error(CoreError),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Envelope {
    pub protocol_version: u32,
    pub request_id: RequestId,
    pub payload: MessagePayload,
}

impl Envelope {
    pub fn new(request_id: RequestId, payload: MessagePayload) -> Self {
        Self {
            protocol_version: PROTOCOL_MAJOR_VERSION,
            request_id,
            payload,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handshake_detects_missing_capabilities_on_older_daemon() {
        let older = HandshakeResponse {
            daemon_instance_id: DaemonInstanceId::new(),
            daemon_version: "0.1.0".to_string(),
            protocol_version: PROTOCOL_MAJOR_VERSION,
            capabilities: vec![
                CAPABILITY_HEALTH.to_string(),
                CAPABILITY_STATUS.to_string(),
                CAPABILITY_VAULT.to_string(),
                CAPABILITY_DOCUMENTS.to_string(),
                CAPABILITY_INDEX.to_string(),
                CAPABILITY_SEARCH.to_string(),
                CAPABILITY_LINKS.to_string(),
            ],
        };

        assert!(older.has_capability(CAPABILITY_DOCUMENTS));
        assert!(!older.has_capability(CAPABILITY_FILE_PREVIEW));
        assert!(!older.has_capability(CAPABILITY_GRAPH));
        assert_eq!(
            older.missing_capabilities(&[
                CAPABILITY_VAULT,
                CAPABILITY_FILE_PREVIEW,
                CAPABILITY_GRAPH,
            ]),
            vec![CAPABILITY_FILE_PREVIEW, CAPABILITY_GRAPH]
        );
    }

    #[test]
    fn required_capabilities_are_advertised_by_current_daemon() {
        use weftleaf_core::OperationId;
        let requests = [
            ServiceRequest::Health,
            ServiceRequest::GetStatus,
            ServiceRequest::GetDiagnostics,
            ServiceRequest::ListVaults,
            ServiceRequest::OpenDocument {
                vault_id: VaultId::new(),
                relative_path: "a.md".to_string(),
            },
            ServiceRequest::ListRecoveries {
                vault_id: VaultId::new(),
            },
            ServiceRequest::ResolveRecoveries {
                vault_id: VaultId::new(),
                recovery_id: None,
            },
            ServiceRequest::LoadUserConfig,
            ServiceRequest::GetIndexStatus { vault_id: None },
            ServiceRequest::QuickOpen(QuickOpenRequest {
                vault_id: VaultId::new(),
                query: String::new(),
                tag_filter: None,
                limit: Some(10),
            }),
            ServiceRequest::GetBacklinks {
                vault_id: VaultId::new(),
                source_id: SourceId::new(),
            },
            ServiceRequest::OpenFilePreview {
                vault_id: VaultId::new(),
                relative_path: "assets/mark.png".to_string(),
            },
            ServiceRequest::GetVaultGraph(VaultGraphRequest {
                vault_id: VaultId::new(),
                include_unresolved: true,
                max_nodes: None,
            }),
            ServiceRequest::CreateVault(CreateVaultRequest {
                parent_dir: ".".to_string(),
                name: "demo".to_string(),
                kind: VaultKind::Notes,
                memory_scope: None,
            }),
            ServiceRequest::RemoveVault {
                vault_id: VaultId::new(),
            },
            ServiceRequest::SaveLocalImage(SaveLocalImageRequest {
                vault_id: VaultId::new(),
                from_relative_path: "notes/demo.md".to_string(),
                suggested_name: Some("diagram.png".to_string()),
                format_hint: None,
                bytes: vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A],
            }),
            ServiceRequest::ImportFiles(ImportFilesRequest {
                vault_id: VaultId::new(),
                target_relative_dir: String::new(),
                source_paths: vec![r"C:\tmp\hello.md".to_string()],
            }),
            ServiceRequest::SetTrayMode { enabled: true },
            ServiceRequest::ShutdownDaemon,
            ServiceRequest::GetMemoryStorageStatus,
            ServiceRequest::ConfigureMemoryStorage(ConfigureMemoryStorageRequest {
                root_path: None,
                initialize: true,
            }),
            ServiceRequest::EnsureMemoryPartition(EnsureMemoryPartitionRequest {
                scope: MemoryScope::Global,
                name: None,
            }),
            ServiceRequest::RenameDocument(RenameDocumentRequest {
                vault_id: VaultId::new(),
                relative_path: "old.md".to_string(),
                new_name: "new".to_string(),
                sync_primary_heading: true,
                expected_revision: None,
                operation_id: OperationId::new(),
            }),
            ServiceRequest::DeleteDocument(DeleteDocumentRequest {
                vault_id: VaultId::new(),
                relative_path: "old.md".to_string(),
                move_to_trash: true,
                operation_id: OperationId::new(),
            }),
        ];

        assert_eq!(requests[11].required_capability(), CAPABILITY_FILE_PREVIEW);
        assert_eq!(requests[12].required_capability(), CAPABILITY_GRAPH);
        assert_eq!(requests[13].required_capability(), CAPABILITY_VAULT_MANAGE);
        assert_eq!(requests[14].required_capability(), CAPABILITY_VAULT_MANAGE);
        assert_eq!(requests[15].required_capability(), CAPABILITY_ATTACHMENTS);
        assert_eq!(requests[16].required_capability(), CAPABILITY_IMPORT);
        assert_eq!(
            requests[17].required_capability(),
            CAPABILITY_TRAY_LIFECYCLE
        );
        assert_eq!(
            requests[18].required_capability(),
            CAPABILITY_TRAY_LIFECYCLE
        );
        assert!(!requests[17].is_allowed_for_scoped_binding());
        assert_eq!(
            requests[19].required_capability(),
            CAPABILITY_UNIFIED_MEMORY_STORAGE
        );
        assert_eq!(
            requests[20].required_capability(),
            CAPABILITY_UNIFIED_MEMORY_STORAGE
        );
        assert_eq!(
            requests[21].required_capability(),
            CAPABILITY_UNIFIED_MEMORY_STORAGE
        );
        assert!(!requests[19].is_allowed_for_scoped_binding());
        assert!(!requests[20].is_allowed_for_scoped_binding());
        assert!(!requests[21].is_allowed_for_scoped_binding());
        assert!(!requests[18].is_allowed_for_scoped_binding());
        assert_eq!(
            requests[22].required_capability(),
            CAPABILITY_DOCUMENT_MANAGE
        );
        assert_eq!(
            requests[23].required_capability(),
            CAPABILITY_DOCUMENT_MANAGE
        );
        assert!(!requests[22].is_allowed_for_scoped_binding());
        assert!(!requests[23].is_allowed_for_scoped_binding());
        for req in &requests {
            let cap = req.required_capability();
            assert!(
                DAEMON_CAPABILITIES.contains(&cap),
                "capability `{cap}` missing from DAEMON_CAPABILITIES"
            );
        }
    }
}

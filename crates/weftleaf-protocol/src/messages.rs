use serde::{Deserialize, Serialize};
use weftleaf_core::{
    ActivityId, AiClientSummary, AttachmentGovernanceFilter, AttachmentGovernanceReport,
    AttachmentGovernanceSort, BacklinkEntry, BackupConfig, CaptureQuickNoteRequest,
    CaptureQuickNoteResponse, ClearSyncCacheResponse, ClientId, ConfigLoadOutcome,
    ConfigureBackupRequest, ConfigureMemoryStorageRequest, CoreError, CreateAiClientRequest,
    CreateBackupRequest, CreateBackupResponse, CreateDocumentRequest,
    CreateDocumentSnapshotRequest, CreateVaultRequest, CreatedAiClient, DaemonInstanceId,
    DaemonStatus, DeleteBackupRequest, DeleteBackupResponse, DeleteDocumentRequest,
    DeleteDocumentResponse, DesktopUiIntent, DiagnosticsReport, DirectoryListing,
    DocumentExternalState, DocumentHistoryResponse, DocumentSnapshotDetail,
    DocumentSnapshotSummary, EnsureMemoryPartitionRequest, ForgetMemoryRequest,
    ForgetMemoryResponse, HealthInfo, ImportFilesRequest, ImportFilesResponse, IndexRebuildReport,
    IndexStatus, ListBackupsRequest, ListBackupsResponse, ListInboxNotesRequest,
    ListInboxNotesResponse, ListMemoriesRequest, ListMemoriesResponse, ListMemoryEntriesRequest,
    LocalImageAsset, LocateSourceRequest, LocateSourceResponse, MemoryActivityEntry,
    MemoryEntryDetail, MemoryEntrySummary, MemoryId, MemoryScope, MemoryStorageStatus,
    MergeDocumentsRequest, MergeDocumentsResponse, MoveDocumentRequest, MoveDocumentResponse,
    MoveMemoryRequest, MoveMemoryResponse, NoteMetadata, OpenedDocument, OpenedFilePreview,
    ProjectSummary, QuickOpenItem, QuickOpenRequest, ReadMemoryRequest, ReadMemoryResponse,
    RecoveryDraftRequest, RecoveryDraftSummary, RelocateProjectRequest, RememberRequest,
    RememberResponse, RenameDocumentRequest, RenameDocumentResponse, RequestId, ResolveLinkRequest,
    ResolveSessionProjectRequest, ResolvedLink, RestoreBackupRequest, RestoreBackupResponse,
    RestoreDocumentSnapshotRequest, RestoreDocumentSnapshotResponse, RollbackMemoryRequest,
    RollbackMemoryResponse, SaveDocumentOutcome, SaveDocumentRequest, SaveLocalImageRequest,
    SavedLocalImage, SearchNotesRequest, SearchNotesResponse, SessionProjectContext,
    SetMemoryProtectedRequest, SnapshotId, SourceId, SourceRevision, SyncBindingStatus,
    SyncPairingRequest, SyncSetEnabledRequest, SyncTriggerReport, SyncUnbindRequest, TagSummary,
    UndoMemoryActivityResponse, UpdateMemoryRequest, UpdateMemoryResponse, UserConfig, VaultGraph,
    VaultGraphRequest, VaultId, VaultKind, VaultSummary, WebDavSyncConfigureRequest,
    WebDavSyncSetEnabledRequest, WebDavSyncStatus, WebDavSyncTriggerReport,
    WebDavSyncUnbindRequest, WebDavTestConnectionRequest, WebDavTestConnectionResponse,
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
pub const CAPABILITY_MEMORY_V2: &str = "memory_v2";
pub const CAPABILITY_CONNECTION_AUTH: &str = "connection_auth";
pub const CAPABILITY_TRAY_LIFECYCLE: &str = "tray_lifecycle";
pub const CAPABILITY_SYNC: &str = "sync";
pub const CAPABILITY_SYNC_WATCH: &str = "sync_watch";
pub const CAPABILITY_INBOX: &str = "inbox";
pub const CAPABILITY_WEBDAV_SYNC: &str = "webdav_sync";
pub const CAPABILITY_BACKUP: &str = "backup";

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
    CAPABILITY_MEMORY_V2,
    CAPABILITY_CONNECTION_AUTH,
    CAPABILITY_TRAY_LIFECYCLE,
    CAPABILITY_SYNC,
    CAPABILITY_SYNC_WATCH,
    CAPABILITY_INBOX,
    CAPABILITY_WEBDAV_SYNC,
    CAPABILITY_BACKUP,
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
    pub client_slug: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_token: Option<String>,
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
    ListVaultDirectories {
        vault_id: VaultId,
    },
    OpenDocument {
        vault_id: VaultId,
        relative_path: String,
    },
    CreateDocument(CreateDocumentRequest),
    SaveDocument(SaveDocumentRequest),
    RenameDocument(RenameDocumentRequest),
    MoveDocument(MoveDocumentRequest),
    MergeDocuments(MergeDocumentsRequest),
    DeleteDocument(DeleteDocumentRequest),
    ListDocumentHistory {
        vault_id: VaultId,
        relative_path: String,
    },
    ReadDocumentSnapshot {
        vault_id: VaultId,
        snapshot_id: SnapshotId,
    },
    CreateDocumentSnapshot(CreateDocumentSnapshotRequest),
    RestoreDocumentSnapshot(RestoreDocumentSnapshotRequest),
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
    OpenRecoveryPreview {
        vault_id: VaultId,
        recovery_id: String,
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
    // Memory v2: Settings, Clients & Session Project Resolution
    GetMemoryStorageStatus,
    ConfigureMemoryStorage(ConfigureMemoryStorageRequest),
    EnsureMemoryPartition(EnsureMemoryPartitionRequest),
    ListProjects,
    RelocateProject(RelocateProjectRequest),
    CreateAiClient(CreateAiClientRequest),
    RevokeAiClient {
        client_id: ClientId,
    },
    ListAiClients,
    ResolveSessionProject(ResolveSessionProjectRequest),
    // Memory v2: 5 AI Memory Operations
    ListMemories(ListMemoriesRequest),
    ReadMemory(ReadMemoryRequest),
    Remember(RememberRequest),
    UpdateMemory(UpdateMemoryRequest),
    ForgetMemory(ForgetMemoryRequest),
    // Memory v2: Human Memory Workspace Operations (DesktopAdmin only)
    GetMemoryEntry {
        vault_id: VaultId,
        source_id: SourceId,
    },
    GetMemoryEntryById {
        memory_id: MemoryId,
    },
    ListMemoryEntries(ListMemoryEntriesRequest),
    SetMemoryProtected(SetMemoryProtectedRequest),
    MoveMemory(MoveMemoryRequest),
    TrashMemory {
        memory_id: MemoryId,
    },
    RestoreMemory {
        memory_id: MemoryId,
    },
    PurgeMemory {
        memory_id: MemoryId,
    },
    RollbackMemory(RollbackMemoryRequest),
    ListMemoryActivities {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client_id: Option<ClientId>,
        #[serde(default)]
        limit: usize,
    },
    UndoMemoryActivity {
        activity_id: ActivityId,
    },
    // Tray resident & explicit daemon lifecycle (DesktopAdmin only)
    SetTrayMode {
        enabled: bool,
    },
    TakePendingDesktopIntent,
    ShutdownDaemon,
    // Offline fleeting-thought inbox (DesktopAdmin only)
    CaptureQuickNote(CaptureQuickNoteRequest),
    ListInboxNotes(ListInboxNotesRequest),
    // Stage 2: Cloud Sync & Attachment Space Governance (DesktopAdmin only)
    GetSyncStatus {
        vault_id: VaultId,
    },
    WaitForSyncChange {
        vault_id: VaultId,
        generation: Option<u64>,
    },
    ListSyncStatuses,
    PairSyncVault(SyncPairingRequest),
    TriggerSyncNow {
        vault_id: VaultId,
    },
    SetSyncEnabled(SyncSetEnabledRequest),
    UnbindSyncVault(SyncUnbindRequest),
    InspectAttachmentGovernance {
        vault_id: VaultId,
        #[serde(default)]
        filter: AttachmentGovernanceFilter,
        #[serde(default)]
        sort: AttachmentGovernanceSort,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<usize>,
    },
    ClearSyncCache {
        vault_id: VaultId,
    },
    // WebDAV bi-directional sync (DesktopAdmin only)
    TestWebDavConnection(WebDavTestConnectionRequest),
    GetWebDavSyncStatus {
        vault_id: VaultId,
    },
    ConfigureWebDavSync(WebDavSyncConfigureRequest),
    SetWebDavSyncEnabled(WebDavSyncSetEnabledRequest),
    TriggerWebDavSyncNow {
        vault_id: VaultId,
    },
    UnbindWebDavSync(WebDavSyncUnbindRequest),
    // Local & WebDAV backup, rotation, and safe restore (DesktopAdmin only)
    GetBackupConfig {
        vault_id: VaultId,
    },
    ConfigureBackup(ConfigureBackupRequest),
    CreateBackupNow(CreateBackupRequest),
    ListBackups(ListBackupsRequest),
    DeleteBackup(DeleteBackupRequest),
    RestoreBackup(RestoreBackupRequest),
}

impl ServiceRequest {
    /// Strict whitelist of requests an external `AiClient` connection may invoke.
    /// All notes, vault-management, config, client-admin, and workspace requests are hard-rejected.
    pub fn is_allowed_for_ai_client(&self) -> bool {
        matches!(
            self,
            Self::Health
                | Self::ResolveSessionProject(_)
                | Self::ListMemories(_)
                | Self::ReadMemory(_)
                | Self::Remember(_)
                | Self::UpdateMemory(_)
                | Self::ForgetMemory(_)
        )
    }

    /// Returns the daemon handshake capability required to serve this request.
    pub fn required_capability(&self) -> &'static str {
        match self {
            Self::Health => CAPABILITY_HEALTH,
            Self::GetStatus => CAPABILITY_STATUS,
            Self::GetDiagnostics => CAPABILITY_DIAGNOSTICS,
            Self::OpenVault { .. }
            | Self::ListVaults
            | Self::ListDirectory { .. }
            | Self::ListVaultDirectories { .. } => CAPABILITY_VAULT,
            Self::CreateVault(_) | Self::RemoveVault { .. } => CAPABILITY_VAULT_MANAGE,
            Self::OpenDocument { .. }
            | Self::CreateDocument(_)
            | Self::SaveDocument(_)
            | Self::CheckDocumentState { .. }
            | Self::ReadLocalImage { .. } => CAPABILITY_DOCUMENTS,
            Self::RenameDocument(_)
            | Self::MoveDocument(_)
            | Self::MergeDocuments(_)
            | Self::DeleteDocument(_)
            | Self::ListDocumentHistory { .. }
            | Self::ReadDocumentSnapshot { .. }
            | Self::CreateDocumentSnapshot(_)
            | Self::RestoreDocumentSnapshot(_) => CAPABILITY_DOCUMENT_MANAGE,
            Self::SaveRecoveryDraft(_)
            | Self::ListRecoveries { .. }
            | Self::ResolveRecoveries { .. }
            | Self::OpenRecoveryPreview { .. } => CAPABILITY_RECOVERY,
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
            Self::ResolveSessionProject(_)
            | Self::ListMemories(_)
            | Self::ReadMemory(_)
            | Self::Remember(_)
            | Self::UpdateMemory(_)
            | Self::ForgetMemory(_) => CAPABILITY_MEMORY,
            Self::GetMemoryStorageStatus
            | Self::ConfigureMemoryStorage(_)
            | Self::EnsureMemoryPartition(_)
            | Self::ListProjects
            | Self::RelocateProject(_)
            | Self::CreateAiClient(_)
            | Self::RevokeAiClient { .. }
            | Self::ListAiClients
            | Self::GetMemoryEntry { .. }
            | Self::GetMemoryEntryById { .. }
            | Self::ListMemoryEntries(_)
            | Self::SetMemoryProtected(_)
            | Self::MoveMemory(_)
            | Self::TrashMemory { .. }
            | Self::RestoreMemory { .. }
            | Self::PurgeMemory { .. }
            | Self::RollbackMemory(_)
            | Self::ListMemoryActivities { .. }
            | Self::UndoMemoryActivity { .. } => CAPABILITY_MEMORY_V2,
            Self::SetTrayMode { .. } | Self::TakePendingDesktopIntent | Self::ShutdownDaemon => {
                CAPABILITY_TRAY_LIFECYCLE
            }
            Self::CaptureQuickNote(_) | Self::ListInboxNotes(_) => CAPABILITY_INBOX,
            Self::GetSyncStatus { .. }
            | Self::ListSyncStatuses
            | Self::PairSyncVault(_)
            | Self::TriggerSyncNow { .. }
            | Self::SetSyncEnabled(_)
            | Self::UnbindSyncVault(_)
            | Self::InspectAttachmentGovernance { .. }
            | Self::ClearSyncCache { .. } => CAPABILITY_SYNC,
            Self::WaitForSyncChange { .. } => CAPABILITY_SYNC_WATCH,
            Self::TestWebDavConnection(_)
            | Self::GetWebDavSyncStatus { .. }
            | Self::ConfigureWebDavSync(_)
            | Self::SetWebDavSyncEnabled(_)
            | Self::TriggerWebDavSyncNow { .. }
            | Self::UnbindWebDavSync(_) => CAPABILITY_WEBDAV_SYNC,
            Self::GetBackupConfig { .. }
            | Self::ConfigureBackup(_)
            | Self::CreateBackupNow(_)
            | Self::ListBackups(_)
            | Self::DeleteBackup(_)
            | Self::RestoreBackup(_) => CAPABILITY_BACKUP,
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
    VaultDirectoriesListed(Vec<String>),
    DocumentOpened(Box<OpenedDocument>),
    DocumentCreated(Box<OpenedDocument>),
    DocumentSaved(SaveDocumentOutcome),
    DocumentRenamed(Box<RenameDocumentResponse>),
    DocumentMoved(Box<MoveDocumentResponse>),
    DocumentsMerged(Box<MergeDocumentsResponse>),
    DocumentDeleted(DeleteDocumentResponse),
    DocumentHistoryListed(Box<DocumentHistoryResponse>),
    DocumentSnapshotLoaded(Box<DocumentSnapshotDetail>),
    DocumentSnapshotCreated(DocumentSnapshotSummary),
    DocumentSnapshotRestored(Box<RestoreDocumentSnapshotResponse>),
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
    // Memory v2 responses
    MemoryStorageStatusLoaded(MemoryStorageStatus),
    MemoryPartitionEnsured(VaultSummary),
    ProjectsListed(Vec<ProjectSummary>),
    ProjectRelocated(ProjectSummary),
    AiClientCreated(Box<CreatedAiClient>),
    AiClientRevoked(AiClientSummary),
    AiClientsListed(Vec<AiClientSummary>),
    SessionProjectResolved(Box<SessionProjectContext>),
    MemoriesListed(Box<ListMemoriesResponse>),
    MemoryRead(Box<ReadMemoryResponse>),
    MemoryRemembered(Box<RememberResponse>),
    MemoryUpdated(Box<UpdateMemoryResponse>),
    MemoryForgotten(ForgetMemoryResponse),
    MemoryEntryLoaded(Option<Box<MemoryEntryDetail>>),
    MemoryEntriesListed(Vec<MemoryEntrySummary>),
    MemoryProtectedUpdated(MemoryEntrySummary),
    MemoryMoved(MoveMemoryResponse),
    MemoryTrashed(MemoryEntrySummary),
    MemoryRestored(MemoryEntrySummary),
    MemoryPurged { memory_id: MemoryId },
    MemoryRolledBack(RollbackMemoryResponse),
    MemoryActivitiesListed(Vec<MemoryActivityEntry>),
    MemoryActivityUndone(UndoMemoryActivityResponse),
    TrayModeUpdated { tray_active: bool },
    PendingDesktopIntent(Option<DesktopUiIntent>),
    ShutdownScheduled,
    // Offline fleeting-thought inbox responses
    QuickNoteCaptured(Box<CaptureQuickNoteResponse>),
    InboxNotesListed(ListInboxNotesResponse),
    // Stage 2: Cloud Sync & Attachment Space Governance responses
    SyncStatusLoaded(Box<SyncBindingStatus>),
    SyncChangeGeneration(Option<u64>),
    SyncStatusesListed(Vec<SyncBindingStatus>),
    SyncVaultPaired(Box<SyncBindingStatus>),
    SyncTriggered(Box<SyncTriggerReport>),
    SyncVaultUnbound { vault_id: VaultId },
    AttachmentGovernanceLoaded(Box<AttachmentGovernanceReport>),
    SyncCacheCleared(ClearSyncCacheResponse),
    // WebDAV bi-directional sync responses
    WebDavConnectionTested(WebDavTestConnectionResponse),
    WebDavSyncStatusLoaded(Box<WebDavSyncStatus>),
    WebDavSyncTriggered(Box<WebDavSyncTriggerReport>),
    WebDavSyncUnbound { vault_id: VaultId },
    // Backup & restore responses
    BackupConfigLoaded(Box<BackupConfig>),
    BackupCreated(Box<CreateBackupResponse>),
    BackupsListed(Box<ListBackupsResponse>),
    BackupDeleted(DeleteBackupResponse),
    BackupRestored(Box<RestoreBackupResponse>),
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
        assert!(!older.has_capability(CAPABILITY_MEMORY_V2));
        assert_eq!(
            older.missing_capabilities(&[CAPABILITY_VAULT, CAPABILITY_MEMORY_V2]),
            vec![CAPABILITY_MEMORY_V2]
        );
    }

    #[test]
    fn required_capabilities_and_ai_client_whitelist_are_consistent() {
        let allowed = [
            ServiceRequest::Health,
            ServiceRequest::ResolveSessionProject(ResolveSessionProjectRequest::default()),
            ServiceRequest::ListMemories(ListMemoriesRequest::default()),
            ServiceRequest::ReadMemory(ReadMemoryRequest {
                id: "m_abcd1234".to_string(),
                max_output_bytes: None,
            }),
            ServiceRequest::Remember(RememberRequest {
                title: "t".to_string(),
                description: "d".to_string(),
                body: "b".to_string(),
                layer: None,
                op_id: None,
            }),
            ServiceRequest::UpdateMemory(UpdateMemoryRequest {
                id: "m_abcd1234".to_string(),
                rev: "r_0123456789ab".to_string(),
                title: Some("t2".to_string()),
                description: None,
                body: None,
                layer: None,
                op_id: None,
            }),
            ServiceRequest::ForgetMemory(ForgetMemoryRequest {
                id: "m_abcd1234".to_string(),
                rev: "r_0123456789ab".to_string(),
                op_id: None,
            }),
        ];
        for req in &allowed {
            assert!(req.is_allowed_for_ai_client());
            assert!(DAEMON_CAPABILITIES.contains(&req.required_capability()));
        }

        let denied = [
            ServiceRequest::ListVaults,
            ServiceRequest::LoadUserConfig,
            ServiceRequest::GetMemoryStorageStatus,
            ServiceRequest::ConfigureMemoryStorage(ConfigureMemoryStorageRequest::default()),
            ServiceRequest::ListAiClients,
            ServiceRequest::ListMemoryActivities {
                client_id: None,
                limit: 10,
            },
            ServiceRequest::SetTrayMode { enabled: true },
            ServiceRequest::TakePendingDesktopIntent,
            ServiceRequest::ShutdownDaemon,
            ServiceRequest::CaptureQuickNote(CaptureQuickNoteRequest {
                vault_id: VaultId::new(),
                inbox_folder: "Inbox".to_string(),
                title: None,
                text: "test".to_string(),
                source_url: None,
                tags: Vec::new(),
                attachment_paths: Vec::new(),
                inline_images: Vec::new(),
                operation_id: weftleaf_core::OperationId::new(),
            }),
            ServiceRequest::ListInboxNotes(ListInboxNotesRequest {
                vault_id: VaultId::new(),
                inbox_folder: None,
                limit: None,
            }),
            ServiceRequest::ListSyncStatuses,
            ServiceRequest::WaitForSyncChange {
                vault_id: VaultId::new(),
                generation: None,
            },
            ServiceRequest::GetSyncStatus {
                vault_id: VaultId::new(),
            },
            ServiceRequest::TriggerSyncNow {
                vault_id: VaultId::new(),
            },
            ServiceRequest::InspectAttachmentGovernance {
                vault_id: VaultId::new(),
                filter: AttachmentGovernanceFilter::All,
                sort: AttachmentGovernanceSort::SizeDesc,
                limit: None,
            },
            ServiceRequest::ClearSyncCache {
                vault_id: VaultId::new(),
            },
            ServiceRequest::GetWebDavSyncStatus {
                vault_id: VaultId::new(),
            },
            ServiceRequest::TriggerWebDavSyncNow {
                vault_id: VaultId::new(),
            },
            ServiceRequest::GetBackupConfig {
                vault_id: VaultId::new(),
            },
            ServiceRequest::ListBackups(ListBackupsRequest {
                vault_id: VaultId::new(),
                include_webdav: false,
            }),
        ];
        for req in &denied {
            assert!(!req.is_allowed_for_ai_client());
            assert!(DAEMON_CAPABILITIES.contains(&req.required_capability()));
        }
    }
}

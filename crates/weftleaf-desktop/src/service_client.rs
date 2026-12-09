use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{mpsc, oneshot};
use tracing::{info, warn};
use weftleaf_core::{
    ActivityId, AiClientSummary, AttachmentGovernanceFilter, AttachmentGovernanceReport,
    AttachmentGovernanceSort, BackupConfig, CaptureQuickNoteRequest, CaptureQuickNoteResponse,
    ClearSyncCacheResponse, ClientId, ConfigLoadOutcome, ConfigureBackupRequest,
    ConfigureMemoryStorageRequest, CoreError, CreateAiClientRequest, CreateBackupRequest,
    CreateBackupResponse, CreateDocumentRequest, CreateDocumentSnapshotRequest, CreateVaultRequest,
    CreatedAiClient, DaemonStatus, DeleteBackupRequest, DeleteBackupResponse,
    DeleteDocumentRequest, DeleteDocumentResponse, DesktopUiIntent, DirectoryListing,
    DocumentExternalState, DocumentHistoryResponse, DocumentSnapshotDetail,
    DocumentSnapshotSummary, EnsureMemoryPartitionRequest, ErrorCode, ImportFilesRequest,
    ImportFilesResponse, IndexRebuildReport, IndexStatus, ListBackupsRequest, ListBackupsResponse,
    ListInboxNotesRequest, ListInboxNotesResponse, ListMemoryEntriesRequest, LocalImageAsset,
    LocateSourceRequest, LocateSourceResponse, MemoryActivityEntry, MemoryEntryDetail,
    MemoryEntrySummary, MemoryId, MemoryScope, MemoryStorageStatus, MergeDocumentsRequest,
    MergeDocumentsResponse, MoveDocumentRequest, MoveDocumentResponse, MoveMemoryRequest,
    MoveMemoryResponse, NoteMetadata, OpenedDocument, OpenedFilePreview, ProjectSummary,
    QuickOpenItem, QuickOpenRequest, RecoveryDraftRequest, RecoveryDraftSummary,
    RelocateProjectRequest, RenameDocumentRequest, RenameDocumentResponse, ResolveLinkRequest,
    ResolvedLink, RestoreBackupRequest, RestoreBackupResponse, RestoreDocumentSnapshotRequest,
    RestoreDocumentSnapshotResponse, RollbackMemoryRequest, RollbackMemoryResponse,
    SaveDocumentOutcome, SaveDocumentRequest, SaveLocalImageRequest, SavedLocalImage,
    SearchNotesRequest, SearchNotesResponse, SetMemoryProtectedRequest, SnapshotId, SourceId,
    SourceRevision, SyncBindingStatus, SyncPairingRequest, SyncSetEnabledRequest,
    SyncTriggerReport, SyncUnbindRequest, TagSummary, UndoMemoryActivityResponse, UserConfig,
    VaultGraph, VaultGraphRequest, VaultId, VaultKind, VaultSummary, WebDavSyncConfigureRequest,
    WebDavSyncSetEnabledRequest, WebDavSyncStatus, WebDavSyncTriggerReport,
    WebDavSyncUnbindRequest, WebDavTestConnectionRequest, WebDavTestConnectionResponse,
};
use weftleaf_protocol::{
    CAPABILITY_ATTACHMENTS, CAPABILITY_BACKUP, CAPABILITY_DOCUMENT_MANAGE, CAPABILITY_DOCUMENTS,
    CAPABILITY_FILE_PREVIEW, CAPABILITY_GRAPH, CAPABILITY_IMPORT, CAPABILITY_INBOX,
    CAPABILITY_INDEX, CAPABILITY_LINKS, CAPABILITY_MEMORY_V2, CAPABILITY_SEARCH, CAPABILITY_SYNC,
    CAPABILITY_VAULT, CAPABILITY_VAULT_MANAGE, CAPABILITY_WEBDAV_SYNC, ClientKind, ConnectedClient,
    HandshakeResponse, ProfilePaths, ServiceRequest, ServiceResponse, ensure_daemon,
};

/// Core daemon capabilities required by all features of the current desktop UI build.
pub const DESKTOP_REQUIRED_CAPABILITIES: &[&str] = &[
    CAPABILITY_VAULT,
    CAPABILITY_VAULT_MANAGE,
    CAPABILITY_DOCUMENTS,
    CAPABILITY_DOCUMENT_MANAGE,
    CAPABILITY_INDEX,
    CAPABILITY_SEARCH,
    CAPABILITY_LINKS,
    CAPABILITY_FILE_PREVIEW,
    CAPABILITY_ATTACHMENTS,
    CAPABILITY_IMPORT,
    CAPABILITY_GRAPH,
    CAPABILITY_MEMORY_V2,
    CAPABILITY_SYNC,
    CAPABILITY_INBOX,
    CAPABILITY_WEBDAV_SYNC,
    CAPABILITY_BACKUP,
];

/// Returns which desktop-required capabilities are absent from the daemon's handshake list.
pub fn missing_desktop_capabilities(advertised: &[String]) -> Vec<&'static str> {
    DESKTOP_REQUIRED_CAPABILITIES
        .iter()
        .copied()
        .filter(|cap| !advertised.iter().any(|item| item == cap))
        .collect()
}

#[derive(Debug, Clone)]
pub struct DaemonSnapshot {
    pub request_seq: u64,
    pub handshake: Option<HandshakeResponse>,
    pub status: Option<DaemonStatus>,
    pub error: Option<CoreError>,
}

enum ClientCommand {
    FetchStatus {
        request_seq: u64,
        reply: oneshot::Sender<DaemonSnapshot>,
    },
    ServiceCall {
        request: Box<ServiceRequest>,
        reply: oneshot::Sender<Result<ServiceResponse, CoreError>>,
    },
    WatchSync {
        vault_id: VaultId,
        changed: mpsc::Sender<()>,
    },
    ShutdownDaemonAndExit,
    Shutdown,
}

/// Dedicated background IPC worker that keeps all named-pipe & daemon requests off the GPUI UI thread.
#[derive(Clone)]
pub struct ServiceClientHandle {
    tx: mpsc::Sender<ClientCommand>,
    profile_display: Arc<String>,
    default_memory_root_dir: Arc<std::path::PathBuf>,
    pipe_name: Arc<String>,
}

impl ServiceClientHandle {
    pub fn spawn(profile: ProfilePaths) -> Result<Self, CoreError> {
        let (tx, mut rx) = mpsc::channel::<ClientCommand>(64);
        let profile_display = Arc::new(profile.profile_dir.to_string_lossy().into_owned());
        let default_memory_root_dir = Arc::new(profile.default_memory_root_dir.clone());
        let pipe_name = Arc::new(profile.pipe_name.clone());

        std::thread::Builder::new()
            .name("weftleaf-desktop-ipc".to_string())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(err) => {
                        warn!(error = %err, "failed to create desktop IPC runtime");
                        return;
                    }
                };

                runtime.block_on(async move {
                    let mut conn: Option<ConnectedClient> = None;

                    while let Some(cmd) = rx.recv().await {
                        match cmd {
                            ClientCommand::FetchStatus { request_seq, reply } => {
                                let snapshot =
                                    fetch_status_with_reconnect(&profile, &mut conn, request_seq)
                                        .await;
                                let _ = reply.send(snapshot);
                            }
                            ClientCommand::ServiceCall { request, reply } => {
                                // Rapid edits can cancel queued searches while the pipe is busy.
                                if reply.is_closed()
                                    && matches!(*request, ServiceRequest::SearchNotes(_))
                                {
                                    continue;
                                }
                                let res =
                                    send_request_with_reconnect(&profile, &mut conn, *request)
                                        .await;
                                let _ = reply.send(res);
                            }
                            ClientCommand::WatchSync { vault_id, changed } => {
                                // A waiting subscription must never occupy the editor's request pipe.
                                tokio::spawn(watch_sync_changes(
                                    profile.clone(),
                                    vault_id,
                                    changed,
                                ));
                            }
                            ClientCommand::ShutdownDaemonAndExit => {
                                info!(
                                    "desktop IPC worker requesting daemon shutdown before exiting"
                                );
                                if let Some(active) = conn.as_mut() {
                                    let _ = tokio::time::timeout(
                                        Duration::from_millis(500),
                                        active.client.shutdown_daemon(),
                                    )
                                    .await;
                                }
                                break;
                            }
                            ClientCommand::Shutdown => {
                                info!("desktop IPC worker shutting down");
                                break;
                            }
                        }
                    }

                    drop(conn);
                });
            })
            .map_err(|err| {
                CoreError::new(
                    ErrorCode::Internal,
                    format!("failed to start desktop IPC worker thread: {err}"),
                )
            })?;

        Ok(Self {
            tx,
            profile_display,
            default_memory_root_dir,
            pipe_name,
        })
    }

    pub fn profile_display(&self) -> &str {
        &self.profile_display
    }

    pub async fn subscribe_sync_changes(&self, vault_id: VaultId) -> mpsc::Receiver<()> {
        let (changed, rx) = mpsc::channel(1);
        let _ = self
            .tx
            .send(ClientCommand::WatchSync { vault_id, changed })
            .await;
        rx
    }

    pub fn profile_dir(&self) -> std::path::PathBuf {
        std::path::PathBuf::from(self.profile_display.as_str())
    }

    pub fn default_memory_root_dir(&self) -> std::path::PathBuf {
        self.default_memory_root_dir.as_ref().clone()
    }

    pub fn pipe_name(&self) -> &str {
        &self.pipe_name
    }

    pub fn request_status(&self, request_seq: u64) -> oneshot::Receiver<DaemonSnapshot> {
        let (reply_tx, reply_rx) = oneshot::channel();
        if self
            .tx
            .try_send(ClientCommand::FetchStatus {
                request_seq,
                reply: reply_tx,
            })
            .is_err()
        {
            let (err_tx, err_rx) = oneshot::channel();
            let _ = err_tx.send(DaemonSnapshot {
                request_seq,
                handshake: None,
                status: None,
                error: Some(CoreError::new(
                    ErrorCode::Busy,
                    "IPC request queue is busy or closed",
                )),
            });
            return err_rx;
        }
        reply_rx
    }

    fn send_call(
        &self,
        request: ServiceRequest,
    ) -> oneshot::Receiver<Result<ServiceResponse, CoreError>> {
        let (reply_tx, reply_rx) = oneshot::channel();
        if self
            .tx
            .try_send(ClientCommand::ServiceCall {
                request: Box::new(request),
                reply: reply_tx,
            })
            .is_err()
        {
            let (err_tx, err_rx) = oneshot::channel();
            let _ = err_tx.send(Err(CoreError::new(
                ErrorCode::Busy,
                "IPC request queue is busy or closed",
            )));
            return err_rx;
        }
        reply_rx
    }

    pub async fn open_vault(&self, root_path: String) -> Result<VaultSummary, CoreError> {
        match self
            .await_call(ServiceRequest::OpenVault {
                root_path,
                kind: None,
                memory_scope: None,
            })
            .await?
        {
            ServiceResponse::VaultOpened(vault) => Ok(vault),
            other => Err(protocol_mismatch("VaultOpened", other)),
        }
    }

    #[allow(dead_code)]
    pub async fn open_vault_with_kind(
        &self,
        root_path: String,
        kind: VaultKind,
        memory_scope: Option<MemoryScope>,
    ) -> Result<VaultSummary, CoreError> {
        match self
            .await_call(ServiceRequest::OpenVault {
                root_path,
                kind: Some(kind),
                memory_scope,
            })
            .await?
        {
            ServiceResponse::VaultOpened(vault) => Ok(vault),
            other => Err(protocol_mismatch("VaultOpened", other)),
        }
    }

    pub async fn get_memory_entry(
        &self,
        vault_id: VaultId,
        source_id: SourceId,
    ) -> Result<Option<MemoryEntryDetail>, CoreError> {
        match self
            .await_call(ServiceRequest::GetMemoryEntry {
                vault_id,
                source_id,
            })
            .await?
        {
            ServiceResponse::MemoryEntryLoaded(detail) => Ok(detail.map(|d| *d)),
            other => Err(protocol_mismatch("MemoryEntryLoaded", other)),
        }
    }

    pub async fn list_memory_entries(
        &self,
        req: ListMemoryEntriesRequest,
    ) -> Result<Vec<MemoryEntrySummary>, CoreError> {
        match self
            .await_call(ServiceRequest::ListMemoryEntries(req))
            .await?
        {
            ServiceResponse::MemoryEntriesListed(list) => Ok(list),
            other => Err(protocol_mismatch("MemoryEntriesListed", other)),
        }
    }

    pub async fn set_memory_protected(
        &self,
        req: SetMemoryProtectedRequest,
    ) -> Result<MemoryEntrySummary, CoreError> {
        match self
            .await_call(ServiceRequest::SetMemoryProtected(req))
            .await?
        {
            ServiceResponse::MemoryProtectedUpdated(entry) => Ok(entry),
            other => Err(protocol_mismatch("MemoryProtectedUpdated", other)),
        }
    }

    pub async fn move_memory(
        &self,
        req: MoveMemoryRequest,
    ) -> Result<MoveMemoryResponse, CoreError> {
        match self.await_call(ServiceRequest::MoveMemory(req)).await? {
            ServiceResponse::MemoryMoved(resp) => Ok(resp),
            other => Err(protocol_mismatch("MemoryMoved", other)),
        }
    }

    pub async fn trash_memory(&self, memory_id: MemoryId) -> Result<MemoryEntrySummary, CoreError> {
        match self
            .await_call(ServiceRequest::TrashMemory { memory_id })
            .await?
        {
            ServiceResponse::MemoryTrashed(entry) => Ok(entry),
            other => Err(protocol_mismatch("MemoryTrashed", other)),
        }
    }

    pub async fn restore_memory(
        &self,
        memory_id: MemoryId,
    ) -> Result<MemoryEntrySummary, CoreError> {
        match self
            .await_call(ServiceRequest::RestoreMemory { memory_id })
            .await?
        {
            ServiceResponse::MemoryRestored(entry) => Ok(entry),
            other => Err(protocol_mismatch("MemoryRestored", other)),
        }
    }

    pub async fn purge_memory(&self, memory_id: MemoryId) -> Result<(), CoreError> {
        match self
            .await_call(ServiceRequest::PurgeMemory { memory_id })
            .await?
        {
            ServiceResponse::MemoryPurged { .. } => Ok(()),
            other => Err(protocol_mismatch("MemoryPurged", other)),
        }
    }

    pub async fn rollback_memory(
        &self,
        req: RollbackMemoryRequest,
    ) -> Result<RollbackMemoryResponse, CoreError> {
        match self.await_call(ServiceRequest::RollbackMemory(req)).await? {
            ServiceResponse::MemoryRolledBack(resp) => Ok(resp),
            other => Err(protocol_mismatch("MemoryRolledBack", other)),
        }
    }

    pub async fn get_memory_storage_status(&self) -> Result<MemoryStorageStatus, CoreError> {
        match self
            .await_call(ServiceRequest::GetMemoryStorageStatus)
            .await?
        {
            ServiceResponse::MemoryStorageStatusLoaded(status) => Ok(status),
            other => Err(protocol_mismatch("MemoryStorageStatusLoaded", other)),
        }
    }

    pub async fn configure_memory_storage(
        &self,
        req: ConfigureMemoryStorageRequest,
    ) -> Result<MemoryStorageStatus, CoreError> {
        match self
            .await_call(ServiceRequest::ConfigureMemoryStorage(req))
            .await?
        {
            ServiceResponse::MemoryStorageStatusLoaded(status) => Ok(status),
            other => Err(protocol_mismatch("MemoryStorageStatusLoaded", other)),
        }
    }

    pub async fn ensure_memory_partition(
        &self,
        req: EnsureMemoryPartitionRequest,
    ) -> Result<VaultSummary, CoreError> {
        match self
            .await_call(ServiceRequest::EnsureMemoryPartition(req))
            .await?
        {
            ServiceResponse::MemoryPartitionEnsured(vault) => Ok(vault),
            other => Err(protocol_mismatch("MemoryPartitionEnsured", other)),
        }
    }

    pub async fn list_projects(&self) -> Result<Vec<ProjectSummary>, CoreError> {
        match self.await_call(ServiceRequest::ListProjects).await? {
            ServiceResponse::ProjectsListed(list) => Ok(list),
            other => Err(protocol_mismatch("ProjectsListed", other)),
        }
    }

    #[allow(dead_code)]
    pub async fn relocate_project(
        &self,
        req: RelocateProjectRequest,
    ) -> Result<ProjectSummary, CoreError> {
        match self
            .await_call(ServiceRequest::RelocateProject(req))
            .await?
        {
            ServiceResponse::ProjectRelocated(p) => Ok(p),
            other => Err(protocol_mismatch("ProjectRelocated", other)),
        }
    }

    pub async fn list_ai_clients(&self) -> Result<Vec<AiClientSummary>, CoreError> {
        match self.await_call(ServiceRequest::ListAiClients).await? {
            ServiceResponse::AiClientsListed(list) => Ok(list),
            other => Err(protocol_mismatch("AiClientsListed", other)),
        }
    }

    pub async fn create_ai_client(
        &self,
        req: CreateAiClientRequest,
    ) -> Result<CreatedAiClient, CoreError> {
        match self.await_call(ServiceRequest::CreateAiClient(req)).await? {
            ServiceResponse::AiClientCreated(c) => Ok(*c),
            other => Err(protocol_mismatch("AiClientCreated", other)),
        }
    }

    pub async fn revoke_ai_client(
        &self,
        client_id: ClientId,
    ) -> Result<AiClientSummary, CoreError> {
        match self
            .await_call(ServiceRequest::RevokeAiClient { client_id })
            .await?
        {
            ServiceResponse::AiClientRevoked(c) => Ok(c),
            other => Err(protocol_mismatch("AiClientRevoked", other)),
        }
    }

    pub async fn list_memory_activities(
        &self,
        client_id: Option<ClientId>,
        limit: usize,
    ) -> Result<Vec<MemoryActivityEntry>, CoreError> {
        match self
            .await_call(ServiceRequest::ListMemoryActivities { client_id, limit })
            .await?
        {
            ServiceResponse::MemoryActivitiesListed(entries) => Ok(entries),
            other => Err(protocol_mismatch("MemoryActivitiesListed", other)),
        }
    }

    pub async fn undo_memory_activity(
        &self,
        activity_id: ActivityId,
    ) -> Result<UndoMemoryActivityResponse, CoreError> {
        match self
            .await_call(ServiceRequest::UndoMemoryActivity { activity_id })
            .await?
        {
            ServiceResponse::MemoryActivityUndone(resp) => Ok(resp),
            other => Err(protocol_mismatch("MemoryActivityUndone", other)),
        }
    }

    pub async fn list_vaults(&self) -> Result<Vec<VaultSummary>, CoreError> {
        match self.await_call(ServiceRequest::ListVaults).await? {
            ServiceResponse::VaultsListed(vaults) => Ok(vaults),
            other => Err(protocol_mismatch("VaultsListed", other)),
        }
    }

    pub async fn create_vault(&self, req: CreateVaultRequest) -> Result<VaultSummary, CoreError> {
        match self.await_call(ServiceRequest::CreateVault(req)).await? {
            ServiceResponse::VaultCreated(vault) => Ok(vault),
            other => Err(protocol_mismatch("VaultCreated", other)),
        }
    }

    pub async fn remove_vault(&self, vault_id: VaultId) -> Result<VaultId, CoreError> {
        match self
            .await_call(ServiceRequest::RemoveVault { vault_id })
            .await?
        {
            ServiceResponse::VaultRemoved { vault_id } => Ok(vault_id),
            other => Err(protocol_mismatch("VaultRemoved", other)),
        }
    }

    pub async fn list_directory(
        &self,
        vault_id: VaultId,
        relative_dir: String,
        offset: usize,
    ) -> Result<DirectoryListing, CoreError> {
        match self
            .await_call(ServiceRequest::ListDirectory {
                vault_id,
                relative_dir,
                offset,
                limit: 300,
            })
            .await?
        {
            ServiceResponse::DirectoryListed(listing) => Ok(listing),
            other => Err(protocol_mismatch("DirectoryListed", other)),
        }
    }

    pub async fn open_document(
        &self,
        vault_id: VaultId,
        relative_path: String,
    ) -> Result<OpenedDocument, CoreError> {
        match self
            .await_call(ServiceRequest::OpenDocument {
                vault_id,
                relative_path,
            })
            .await?
        {
            ServiceResponse::DocumentOpened(doc) => Ok(*doc),
            other => Err(protocol_mismatch("DocumentOpened", other)),
        }
    }

    pub async fn create_document(
        &self,
        req: CreateDocumentRequest,
    ) -> Result<OpenedDocument, CoreError> {
        match self.await_call(ServiceRequest::CreateDocument(req)).await? {
            ServiceResponse::DocumentCreated(doc) => Ok(*doc),
            other => Err(protocol_mismatch("DocumentCreated", other)),
        }
    }

    pub async fn save_document(
        &self,
        req: SaveDocumentRequest,
    ) -> Result<SaveDocumentOutcome, CoreError> {
        match self.await_call(ServiceRequest::SaveDocument(req)).await? {
            ServiceResponse::DocumentSaved(outcome) => Ok(outcome),
            other => Err(protocol_mismatch("DocumentSaved", other)),
        }
    }

    pub async fn rename_document(
        &self,
        req: RenameDocumentRequest,
    ) -> Result<RenameDocumentResponse, CoreError> {
        match self.await_call(ServiceRequest::RenameDocument(req)).await? {
            ServiceResponse::DocumentRenamed(res) => Ok(*res),
            other => Err(protocol_mismatch("DocumentRenamed", other)),
        }
    }

    pub async fn list_vault_directories(
        &self,
        vault_id: VaultId,
    ) -> Result<Vec<String>, CoreError> {
        match self
            .await_call(ServiceRequest::ListVaultDirectories { vault_id })
            .await?
        {
            ServiceResponse::VaultDirectoriesListed(dirs) => Ok(dirs),
            other => Err(protocol_mismatch("VaultDirectoriesListed", other)),
        }
    }

    pub async fn move_document(
        &self,
        req: MoveDocumentRequest,
    ) -> Result<MoveDocumentResponse, CoreError> {
        match self.await_call(ServiceRequest::MoveDocument(req)).await? {
            ServiceResponse::DocumentMoved(res) => Ok(*res),
            other => Err(protocol_mismatch("DocumentMoved", other)),
        }
    }

    pub async fn merge_documents(
        &self,
        req: MergeDocumentsRequest,
    ) -> Result<MergeDocumentsResponse, CoreError> {
        match self.await_call(ServiceRequest::MergeDocuments(req)).await? {
            ServiceResponse::DocumentsMerged(res) => Ok(*res),
            other => Err(protocol_mismatch("DocumentsMerged", other)),
        }
    }

    pub async fn list_document_history(
        &self,
        vault_id: VaultId,
        relative_path: String,
    ) -> Result<DocumentHistoryResponse, CoreError> {
        match self
            .await_call(ServiceRequest::ListDocumentHistory {
                vault_id,
                relative_path,
            })
            .await?
        {
            ServiceResponse::DocumentHistoryListed(res) => Ok(*res),
            other => Err(protocol_mismatch("DocumentHistoryListed", other)),
        }
    }

    pub async fn read_document_snapshot(
        &self,
        vault_id: VaultId,
        snapshot_id: SnapshotId,
    ) -> Result<DocumentSnapshotDetail, CoreError> {
        match self
            .await_call(ServiceRequest::ReadDocumentSnapshot {
                vault_id,
                snapshot_id,
            })
            .await?
        {
            ServiceResponse::DocumentSnapshotLoaded(res) => Ok(*res),
            other => Err(protocol_mismatch("DocumentSnapshotLoaded", other)),
        }
    }

    pub async fn create_document_snapshot(
        &self,
        req: CreateDocumentSnapshotRequest,
    ) -> Result<DocumentSnapshotSummary, CoreError> {
        match self
            .await_call(ServiceRequest::CreateDocumentSnapshot(req))
            .await?
        {
            ServiceResponse::DocumentSnapshotCreated(res) => Ok(res),
            other => Err(protocol_mismatch("DocumentSnapshotCreated", other)),
        }
    }

    pub async fn restore_document_snapshot(
        &self,
        req: RestoreDocumentSnapshotRequest,
    ) -> Result<RestoreDocumentSnapshotResponse, CoreError> {
        match self
            .await_call(ServiceRequest::RestoreDocumentSnapshot(req))
            .await?
        {
            ServiceResponse::DocumentSnapshotRestored(res) => Ok(*res),
            other => Err(protocol_mismatch("DocumentSnapshotRestored", other)),
        }
    }

    pub async fn delete_document(
        &self,
        req: DeleteDocumentRequest,
    ) -> Result<DeleteDocumentResponse, CoreError> {
        match self.await_call(ServiceRequest::DeleteDocument(req)).await? {
            ServiceResponse::DocumentDeleted(res) => Ok(res),
            other => Err(protocol_mismatch("DocumentDeleted", other)),
        }
    }

    pub async fn save_recovery_draft(
        &self,
        req: RecoveryDraftRequest,
    ) -> Result<RecoveryDraftSummary, CoreError> {
        match self
            .await_call(ServiceRequest::SaveRecoveryDraft(req))
            .await?
        {
            ServiceResponse::RecoveryDraftSaved(summary) => Ok(summary),
            other => Err(protocol_mismatch("RecoveryDraftSaved", other)),
        }
    }

    pub async fn check_document_state(
        &self,
        vault_id: VaultId,
        source_id: SourceId,
        known_revision: SourceRevision,
    ) -> Result<DocumentExternalState, CoreError> {
        match self
            .await_call(ServiceRequest::CheckDocumentState {
                vault_id,
                source_id,
                known_revision,
            })
            .await?
        {
            ServiceResponse::DocumentStateChecked(state) => Ok(state),
            other => Err(protocol_mismatch("DocumentStateChecked", other)),
        }
    }

    pub async fn list_recoveries(
        &self,
        vault_id: VaultId,
    ) -> Result<Vec<RecoveryDraftSummary>, CoreError> {
        match self
            .await_call(ServiceRequest::ListRecoveries { vault_id })
            .await?
        {
            ServiceResponse::RecoveriesListed(list) => Ok(list),
            other => Err(protocol_mismatch("RecoveriesListed", other)),
        }
    }

    pub async fn resolve_recoveries(
        &self,
        vault_id: VaultId,
        recovery_id: Option<String>,
    ) -> Result<usize, CoreError> {
        match self
            .await_call(ServiceRequest::ResolveRecoveries {
                vault_id,
                recovery_id,
            })
            .await?
        {
            ServiceResponse::RecoveriesResolved { resolved_count } => Ok(resolved_count),
            other => Err(protocol_mismatch("RecoveriesResolved", other)),
        }
    }

    pub async fn load_user_config(&self) -> Result<ConfigLoadOutcome, CoreError> {
        match self.await_call(ServiceRequest::LoadUserConfig).await? {
            ServiceResponse::UserConfigLoaded(outcome) => Ok(*outcome),
            other => Err(protocol_mismatch("UserConfigLoaded", other)),
        }
    }

    pub async fn save_user_config(&self, config: UserConfig) -> Result<(), CoreError> {
        match self
            .await_call(ServiceRequest::SaveUserConfig(Box::new(config)))
            .await?
        {
            ServiceResponse::UserConfigSaved => Ok(()),
            other => Err(protocol_mismatch("UserConfigSaved", other)),
        }
    }

    pub async fn get_index_status(
        &self,
        vault_id: Option<VaultId>,
    ) -> Result<IndexStatus, CoreError> {
        match self
            .await_call(ServiceRequest::GetIndexStatus { vault_id })
            .await?
        {
            ServiceResponse::IndexStatus(st) => Ok(*st),
            other => Err(protocol_mismatch("IndexStatus", other)),
        }
    }

    pub async fn trigger_index_scan(&self, vault_id: VaultId) -> Result<VaultId, CoreError> {
        match self
            .await_call(ServiceRequest::TriggerIndexScan { vault_id })
            .await?
        {
            ServiceResponse::IndexScanQueued { vault_id } => Ok(vault_id),
            other => Err(protocol_mismatch("IndexScanQueued", other)),
        }
    }

    pub async fn rebuild_index(&self, vault_id: VaultId) -> Result<IndexRebuildReport, CoreError> {
        match self
            .await_call(ServiceRequest::RebuildIndex { vault_id })
            .await?
        {
            ServiceResponse::IndexRebuilt(report) => Ok(report),
            other => Err(protocol_mismatch("IndexRebuilt", other)),
        }
    }

    pub async fn search_notes(
        &self,
        req: SearchNotesRequest,
    ) -> Result<SearchNotesResponse, CoreError> {
        match self.await_call(ServiceRequest::SearchNotes(req)).await? {
            ServiceResponse::NotesSearched(resp) => Ok(resp),
            other => Err(protocol_mismatch("NotesSearched", other)),
        }
    }

    pub async fn quick_open(&self, req: QuickOpenRequest) -> Result<Vec<QuickOpenItem>, CoreError> {
        match self.await_call(ServiceRequest::QuickOpen(req)).await? {
            ServiceResponse::QuickOpenListed(items) => Ok(items),
            other => Err(protocol_mismatch("QuickOpenListed", other)),
        }
    }

    pub async fn list_tags(&self, vault_id: VaultId) -> Result<Vec<TagSummary>, CoreError> {
        match self
            .await_call(ServiceRequest::ListTags { vault_id })
            .await?
        {
            ServiceResponse::TagsListed(tags) => Ok(tags),
            other => Err(protocol_mismatch("TagsListed", other)),
        }
    }

    pub async fn get_note_metadata(
        &self,
        vault_id: VaultId,
        source_id: SourceId,
    ) -> Result<NoteMetadata, CoreError> {
        match self
            .await_call(ServiceRequest::GetNoteMetadata {
                vault_id,
                source_id,
            })
            .await?
        {
            ServiceResponse::NoteMetadata(meta) => Ok(*meta),
            other => Err(protocol_mismatch("NoteMetadata", other)),
        }
    }

    pub async fn resolve_link(&self, req: ResolveLinkRequest) -> Result<ResolvedLink, CoreError> {
        match self.await_call(ServiceRequest::ResolveLink(req)).await? {
            ServiceResponse::LinkResolved(res) => Ok(res),
            other => Err(protocol_mismatch("LinkResolved", other)),
        }
    }

    pub async fn locate_source(
        &self,
        req: LocateSourceRequest,
    ) -> Result<LocateSourceResponse, CoreError> {
        match self.await_call(ServiceRequest::LocateSource(req)).await? {
            ServiceResponse::SourceLocated(res) => Ok(res),
            other => Err(protocol_mismatch("SourceLocated", other)),
        }
    }

    pub async fn read_local_image(
        &self,
        vault_id: VaultId,
        from_relative_path: String,
        raw_target: String,
    ) -> Result<LocalImageAsset, CoreError> {
        match self
            .await_call(ServiceRequest::ReadLocalImage {
                vault_id,
                from_relative_path,
                raw_target,
            })
            .await?
        {
            ServiceResponse::LocalImageLoaded(asset) => Ok(asset),
            other => Err(protocol_mismatch("LocalImageLoaded", other)),
        }
    }

    pub async fn save_local_image(
        &self,
        req: SaveLocalImageRequest,
    ) -> Result<SavedLocalImage, CoreError> {
        match self.await_call(ServiceRequest::SaveLocalImage(req)).await? {
            ServiceResponse::LocalImageSaved(saved) => Ok(saved),
            other => Err(protocol_mismatch("LocalImageSaved", other)),
        }
    }

    pub async fn import_files(
        &self,
        req: ImportFilesRequest,
    ) -> Result<ImportFilesResponse, CoreError> {
        match self.await_call(ServiceRequest::ImportFiles(req)).await? {
            ServiceResponse::FilesImported(res) => Ok(res),
            other => Err(protocol_mismatch("FilesImported", other)),
        }
    }

    pub async fn open_file_preview(
        &self,
        vault_id: VaultId,
        relative_path: String,
    ) -> Result<OpenedFilePreview, CoreError> {
        match self
            .await_call(ServiceRequest::OpenFilePreview {
                vault_id,
                relative_path,
            })
            .await?
        {
            ServiceResponse::FilePreviewOpened(preview) => Ok(*preview),
            other => Err(protocol_mismatch("FilePreviewOpened", other)),
        }
    }

    pub async fn get_vault_graph(&self, req: VaultGraphRequest) -> Result<VaultGraph, CoreError> {
        match self.await_call(ServiceRequest::GetVaultGraph(req)).await? {
            ServiceResponse::VaultGraphLoaded(graph) => Ok(*graph),
            other => Err(protocol_mismatch("VaultGraphLoaded", other)),
        }
    }

    pub async fn set_tray_mode(&self, enabled: bool) -> Result<bool, CoreError> {
        match self
            .await_call(ServiceRequest::SetTrayMode { enabled })
            .await?
        {
            ServiceResponse::TrayModeUpdated { tray_active } => Ok(tray_active),
            other => Err(protocol_mismatch("TrayModeUpdated", other)),
        }
    }

    pub async fn shutdown_daemon(&self) -> Result<(), CoreError> {
        match self.await_call(ServiceRequest::ShutdownDaemon).await? {
            ServiceResponse::ShutdownScheduled => Ok(()),
            other => Err(protocol_mismatch("ShutdownScheduled", other)),
        }
    }

    pub async fn open_recovery_preview(
        &self,
        vault_id: VaultId,
        recovery_id: String,
    ) -> Result<OpenedFilePreview, CoreError> {
        match self
            .await_call(ServiceRequest::OpenRecoveryPreview {
                vault_id,
                recovery_id,
            })
            .await?
        {
            ServiceResponse::FilePreviewOpened(preview) => Ok(*preview),
            other => Err(protocol_mismatch("FilePreviewOpened", other)),
        }
    }

    pub async fn get_sync_status(&self, vault_id: VaultId) -> Result<SyncBindingStatus, CoreError> {
        match self
            .await_call(ServiceRequest::GetSyncStatus { vault_id })
            .await?
        {
            ServiceResponse::SyncStatusLoaded(status) => Ok(*status),
            other => Err(protocol_mismatch("SyncStatusLoaded", other)),
        }
    }

    pub async fn pair_sync_vault(
        &self,
        req: SyncPairingRequest,
    ) -> Result<SyncBindingStatus, CoreError> {
        match self.await_call(ServiceRequest::PairSyncVault(req)).await? {
            ServiceResponse::SyncVaultPaired(status) => Ok(*status),
            other => Err(protocol_mismatch("SyncVaultPaired", other)),
        }
    }

    pub async fn trigger_sync_now(
        &self,
        vault_id: VaultId,
    ) -> Result<SyncTriggerReport, CoreError> {
        match self
            .await_call(ServiceRequest::TriggerSyncNow { vault_id })
            .await?
        {
            ServiceResponse::SyncTriggered(report) => Ok(*report),
            other => Err(protocol_mismatch("SyncTriggered", other)),
        }
    }

    pub async fn set_sync_enabled(
        &self,
        req: SyncSetEnabledRequest,
    ) -> Result<SyncBindingStatus, CoreError> {
        match self.await_call(ServiceRequest::SetSyncEnabled(req)).await? {
            ServiceResponse::SyncStatusLoaded(status) => Ok(*status),
            other => Err(protocol_mismatch("SyncStatusLoaded", other)),
        }
    }

    pub async fn unbind_sync_vault(&self, req: SyncUnbindRequest) -> Result<VaultId, CoreError> {
        match self
            .await_call(ServiceRequest::UnbindSyncVault(req))
            .await?
        {
            ServiceResponse::SyncVaultUnbound { vault_id } => Ok(vault_id),
            other => Err(protocol_mismatch("SyncVaultUnbound", other)),
        }
    }

    pub async fn inspect_attachment_governance(
        &self,
        vault_id: VaultId,
    ) -> Result<AttachmentGovernanceReport, CoreError> {
        match self
            .await_call(ServiceRequest::InspectAttachmentGovernance {
                vault_id,
                filter: AttachmentGovernanceFilter::All,
                sort: AttachmentGovernanceSort::SizeDesc,
                limit: None,
            })
            .await?
        {
            ServiceResponse::AttachmentGovernanceLoaded(report) => Ok(*report),
            other => Err(protocol_mismatch("AttachmentGovernanceLoaded", other)),
        }
    }

    pub async fn capture_quick_note(
        &self,
        req: CaptureQuickNoteRequest,
    ) -> Result<CaptureQuickNoteResponse, CoreError> {
        match self
            .await_call(ServiceRequest::CaptureQuickNote(req))
            .await?
        {
            ServiceResponse::QuickNoteCaptured(resp) => Ok(*resp),
            other => Err(protocol_mismatch("QuickNoteCaptured", other)),
        }
    }

    pub async fn list_inbox_notes(
        &self,
        req: ListInboxNotesRequest,
    ) -> Result<ListInboxNotesResponse, CoreError> {
        match self.await_call(ServiceRequest::ListInboxNotes(req)).await? {
            ServiceResponse::InboxNotesListed(resp) => Ok(resp),
            other => Err(protocol_mismatch("InboxNotesListed", other)),
        }
    }

    pub async fn take_pending_desktop_intent(&self) -> Result<Option<DesktopUiIntent>, CoreError> {
        match self
            .await_call(ServiceRequest::TakePendingDesktopIntent)
            .await?
        {
            ServiceResponse::PendingDesktopIntent(intent) => Ok(intent),
            other => Err(protocol_mismatch("PendingDesktopIntent", other)),
        }
    }

    pub async fn clear_sync_cache(
        &self,
        vault_id: VaultId,
    ) -> Result<ClearSyncCacheResponse, CoreError> {
        match self
            .await_call(ServiceRequest::ClearSyncCache { vault_id })
            .await?
        {
            ServiceResponse::SyncCacheCleared(resp) => Ok(resp),
            other => Err(protocol_mismatch("SyncCacheCleared", other)),
        }
    }

    pub async fn test_webdav_connection(
        &self,
        req: WebDavTestConnectionRequest,
    ) -> Result<WebDavTestConnectionResponse, CoreError> {
        match self
            .await_call(ServiceRequest::TestWebDavConnection(req))
            .await?
        {
            ServiceResponse::WebDavConnectionTested(resp) => Ok(resp),
            other => Err(protocol_mismatch("WebDavConnectionTested", other)),
        }
    }

    pub async fn get_webdav_sync_status(
        &self,
        vault_id: VaultId,
    ) -> Result<WebDavSyncStatus, CoreError> {
        match self
            .await_call(ServiceRequest::GetWebDavSyncStatus { vault_id })
            .await?
        {
            ServiceResponse::WebDavSyncStatusLoaded(st) => Ok(*st),
            other => Err(protocol_mismatch("WebDavSyncStatusLoaded", other)),
        }
    }

    pub async fn configure_webdav_sync(
        &self,
        req: WebDavSyncConfigureRequest,
    ) -> Result<WebDavSyncStatus, CoreError> {
        match self
            .await_call(ServiceRequest::ConfigureWebDavSync(req))
            .await?
        {
            ServiceResponse::WebDavSyncStatusLoaded(st) => Ok(*st),
            other => Err(protocol_mismatch("WebDavSyncStatusLoaded", other)),
        }
    }

    pub async fn set_webdav_sync_enabled(
        &self,
        req: WebDavSyncSetEnabledRequest,
    ) -> Result<WebDavSyncStatus, CoreError> {
        match self
            .await_call(ServiceRequest::SetWebDavSyncEnabled(req))
            .await?
        {
            ServiceResponse::WebDavSyncStatusLoaded(st) => Ok(*st),
            other => Err(protocol_mismatch("WebDavSyncStatusLoaded", other)),
        }
    }

    pub async fn trigger_webdav_sync_now(
        &self,
        vault_id: VaultId,
    ) -> Result<WebDavSyncTriggerReport, CoreError> {
        match self
            .await_call(ServiceRequest::TriggerWebDavSyncNow { vault_id })
            .await?
        {
            ServiceResponse::WebDavSyncTriggered(rep) => Ok(*rep),
            other => Err(protocol_mismatch("WebDavSyncTriggered", other)),
        }
    }

    pub async fn unbind_webdav_sync(
        &self,
        req: WebDavSyncUnbindRequest,
    ) -> Result<VaultId, CoreError> {
        match self
            .await_call(ServiceRequest::UnbindWebDavSync(req))
            .await?
        {
            ServiceResponse::WebDavSyncUnbound { vault_id } => Ok(vault_id),
            other => Err(protocol_mismatch("WebDavSyncUnbound", other)),
        }
    }

    pub async fn get_backup_config(&self, vault_id: VaultId) -> Result<BackupConfig, CoreError> {
        match self
            .await_call(ServiceRequest::GetBackupConfig { vault_id })
            .await?
        {
            ServiceResponse::BackupConfigLoaded(cfg) => Ok(*cfg),
            other => Err(protocol_mismatch("BackupConfigLoaded", other)),
        }
    }

    pub async fn configure_backup(
        &self,
        req: ConfigureBackupRequest,
    ) -> Result<BackupConfig, CoreError> {
        match self
            .await_call(ServiceRequest::ConfigureBackup(req))
            .await?
        {
            ServiceResponse::BackupConfigLoaded(cfg) => Ok(*cfg),
            other => Err(protocol_mismatch("BackupConfigLoaded", other)),
        }
    }

    pub async fn create_backup_now(
        &self,
        req: CreateBackupRequest,
    ) -> Result<CreateBackupResponse, CoreError> {
        match self
            .await_call(ServiceRequest::CreateBackupNow(req))
            .await?
        {
            ServiceResponse::BackupCreated(resp) => Ok(*resp),
            other => Err(protocol_mismatch("BackupCreated", other)),
        }
    }

    pub async fn list_backups(
        &self,
        req: ListBackupsRequest,
    ) -> Result<ListBackupsResponse, CoreError> {
        match self.await_call(ServiceRequest::ListBackups(req)).await? {
            ServiceResponse::BackupsListed(resp) => Ok(*resp),
            other => Err(protocol_mismatch("BackupsListed", other)),
        }
    }

    pub async fn delete_backup(
        &self,
        req: DeleteBackupRequest,
    ) -> Result<DeleteBackupResponse, CoreError> {
        match self.await_call(ServiceRequest::DeleteBackup(req)).await? {
            ServiceResponse::BackupDeleted(resp) => Ok(resp),
            other => Err(protocol_mismatch("BackupDeleted", other)),
        }
    }

    pub async fn restore_backup(
        &self,
        req: RestoreBackupRequest,
    ) -> Result<RestoreBackupResponse, CoreError> {
        match self.await_call(ServiceRequest::RestoreBackup(req)).await? {
            ServiceResponse::BackupRestored(resp) => Ok(*resp),
            other => Err(protocol_mismatch("BackupRestored", other)),
        }
    }

    async fn await_call(&self, req: ServiceRequest) -> Result<ServiceResponse, CoreError> {
        let read_only = request_is_read_only(&req);
        match self.send_call(req).await {
            Ok(res) => res,
            Err(_) => {
                let err = CoreError::new(
                    ErrorCode::TransportDisconnected,
                    "background IPC channel closed before replying",
                );
                Err(if read_only {
                    err
                } else {
                    unknown_mutation_result(err)
                })
            }
        }
    }

    pub fn shutdown_daemon_and_close_worker(&self) {
        let _ = self.tx.try_send(ClientCommand::ShutdownDaemonAndExit);
    }

    pub fn shutdown(&self) {
        let _ = self.tx.try_send(ClientCommand::Shutdown);
    }
}

fn protocol_mismatch(expected: &str, got: ServiceResponse) -> CoreError {
    CoreError::new(
        ErrorCode::ProtocolMismatch,
        format!("expected {expected} response, got {got:?}"),
    )
}

async fn watch_sync_changes(profile: ProfilePaths, vault_id: VaultId, changed: mpsc::Sender<()>) {
    let Ok(Some(mut conn)) = weftleaf_protocol::try_connect_existing(
        &profile,
        ClientKind::Desktop,
        env!("CARGO_PKG_VERSION"),
    )
    .await
    else {
        return;
    };
    if !conn
        .handshake
        .has_capability(weftleaf_protocol::CAPABILITY_SYNC_WATCH)
    {
        return;
    }
    let mut generation = None;
    loop {
        let request = ServiceRequest::WaitForSyncChange {
            vault_id,
            generation,
        };
        let result = tokio::select! {
            _ = changed.closed() => return,
            res = conn.client.send_request_with_timeout(request, Duration::from_secs(35)) => res,
        };
        let Ok(ServiceResponse::SyncChangeGeneration(Some(next))) = result else {
            return;
        };
        if generation != Some(next) {
            generation = Some(next);
            // A queued refresh already reads the latest applied state.
            let _ = changed.try_send(());
        }
    }
}

fn missing_capability_error(daemon_version: &str, required_cap: &str) -> CoreError {
    CoreError::new(
        ErrorCode::ProtocolMismatch,
        format!(
            "当前连接的后台服务 weftleafd (v{daemon_version}) 版本过旧，缺少 `{required_cap}` 能力。请先结束旧的 weftleafd.exe，执行 `cargo build --workspace --locked`（或 `cargo build -p weftleaf-daemon --locked`）更新后台服务后重试。"
        ),
    )
}

async fn ensure_connected<'a>(
    profile: &ProfilePaths,
    conn: &'a mut Option<ConnectedClient>,
) -> Result<&'a mut ConnectedClient, CoreError> {
    if conn
        .as_ref()
        .is_some_and(|active| !active.client.is_usable())
    {
        *conn = None;
    }
    if conn.is_none() {
        let connected = ensure_daemon(
            profile,
            ClientKind::Desktop,
            env!("CARGO_PKG_VERSION"),
            Duration::from_secs(5),
        )
        .await?;
        *conn = Some(connected);
    }
    Ok(conn.as_mut().expect("connection initialized above"))
}

async fn ensure_connected_with_capability<'a>(
    profile: &ProfilePaths,
    conn: &'a mut Option<ConnectedClient>,
    required_cap: &str,
) -> Result<&'a mut ConnectedClient, CoreError> {
    let needs_refresh = {
        let active = ensure_connected(profile, conn).await?;
        !active.handshake.has_capability(required_cap)
    };
    if needs_refresh {
        warn!(
            required_cap,
            "connected weftleafd lacks required capability; reconnecting once"
        );
        *conn = None;
        let reconnected = ensure_connected(profile, conn).await?;
        if !reconnected.handshake.has_capability(required_cap) {
            let err = missing_capability_error(&reconnected.handshake.daemon_version, required_cap);
            return Err(err);
        }
    }
    Ok(conn.as_mut().expect("connection initialized above"))
}

async fn send_request_with_reconnect(
    profile: &ProfilePaths,
    conn: &mut Option<ConnectedClient>,
    request: ServiceRequest,
) -> Result<ServiceResponse, CoreError> {
    let req_timeout = match &request {
        ServiceRequest::RebuildIndex { .. } => Duration::from_secs(300),
        ServiceRequest::TriggerSyncNow { .. } => Duration::from_secs(120),
        ServiceRequest::ImportFiles(_) | ServiceRequest::PairSyncVault(_) => {
            Duration::from_secs(60)
        }
        ServiceRequest::InspectAttachmentGovernance { .. }
        | ServiceRequest::UnbindSyncVault(_)
        | ServiceRequest::CaptureQuickNote(_) => Duration::from_secs(30),
        _ => Duration::from_secs(10),
    };
    let required_cap = request.required_capability();
    let retry_safe = request_is_read_only(&request);
    let mut retried = false;
    loop {
        let active = ensure_connected_with_capability(profile, conn, required_cap).await?;
        let result = active
            .client
            .send_request_with_timeout(request.clone(), req_timeout)
            .await;
        let poisoned = !active.client.is_usable();
        if poisoned || matches!(&result, Err(err) if err.code == ErrorCode::ProtocolMismatch) {
            *conn = None;
        }
        match result {
            Err(err) if poisoned => {
                if !retry_safe {
                    return Err(unknown_mutation_result(err));
                }
                if !retried
                    && matches!(err.code, ErrorCode::TransportDisconnected | ErrorCode::Busy)
                {
                    warn!(error = %err, "IPC exchange failed; reconnecting and retrying read request");
                    retried = true;
                    continue;
                }
                return Err(err);
            }
            result => return result,
        }
    }
}

fn unknown_mutation_result(mut err: CoreError) -> CoreError {
    err.message = format!(
        "操作结果未知，后台可能已执行。请刷新并确认结果后再决定是否重试。[{}] {}",
        err.code, err.message
    );
    err.code = ErrorCode::TransportDisconnected;
    err.recoverable = false;
    err
}

fn request_is_read_only(request: &ServiceRequest) -> bool {
    // Mutations need durable in-flight deduplication before they can be replayed safely.
    matches!(
        request,
        ServiceRequest::Health
            | ServiceRequest::GetStatus
            | ServiceRequest::GetDiagnostics
            | ServiceRequest::ListVaults
            | ServiceRequest::ListDirectory { .. }
            | ServiceRequest::ListVaultDirectories { .. }
            | ServiceRequest::OpenDocument { .. }
            | ServiceRequest::CheckDocumentState { .. }
            | ServiceRequest::ListDocumentHistory { .. }
            | ServiceRequest::ReadDocumentSnapshot { .. }
            | ServiceRequest::ListRecoveries { .. }
            | ServiceRequest::LoadUserConfig
            | ServiceRequest::GetIndexStatus { .. }
            | ServiceRequest::SearchNotes(_)
            | ServiceRequest::QuickOpen(_)
            | ServiceRequest::ListTags { .. }
            | ServiceRequest::GetNoteMetadata { .. }
            | ServiceRequest::GetBacklinks { .. }
            | ServiceRequest::ResolveLink(_)
            | ServiceRequest::LocateSource(_)
            | ServiceRequest::ReadLocalImage { .. }
            | ServiceRequest::OpenFilePreview { .. }
            | ServiceRequest::GetVaultGraph(_)
            | ServiceRequest::GetMemoryStorageStatus
            | ServiceRequest::ListProjects
            | ServiceRequest::ListAiClients
            | ServiceRequest::ListMemories(_)
            | ServiceRequest::ReadMemory(_)
            | ServiceRequest::GetMemoryEntry { .. }
            | ServiceRequest::GetMemoryEntryById { .. }
            | ServiceRequest::ListMemoryEntries(_)
            | ServiceRequest::ListMemoryActivities { .. }
            | ServiceRequest::OpenRecoveryPreview { .. }
            | ServiceRequest::GetSyncStatus { .. }
            | ServiceRequest::ListSyncStatuses
            | ServiceRequest::InspectAttachmentGovernance { .. }
            | ServiceRequest::ListInboxNotes(_)
            | ServiceRequest::TakePendingDesktopIntent
            | ServiceRequest::TestWebDavConnection(_)
            | ServiceRequest::GetWebDavSyncStatus { .. }
            | ServiceRequest::GetBackupConfig { .. }
            | ServiceRequest::ListBackups(_)
    )
}

async fn fetch_status_with_reconnect(
    profile: &ProfilePaths,
    conn: &mut Option<ConnectedClient>,
    request_seq: u64,
) -> DaemonSnapshot {
    if conn.as_ref().is_some_and(|c| {
        !c.handshake
            .missing_capabilities(DESKTOP_REQUIRED_CAPABILITIES)
            .is_empty()
    }) {
        // Force a fresh handshake when the user retries after upgrading/restarting weftleafd.
        *conn = None;
    }

    match send_request_with_reconnect(profile, conn, ServiceRequest::GetStatus).await {
        Ok(ServiceResponse::Status(status)) => DaemonSnapshot {
            request_seq,
            handshake: conn.as_ref().map(|c| c.handshake.clone()),
            status: Some(*status),
            error: None,
        },
        Ok(other) => DaemonSnapshot {
            request_seq,
            handshake: None,
            status: None,
            error: Some(protocol_mismatch("Status", other)),
        },
        Err(err) => DaemonSnapshot {
            request_seq,
            handshake: None,
            status: None,
            error: Some(err),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use weftleaf_protocol::DAEMON_CAPABILITIES;

    #[test]
    fn missing_desktop_capabilities_flags_stale_daemon_and_passes_current() {
        let stale = vec![
            "health".to_string(),
            "status".to_string(),
            "vault".to_string(),
            "documents".to_string(),
            "index".to_string(),
            "search".to_string(),
            "links".to_string(),
        ];
        assert_eq!(
            missing_desktop_capabilities(&stale),
            vec![
                CAPABILITY_VAULT_MANAGE,
                CAPABILITY_DOCUMENT_MANAGE,
                CAPABILITY_FILE_PREVIEW,
                CAPABILITY_ATTACHMENTS,
                CAPABILITY_IMPORT,
                CAPABILITY_GRAPH,
                CAPABILITY_MEMORY_V2,
                CAPABILITY_SYNC,
                CAPABILITY_INBOX,
                CAPABILITY_WEBDAV_SYNC,
                CAPABILITY_BACKUP,
            ]
        );

        let current: Vec<String> = DAEMON_CAPABILITIES
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        assert!(missing_desktop_capabilities(&current).is_empty());
    }

    #[test]
    fn missing_capability_error_uses_protocol_mismatch_and_guidance() {
        let err = missing_capability_error("0.1.0", CAPABILITY_GRAPH);
        assert_eq!(err.code, ErrorCode::ProtocolMismatch);
        assert!(err.message.contains("graph"));
        assert!(err.message.contains("weftleaf-daemon"));
    }

    #[tokio::test]
    async fn list_directory_forwards_offset_and_keeps_page_size() {
        let (tx, mut rx) = mpsc::channel(1);
        let handle = ServiceClientHandle {
            tx,
            profile_display: Arc::new(String::new()),
            default_memory_root_dir: Arc::new(std::path::PathBuf::new()),
            pipe_name: Arc::new(String::new()),
        };
        let vault_id = VaultId::new();
        let listing = DirectoryListing {
            vault_id,
            relative_dir: "notes".to_string(),
            entries: vec![],
            total_count: 950,
            next_offset: Some(900),
        };
        let (result, ()) = tokio::join!(
            handle.list_directory(vault_id, "notes".to_string(), 600),
            async {
                let ClientCommand::ServiceCall { request, reply } = rx.recv().await.unwrap() else {
                    panic!("expected service call");
                };
                assert_eq!(
                    *request,
                    ServiceRequest::ListDirectory {
                        vault_id,
                        relative_dir: "notes".to_string(),
                        offset: 600,
                        limit: 300,
                    }
                );
                reply
                    .send(Ok(ServiceResponse::DirectoryListed(listing.clone())))
                    .unwrap();
            }
        );
        assert_eq!(result.unwrap(), listing);
    }

    #[test]
    fn ambiguous_mutation_error_keeps_cause_and_request_id() {
        let request_id = weftleaf_core::RequestId::new();
        for code in [
            ErrorCode::Busy,
            ErrorCode::ProtocolMismatch,
            ErrorCode::TooLarge,
        ] {
            let err = unknown_mutation_result(
                CoreError::new(code, "original cause").with_request_id(request_id),
            );
            assert_eq!(err.code, ErrorCode::TransportDisconnected);
            assert_eq!(err.request_id, Some(request_id));
            assert!(!err.recoverable);
            assert!(err.message.contains("操作结果未知"));
            assert!(err.message.contains(&format!("[{code}] original cause")));
        }
    }

    #[tokio::test]
    async fn lost_worker_reply_returns_unknown_mutation_result() {
        let (tx, mut rx) = mpsc::channel(1);
        let handle = ServiceClientHandle {
            tx,
            profile_display: Arc::new(String::new()),
            default_memory_root_dir: Arc::new(std::path::PathBuf::new()),
            pipe_name: Arc::new(String::new()),
        };
        let (result, ()) = tokio::join!(handle.await_call(ServiceRequest::ShutdownDaemon), async {
            drop(rx.recv().await.unwrap());
        });
        let err = result.unwrap_err();
        assert_eq!(err.code, ErrorCode::TransportDisconnected);
        assert!(err.message.contains("操作结果未知"));
        assert!(!err.recoverable);
    }

    #[cfg(windows)]
    mod pipe_tests {
        use super::*;
        use tokio::net::windows::named_pipe::ServerOptions;
        use weftleaf_core::{DaemonInstanceId, HealthInfo, OperationId, RequestId};
        use weftleaf_protocol::{
            Envelope, MessagePayload, PROTOCOL_MAJOR_VERSION, read_frame, try_connect_existing,
            write_frame,
        };

        fn profile() -> ProfilePaths {
            let path = std::env::temp_dir().join(format!("weftleaf-ipc-test-{}", RequestId::new()));
            ProfilePaths::resolve(Some(&path)).unwrap()
        }

        fn serve(
            profile: &ProfilePaths,
            replies: Vec<Option<MessagePayload>>,
        ) -> tokio::task::JoinHandle<Vec<ServiceRequest>> {
            let mut server = ServerOptions::new().create(&profile.pipe_name).unwrap();
            tokio::spawn(async move {
                server.connect().await.unwrap();
                let handshake = read_frame(&mut server).await.unwrap().unwrap();
                let response = HandshakeResponse {
                    daemon_instance_id: DaemonInstanceId::new(),
                    daemon_version: "test".to_string(),
                    protocol_version: PROTOCOL_MAJOR_VERSION,
                    capabilities: DAEMON_CAPABILITIES
                        .iter()
                        .map(|cap| (*cap).to_string())
                        .collect(),
                };
                write_frame(
                    &mut server,
                    &Envelope::new(
                        handshake.request_id,
                        MessagePayload::HandshakeResponse(response),
                    ),
                )
                .await
                .unwrap();
                let mut requests = Vec::new();
                for reply in replies {
                    let request = read_frame(&mut server).await.unwrap().unwrap();
                    let MessagePayload::Request(body) = request.payload else {
                        panic!("expected service request");
                    };
                    requests.push(body);
                    let Some(reply) = reply else {
                        return requests;
                    };
                    write_frame(&mut server, &Envelope::new(request.request_id, reply))
                        .await
                        .unwrap();
                }
                assert!(read_frame(&mut server).await.unwrap().is_none());
                requests
            })
        }

        fn health_reply() -> Option<MessagePayload> {
            Some(MessagePayload::Response(ServiceResponse::Health(
                HealthInfo {
                    ok: true,
                    daemon_instance_id: DaemonInstanceId::new(),
                    version: "test".to_string(),
                    protocol_version: PROTOCOL_MAJOR_VERSION,
                    pid: std::process::id(),
                },
            )))
        }

        #[tokio::test]
        async fn worker_skips_cancelled_search_but_delivers_queued_save() {
            let profile = profile();
            let server = serve(
                &profile,
                vec![
                    health_reply(),
                    Some(MessagePayload::Response(ServiceResponse::VaultsListed(
                        vec![],
                    ))),
                    Some(MessagePayload::Response(ServiceResponse::UserConfigSaved)),
                ],
            );
            let client = ServiceClientHandle::spawn(profile).unwrap();
            let first = client.send_call(ServiceRequest::ListVaults);
            let search = SearchNotesRequest {
                vault_id: VaultId::new(),
                query: "old query".into(),
                tag_filter: None,
                limit: None,
                cursor: None,
            };
            drop(client.send_call(ServiceRequest::SearchNotes(search)));
            let save = ServiceRequest::SaveUserConfig(Box::default());
            drop(client.send_call(save.clone()));
            client.shutdown();
            first.await.unwrap().unwrap();
            assert_eq!(
                server.await.unwrap(),
                vec![ServiceRequest::Health, ServiceRequest::ListVaults, save]
            );
        }

        #[tokio::test]
        async fn read_retries_once_and_discards_failed_retry() {
            for reply in [
                Some(MessagePayload::Response(ServiceResponse::VaultsListed(
                    vec![],
                ))),
                None,
            ] {
                let succeeds = reply.is_some();
                let profile = profile();
                let first = serve(&profile, vec![None]);
                let mut conn = try_connect_existing(&profile, ClientKind::Desktop, "test")
                    .await
                    .unwrap();
                let second = serve(&profile, vec![health_reply(), reply]);
                let result =
                    send_request_with_reconnect(&profile, &mut conn, ServiceRequest::ListVaults)
                        .await;
                if succeeds {
                    assert_eq!(result.unwrap(), ServiceResponse::VaultsListed(vec![]));
                    assert!(conn.is_some());
                } else {
                    assert_eq!(result.unwrap_err().code, ErrorCode::TransportDisconnected);
                    assert!(conn.is_none());
                }
                drop(conn);
                assert_eq!(first.await.unwrap(), vec![ServiceRequest::ListVaults]);
                assert_eq!(
                    second.await.unwrap(),
                    vec![ServiceRequest::Health, ServiceRequest::ListVaults]
                );
            }
        }

        #[tokio::test]
        async fn ambiguous_mutations_are_not_replayed() {
            let vault_id = VaultId::new();
            let requests = [
                ServiceRequest::ImportFiles(ImportFilesRequest {
                    vault_id,
                    target_relative_dir: String::new(),
                    source_paths: vec!["image.png".to_string()],
                }),
                ServiceRequest::SaveLocalImage(SaveLocalImageRequest {
                    vault_id,
                    from_relative_path: "note.md".to_string(),
                    suggested_name: None,
                    format_hint: None,
                    bytes: vec![1],
                }),
                ServiceRequest::SaveDocument(SaveDocumentRequest {
                    vault_id,
                    source_id: SourceId::new(),
                    expected_revision: SourceRevision::from_bytes(b"old"),
                    content: "new".to_string(),
                    encoding: Default::default(),
                    operation_id: OperationId::new(),
                    options: Default::default(),
                }),
            ];
            for request in requests {
                let profile = profile();
                let first = serve(&profile, vec![None]);
                let mut conn = try_connect_existing(&profile, ClientKind::Desktop, "test")
                    .await
                    .unwrap();
                let second = serve(
                    &profile,
                    vec![
                        health_reply(),
                        Some(MessagePayload::Response(ServiceResponse::VaultsListed(
                            vec![],
                        ))),
                    ],
                );
                let err = send_request_with_reconnect(&profile, &mut conn, request.clone())
                    .await
                    .unwrap_err();
                assert_eq!(err.code, ErrorCode::TransportDisconnected);
                assert!(err.message.contains("操作结果未知"));
                assert!(!err.recoverable);
                assert!(conn.is_none());
                assert_eq!(first.await.unwrap(), vec![request]);
                second.abort();
                let _ = second.await;
            }
        }

        #[tokio::test]
        async fn daemon_busy_is_returned_without_reconnect() {
            let profile = profile();
            let server = serve(
                &profile,
                vec![Some(MessagePayload::Error(CoreError::new(
                    ErrorCode::Busy,
                    "daemon busy",
                )))],
            );
            let mut conn = try_connect_existing(&profile, ClientKind::Desktop, "test")
                .await
                .unwrap();
            let err = send_request_with_reconnect(&profile, &mut conn, ServiceRequest::ListVaults)
                .await
                .unwrap_err();
            assert_eq!(err.code, ErrorCode::Busy);
            assert!(conn.as_ref().unwrap().client.is_usable());
            drop(conn);
            assert_eq!(server.await.unwrap(), vec![ServiceRequest::ListVaults]);
        }

        #[tokio::test]
        async fn invalid_mutation_reply_returns_unknown_result_and_discards_pipe() {
            let profile = profile();
            let server = serve(
                &profile,
                vec![Some(MessagePayload::Request(ServiceRequest::Health))],
            );
            let mut conn = try_connect_existing(&profile, ClientKind::Desktop, "test")
                .await
                .unwrap();
            let err =
                send_request_with_reconnect(&profile, &mut conn, ServiceRequest::ShutdownDaemon)
                    .await
                    .unwrap_err();
            assert_eq!(err.code, ErrorCode::TransportDisconnected);
            assert!(err.message.contains("[ProtocolMismatch]"));
            assert!(conn.is_none());
            assert_eq!(server.await.unwrap(), vec![ServiceRequest::ShutdownDaemon]);
        }
    }
}

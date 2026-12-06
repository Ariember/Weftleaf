use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{mpsc, oneshot};
use tracing::{info, warn};
use weftleaf_core::{
    ActivateRuleRequest, BindingId, ClientBindingSummary, ConfigLoadOutcome,
    ConfigureMemoryStorageRequest, CoreError, CreateClientBindingRequest, CreateDocumentRequest,
    CreateProjectRequest, CreateVaultRequest, CreatedClientBinding, DaemonStatus,
    DeactivateRuleRequest, DiagnosticsReport, DirectoryListing, DocumentExternalState,
    EnsureMemoryPartitionRequest, ErrorCode, ImportFilesRequest, ImportFilesResponse,
    IndexRebuildReport, IndexStatus, ListMemoryEntriesRequest, LocalImageAsset,
    LocateSourceRequest, LocateSourceResponse, MemoryAuditEntry, MemoryEntryDetail,
    MemoryEntrySummary, MemoryScope, MemoryStorageStatus, NoteMetadata, OpenedDocument,
    OpenedFilePreview, ProjectId, ProjectSummary, PromoteMemoryToGlobalRequest,
    PromoteMemoryToGlobalResponse, QuickOpenItem, QuickOpenRequest, RecoveryDraftRequest,
    RecoveryDraftSummary, ResolveLinkRequest, ResolvedLink, ReviewMemoryRequest,
    RollbackMemoryRequest, RollbackMemoryResponse, RuleBindingSummary, SaveDocumentOutcome,
    SaveDocumentRequest, SaveLocalImageRequest, SavedLocalImage, SearchNotesRequest,
    SearchNotesResponse, SourceId, SourceRevision, TagSummary, UpdateClientBindingRequest,
    UserConfig, VaultGraph, VaultGraphRequest, VaultId, VaultKind, VaultSummary,
};
use weftleaf_protocol::{
    CAPABILITY_ATTACHMENTS, CAPABILITY_DOCUMENTS, CAPABILITY_FILE_PREVIEW, CAPABILITY_GRAPH,
    CAPABILITY_IMPORT, CAPABILITY_INDEX, CAPABILITY_LINKS, CAPABILITY_SEARCH,
    CAPABILITY_UNIFIED_MEMORY_STORAGE, CAPABILITY_VAULT, CAPABILITY_VAULT_MANAGE, ClientKind,
    ConnectedClient, HandshakeResponse, ProfilePaths, ServiceRequest, ServiceResponse,
    ensure_daemon,
};

/// Core daemon capabilities required by all features of the current desktop UI build.
pub const DESKTOP_REQUIRED_CAPABILITIES: &[&str] = &[
    CAPABILITY_VAULT,
    CAPABILITY_VAULT_MANAGE,
    CAPABILITY_DOCUMENTS,
    CAPABILITY_INDEX,
    CAPABILITY_SEARCH,
    CAPABILITY_LINKS,
    CAPABILITY_FILE_PREVIEW,
    CAPABILITY_ATTACHMENTS,
    CAPABILITY_IMPORT,
    CAPABILITY_GRAPH,
    CAPABILITY_UNIFIED_MEMORY_STORAGE,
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
    ShutdownDaemonAndExit,
    Shutdown,
}

/// Dedicated background IPC worker that keeps all named-pipe & daemon requests off the GPUI UI thread.
#[derive(Clone)]
pub struct ServiceClientHandle {
    tx: mpsc::Sender<ClientCommand>,
    profile_display: Arc<String>,
    pipe_name: Arc<String>,
}

impl ServiceClientHandle {
    pub fn spawn(profile: ProfilePaths) -> Result<Self, CoreError> {
        let (tx, mut rx) = mpsc::channel::<ClientCommand>(64);
        let profile_display = Arc::new(profile.profile_dir.to_string_lossy().into_owned());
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
                                let res =
                                    send_request_with_reconnect(&profile, &mut conn, *request)
                                        .await;
                                let _ = reply.send(res);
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
            pipe_name,
        })
    }

    pub fn profile_display(&self) -> &str {
        &self.profile_display
    }

    pub fn profile_dir(&self) -> std::path::PathBuf {
        std::path::PathBuf::from(self.profile_display.as_str())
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

    pub async fn get_diagnostics(&self) -> Result<DiagnosticsReport, CoreError> {
        match self.await_call(ServiceRequest::GetDiagnostics).await? {
            ServiceResponse::Diagnostics(diag) => Ok(*diag),
            other => Err(protocol_mismatch("Diagnostics", other)),
        }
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

    #[allow(dead_code)]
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

    pub async fn review_memory(
        &self,
        req: ReviewMemoryRequest,
    ) -> Result<MemoryEntrySummary, CoreError> {
        match self.await_call(ServiceRequest::ReviewMemory(req)).await? {
            ServiceResponse::MemoryReviewed(entry) => Ok(entry),
            other => Err(protocol_mismatch("MemoryReviewed", other)),
        }
    }

    pub async fn activate_rule(
        &self,
        req: ActivateRuleRequest,
    ) -> Result<RuleBindingSummary, CoreError> {
        match self.await_call(ServiceRequest::ActivateRule(req)).await? {
            ServiceResponse::RuleActivated(rule) => Ok(rule),
            other => Err(protocol_mismatch("RuleActivated", other)),
        }
    }

    pub async fn deactivate_rule(
        &self,
        req: DeactivateRuleRequest,
    ) -> Result<RuleBindingSummary, CoreError> {
        match self.await_call(ServiceRequest::DeactivateRule(req)).await? {
            ServiceResponse::RuleDeactivated(rule) => Ok(rule),
            other => Err(protocol_mismatch("RuleDeactivated", other)),
        }
    }

    pub async fn promote_memory_to_global(
        &self,
        req: PromoteMemoryToGlobalRequest,
    ) -> Result<PromoteMemoryToGlobalResponse, CoreError> {
        match self
            .await_call(ServiceRequest::PromoteMemoryToGlobal(req))
            .await?
        {
            ServiceResponse::MemoryPromotedToGlobal(resp) => Ok(resp),
            other => Err(protocol_mismatch("MemoryPromotedToGlobal", other)),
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

    pub async fn create_project(
        &self,
        req: CreateProjectRequest,
    ) -> Result<ProjectSummary, CoreError> {
        match self.await_call(ServiceRequest::CreateProject(req)).await? {
            ServiceResponse::ProjectCreated(p) => Ok(p),
            other => Err(protocol_mismatch("ProjectCreated", other)),
        }
    }

    pub async fn list_client_bindings(
        &self,
        project_id: Option<ProjectId>,
    ) -> Result<Vec<ClientBindingSummary>, CoreError> {
        match self
            .await_call(ServiceRequest::ListClientBindings { project_id })
            .await?
        {
            ServiceResponse::ClientBindingsListed(list) => Ok(list),
            other => Err(protocol_mismatch("ClientBindingsListed", other)),
        }
    }

    pub async fn create_client_binding(
        &self,
        req: CreateClientBindingRequest,
    ) -> Result<CreatedClientBinding, CoreError> {
        match self
            .await_call(ServiceRequest::CreateClientBinding(req))
            .await?
        {
            ServiceResponse::ClientBindingCreated(b) => Ok(*b),
            other => Err(protocol_mismatch("ClientBindingCreated", other)),
        }
    }

    pub async fn update_client_binding(
        &self,
        req: UpdateClientBindingRequest,
    ) -> Result<ClientBindingSummary, CoreError> {
        match self
            .await_call(ServiceRequest::UpdateClientBinding(req))
            .await?
        {
            ServiceResponse::ClientBindingUpdated(b) => Ok(b),
            other => Err(protocol_mismatch("ClientBindingUpdated", other)),
        }
    }

    pub async fn revoke_client_binding(
        &self,
        binding_id: BindingId,
    ) -> Result<ClientBindingSummary, CoreError> {
        match self
            .await_call(ServiceRequest::RevokeClientBinding { binding_id })
            .await?
        {
            ServiceResponse::ClientBindingRevoked(b) => Ok(b),
            other => Err(protocol_mismatch("ClientBindingRevoked", other)),
        }
    }

    pub async fn list_memory_audit_log(
        &self,
        project_id: Option<ProjectId>,
        limit: usize,
    ) -> Result<Vec<MemoryAuditEntry>, CoreError> {
        match self
            .await_call(ServiceRequest::ListMemoryAuditLog { project_id, limit })
            .await?
        {
            ServiceResponse::MemoryAuditLogListed(entries) => Ok(entries),
            other => Err(protocol_mismatch("MemoryAuditLogListed", other)),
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
    ) -> Result<DirectoryListing, CoreError> {
        match self
            .await_call(ServiceRequest::ListDirectory {
                vault_id,
                relative_dir,
                offset: 0,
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

    async fn await_call(&self, req: ServiceRequest) -> Result<ServiceResponse, CoreError> {
        match self.send_call(req).await {
            Ok(res) => res,
            Err(_) => Err(CoreError::new(
                ErrorCode::TransportDisconnected,
                "background IPC channel closed before replying",
            )),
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
        ServiceRequest::ImportFiles(_) => Duration::from_secs(60),
        _ => Duration::from_secs(10),
    };
    let required_cap = request.required_capability();
    let active = ensure_connected_with_capability(profile, conn, required_cap).await?;
    match active
        .client
        .send_request_with_timeout(request.clone(), req_timeout)
        .await
    {
        Ok(resp) => Ok(resp),
        Err(err) if err.code == ErrorCode::TransportDisconnected => {
            warn!(error = %err, "IPC disconnected; reconnecting and retrying request");
            *conn = None;
            let reconnected = ensure_connected(profile, conn).await?;
            if !reconnected.handshake.has_capability(required_cap) {
                return Err(missing_capability_error(
                    &reconnected.handshake.daemon_version,
                    required_cap,
                ));
            }
            reconnected
                .client
                .send_request_with_timeout(request, req_timeout)
                .await
        }
        Err(err) if err.code == ErrorCode::ProtocolMismatch => {
            warn!(error = %err, "IPC protocol mismatch; resetting connection");
            *conn = None;
            Err(err)
        }
        Err(err) => Err(err),
    }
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
                CAPABILITY_FILE_PREVIEW,
                CAPABILITY_ATTACHMENTS,
                CAPABILITY_IMPORT,
                CAPABILITY_GRAPH,
                CAPABILITY_UNIFIED_MEMORY_STORAGE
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
}

use std::path::PathBuf;
use std::time::{Duration, Instant};

use tokio::time::timeout;
use tracing::{debug, warn};
use weftleaf_core::{
    ActivityId, AiClientSummary, AttachmentGovernanceFilter, AttachmentGovernanceReport,
    AttachmentGovernanceSort, BacklinkEntry, CaptureQuickNoteRequest, CaptureQuickNoteResponse,
    ClearSyncCacheResponse, ClientId, ConfigLoadOutcome, ConfigureMemoryStorageRequest, CoreError,
    CreateAiClientRequest, CreateDocumentRequest, CreateDocumentSnapshotRequest,
    CreateVaultRequest, CreatedAiClient, DaemonStatus, DeleteDocumentRequest,
    DeleteDocumentResponse, DesktopUiIntent, DiagnosticsReport, DirectoryListing,
    DocumentExternalState, DocumentHistoryResponse, DocumentSnapshotDetail,
    DocumentSnapshotSummary, EnsureMemoryPartitionRequest, ErrorCode, ForgetMemoryRequest,
    ForgetMemoryResponse, HealthInfo, ImportFilesRequest, ImportFilesResponse, IndexRebuildReport,
    IndexStatus, ListInboxNotesRequest, ListInboxNotesResponse, ListMemoriesRequest,
    ListMemoriesResponse, ListMemoryEntriesRequest, LocalImageAsset, LocateSourceRequest,
    LocateSourceResponse, MemoryActivityEntry, MemoryEntryDetail, MemoryEntrySummary, MemoryId,
    MemoryScope, MemoryStorageStatus, MergeDocumentsRequest, MergeDocumentsResponse,
    MoveDocumentRequest, MoveDocumentResponse, MoveMemoryRequest, MoveMemoryResponse, NoteMetadata,
    OpenedDocument, OpenedFilePreview, ProjectSummary, QuickOpenItem, QuickOpenRequest,
    ReadMemoryRequest, ReadMemoryResponse, RecoveryDraftRequest, RecoveryDraftSummary,
    RelocateProjectRequest, RememberRequest, RememberResponse, RenameDocumentRequest,
    RenameDocumentResponse, RequestId, ResolveLinkRequest, ResolveSessionProjectRequest,
    ResolvedLink, RestoreDocumentSnapshotRequest, RestoreDocumentSnapshotResponse,
    RollbackMemoryRequest, RollbackMemoryResponse, SaveDocumentOutcome, SaveDocumentRequest,
    SaveLocalImageRequest, SavedLocalImage, SearchNotesRequest, SearchNotesResponse,
    SessionProjectContext, SetMemoryProtectedRequest, SnapshotId, SourceId, SourceRevision,
    SyncBindingStatus, SyncPairingRequest, SyncSetEnabledRequest, SyncTriggerReport,
    SyncUnbindRequest, TagSummary, UndoMemoryActivityResponse, UpdateMemoryRequest,
    UpdateMemoryResponse, UserConfig, VaultGraph, VaultGraphRequest, VaultId, VaultKind,
    VaultSummary,
};

use crate::PROTOCOL_MAJOR_VERSION;
use crate::endpoint::ProfilePaths;
use crate::framing::{read_frame, write_frame};
use crate::messages::{
    ClientKind, Envelope, HandshakeRequest, HandshakeResponse, MessagePayload, ServiceRequest,
    ServiceResponse,
};

#[cfg(windows)]
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient};

const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

pub struct ConnectedClient {
    pub client: IpcClient,
    pub handshake: HandshakeResponse,
}

pub struct IpcClient {
    #[cfg(windows)]
    pipe: Option<NamedPipeClient>,
    request_timeout: Duration,
}

impl IpcClient {
    /// False after cancellation, transport failure, or an invalid response frame.
    pub fn is_usable(&self) -> bool {
        #[cfg(windows)]
        {
            self.pipe.is_some()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    pub fn with_timeout(mut self, timeout_dur: Duration) -> Self {
        self.request_timeout = timeout_dur;
        self
    }

    pub async fn send_request(
        &mut self,
        request: ServiceRequest,
    ) -> Result<ServiceResponse, CoreError> {
        let dur = self.request_timeout;
        self.send_request_with_timeout(request, dur).await
    }

    pub async fn send_request_with_timeout(
        &mut self,
        request: ServiceRequest,
        timeout_dur: Duration,
    ) -> Result<ServiceResponse, CoreError> {
        #[cfg(windows)]
        {
            let req_id = RequestId::new();
            let envelope = Envelope::new(req_id, MessagePayload::Request(request));
            // Keep ownership in the future so cancellation also discards a partial exchange.
            let mut pipe = self.pipe.take().ok_or_else(|| {
                CoreError::new(ErrorCode::TransportDisconnected, "IPC connection is closed")
                    .with_request_id(req_id)
            })?;
            let mut reusable = false;
            let fut = async {
                if let Err(err) = write_frame(&mut pipe, &envelope).await {
                    // Serialization/size rejection happens before any bytes are written.
                    reusable = matches!(err.code, ErrorCode::TooLarge | ErrorCode::Internal);
                    return Err(err);
                }
                let response = read_frame(&mut pipe).await?.ok_or_else(|| {
                    CoreError::new(
                        ErrorCode::TransportDisconnected,
                        "daemon closed connection before replying",
                    )
                    .with_request_id(req_id)
                })?;
                if response.request_id != req_id {
                    return Err(CoreError::new(
                        ErrorCode::ProtocolMismatch,
                        "IPC response request ID does not match the current request",
                    ));
                }
                if response.protocol_version != PROTOCOL_MAJOR_VERSION {
                    return Err(CoreError::new(
                        ErrorCode::ProtocolMismatch,
                        format!(
                            "protocol version mismatch: client={} daemon={}",
                            PROTOCOL_MAJOR_VERSION, response.protocol_version
                        ),
                    )
                    .with_request_id(req_id));
                }
                match response.payload {
                    MessagePayload::Response(resp) => {
                        reusable = true;
                        Ok(resp)
                    }
                    MessagePayload::Error(err) => {
                        reusable = true;
                        Err(err)
                    }
                    _ => Err(CoreError::new(
                        ErrorCode::ProtocolMismatch,
                        "unexpected IPC response payload",
                    )
                    .with_request_id(req_id)),
                }
            };

            let result = timeout(timeout_dur, fut).await.unwrap_or_else(|_| {
                Err(CoreError::new(
                    ErrorCode::Busy,
                    format!("IPC request timed out after {timeout_dur:?}"),
                ))
            });
            if reusable {
                self.pipe = Some(pipe);
            }
            result.map_err(|err| err.with_request_id(req_id))
        }
        #[cfg(not(windows))]
        {
            let _ = (request, timeout_dur);
            Err(CoreError::new(
                ErrorCode::UnsupportedPlatform,
                "IPC transport is currently implemented for Windows named pipes only",
            ))
        }
    }

    pub async fn health(&mut self) -> Result<HealthInfo, CoreError> {
        match self.send_request(ServiceRequest::Health).await? {
            ServiceResponse::Health(info) => Ok(info),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected Health response, got {other:?}"),
            )),
        }
    }

    pub async fn get_status(&mut self) -> Result<DaemonStatus, CoreError> {
        match self.send_request(ServiceRequest::GetStatus).await? {
            ServiceResponse::Status(status) => Ok(*status),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected Status response, got {other:?}"),
            )),
        }
    }

    pub async fn get_diagnostics(&mut self) -> Result<DiagnosticsReport, CoreError> {
        match self.send_request(ServiceRequest::GetDiagnostics).await? {
            ServiceResponse::Diagnostics(diag) => Ok(*diag),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected Diagnostics response, got {other:?}"),
            )),
        }
    }

    pub async fn open_vault(&mut self, root_path: String) -> Result<VaultSummary, CoreError> {
        match self
            .send_request(ServiceRequest::OpenVault {
                root_path,
                kind: None,
                memory_scope: None,
            })
            .await?
        {
            ServiceResponse::VaultOpened(vault) => Ok(vault),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected VaultOpened response, got {other:?}"),
            )),
        }
    }

    pub async fn open_vault_with_kind(
        &mut self,
        root_path: String,
        kind: VaultKind,
        memory_scope: Option<MemoryScope>,
    ) -> Result<VaultSummary, CoreError> {
        match self
            .send_request(ServiceRequest::OpenVault {
                root_path,
                kind: Some(kind),
                memory_scope,
            })
            .await?
        {
            ServiceResponse::VaultOpened(vault) => Ok(vault),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected VaultOpened response, got {other:?}"),
            )),
        }
    }

    pub async fn create_vault(
        &mut self,
        req: CreateVaultRequest,
    ) -> Result<VaultSummary, CoreError> {
        match self.send_request(ServiceRequest::CreateVault(req)).await? {
            ServiceResponse::VaultCreated(vault) => Ok(vault),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected VaultCreated response, got {other:?}"),
            )),
        }
    }

    pub async fn remove_vault(&mut self, vault_id: VaultId) -> Result<VaultId, CoreError> {
        match self
            .send_request(ServiceRequest::RemoveVault { vault_id })
            .await?
        {
            ServiceResponse::VaultRemoved { vault_id } => Ok(vault_id),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected VaultRemoved response, got {other:?}"),
            )),
        }
    }

    pub async fn list_directory(
        &mut self,
        vault_id: VaultId,
        relative_dir: String,
        offset: usize,
        limit: usize,
    ) -> Result<DirectoryListing, CoreError> {
        match self
            .send_request(ServiceRequest::ListDirectory {
                vault_id,
                relative_dir,
                offset,
                limit,
            })
            .await?
        {
            ServiceResponse::DirectoryListed(listing) => Ok(listing),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected DirectoryListed response, got {other:?}"),
            )),
        }
    }

    pub async fn open_document(
        &mut self,
        vault_id: VaultId,
        relative_path: String,
    ) -> Result<OpenedDocument, CoreError> {
        match self
            .send_request(ServiceRequest::OpenDocument {
                vault_id,
                relative_path,
            })
            .await?
        {
            ServiceResponse::DocumentOpened(doc) => Ok(*doc),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected DocumentOpened response, got {other:?}"),
            )),
        }
    }

    pub async fn create_document(
        &mut self,
        req: CreateDocumentRequest,
    ) -> Result<OpenedDocument, CoreError> {
        match self
            .send_request(ServiceRequest::CreateDocument(req))
            .await?
        {
            ServiceResponse::DocumentCreated(doc) => Ok(*doc),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected DocumentCreated response, got {other:?}"),
            )),
        }
    }

    pub async fn save_document(
        &mut self,
        req: SaveDocumentRequest,
    ) -> Result<SaveDocumentOutcome, CoreError> {
        match self.send_request(ServiceRequest::SaveDocument(req)).await? {
            ServiceResponse::DocumentSaved(outcome) => Ok(outcome),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected DocumentSaved response, got {other:?}"),
            )),
        }
    }

    pub async fn rename_document(
        &mut self,
        req: RenameDocumentRequest,
    ) -> Result<RenameDocumentResponse, CoreError> {
        match self
            .send_request(ServiceRequest::RenameDocument(req))
            .await?
        {
            ServiceResponse::DocumentRenamed(res) => Ok(*res),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected DocumentRenamed response, got {other:?}"),
            )),
        }
    }

    pub async fn list_vault_directories(
        &mut self,
        vault_id: VaultId,
    ) -> Result<Vec<String>, CoreError> {
        match self
            .send_request(ServiceRequest::ListVaultDirectories { vault_id })
            .await?
        {
            ServiceResponse::VaultDirectoriesListed(dirs) => Ok(dirs),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected VaultDirectoriesListed response, got {other:?}"),
            )),
        }
    }

    pub async fn move_document(
        &mut self,
        req: MoveDocumentRequest,
    ) -> Result<MoveDocumentResponse, CoreError> {
        match self.send_request(ServiceRequest::MoveDocument(req)).await? {
            ServiceResponse::DocumentMoved(res) => Ok(*res),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected DocumentMoved response, got {other:?}"),
            )),
        }
    }

    pub async fn merge_documents(
        &mut self,
        req: MergeDocumentsRequest,
    ) -> Result<MergeDocumentsResponse, CoreError> {
        match self
            .send_request(ServiceRequest::MergeDocuments(req))
            .await?
        {
            ServiceResponse::DocumentsMerged(res) => Ok(*res),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected DocumentsMerged response, got {other:?}"),
            )),
        }
    }

    pub async fn list_document_history(
        &mut self,
        vault_id: VaultId,
        relative_path: String,
    ) -> Result<DocumentHistoryResponse, CoreError> {
        match self
            .send_request(ServiceRequest::ListDocumentHistory {
                vault_id,
                relative_path,
            })
            .await?
        {
            ServiceResponse::DocumentHistoryListed(res) => Ok(*res),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected DocumentHistoryListed response, got {other:?}"),
            )),
        }
    }

    pub async fn read_document_snapshot(
        &mut self,
        vault_id: VaultId,
        snapshot_id: SnapshotId,
    ) -> Result<DocumentSnapshotDetail, CoreError> {
        match self
            .send_request(ServiceRequest::ReadDocumentSnapshot {
                vault_id,
                snapshot_id,
            })
            .await?
        {
            ServiceResponse::DocumentSnapshotLoaded(res) => Ok(*res),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected DocumentSnapshotLoaded response, got {other:?}"),
            )),
        }
    }

    pub async fn create_document_snapshot(
        &mut self,
        req: CreateDocumentSnapshotRequest,
    ) -> Result<DocumentSnapshotSummary, CoreError> {
        match self
            .send_request(ServiceRequest::CreateDocumentSnapshot(req))
            .await?
        {
            ServiceResponse::DocumentSnapshotCreated(res) => Ok(res),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected DocumentSnapshotCreated response, got {other:?}"),
            )),
        }
    }

    pub async fn restore_document_snapshot(
        &mut self,
        req: RestoreDocumentSnapshotRequest,
    ) -> Result<RestoreDocumentSnapshotResponse, CoreError> {
        match self
            .send_request(ServiceRequest::RestoreDocumentSnapshot(req))
            .await?
        {
            ServiceResponse::DocumentSnapshotRestored(res) => Ok(*res),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected DocumentSnapshotRestored response, got {other:?}"),
            )),
        }
    }

    pub async fn delete_document(
        &mut self,
        req: DeleteDocumentRequest,
    ) -> Result<DeleteDocumentResponse, CoreError> {
        match self
            .send_request(ServiceRequest::DeleteDocument(req))
            .await?
        {
            ServiceResponse::DocumentDeleted(res) => Ok(res),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected DocumentDeleted response, got {other:?}"),
            )),
        }
    }

    pub async fn save_recovery_draft(
        &mut self,
        req: RecoveryDraftRequest,
    ) -> Result<RecoveryDraftSummary, CoreError> {
        match self
            .send_request(ServiceRequest::SaveRecoveryDraft(req))
            .await?
        {
            ServiceResponse::RecoveryDraftSaved(summary) => Ok(summary),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected RecoveryDraftSaved response, got {other:?}"),
            )),
        }
    }

    pub async fn check_document_state(
        &mut self,
        vault_id: VaultId,
        source_id: SourceId,
        known_revision: SourceRevision,
    ) -> Result<DocumentExternalState, CoreError> {
        match self
            .send_request(ServiceRequest::CheckDocumentState {
                vault_id,
                source_id,
                known_revision,
            })
            .await?
        {
            ServiceResponse::DocumentStateChecked(state) => Ok(state),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected DocumentStateChecked response, got {other:?}"),
            )),
        }
    }

    pub async fn list_recoveries(
        &mut self,
        vault_id: VaultId,
    ) -> Result<Vec<RecoveryDraftSummary>, CoreError> {
        match self
            .send_request(ServiceRequest::ListRecoveries { vault_id })
            .await?
        {
            ServiceResponse::RecoveriesListed(list) => Ok(list),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected RecoveriesListed response, got {other:?}"),
            )),
        }
    }

    pub async fn resolve_recoveries(
        &mut self,
        vault_id: VaultId,
        recovery_id: Option<String>,
    ) -> Result<usize, CoreError> {
        match self
            .send_request(ServiceRequest::ResolveRecoveries {
                vault_id,
                recovery_id,
            })
            .await?
        {
            ServiceResponse::RecoveriesResolved { resolved_count } => Ok(resolved_count),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected RecoveriesResolved response, got {other:?}"),
            )),
        }
    }

    pub async fn load_user_config(&mut self) -> Result<ConfigLoadOutcome, CoreError> {
        match self.send_request(ServiceRequest::LoadUserConfig).await? {
            ServiceResponse::UserConfigLoaded(outcome) => Ok(*outcome),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected UserConfigLoaded response, got {other:?}"),
            )),
        }
    }

    pub async fn save_user_config(&mut self, config: UserConfig) -> Result<(), CoreError> {
        match self
            .send_request(ServiceRequest::SaveUserConfig(Box::new(config)))
            .await?
        {
            ServiceResponse::UserConfigSaved => Ok(()),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected UserConfigSaved response, got {other:?}"),
            )),
        }
    }

    pub async fn list_vaults(&mut self) -> Result<Vec<VaultSummary>, CoreError> {
        match self.send_request(ServiceRequest::ListVaults).await? {
            ServiceResponse::VaultsListed(list) => Ok(list),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected VaultsListed response, got {other:?}"),
            )),
        }
    }

    pub async fn get_index_status(
        &mut self,
        vault_id: Option<VaultId>,
    ) -> Result<IndexStatus, CoreError> {
        match self
            .send_request(ServiceRequest::GetIndexStatus { vault_id })
            .await?
        {
            ServiceResponse::IndexStatus(st) => Ok(*st),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected IndexStatus response, got {other:?}"),
            )),
        }
    }

    pub async fn trigger_index_scan(&mut self, vault_id: VaultId) -> Result<VaultId, CoreError> {
        match self
            .send_request(ServiceRequest::TriggerIndexScan { vault_id })
            .await?
        {
            ServiceResponse::IndexScanQueued { vault_id } => Ok(vault_id),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected IndexScanQueued response, got {other:?}"),
            )),
        }
    }

    pub async fn rebuild_index(
        &mut self,
        vault_id: VaultId,
    ) -> Result<IndexRebuildReport, CoreError> {
        match self
            .send_request_with_timeout(
                ServiceRequest::RebuildIndex { vault_id },
                Duration::from_secs(300),
            )
            .await?
        {
            ServiceResponse::IndexRebuilt(report) => Ok(report),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected IndexRebuilt response, got {other:?}"),
            )),
        }
    }

    pub async fn search_notes(
        &mut self,
        req: SearchNotesRequest,
    ) -> Result<SearchNotesResponse, CoreError> {
        match self.send_request(ServiceRequest::SearchNotes(req)).await? {
            ServiceResponse::NotesSearched(resp) => Ok(resp),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected NotesSearched response, got {other:?}"),
            )),
        }
    }

    pub async fn quick_open(
        &mut self,
        req: QuickOpenRequest,
    ) -> Result<Vec<QuickOpenItem>, CoreError> {
        match self.send_request(ServiceRequest::QuickOpen(req)).await? {
            ServiceResponse::QuickOpenListed(items) => Ok(items),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected QuickOpenListed response, got {other:?}"),
            )),
        }
    }

    pub async fn list_tags(&mut self, vault_id: VaultId) -> Result<Vec<TagSummary>, CoreError> {
        match self
            .send_request(ServiceRequest::ListTags { vault_id })
            .await?
        {
            ServiceResponse::TagsListed(tags) => Ok(tags),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected TagsListed response, got {other:?}"),
            )),
        }
    }

    pub async fn get_note_metadata(
        &mut self,
        vault_id: VaultId,
        source_id: SourceId,
    ) -> Result<NoteMetadata, CoreError> {
        match self
            .send_request(ServiceRequest::GetNoteMetadata {
                vault_id,
                source_id,
            })
            .await?
        {
            ServiceResponse::NoteMetadata(meta) => Ok(*meta),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected NoteMetadata response, got {other:?}"),
            )),
        }
    }

    pub async fn get_backlinks(
        &mut self,
        vault_id: VaultId,
        source_id: SourceId,
    ) -> Result<Vec<BacklinkEntry>, CoreError> {
        match self
            .send_request(ServiceRequest::GetBacklinks {
                vault_id,
                source_id,
            })
            .await?
        {
            ServiceResponse::BacklinksListed(list) => Ok(list),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected BacklinksListed response, got {other:?}"),
            )),
        }
    }

    pub async fn resolve_link(
        &mut self,
        req: ResolveLinkRequest,
    ) -> Result<ResolvedLink, CoreError> {
        match self.send_request(ServiceRequest::ResolveLink(req)).await? {
            ServiceResponse::LinkResolved(res) => Ok(res),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected LinkResolved response, got {other:?}"),
            )),
        }
    }

    pub async fn locate_source(
        &mut self,
        req: LocateSourceRequest,
    ) -> Result<LocateSourceResponse, CoreError> {
        match self.send_request(ServiceRequest::LocateSource(req)).await? {
            ServiceResponse::SourceLocated(res) => Ok(res),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected SourceLocated response, got {other:?}"),
            )),
        }
    }

    pub async fn read_local_image(
        &mut self,
        vault_id: VaultId,
        from_relative_path: String,
        raw_target: String,
    ) -> Result<LocalImageAsset, CoreError> {
        match self
            .send_request(ServiceRequest::ReadLocalImage {
                vault_id,
                from_relative_path,
                raw_target,
            })
            .await?
        {
            ServiceResponse::LocalImageLoaded(asset) => Ok(asset),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected LocalImageLoaded response, got {other:?}"),
            )),
        }
    }

    pub async fn save_local_image(
        &mut self,
        req: SaveLocalImageRequest,
    ) -> Result<SavedLocalImage, CoreError> {
        match self
            .send_request(ServiceRequest::SaveLocalImage(req))
            .await?
        {
            ServiceResponse::LocalImageSaved(saved) => Ok(saved),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected LocalImageSaved response, got {other:?}"),
            )),
        }
    }

    pub async fn import_files(
        &mut self,
        req: ImportFilesRequest,
    ) -> Result<ImportFilesResponse, CoreError> {
        match self
            .send_request_with_timeout(ServiceRequest::ImportFiles(req), Duration::from_secs(60))
            .await?
        {
            ServiceResponse::FilesImported(res) => Ok(res),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected FilesImported response, got {other:?}"),
            )),
        }
    }

    pub async fn open_file_preview(
        &mut self,
        vault_id: VaultId,
        relative_path: String,
    ) -> Result<OpenedFilePreview, CoreError> {
        match self
            .send_request(ServiceRequest::OpenFilePreview {
                vault_id,
                relative_path,
            })
            .await?
        {
            ServiceResponse::FilePreviewOpened(preview) => Ok(*preview),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected FilePreviewOpened response, got {other:?}"),
            )),
        }
    }

    pub async fn get_vault_graph(
        &mut self,
        req: VaultGraphRequest,
    ) -> Result<VaultGraph, CoreError> {
        match self
            .send_request(ServiceRequest::GetVaultGraph(req))
            .await?
        {
            ServiceResponse::VaultGraphLoaded(graph) => Ok(*graph),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected VaultGraphLoaded response, got {other:?}"),
            )),
        }
    }

    // ── Unified Memory Storage & Partition IPC helpers ──────────────────────

    pub async fn get_memory_storage_status(&mut self) -> Result<MemoryStorageStatus, CoreError> {
        match self
            .send_request(ServiceRequest::GetMemoryStorageStatus)
            .await?
        {
            ServiceResponse::MemoryStorageStatusLoaded(status) => Ok(status),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected MemoryStorageStatusLoaded response, got {other:?}"),
            )),
        }
    }

    pub async fn configure_memory_storage(
        &mut self,
        req: ConfigureMemoryStorageRequest,
    ) -> Result<MemoryStorageStatus, CoreError> {
        match self
            .send_request(ServiceRequest::ConfigureMemoryStorage(req))
            .await?
        {
            ServiceResponse::MemoryStorageStatusLoaded(status) => Ok(status),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected MemoryStorageStatusLoaded response, got {other:?}"),
            )),
        }
    }

    pub async fn ensure_memory_partition(
        &mut self,
        req: EnsureMemoryPartitionRequest,
    ) -> Result<VaultSummary, CoreError> {
        match self
            .send_request(ServiceRequest::EnsureMemoryPartition(req))
            .await?
        {
            ServiceResponse::MemoryPartitionEnsured(vault) => Ok(vault),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected MemoryPartitionEnsured response, got {other:?}"),
            )),
        }
    }

    // ── Memory v2 IPC helpers ──────────────────────────────────────────────

    pub async fn list_projects(&mut self) -> Result<Vec<ProjectSummary>, CoreError> {
        match self.send_request(ServiceRequest::ListProjects).await? {
            ServiceResponse::ProjectsListed(list) => Ok(list),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected ProjectsListed response, got {other:?}"),
            )),
        }
    }

    pub async fn relocate_project(
        &mut self,
        req: RelocateProjectRequest,
    ) -> Result<ProjectSummary, CoreError> {
        match self
            .send_request(ServiceRequest::RelocateProject(req))
            .await?
        {
            ServiceResponse::ProjectRelocated(p) => Ok(p),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected ProjectRelocated response, got {other:?}"),
            )),
        }
    }

    pub async fn create_ai_client(
        &mut self,
        req: CreateAiClientRequest,
    ) -> Result<CreatedAiClient, CoreError> {
        match self
            .send_request(ServiceRequest::CreateAiClient(req))
            .await?
        {
            ServiceResponse::AiClientCreated(c) => Ok(*c),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected AiClientCreated response, got {other:?}"),
            )),
        }
    }

    pub async fn revoke_ai_client(
        &mut self,
        client_id: ClientId,
    ) -> Result<AiClientSummary, CoreError> {
        match self
            .send_request(ServiceRequest::RevokeAiClient { client_id })
            .await?
        {
            ServiceResponse::AiClientRevoked(c) => Ok(c),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected AiClientRevoked response, got {other:?}"),
            )),
        }
    }

    pub async fn list_ai_clients(&mut self) -> Result<Vec<AiClientSummary>, CoreError> {
        match self.send_request(ServiceRequest::ListAiClients).await? {
            ServiceResponse::AiClientsListed(list) => Ok(list),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected AiClientsListed response, got {other:?}"),
            )),
        }
    }

    pub async fn resolve_session_project(
        &mut self,
        req: ResolveSessionProjectRequest,
    ) -> Result<SessionProjectContext, CoreError> {
        match self
            .send_request(ServiceRequest::ResolveSessionProject(req))
            .await?
        {
            ServiceResponse::SessionProjectResolved(ctx) => Ok(*ctx),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected SessionProjectResolved response, got {other:?}"),
            )),
        }
    }

    pub async fn list_memories(
        &mut self,
        req: ListMemoriesRequest,
    ) -> Result<ListMemoriesResponse, CoreError> {
        match self.send_request(ServiceRequest::ListMemories(req)).await? {
            ServiceResponse::MemoriesListed(resp) => Ok(*resp),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected MemoriesListed response, got {other:?}"),
            )),
        }
    }

    pub async fn read_memory(
        &mut self,
        req: ReadMemoryRequest,
    ) -> Result<ReadMemoryResponse, CoreError> {
        match self.send_request(ServiceRequest::ReadMemory(req)).await? {
            ServiceResponse::MemoryRead(resp) => Ok(*resp),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected MemoryRead response, got {other:?}"),
            )),
        }
    }

    pub async fn remember(&mut self, req: RememberRequest) -> Result<RememberResponse, CoreError> {
        match self.send_request(ServiceRequest::Remember(req)).await? {
            ServiceResponse::MemoryRemembered(resp) => Ok(*resp),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected MemoryRemembered response, got {other:?}"),
            )),
        }
    }

    pub async fn update_memory(
        &mut self,
        req: UpdateMemoryRequest,
    ) -> Result<UpdateMemoryResponse, CoreError> {
        match self.send_request(ServiceRequest::UpdateMemory(req)).await? {
            ServiceResponse::MemoryUpdated(resp) => Ok(*resp),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected MemoryUpdated response, got {other:?}"),
            )),
        }
    }

    pub async fn forget_memory(
        &mut self,
        req: ForgetMemoryRequest,
    ) -> Result<ForgetMemoryResponse, CoreError> {
        match self.send_request(ServiceRequest::ForgetMemory(req)).await? {
            ServiceResponse::MemoryForgotten(resp) => Ok(resp),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected MemoryForgotten response, got {other:?}"),
            )),
        }
    }

    pub async fn get_memory_entry(
        &mut self,
        vault_id: VaultId,
        source_id: SourceId,
    ) -> Result<Option<MemoryEntryDetail>, CoreError> {
        match self
            .send_request(ServiceRequest::GetMemoryEntry {
                vault_id,
                source_id,
            })
            .await?
        {
            ServiceResponse::MemoryEntryLoaded(detail) => Ok(detail.map(|d| *d)),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected MemoryEntryLoaded response, got {other:?}"),
            )),
        }
    }

    pub async fn get_memory_entry_by_id(
        &mut self,
        memory_id: MemoryId,
    ) -> Result<MemoryEntryDetail, CoreError> {
        match self
            .send_request(ServiceRequest::GetMemoryEntryById { memory_id })
            .await?
        {
            ServiceResponse::MemoryEntryLoaded(Some(detail)) => Ok(*detail),
            ServiceResponse::MemoryEntryLoaded(None) => Err(CoreError::new(
                ErrorCode::NotFound,
                format!("memory entry {memory_id} not found"),
            )),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected MemoryEntryLoaded response, got {other:?}"),
            )),
        }
    }

    pub async fn list_memory_entries(
        &mut self,
        req: ListMemoryEntriesRequest,
    ) -> Result<Vec<MemoryEntrySummary>, CoreError> {
        match self
            .send_request(ServiceRequest::ListMemoryEntries(req))
            .await?
        {
            ServiceResponse::MemoryEntriesListed(list) => Ok(list),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected MemoryEntriesListed response, got {other:?}"),
            )),
        }
    }

    pub async fn set_memory_protected(
        &mut self,
        req: SetMemoryProtectedRequest,
    ) -> Result<MemoryEntrySummary, CoreError> {
        match self
            .send_request(ServiceRequest::SetMemoryProtected(req))
            .await?
        {
            ServiceResponse::MemoryProtectedUpdated(entry) => Ok(entry),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected MemoryProtectedUpdated response, got {other:?}"),
            )),
        }
    }

    pub async fn move_memory(
        &mut self,
        req: MoveMemoryRequest,
    ) -> Result<MoveMemoryResponse, CoreError> {
        match self.send_request(ServiceRequest::MoveMemory(req)).await? {
            ServiceResponse::MemoryMoved(resp) => Ok(resp),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected MemoryMoved response, got {other:?}"),
            )),
        }
    }

    pub async fn trash_memory(
        &mut self,
        memory_id: MemoryId,
    ) -> Result<MemoryEntrySummary, CoreError> {
        match self
            .send_request(ServiceRequest::TrashMemory { memory_id })
            .await?
        {
            ServiceResponse::MemoryTrashed(entry) => Ok(entry),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected MemoryTrashed response, got {other:?}"),
            )),
        }
    }

    pub async fn restore_memory(
        &mut self,
        memory_id: MemoryId,
    ) -> Result<MemoryEntrySummary, CoreError> {
        match self
            .send_request(ServiceRequest::RestoreMemory { memory_id })
            .await?
        {
            ServiceResponse::MemoryRestored(entry) => Ok(entry),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected MemoryRestored response, got {other:?}"),
            )),
        }
    }

    pub async fn purge_memory(&mut self, memory_id: MemoryId) -> Result<(), CoreError> {
        match self
            .send_request(ServiceRequest::PurgeMemory { memory_id })
            .await?
        {
            ServiceResponse::MemoryPurged { .. } => Ok(()),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected MemoryPurged response, got {other:?}"),
            )),
        }
    }

    pub async fn rollback_memory(
        &mut self,
        req: RollbackMemoryRequest,
    ) -> Result<RollbackMemoryResponse, CoreError> {
        match self
            .send_request(ServiceRequest::RollbackMemory(req))
            .await?
        {
            ServiceResponse::MemoryRolledBack(resp) => Ok(resp),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected MemoryRolledBack response, got {other:?}"),
            )),
        }
    }

    pub async fn list_memory_activities(
        &mut self,
        client_id: Option<ClientId>,
        limit: usize,
    ) -> Result<Vec<MemoryActivityEntry>, CoreError> {
        match self
            .send_request(ServiceRequest::ListMemoryActivities { client_id, limit })
            .await?
        {
            ServiceResponse::MemoryActivitiesListed(list) => Ok(list),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected MemoryActivitiesListed response, got {other:?}"),
            )),
        }
    }

    pub async fn undo_memory_activity(
        &mut self,
        activity_id: ActivityId,
    ) -> Result<UndoMemoryActivityResponse, CoreError> {
        match self
            .send_request(ServiceRequest::UndoMemoryActivity { activity_id })
            .await?
        {
            ServiceResponse::MemoryActivityUndone(resp) => Ok(resp),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected MemoryActivityUndone response, got {other:?}"),
            )),
        }
    }

    pub async fn set_tray_mode(&mut self, enabled: bool) -> Result<bool, CoreError> {
        match self
            .send_request(ServiceRequest::SetTrayMode { enabled })
            .await?
        {
            ServiceResponse::TrayModeUpdated { tray_active } => Ok(tray_active),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected TrayModeUpdated response, got {other:?}"),
            )),
        }
    }

    pub async fn shutdown_daemon(&mut self) -> Result<(), CoreError> {
        match self.send_request(ServiceRequest::ShutdownDaemon).await? {
            ServiceResponse::ShutdownScheduled => Ok(()),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected ShutdownScheduled response, got {other:?}"),
            )),
        }
    }

    pub async fn open_recovery_preview(
        &mut self,
        vault_id: VaultId,
        recovery_id: String,
    ) -> Result<OpenedFilePreview, CoreError> {
        match self
            .send_request(ServiceRequest::OpenRecoveryPreview {
                vault_id,
                recovery_id,
            })
            .await?
        {
            ServiceResponse::FilePreviewOpened(preview) => Ok(*preview),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected FilePreviewOpened response, got {other:?}"),
            )),
        }
    }

    pub async fn get_sync_status(
        &mut self,
        vault_id: VaultId,
    ) -> Result<SyncBindingStatus, CoreError> {
        match self
            .send_request(ServiceRequest::GetSyncStatus { vault_id })
            .await?
        {
            ServiceResponse::SyncStatusLoaded(status) => Ok(*status),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected SyncStatusLoaded response, got {other:?}"),
            )),
        }
    }

    pub async fn list_sync_statuses(&mut self) -> Result<Vec<SyncBindingStatus>, CoreError> {
        match self.send_request(ServiceRequest::ListSyncStatuses).await? {
            ServiceResponse::SyncStatusesListed(list) => Ok(list),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected SyncStatusesListed response, got {other:?}"),
            )),
        }
    }

    pub async fn pair_sync_vault(
        &mut self,
        req: SyncPairingRequest,
    ) -> Result<SyncBindingStatus, CoreError> {
        match self
            .send_request_with_timeout(ServiceRequest::PairSyncVault(req), Duration::from_secs(60))
            .await?
        {
            ServiceResponse::SyncVaultPaired(status) => Ok(*status),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected SyncVaultPaired response, got {other:?}"),
            )),
        }
    }

    pub async fn trigger_sync_now(
        &mut self,
        vault_id: VaultId,
    ) -> Result<SyncTriggerReport, CoreError> {
        match self
            .send_request_with_timeout(
                ServiceRequest::TriggerSyncNow { vault_id },
                Duration::from_secs(120),
            )
            .await?
        {
            ServiceResponse::SyncTriggered(report) => Ok(*report),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected SyncTriggered response, got {other:?}"),
            )),
        }
    }

    pub async fn set_sync_enabled(
        &mut self,
        req: SyncSetEnabledRequest,
    ) -> Result<SyncBindingStatus, CoreError> {
        match self
            .send_request(ServiceRequest::SetSyncEnabled(req))
            .await?
        {
            ServiceResponse::SyncStatusLoaded(status) => Ok(*status),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected SyncStatusLoaded response, got {other:?}"),
            )),
        }
    }

    pub async fn unbind_sync_vault(
        &mut self,
        req: SyncUnbindRequest,
    ) -> Result<VaultId, CoreError> {
        match self
            .send_request_with_timeout(
                ServiceRequest::UnbindSyncVault(req),
                Duration::from_secs(20),
            )
            .await?
        {
            ServiceResponse::SyncVaultUnbound { vault_id } => Ok(vault_id),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected SyncVaultUnbound response, got {other:?}"),
            )),
        }
    }

    pub async fn inspect_attachment_governance(
        &mut self,
        vault_id: VaultId,
    ) -> Result<AttachmentGovernanceReport, CoreError> {
        self.inspect_attachment_governance_filtered(
            vault_id,
            AttachmentGovernanceFilter::All,
            AttachmentGovernanceSort::SizeDesc,
            None,
        )
        .await
    }

    pub async fn inspect_attachment_governance_filtered(
        &mut self,
        vault_id: VaultId,
        filter: AttachmentGovernanceFilter,
        sort: AttachmentGovernanceSort,
        limit: Option<usize>,
    ) -> Result<AttachmentGovernanceReport, CoreError> {
        match self
            .send_request_with_timeout(
                ServiceRequest::InspectAttachmentGovernance {
                    vault_id,
                    filter,
                    sort,
                    limit,
                },
                Duration::from_secs(30),
            )
            .await?
        {
            ServiceResponse::AttachmentGovernanceLoaded(report) => Ok(*report),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected AttachmentGovernanceLoaded response, got {other:?}"),
            )),
        }
    }

    pub async fn capture_quick_note(
        &mut self,
        req: CaptureQuickNoteRequest,
    ) -> Result<CaptureQuickNoteResponse, CoreError> {
        match self
            .send_request_with_timeout(
                ServiceRequest::CaptureQuickNote(req),
                Duration::from_secs(30),
            )
            .await?
        {
            ServiceResponse::QuickNoteCaptured(resp) => Ok(*resp),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected QuickNoteCaptured response, got {other:?}"),
            )),
        }
    }

    pub async fn list_inbox_notes(
        &mut self,
        req: ListInboxNotesRequest,
    ) -> Result<ListInboxNotesResponse, CoreError> {
        match self
            .send_request(ServiceRequest::ListInboxNotes(req))
            .await?
        {
            ServiceResponse::InboxNotesListed(resp) => Ok(resp),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected InboxNotesListed response, got {other:?}"),
            )),
        }
    }

    pub async fn take_pending_desktop_intent(
        &mut self,
    ) -> Result<Option<DesktopUiIntent>, CoreError> {
        match self
            .send_request(ServiceRequest::TakePendingDesktopIntent)
            .await?
        {
            ServiceResponse::PendingDesktopIntent(intent) => Ok(intent),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected PendingDesktopIntent response, got {other:?}"),
            )),
        }
    }

    pub async fn clear_sync_cache(
        &mut self,
        vault_id: VaultId,
    ) -> Result<ClearSyncCacheResponse, CoreError> {
        match self
            .send_request(ServiceRequest::ClearSyncCache { vault_id })
            .await?
        {
            ServiceResponse::SyncCacheCleared(resp) => Ok(resp),
            other => Err(CoreError::new(
                ErrorCode::ProtocolMismatch,
                format!("expected SyncCacheCleared response, got {other:?}"),
            )),
        }
    }
}

/// Attempts to connect to an already-running daemon without spawning one.
pub async fn try_connect_existing(
    profile: &ProfilePaths,
    client_kind: ClientKind,
    client_version: &str,
) -> Result<Option<ConnectedClient>, CoreError> {
    try_connect_existing_with_client(profile, client_kind, client_version, None, None).await
}

/// Attempts to connect to an already-running daemon with optional AI client credentials.
pub async fn try_connect_existing_with_client(
    profile: &ProfilePaths,
    client_kind: ClientKind,
    client_version: &str,
    client_slug: Option<&str>,
    client_token: Option<&str>,
) -> Result<Option<ConnectedClient>, CoreError> {
    #[cfg(windows)]
    {
        match open_pipe_with_busy_retry(&profile.pipe_name, Duration::from_millis(500)).await? {
            Some(pipe) => {
                let connected =
                    perform_handshake(pipe, client_kind, client_version, client_slug, client_token)
                        .await?;
                Ok(Some(connected))
            }
            None => Ok(None),
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (
            profile,
            client_kind,
            client_version,
            client_slug,
            client_token,
        );
        Err(CoreError::new(
            ErrorCode::UnsupportedPlatform,
            "named pipe IPC is only implemented on Windows",
        ))
    }
}

/// Connects to the single-instance daemon for `profile`, starting `weftleafd` under an OS startup
/// mutex if no instance is currently running, and verifies protocol handshake + health response.
pub async fn ensure_daemon(
    profile: &ProfilePaths,
    client_kind: ClientKind,
    client_version: &str,
    startup_timeout: Duration,
) -> Result<ConnectedClient, CoreError> {
    ensure_daemon_with_client(
        profile,
        client_kind,
        client_version,
        None,
        None,
        startup_timeout,
    )
    .await
}

/// Connects to the single-instance daemon for `profile` with optional AI client credentials.
pub async fn ensure_daemon_with_client(
    profile: &ProfilePaths,
    client_kind: ClientKind,
    client_version: &str,
    client_slug: Option<&str>,
    client_token: Option<&str>,
    startup_timeout: Duration,
) -> Result<ConnectedClient, CoreError> {
    #[cfg(not(windows))]
    {
        let _ = (
            profile,
            client_kind,
            client_version,
            client_slug,
            client_token,
            startup_timeout,
        );
        Err(CoreError::new(
            ErrorCode::UnsupportedPlatform,
            "ensure_daemon is only implemented on Windows",
        ))
    }

    #[cfg(windows)]
    {
        // Fast path: daemon is already running.
        if let Some(mut connected) = try_connect_existing_with_client(
            profile,
            client_kind,
            client_version,
            client_slug,
            client_token,
        )
        .await?
        {
            connected.client.health().await?;
            return Ok(connected);
        }

        profile.ensure_dirs()?;

        // Serialize concurrent startup attempts across clients using an OS mutex.
        let startup_mutex_name = profile.startup_mutex_name.clone();
        let lock_timeout_ms = startup_timeout.as_millis().min(u32::MAX as u128) as u32;
        let _startup_guard =
            crate::win_ipc::AsyncNamedMutexGuard::lock(startup_mutex_name, lock_timeout_ms).await?;

        // Re-check after acquiring startup lock in case another client just started the daemon.
        if let Some(mut connected) = try_connect_existing_with_client(
            profile,
            client_kind,
            client_version,
            client_slug,
            client_token,
        )
        .await?
        {
            connected.client.health().await?;
            return Ok(connected);
        }

        let daemon_exe = resolve_adjacent_daemon_exe()?;
        spawn_detached_daemon(&daemon_exe, &profile.profile_dir)?;

        let deadline = Instant::now() + startup_timeout;
        let mut backoff = Duration::from_millis(25);
        let mut last_err: Option<CoreError> = None;

        while Instant::now() < deadline {
            match try_connect_existing_with_client(
                profile,
                client_kind,
                client_version,
                client_slug,
                client_token,
            )
            .await
            {
                Ok(Some(mut connected)) => match connected.client.health().await {
                    Ok(health) if health.ok => return Ok(connected),
                    Ok(_) => {
                        last_err = Some(CoreError::new(
                            ErrorCode::Busy,
                            "daemon reported unhealthy status during startup",
                        ));
                    }
                    Err(err) => last_err = Some(err),
                },
                Ok(None) => {}
                Err(err) => {
                    // Do not spin-retry an explicit PermissionDenied auth rejection!
                    if err.code == ErrorCode::PermissionDenied {
                        return Err(err);
                    }
                    last_err = Some(err);
                }
            }

            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(Duration::from_millis(150));
        }

        Err(last_err.unwrap_or_else(|| {
            CoreError::new(
                ErrorCode::TransportDisconnected,
                format!(
                    "daemon failed to become ready within {:?} (executable: {})",
                    startup_timeout,
                    daemon_exe.display()
                ),
            )
        }))
    }
}

#[cfg(windows)]
async fn open_pipe_with_busy_retry(
    pipe_name: &str,
    busy_budget: Duration,
) -> Result<Option<NamedPipeClient>, CoreError> {
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY};

    let deadline = Instant::now() + busy_budget;
    loop {
        match ClientOptions::new().open(pipe_name) {
            Ok(client) => return Ok(Some(client)),
            Err(err) if err.raw_os_error() == Some(ERROR_FILE_NOT_FOUND as i32) => {
                return Ok(None);
            }
            Err(err) if err.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => {
                if Instant::now() >= deadline {
                    return Err(CoreError::new(
                        ErrorCode::Busy,
                        "daemon named pipe stayed busy while connecting",
                    ));
                }
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
            Err(err) => {
                return Err(CoreError::new(
                    ErrorCode::TransportDisconnected,
                    format!("failed to connect to daemon named pipe: {err}"),
                ));
            }
        }
    }
}

#[cfg(windows)]
async fn perform_handshake(
    mut pipe: NamedPipeClient,
    client_kind: ClientKind,
    client_version: &str,
    client_slug: Option<&str>,
    client_token: Option<&str>,
) -> Result<ConnectedClient, CoreError> {
    let req_id = RequestId::new();
    let req = Envelope::new(
        req_id,
        MessagePayload::HandshakeRequest(HandshakeRequest {
            client_kind,
            client_version: client_version.to_string(),
            client_slug: client_slug.map(ToString::to_string),
            client_token: client_token.map(ToString::to_string),
            client_pid: Some(std::process::id()),
        }),
    );

    timeout(DEFAULT_REQUEST_TIMEOUT, write_frame(&mut pipe, &req))
        .await
        .map_err(|_| CoreError::new(ErrorCode::Busy, "handshake write timed out"))??;

    let resp = timeout(DEFAULT_REQUEST_TIMEOUT, read_frame(&mut pipe))
        .await
        .map_err(|_| CoreError::new(ErrorCode::Busy, "handshake read timed out"))??
        .ok_or_else(|| {
            CoreError::new(
                ErrorCode::TransportDisconnected,
                "daemon closed connection during handshake",
            )
        })?;

    if resp.request_id != req_id {
        return Err(CoreError::new(
            ErrorCode::ProtocolMismatch,
            "handshake response request ID does not match the current request",
        )
        .with_request_id(req_id));
    }

    if resp.protocol_version != PROTOCOL_MAJOR_VERSION {
        return Err(CoreError::new(
            ErrorCode::ProtocolMismatch,
            format!(
                "incompatible daemon protocol version: client={} daemon={}",
                PROTOCOL_MAJOR_VERSION, resp.protocol_version
            ),
        ));
    }

    match resp.payload {
        MessagePayload::HandshakeResponse(handshake) => Ok(ConnectedClient {
            client: IpcClient {
                pipe: Some(pipe),
                request_timeout: DEFAULT_REQUEST_TIMEOUT,
            },
            handshake,
        }),
        MessagePayload::Error(err) => Err(err),
        other => Err(CoreError::new(
            ErrorCode::ProtocolMismatch,
            format!("unexpected handshake reply: {other:?}"),
        )),
    }
}

#[cfg(windows)]
fn resolve_adjacent_daemon_exe() -> Result<PathBuf, CoreError> {
    let current = std::env::current_exe().map_err(|err| {
        CoreError::new(
            ErrorCode::Internal,
            format!("failed to determine current executable path: {err}"),
        )
    })?;
    let dir = current.parent().ok_or_else(|| {
        CoreError::new(
            ErrorCode::Internal,
            "current executable has no parent directory",
        )
    })?;

    let direct = dir.join("weftleafd.exe");
    if direct.is_file() {
        return Ok(direct);
    }

    // When running integration tests (`target/debug/deps/*.exe`), check parent (`target/debug/`).
    if let Some(parent_dir) = dir.parent() {
        let parent_candidate = parent_dir.join("weftleafd.exe");
        if parent_candidate.is_file() {
            return Ok(parent_candidate);
        }
    }

    Err(CoreError::new(
        ErrorCode::NotFound,
        format!(
            "adjacent daemon executable not found at {}; build the full workspace first",
            direct.display()
        ),
    ))
}

#[cfg(windows)]
fn spawn_detached_daemon(
    daemon_exe: &std::path::Path,
    profile_dir: &std::path::Path,
) -> Result<(), CoreError> {
    let args = vec![
        "--profile-dir".to_string(),
        profile_dir.to_string_lossy().into_owned(),
    ];
    let (pid, broke_away) = crate::win_ipc::spawn_detached_no_inherit(daemon_exe, &args)?;
    if broke_away {
        debug!(
            pid,
            "spawned weftleafd with bInheritHandles=FALSE and job breakaway"
        );
    } else {
        warn!(
            pid,
            "spawned weftleafd with bInheritHandles=FALSE (parent job object denied breakaway)"
        );
    }
    Ok(())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;
    use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};

    async fn connected_pair() -> (IpcClient, NamedPipeServer) {
        let name = format!(r"\\.\pipe\weftleaf-client-test-{}", RequestId::new());
        let server = ServerOptions::new()
            .first_pipe_instance(true)
            .create(&name)
            .unwrap();
        let pipe = ClientOptions::new().open(&name).unwrap();
        server.connect().await.unwrap();
        (
            IpcClient {
                pipe: Some(pipe),
                request_timeout: Duration::from_secs(1),
            },
            server,
        )
    }

    #[tokio::test]
    async fn mismatched_response_and_error_ids_close_connection() {
        for payload in [
            MessagePayload::Response(ServiceResponse::VaultsListed(vec![])),
            MessagePayload::Error(CoreError::new(ErrorCode::Busy, "busy")),
        ] {
            let (mut client, mut server) = connected_pair().await;
            let (result, request_id) =
                tokio::join!(client.send_request(ServiceRequest::ListVaults), async {
                    let request = read_frame(&mut server).await.unwrap().unwrap();
                    write_frame(&mut server, &Envelope::new(RequestId::new(), payload))
                        .await
                        .unwrap();
                    request.request_id
                });
            let err = result.unwrap_err();
            assert_eq!(err.code, ErrorCode::ProtocolMismatch);
            assert_eq!(err.request_id, Some(request_id));
            assert!(!client.is_usable());
            assert_eq!(
                client
                    .send_request(ServiceRequest::ListVaults)
                    .await
                    .unwrap_err()
                    .code,
                ErrorCode::TransportDisconnected,
            );
        }
    }

    #[tokio::test]
    async fn timed_out_partial_frame_cannot_reach_next_request() {
        let (mut client, mut server) = connected_pair().await;
        let (result, ()) = tokio::join!(
            client.send_request_with_timeout(ServiceRequest::ListVaults, Duration::from_millis(30)),
            async {
                read_frame(&mut server).await.unwrap().unwrap();
                server.write_all(&[20, 0]).await.unwrap();
            }
        );
        assert_eq!(result.unwrap_err().code, ErrorCode::Busy);
        assert!(!client.is_usable());
        assert_eq!(
            client
                .send_request(ServiceRequest::ListVaults)
                .await
                .unwrap_err()
                .code,
            ErrorCode::TransportDisconnected,
        );
        assert!(read_frame(&mut server).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn cancelling_request_closes_connection() {
        let (mut client, mut server) = connected_pair().await;
        let mut pending = Box::pin(client.send_request(ServiceRequest::ListVaults));
        tokio::select! {
            result = &mut pending => panic!("request unexpectedly completed: {result:?}"),
            request = read_frame(&mut server) => { request.unwrap().unwrap(); }
        }
        drop(pending);
        assert!(!client.is_usable());
        assert!(read_frame(&mut server).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn matching_daemon_error_preserves_connection() {
        let (mut client, mut server) = connected_pair().await;
        for payload in [
            MessagePayload::Error(CoreError::new(ErrorCode::Busy, "daemon busy")),
            MessagePayload::Response(ServiceResponse::VaultsListed(vec![])),
        ] {
            let expected = payload.clone();
            let (result, ()) =
                tokio::join!(client.send_request(ServiceRequest::ListVaults), async {
                    let request = read_frame(&mut server).await.unwrap().unwrap();
                    write_frame(&mut server, &Envelope::new(request.request_id, payload))
                        .await
                        .unwrap();
                });
            match expected {
                MessagePayload::Error(_) => assert_eq!(result.unwrap_err().code, ErrorCode::Busy),
                MessagePayload::Response(response) => assert_eq!(result.unwrap(), response),
                _ => unreachable!(),
            }
            assert!(client.is_usable());
        }
    }

    #[tokio::test]
    async fn invalid_frames_close_connection() {
        for (bytes, code) in [
            (0u32.to_le_bytes().to_vec(), ErrorCode::ProtocolMismatch),
            (
                ((crate::MAX_FRAME_BYTES + 1) as u32).to_le_bytes().to_vec(),
                ErrorCode::TooLarge,
            ),
            (vec![1, 0, 0, 0, b'{'], ErrorCode::ProtocolMismatch),
        ] {
            let (mut client, mut server) = connected_pair().await;
            let (result, ()) =
                tokio::join!(client.send_request(ServiceRequest::ListVaults), async {
                    read_frame(&mut server).await.unwrap().unwrap();
                    server.write_all(&bytes).await.unwrap();
                });
            assert_eq!(result.unwrap_err().code, code);
            assert!(!client.is_usable());
        }
    }

    #[tokio::test]
    async fn handshake_rejects_wrong_request_id() {
        let (mut client, mut server) = connected_pair().await;
        let (result, ()) = tokio::join!(
            perform_handshake(
                client.pipe.take().unwrap(),
                ClientKind::Desktop,
                "test",
                None,
                None
            ),
            async {
                read_frame(&mut server).await.unwrap().unwrap();
                let payload = MessagePayload::Error(CoreError::new(ErrorCode::Busy, "busy"));
                write_frame(&mut server, &Envelope::new(RequestId::new(), payload))
                    .await
                    .unwrap();
            }
        );
        assert!(matches!(result, Err(err) if err.code == ErrorCode::ProtocolMismatch));
    }

    #[tokio::test]
    async fn oversized_request_is_rejected_before_sending() {
        let (mut client, mut server) = connected_pair().await;
        let err = client
            .send_request(ServiceRequest::OpenVault {
                root_path: "x".repeat(crate::MAX_FRAME_BYTES),
                kind: None,
                memory_scope: None,
            })
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::TooLarge);
        assert!(client.is_usable());
        let (result, ()) = tokio::join!(client.send_request(ServiceRequest::ListVaults), async {
            let request = read_frame(&mut server).await.unwrap().unwrap();
            assert_eq!(
                request.payload,
                MessagePayload::Request(ServiceRequest::ListVaults)
            );
            write_frame(
                &mut server,
                &Envelope::new(
                    request.request_id,
                    MessagePayload::Response(ServiceResponse::VaultsListed(vec![])),
                ),
            )
            .await
            .unwrap();
        });
        assert_eq!(result.unwrap(), ServiceResponse::VaultsListed(vec![]));
    }
}

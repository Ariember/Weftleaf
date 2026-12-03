use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{mpsc, oneshot};
use tracing::{info, warn};
use weftleaf_core::{
    ConfigLoadOutcome, CoreError, CreateDocumentRequest, DaemonStatus, DirectoryListing,
    DocumentExternalState, ErrorCode, OpenedDocument, RecoveryDraftRequest, RecoveryDraftSummary,
    SaveDocumentOutcome, SaveDocumentRequest, SourceId, SourceRevision, UserConfig, VaultId,
    VaultSummary,
};
use weftleaf_protocol::{
    ClientKind, ConnectedClient, HandshakeResponse, ProfilePaths, ServiceRequest, ServiceResponse,
    ensure_daemon,
};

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
        request: ServiceRequest,
        reply: oneshot::Sender<Result<ServiceResponse, CoreError>>,
    },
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
                                    send_request_with_reconnect(&profile, &mut conn, request).await;
                                let _ = reply.send(res);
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
                request,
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
            .await_call(ServiceRequest::OpenVault { root_path })
            .await?
        {
            ServiceResponse::VaultOpened(vault) => Ok(vault),
            other => Err(protocol_mismatch("VaultOpened", other)),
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

    pub async fn load_user_config(&self) -> Result<ConfigLoadOutcome, CoreError> {
        match self.await_call(ServiceRequest::LoadUserConfig).await? {
            ServiceResponse::UserConfigLoaded(outcome) => Ok(outcome),
            other => Err(protocol_mismatch("UserConfigLoaded", other)),
        }
    }

    pub async fn save_user_config(&self, config: UserConfig) -> Result<(), CoreError> {
        match self
            .await_call(ServiceRequest::SaveUserConfig(config))
            .await?
        {
            ServiceResponse::UserConfigSaved => Ok(()),
            other => Err(protocol_mismatch("UserConfigSaved", other)),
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

async fn send_request_with_reconnect(
    profile: &ProfilePaths,
    conn: &mut Option<ConnectedClient>,
    request: ServiceRequest,
) -> Result<ServiceResponse, CoreError> {
    let active = ensure_connected(profile, conn).await?;
    match active.client.send_request(request.clone()).await {
        Ok(resp) => Ok(resp),
        Err(err) if err.code == ErrorCode::TransportDisconnected => {
            warn!(error = %err, "IPC disconnected; reconnecting and retrying request");
            *conn = None;
            let reconnected = ensure_connected(profile, conn).await?;
            reconnected.client.send_request(request).await
        }
        Err(err) => Err(err),
    }
}

async fn fetch_status_with_reconnect(
    profile: &ProfilePaths,
    conn: &mut Option<ConnectedClient>,
    request_seq: u64,
) -> DaemonSnapshot {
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

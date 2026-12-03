use std::fs::OpenOptions;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use clap::Parser;
use tokio::sync::{Notify, watch};
use tokio::time::timeout;
use tracing::{error, info, warn};
use weftleaf_core::{
    CoreError, DaemonInstanceId, DaemonStatus, DiagnosticsReport, ErrorCode, HealthInfo,
    IndexState, VaultStoragePort,
};
use weftleaf_protocol::{
    Envelope, HandshakeResponse, MessagePayload, PROTOCOL_MAJOR_VERSION, ProfilePaths,
    ServiceRequest, ServiceResponse, read_frame, write_frame,
};
use weftleaf_storage::LocalVaultStorage;

const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Parser)]
#[command(
    name = "weftleafd",
    version,
    about = "Weftleaf single-instance local background daemon"
)]
struct Args {
    /// Isolated profile directory for configuration, state, and IPC identity.
    #[arg(long)]
    profile_dir: Option<PathBuf>,

    /// Idle timeout in seconds before shutting down when no clients are connected (0 disables auto-exit).
    #[arg(long, default_value_t = 60)]
    idle_timeout_secs: u64,
}

struct DaemonState {
    instance_id: DaemonInstanceId,
    started_at: Instant,
    profile: ProfilePaths,
    storage: Arc<dyn VaultStoragePort>,
    idle_timeout_secs: u64,
    active_clients: AtomicU32,
    pending_operations: AtomicU32,
    activity_notify: Notify,
}

impl DaemonState {
    fn new(
        profile: ProfilePaths,
        storage: Arc<dyn VaultStoragePort>,
        idle_timeout_secs: u64,
    ) -> Self {
        Self {
            instance_id: DaemonInstanceId::new(),
            started_at: Instant::now(),
            profile,
            storage,
            idle_timeout_secs,
            active_clients: AtomicU32::new(0),
            pending_operations: AtomicU32::new(0),
            activity_notify: Notify::new(),
        }
    }

    fn health(&self) -> HealthInfo {
        HealthInfo {
            ok: true,
            daemon_instance_id: self.instance_id,
            version: env!("CARGO_PKG_VERSION").to_string(),
            protocol_version: PROTOCOL_MAJOR_VERSION,
            pid: std::process::id(),
        }
    }

    fn status(&self) -> DaemonStatus {
        DaemonStatus {
            daemon_instance_id: self.instance_id,
            version: env!("CARGO_PKG_VERSION").to_string(),
            protocol_version: PROTOCOL_MAJOR_VERSION,
            pid: std::process::id(),
            profile_dir: self.profile.profile_dir.to_string_lossy().into_owned(),
            uptime_secs: self.started_at.elapsed().as_secs(),
            active_clients: self.active_clients.load(Ordering::SeqCst),
            pending_operations: self.pending_operations.load(Ordering::SeqCst),
            idle_shutdown_secs: self.idle_timeout_secs,
            // Derived FTS5/link index is wired in Phase S2.3; honestly report Unavailable until active.
            index_state: IndexState::Unavailable,
            index_generation: 0,
            indexed_sources: 0,
            pending_index_jobs: 0,
        }
    }

    fn diagnostics(&self) -> DiagnosticsReport {
        let mut warnings = self.storage.startup_warnings();
        if let Ok(cfg) = self.storage.load_user_config()
            && !cfg.unknown_keys.is_empty()
        {
            warnings.push(format!(
                "config.toml contains unrecognized keys: {}",
                cfg.unknown_keys.join(", ")
            ));
        }

        DiagnosticsReport {
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            protocol_version: PROTOCOL_MAJOR_VERSION,
            platform: std::env::consts::OS.to_string(),
            arch: std::env::consts::ARCH.to_string(),
            profile_dir: self.profile.profile_dir.to_string_lossy().into_owned(),
            pipe_name: self.profile.pipe_name.clone(),
            daemon_connected: true,
            daemon_status: Some(self.status()),
            state_db_schema_version: Some(self.storage.state_db_schema_version()),
            index_db_schema_version: None,
            index_generation: None,
            index_state: Some(IndexState::Unavailable),
            recoverable_warnings: warnings,
        }
    }
}

struct ClientGuard {
    state: Arc<DaemonState>,
}

impl ClientGuard {
    fn enter(state: Arc<DaemonState>) -> Self {
        let count = state.active_clients.fetch_add(1, Ordering::SeqCst) + 1;
        state.activity_notify.notify_waiters();
        info!(active_clients = count, "IPC client connected");
        Self { state }
    }
}

impl Drop for ClientGuard {
    fn drop(&mut self) {
        let prev = self.state.active_clients.fetch_sub(1, Ordering::SeqCst);
        self.state.activity_notify.notify_waiters();
        info!(
            active_clients = prev.saturating_sub(1),
            "IPC client disconnected"
        );
    }
}

struct PendingOpGuard {
    state: Arc<DaemonState>,
}

impl PendingOpGuard {
    fn enter(state: Arc<DaemonState>) -> Self {
        state.pending_operations.fetch_add(1, Ordering::SeqCst);
        state.activity_notify.notify_waiters();
        Self { state }
    }
}

impl Drop for PendingOpGuard {
    fn drop(&mut self) {
        self.state.pending_operations.fetch_sub(1, Ordering::SeqCst);
        self.state.activity_notify.notify_waiters();
    }
}

fn init_logging(profile: &ProfilePaths) {
    let log_path = profile.logs_dir.join("weftleafd.log");
    if let Ok(meta) = std::fs::metadata(&log_path)
        && meta.len() > MAX_LOG_BYTES
    {
        let backup = profile.logs_dir.join("weftleafd.log.1");
        let _ = std::fs::remove_file(&backup);
        let _ = std::fs::rename(&log_path, &backup);
    }

    let file = OpenOptions::new().create(true).append(true).open(&log_path);
    match file {
        Ok(log_file) => {
            let _ = tracing_subscriber::fmt()
                .with_env_filter(
                    tracing_subscriber::EnvFilter::try_from_default_env()
                        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
                )
                .with_ansi(false)
                .with_writer(std::sync::Mutex::new(log_file))
                .try_init();
        }
        Err(_) => {
            let _ = tracing_subscriber::fmt()
                .with_env_filter(tracing_subscriber::EnvFilter::new("info"))
                .with_ansi(false)
                .with_writer(std::io::stderr)
                .try_init();
        }
    }
}

fn main() -> std::process::ExitCode {
    let args = Args::parse();
    let profile = match ProfilePaths::resolve(args.profile_dir.as_deref()) {
        Ok(p) => p,
        Err(err) => {
            eprintln!("weftleafd: failed to resolve profile directory: {err}");
            return std::process::ExitCode::FAILURE;
        }
    };
    if let Err(err) = profile.ensure_dirs() {
        eprintln!("weftleafd: failed to prepare profile directories: {err}");
        return std::process::ExitCode::FAILURE;
    }

    init_logging(&profile);

    #[cfg(not(windows))]
    {
        error!("weftleafd named-pipe server is currently implemented for Windows only");
        return std::process::ExitCode::FAILURE;
    }

    #[cfg(windows)]
    {
        let _single_instance = match weftleaf_protocol::win_ipc::SingleInstanceGuard::try_acquire(
            &profile.daemon_mutex_name,
        ) {
            Ok(Some(guard)) => guard,
            Ok(None) => {
                info!(
                    mutex = %profile.daemon_mutex_name,
                    "another weftleafd instance already owns this profile; exiting cleanly"
                );
                return std::process::ExitCode::SUCCESS;
            }
            Err(err) => {
                error!(error = %err, "failed to acquire single-instance mutex");
                return std::process::ExitCode::FAILURE;
            }
        };

        let storage: Arc<dyn VaultStoragePort> =
            match LocalVaultStorage::open(&profile.state_db_path, profile.config_path.clone()) {
                Ok(s) => Arc::new(s),
                Err(err) => {
                    error!(error = %err, "failed to initialize persistent state storage");
                    return std::process::ExitCode::FAILURE;
                }
            };

        let _ = std::fs::write(&profile.pid_file_path, format!("{}\n", std::process::id()));

        let runtime = match tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .max_blocking_threads(4)
            .thread_name("weftleafd-worker")
            .enable_all()
            .build()
        {
            Ok(rt) => rt,
            Err(err) => {
                error!(error = %err, "failed to build bounded Tokio runtime");
                return std::process::ExitCode::FAILURE;
            }
        };

        let state = Arc::new(DaemonState::new(
            profile.clone(),
            storage,
            args.idle_timeout_secs,
        ));
        let exit_result = runtime.block_on(run_windows_server(Arc::clone(&state)));

        let _ = std::fs::remove_file(&profile.pid_file_path);

        match exit_result {
            Ok(()) => {
                info!("weftleafd exited cleanly");
                std::process::ExitCode::SUCCESS
            }
            Err(err) => {
                error!(error = %err, "weftleafd terminated with error");
                std::process::ExitCode::FAILURE
            }
        }
    }
}

#[cfg(windows)]
fn create_pipe_instance(
    pipe_name: &str,
    first_instance: bool,
) -> Result<tokio::net::windows::named_pipe::NamedPipeServer, CoreError> {
    use tokio::net::windows::named_pipe::ServerOptions;
    use weftleaf_protocol::win_ipc::CurrentUserSecurity;

    let mut security = CurrentUserSecurity::new()?;
    let mut opts = ServerOptions::new();
    opts.first_pipe_instance(first_instance)
        .reject_remote_clients(true);

    // SAFETY: `security` holds a valid Win32 SECURITY_ATTRIBUTES struct for the duration of this call.
    unsafe {
        opts.create_with_security_attributes_raw(
            pipe_name,
            security.as_security_attributes_mut().cast(),
        )
    }
    .map_err(|err| {
        CoreError::new(
            ErrorCode::PermissionDenied,
            format!("failed to create named pipe server {pipe_name}: {err}"),
        )
    })
}

#[cfg(windows)]
async fn run_windows_server(state: Arc<DaemonState>) -> Result<(), CoreError> {
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

    info!(
        instance_id = %state.instance_id,
        pid = std::process::id(),
        pipe = %state.profile.pipe_name,
        idle_timeout_secs = state.idle_timeout_secs,
        state_db_schema = state.storage.state_db_schema_version(),
        "weftleafd starting named pipe IPC server"
    );

    if state.idle_timeout_secs > 0 {
        let idle_state = Arc::clone(&state);
        let idle_shutdown = shutdown_tx.clone();
        tokio::spawn(async move {
            let idle_dur = Duration::from_secs(idle_state.idle_timeout_secs);
            loop {
                if idle_state.active_clients.load(Ordering::SeqCst) == 0
                    && idle_state.pending_operations.load(Ordering::SeqCst) == 0
                {
                    let notified = idle_state.activity_notify.notified();
                    tokio::select! {
                        _ = notified => continue,
                        _ = tokio::time::sleep(idle_dur) => {
                            if idle_state.active_clients.load(Ordering::SeqCst) == 0
                                && idle_state.pending_operations.load(Ordering::SeqCst) == 0
                            {
                                info!(
                                    idle_secs = idle_state.idle_timeout_secs,
                                    "idle timeout reached with zero active clients; shutting down"
                                );
                                let _ = idle_shutdown.send(true);
                                break;
                            }
                        }
                    }
                } else {
                    idle_state.activity_notify.notified().await;
                }
            }
        });
    }

    let ctrl_c_shutdown = shutdown_tx.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            info!("received Ctrl+C signal; initiating graceful shutdown");
            let _ = ctrl_c_shutdown.send(true);
        }
    });

    let mut server = create_pipe_instance(&state.profile.pipe_name, true)?;

    loop {
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
            connect_res = server.connect() => {
                match connect_res {
                    Ok(()) => {
                        let connected_pipe = server;
                        server = create_pipe_instance(&state.profile.pipe_name, false)?;
                        let conn_state = Arc::clone(&state);
                        let conn_shutdown = shutdown_rx.clone();
                        tokio::spawn(async move {
                            handle_connection(connected_pipe, conn_state, conn_shutdown).await;
                        });
                    }
                    Err(err) => {
                        warn!(error = %err, "named pipe accept error; recreating instance");
                        server = create_pipe_instance(&state.profile.pipe_name, false)?;
                    }
                }
            }
        }
    }

    Ok(())
}

#[cfg(windows)]
async fn handle_connection(
    mut pipe: tokio::net::windows::named_pipe::NamedPipeServer,
    state: Arc<DaemonState>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let first_frame = match timeout(HANDSHAKE_TIMEOUT, read_frame(&mut pipe)).await {
        Ok(Ok(Some(frame))) => frame,
        Ok(Ok(None)) => return,
        Ok(Err(err)) => {
            warn!(error = %err, "failed to read handshake frame");
            let _ = write_frame(
                &mut pipe,
                &Envelope::new(weftleaf_core::RequestId::new(), MessagePayload::Error(err)),
            )
            .await;
            return;
        }
        Err(_) => {
            warn!("handshake timed out");
            return;
        }
    };

    if first_frame.protocol_version != PROTOCOL_MAJOR_VERSION {
        let err = CoreError::new(
            ErrorCode::ProtocolMismatch,
            format!(
                "unsupported protocol version {}; daemon requires {}",
                first_frame.protocol_version, PROTOCOL_MAJOR_VERSION
            ),
        )
        .with_request_id(first_frame.request_id);
        let _ = write_frame(
            &mut pipe,
            &Envelope::new(first_frame.request_id, MessagePayload::Error(err)),
        )
        .await;
        return;
    }

    match first_frame.payload {
        MessagePayload::HandshakeRequest(hs) => {
            info!(
                client_kind = ?hs.client_kind,
                client_version = %hs.client_version,
                request_id = %first_frame.request_id,
                "IPC handshake accepted"
            );
            let reply = Envelope::new(
                first_frame.request_id,
                MessagePayload::HandshakeResponse(HandshakeResponse {
                    daemon_instance_id: state.instance_id,
                    daemon_version: env!("CARGO_PKG_VERSION").to_string(),
                    protocol_version: PROTOCOL_MAJOR_VERSION,
                    capabilities: vec![
                        "health".to_string(),
                        "status".to_string(),
                        "diagnostics".to_string(),
                        "vault".to_string(),
                        "documents".to_string(),
                        "recovery".to_string(),
                        "config".to_string(),
                    ],
                }),
            );
            if let Err(err) = write_frame(&mut pipe, &reply).await {
                warn!(error = %err, "failed to write handshake response");
                return;
            }
        }
        _ => {
            let err = CoreError::new(
                ErrorCode::ProtocolMismatch,
                "first IPC message must be handshake_request",
            )
            .with_request_id(first_frame.request_id);
            let _ = write_frame(
                &mut pipe,
                &Envelope::new(first_frame.request_id, MessagePayload::Error(err)),
            )
            .await;
            return;
        }
    }

    let _client_guard = ClientGuard::enter(Arc::clone(&state));

    loop {
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
            frame_res = read_frame(&mut pipe) => {
                match frame_res {
                    Ok(Some(frame)) => {
                        let response = handle_envelope(Arc::clone(&state), frame).await;
                        if let Err(err) = write_frame(&mut pipe, &response).await {
                            warn!(error = %err, "failed to send IPC response");
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(err) => {
                        warn!(error = %err, "IPC read error");
                        let _ = write_frame(
                            &mut pipe,
                            &Envelope::new(weftleaf_core::RequestId::new(), MessagePayload::Error(err)),
                        ).await;
                        break;
                    }
                }
            }
        }
    }
}

async fn handle_envelope(state: Arc<DaemonState>, frame: Envelope) -> Envelope {
    let request_id = frame.request_id;
    if frame.protocol_version != PROTOCOL_MAJOR_VERSION {
        return Envelope::new(
            request_id,
            MessagePayload::Error(
                CoreError::new(
                    ErrorCode::ProtocolMismatch,
                    format!(
                        "protocol version mismatch: got {}, expected {}",
                        frame.protocol_version, PROTOCOL_MAJOR_VERSION
                    ),
                )
                .with_request_id(request_id),
            ),
        );
    }

    let req = match frame.payload {
        MessagePayload::Request(req) => req,
        other => {
            return Envelope::new(
                request_id,
                MessagePayload::Error(
                    CoreError::new(
                        ErrorCode::ProtocolMismatch,
                        format!("unexpected message payload after handshake: {other:?}"),
                    )
                    .with_request_id(request_id),
                ),
            );
        }
    };

    // Fast in-memory requests stay off the blocking thread pool.
    match req {
        ServiceRequest::Health => {
            return Envelope::new(
                request_id,
                MessagePayload::Response(ServiceResponse::Health(state.health())),
            );
        }
        ServiceRequest::GetStatus => {
            return Envelope::new(
                request_id,
                MessagePayload::Response(ServiceResponse::Status(Box::new(state.status()))),
            );
        }
        _ => {}
    }

    // All filesystem & SQLite work executes on bounded blocking threads under a pending-op guard.
    let _op_guard = PendingOpGuard::enter(Arc::clone(&state));
    let state_for_blocking = Arc::clone(&state);
    let outcome =
        tokio::task::spawn_blocking(move || dispatch_storage_request(&state_for_blocking, req))
            .await
            .map_err(|err| {
                CoreError::new(
                    ErrorCode::Internal,
                    format!("storage worker task failed: {err}"),
                )
                .with_request_id(request_id)
            })
            .and_then(|res| res.map_err(|err| err.with_request_id(request_id)));

    match outcome {
        Ok(resp) => Envelope::new(request_id, MessagePayload::Response(resp)),
        Err(err) => Envelope::new(request_id, MessagePayload::Error(err)),
    }
}

fn dispatch_storage_request(
    state: &DaemonState,
    req: ServiceRequest,
) -> Result<ServiceResponse, CoreError> {
    let storage = state.storage.as_ref();
    match req {
        ServiceRequest::GetDiagnostics => {
            Ok(ServiceResponse::Diagnostics(Box::new(state.diagnostics())))
        }
        ServiceRequest::OpenVault { root_path } => {
            let summary = storage.open_vault(std::path::Path::new(&root_path))?;
            Ok(ServiceResponse::VaultOpened(summary))
        }
        ServiceRequest::ListDirectory {
            vault_id,
            relative_dir,
            offset,
            limit,
        } => {
            let listing = storage.list_directory(vault_id, &relative_dir, offset, limit)?;
            Ok(ServiceResponse::DirectoryListed(listing))
        }
        ServiceRequest::OpenDocument {
            vault_id,
            relative_path,
        } => {
            let doc = storage.open_document(vault_id, &relative_path)?;
            Ok(ServiceResponse::DocumentOpened(Box::new(doc)))
        }
        ServiceRequest::CreateDocument(create_req) => {
            let doc = storage.create_document(create_req)?;
            Ok(ServiceResponse::DocumentCreated(Box::new(doc)))
        }
        ServiceRequest::SaveDocument(save_req) => {
            let outcome = storage.save_document(save_req)?;
            Ok(ServiceResponse::DocumentSaved(outcome))
        }
        ServiceRequest::SaveRecoveryDraft(draft_req) => {
            let summary = storage.save_recovery_draft(draft_req)?;
            Ok(ServiceResponse::RecoveryDraftSaved(summary))
        }
        ServiceRequest::CheckDocumentState {
            vault_id,
            source_id,
            known_revision,
        } => {
            let ext_state = storage.check_document_state(vault_id, source_id, &known_revision)?;
            Ok(ServiceResponse::DocumentStateChecked(ext_state))
        }
        ServiceRequest::ListRecoveries { vault_id } => {
            let list = storage.list_recoveries(vault_id)?;
            Ok(ServiceResponse::RecoveriesListed(list))
        }
        ServiceRequest::LoadUserConfig => {
            let loaded = storage.load_user_config()?;
            Ok(ServiceResponse::UserConfigLoaded(loaded))
        }
        ServiceRequest::SaveUserConfig(config) => {
            storage.save_user_config(&config)?;
            Ok(ServiceResponse::UserConfigSaved)
        }
        ServiceRequest::Health | ServiceRequest::GetStatus => {
            unreachable!("handled directly before blocking dispatch")
        }
    }
}

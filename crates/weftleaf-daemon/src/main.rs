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
    CoreError, DaemonInstanceId, DaemonStatus, DiagnosticsReport, ErrorCode, HealthInfo, IndexState,
};
use weftleaf_protocol::{
    Envelope, HandshakeResponse, MessagePayload, PROTOCOL_MAJOR_VERSION, ProfilePaths,
    ServiceRequest, ServiceResponse, read_frame, write_frame,
};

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
    idle_timeout_secs: u64,
    active_clients: AtomicU32,
    pending_operations: AtomicU32,
    activity_notify: Notify,
}

impl DaemonState {
    fn new(profile: ProfilePaths, idle_timeout_secs: u64) -> Self {
        Self {
            instance_id: DaemonInstanceId::new(),
            started_at: Instant::now(),
            profile,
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
            // S0 has no derived index yet; honestly report Unavailable until S2 indexing lands.
            index_state: IndexState::Unavailable,
        }
    }

    fn diagnostics(&self) -> DiagnosticsReport {
        DiagnosticsReport {
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            protocol_version: PROTOCOL_MAJOR_VERSION,
            platform: std::env::consts::OS.to_string(),
            arch: std::env::consts::ARCH.to_string(),
            profile_dir: self.profile.profile_dir.to_string_lossy().into_owned(),
            pipe_name: self.profile.pipe_name.clone(),
            daemon_connected: true,
            daemon_status: Some(self.status()),
            state_db_schema_version: None,
            recoverable_warnings: vec![],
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
            // Never log to stdout; fall back to stderr only if log file cannot be opened.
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

        let state = Arc::new(DaemonState::new(profile.clone(), args.idle_timeout_secs));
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
        "weftleafd starting named pipe IPC server"
    );

    // Spawn idle shutdown monitor.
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

    // Spawn Ctrl+C handler for manual daemon runs.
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
                        // Create the next pipe listener immediately so concurrent clients never fail with not-found.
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
                        let response = handle_envelope(&state, frame);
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

fn handle_envelope(state: &DaemonState, frame: Envelope) -> Envelope {
    if frame.protocol_version != PROTOCOL_MAJOR_VERSION {
        return Envelope::new(
            frame.request_id,
            MessagePayload::Error(
                CoreError::new(
                    ErrorCode::ProtocolMismatch,
                    format!(
                        "protocol version mismatch: got {}, expected {}",
                        frame.protocol_version, PROTOCOL_MAJOR_VERSION
                    ),
                )
                .with_request_id(frame.request_id),
            ),
        );
    }

    match frame.payload {
        MessagePayload::Request(req) => {
            let resp = match req {
                ServiceRequest::Health => ServiceResponse::Health(state.health()),
                ServiceRequest::GetStatus => ServiceResponse::Status(state.status()),
                ServiceRequest::GetDiagnostics => ServiceResponse::Diagnostics(state.diagnostics()),
            };
            Envelope::new(frame.request_id, MessagePayload::Response(resp))
        }
        other => Envelope::new(
            frame.request_id,
            MessagePayload::Error(
                CoreError::new(
                    ErrorCode::ProtocolMismatch,
                    format!("unexpected message payload after handshake: {other:?}"),
                )
                .with_request_id(frame.request_id),
            ),
        ),
    }
}

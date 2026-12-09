mod backup_worker;
mod indexer_worker;
mod sync_worker;
mod tray;
mod webdav_worker;

use std::collections::HashMap;
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use clap::Parser;
use tokio::sync::{Notify, mpsc, watch};
use tokio::time::timeout;
use tracing::{error, info, warn};
use weftleaf_core::{
    AuthContext, CoreError, DaemonInstanceId, DaemonStatus, DesktopUiIntent, DiagnosticsReport,
    ErrorCode, HealthInfo, IndexState, SaveDocumentOutcome, SessionProjectContext, VaultIndexPort,
    VaultMemoryPort, VaultStoragePort,
};
use weftleaf_protocol::{
    ClientKind, DAEMON_CAPABILITIES, Envelope, HandshakeResponse, MessagePayload,
    PROTOCOL_MAJOR_VERSION, ProfilePaths, ServiceRequest, ServiceResponse, read_frame, write_frame,
};
use weftleaf_storage::{
    AttachmentGovernanceQuery, LocalMemoryService, LocalVaultIndex, LocalVaultStorage,
};

use crate::backup_worker::BackupCoordinator;
use crate::indexer_worker::IndexerCoordinator;
use crate::sync_worker::SyncCoordinator;
use crate::tray::{TrayAction, TrayHotkeyConfig, TrayStatusSnapshot};
use crate::webdav_worker::WebDavSyncCoordinator;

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
    /// When omitted, initialized from `config.toml` (`idle_shutdown_secs`, default 60) and updated live on config save.
    #[arg(long)]
    idle_timeout_secs: Option<u64>,

    /// Immediately activate Windows system tray resident mode on startup.
    #[arg(long, conflicts_with = "no_tray")]
    tray: bool,

    /// Disallow Windows system tray activation even when requested by desktop clients.
    #[arg(long, conflicts_with = "tray")]
    no_tray: bool,
}

struct DaemonState {
    instance_id: DaemonInstanceId,
    started_at: Instant,
    profile: ProfilePaths,
    local_storage: Arc<LocalVaultStorage>,
    storage: Arc<dyn VaultStoragePort>,
    memory: Arc<dyn VaultMemoryPort>,
    indexer: Option<Arc<IndexerCoordinator>>,
    sync: Arc<SyncCoordinator>,
    webdav: Arc<WebDavSyncCoordinator>,
    backup: Arc<BackupCoordinator>,
    index_init_error: Option<String>,
    idle_timeout_secs: AtomicU64,
    idle_timeout_override: bool,
    tray_disabled_by_cli: bool,
    tray_active: AtomicBool,
    shutting_down: AtomicBool,
    active_clients: AtomicU32,
    pending_operations: AtomicU32,
    policy_epoch: AtomicU64,
    next_conn_id: AtomicU64,
    desktop_clients: std::sync::Mutex<HashMap<u64, u32>>,
    pending_desktop_intent: std::sync::Mutex<Option<DesktopUiIntent>>,
    #[cfg(windows)]
    tray_handle: std::sync::Mutex<Option<tray::TrayHandle>>,
    tray_action_tx: mpsc::UnboundedSender<TrayAction>,
    shutdown_tx: watch::Sender<bool>,
    activity_notify: Arc<Notify>,
}

impl DaemonState {
    #[allow(clippy::too_many_arguments)]
    fn new(
        profile: ProfilePaths,
        local_storage: Arc<LocalVaultStorage>,
        storage: Arc<dyn VaultStoragePort>,
        memory: Arc<dyn VaultMemoryPort>,
        indexer: Option<Arc<IndexerCoordinator>>,
        sync: Arc<SyncCoordinator>,
        webdav: Arc<WebDavSyncCoordinator>,
        backup: Arc<BackupCoordinator>,
        index_init_error: Option<String>,
        idle_timeout_secs: u64,
        idle_timeout_override: bool,
        tray_disabled_by_cli: bool,
        tray_action_tx: mpsc::UnboundedSender<TrayAction>,
        shutdown_tx: watch::Sender<bool>,
        activity_notify: Arc<Notify>,
    ) -> Self {
        Self {
            instance_id: DaemonInstanceId::new(),
            started_at: Instant::now(),
            profile,
            local_storage,
            storage,
            memory,
            indexer,
            sync,
            webdav,
            backup,
            index_init_error,
            idle_timeout_secs: AtomicU64::new(idle_timeout_secs),
            idle_timeout_override,
            tray_disabled_by_cli,
            tray_active: AtomicBool::new(false),
            shutting_down: AtomicBool::new(false),
            active_clients: AtomicU32::new(0),
            pending_operations: AtomicU32::new(0),
            policy_epoch: AtomicU64::new(0),
            next_conn_id: AtomicU64::new(0),
            desktop_clients: std::sync::Mutex::new(HashMap::new()),
            pending_desktop_intent: std::sync::Mutex::new(None),
            #[cfg(windows)]
            tray_handle: std::sync::Mutex::new(None),
            tray_action_tx,
            shutdown_tx,
            activity_notify,
        }
    }

    fn is_tray_active(&self) -> bool {
        self.tray_active.load(Ordering::SeqCst)
    }

    fn active_desktop_pids(&self) -> Vec<u32> {
        let guard = self
            .desktop_clients
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut pids: Vec<u32> = guard.values().copied().collect();
        pids.sort_unstable();
        pids.dedup();
        pids
    }

    fn has_active_background_work(&self) -> bool {
        self.sync.active_passes() > 0
            || self.webdav.active_passes() > 0
            || self.backup.active_jobs() > 0
    }

    fn notify_local_vault_change(&self, vault_id: weftleaf_core::VaultId) {
        self.sync.notify_local_change(vault_id);
        self.webdav.notify_local_change(vault_id);
    }

    async fn finish_tray_quit(&self, deadline: Instant) {
        loop {
            if self.active_desktop_pids().is_empty()
                && self.pending_operations.load(Ordering::SeqCst) == 0
                && !self.has_active_background_work()
            {
                let _ = self.shutdown_tx.send(true);
                return;
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                self.shutting_down.store(false, Ordering::SeqCst);
                self.activity_notify.notify_waiters();
                warn!("tray exit cancelled while desktop windows or pending operations remain");
                return;
            };
            tokio::select! {
                _ = self.activity_notify.notified() => {}
                _ = tokio::time::sleep(remaining.min(Duration::from_millis(200))) => {}
            }
        }
    }

    #[cfg(windows)]
    fn set_tray_mode(self: &Arc<Self>, enabled: bool) -> bool {
        if self.tray_disabled_by_cli || self.shutting_down.load(Ordering::SeqCst) {
            return false;
        }
        if enabled {
            let mut slot = self
                .tray_handle
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if slot.is_some() {
                self.tray_active.store(true, Ordering::SeqCst);
                self.activity_notify.notify_waiters();
                return true;
            }

            let weak_state = Arc::downgrade(self);
            let status_provider: Arc<dyn Fn() -> TrayStatusSnapshot + Send + Sync> =
                Arc::new(move || {
                    if let Some(st) = weak_state.upgrade() {
                        TrayStatusSnapshot {
                            desktop_window_open: !st.active_desktop_pids().is_empty(),
                            active_clients: st.active_clients.load(Ordering::SeqCst),
                        }
                    } else {
                        TrayStatusSnapshot {
                            desktop_window_open: false,
                            active_clients: 0,
                        }
                    }
                });

            let initial_hotkey = self
                .storage
                .load_user_config()
                .map(|loaded| TrayHotkeyConfig {
                    enabled: loaded.config.global_quick_capture_enabled,
                    keystroke: loaded.config.global_quick_capture_hotkey,
                })
                .unwrap_or_default();

            match tray::TrayHandle::start(
                &self.profile.instance_key,
                self.tray_action_tx.clone(),
                status_provider,
                initial_hotkey,
            ) {
                Ok(handle) => {
                    *slot = Some(handle);
                    self.tray_active.store(true, Ordering::SeqCst);
                    self.activity_notify.notify_waiters();
                    info!(
                        profile = %self.profile.profile_dir.display(),
                        "weftleafd entered Windows system tray resident mode"
                    );
                    true
                }
                Err(err) => {
                    warn!(error = %err, "failed to start Windows system tray icon");
                    self.tray_active.store(false, Ordering::SeqCst);
                    false
                }
            }
        } else {
            self.stop_tray();
            false
        }
    }

    #[cfg(windows)]
    fn stop_tray(&self) {
        let existing = {
            let mut slot = self
                .tray_handle
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            self.tray_active.store(false, Ordering::SeqCst);
            slot.take()
        };
        if let Some(mut handle) = existing {
            handle.stop();
            info!("weftleafd exited Windows system tray resident mode");
        }
        self.activity_notify.notify_waiters();
    }

    #[cfg(windows)]
    fn update_tray_hotkey(&self, enabled: bool, keystroke: &str) {
        let slot = self
            .tray_handle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(handle) = slot.as_ref() {
            handle.update_global_hotkey(TrayHotkeyConfig {
                enabled,
                keystroke: keystroke.to_string(),
            });
        }
    }

    fn set_pending_desktop_intent(&self, intent: DesktopUiIntent) {
        let mut slot = self
            .pending_desktop_intent
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *slot = Some(intent);
    }

    fn take_pending_desktop_intent(&self) -> Option<DesktopUiIntent> {
        let mut slot = self
            .pending_desktop_intent
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        slot.take()
    }

    fn current_idle_timeout_secs(&self) -> u64 {
        self.idle_timeout_secs.load(Ordering::SeqCst)
    }

    fn apply_config_idle_timeout(&self, secs: u64) {
        if !self.idle_timeout_override {
            self.idle_timeout_secs.store(secs, Ordering::SeqCst);
            self.activity_notify.notify_waiters();
        }
    }

    fn require_indexer(&self) -> Result<&Arc<IndexerCoordinator>, CoreError> {
        self.indexer.as_ref().ok_or_else(|| {
            CoreError::new(
                ErrorCode::IndexUnavailable,
                self.index_init_error
                    .clone()
                    .unwrap_or_else(|| "derived index subsystem is unavailable".to_string()),
            )
        })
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
        let (index_state, index_generation, indexed_sources, pending_index_jobs) =
            if let Some(coord) = &self.indexer {
                match coord.index().index_status(None) {
                    Ok(st) => (
                        st.state,
                        st.generation.value(),
                        st.indexed_sources,
                        st.pending_jobs,
                    ),
                    Err(_) => (IndexState::Unavailable, 0, 0, 0),
                }
            } else {
                (IndexState::Unavailable, 0, 0, 0)
            };

        DaemonStatus {
            daemon_instance_id: self.instance_id,
            version: env!("CARGO_PKG_VERSION").to_string(),
            protocol_version: PROTOCOL_MAJOR_VERSION,
            pid: std::process::id(),
            profile_dir: self.profile.profile_dir.to_string_lossy().into_owned(),
            uptime_secs: self.started_at.elapsed().as_secs(),
            active_clients: self.active_clients.load(Ordering::SeqCst),
            pending_operations: self.pending_operations.load(Ordering::SeqCst),
            idle_shutdown_secs: self.current_idle_timeout_secs(),
            tray_active: self.is_tray_active(),
            index_state,
            index_generation,
            indexed_sources,
            pending_index_jobs,
        }
    }

    fn diagnostics(&self) -> DiagnosticsReport {
        let mut warnings = self.storage.startup_warnings();
        if let Some(coord) = &self.indexer {
            warnings.extend(coord.index().startup_warnings());
        } else if let Some(err) = &self.index_init_error {
            warnings.push(format!("derived index unavailable: {err}"));
        }
        if let Ok(cfg) = self.storage.load_user_config()
            && !cfg.unknown_keys.is_empty()
        {
            warnings.push(format!(
                "config.toml contains unrecognized keys: {}",
                cfg.unknown_keys.join(", ")
            ));
        }

        let status = self.status();
        let index_schema = self
            .indexer
            .as_ref()
            .map(|c| c.index().index_db_schema_version());

        DiagnosticsReport {
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            protocol_version: PROTOCOL_MAJOR_VERSION,
            platform: std::env::consts::OS.to_string(),
            arch: std::env::consts::ARCH.to_string(),
            profile_dir: self.profile.profile_dir.to_string_lossy().into_owned(),
            pipe_name: self.profile.pipe_name.clone(),
            daemon_connected: true,
            index_db_schema_version: index_schema,
            index_generation: Some(status.index_generation),
            index_state: Some(status.index_state),
            daemon_status: Some(status),
            state_db_schema_version: Some(self.storage.state_db_schema_version()),
            recoverable_warnings: warnings,
        }
    }
}

struct ClientGuard {
    state: Arc<DaemonState>,
    desktop_conn_id: Option<u64>,
}

impl ClientGuard {
    fn enter(state: Arc<DaemonState>, desktop_pid: Option<u32>) -> Self {
        let count = state.active_clients.fetch_add(1, Ordering::SeqCst) + 1;
        let desktop_conn_id = desktop_pid.map(|pid| {
            let conn_id = state.next_conn_id.fetch_add(1, Ordering::SeqCst) + 1;
            let mut guard = state
                .desktop_clients
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.insert(conn_id, pid);
            conn_id
        });
        state.activity_notify.notify_waiters();
        info!(
            active_clients = count,
            desktop_pid = ?desktop_pid,
            "IPC client connected"
        );
        Self {
            state,
            desktop_conn_id,
        }
    }
}

impl Drop for ClientGuard {
    fn drop(&mut self) {
        if let Some(conn_id) = self.desktop_conn_id {
            let mut guard = self
                .state
                .desktop_clients
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.remove(&conn_id);
        }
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

        let local_storage = match LocalVaultStorage::open_with_default_memory_root(
            &profile.state_db_path,
            profile.config_path.clone(),
            profile.default_memory_root_dir.clone(),
        ) {
            Ok(s) => Arc::new(s),
            Err(err) => {
                error!(error = %err, "failed to initialize persistent state storage");
                return std::process::ExitCode::FAILURE;
            }
        };

        let (local_index, index_init_error) = match LocalVaultIndex::open(
            local_storage.state_db(),
            &profile.index_db_path,
        ) {
            Ok(idx) => (Some(Arc::new(idx)), None),
            Err(err) => {
                warn!(error = %err, "derived index failed to open; file editing remains available");
                (None, Some(err.to_string()))
            }
        };

        let memory_service: Arc<dyn VaultMemoryPort> = Arc::new(LocalMemoryService::new(
            Arc::clone(&local_storage),
            local_index.clone(),
        ));
        let storage: Arc<dyn VaultStoragePort> = local_storage.clone();

        let _ = std::fs::write(&profile.pid_file_path, format!("{}\n", std::process::id()));

        // Bounded runtime: 2 async workers, max 6 blocking threads (2 capped for background indexing,
        // leaving 4 dedicated to high-priority interactive saves/reads/searches).
        let runtime = match tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .max_blocking_threads(6)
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

        let initial_idle_timeout = args.idle_timeout_secs.unwrap_or_else(|| {
            storage
                .load_user_config()
                .map(|loaded| loaded.config.idle_shutdown_secs)
                .unwrap_or(60)
        });
        let idle_timeout_override = args.idle_timeout_secs.is_some();

        let profile_for_server = profile.clone();
        let start_with_tray = args.tray;
        let tray_disabled_by_cli = args.no_tray;
        let exit_result = runtime.block_on(async move {
            let (shutdown_tx, shutdown_rx) = watch::channel(false);
            let (tray_action_tx, tray_action_rx) = mpsc::unbounded_channel();
            let activity_notify = Arc::new(Notify::new());
            let (watch_tx, mut watch_rx) = mpsc::channel(256);
            let (sync_watch_tx, sync_watch_rx) = mpsc::channel(256);
            let indexer = local_index.map(|idx| {
                IndexerCoordinator::start_with_watch_forwarder(
                    idx,
                    shutdown_rx.clone(),
                    Some(watch_tx),
                )
            });
            let sync = SyncCoordinator::start(
                Arc::clone(&local_storage),
                profile_for_server.clone(),
                indexer.clone(),
                Some(sync_watch_rx),
                shutdown_rx.clone(),
                Arc::clone(&activity_notify),
            );
            let webdav = WebDavSyncCoordinator::start(
                Arc::clone(&local_storage),
                profile_for_server.clone(),
                indexer.clone(),
                shutdown_rx.clone(),
                Arc::clone(&activity_notify),
            );
            let backup = BackupCoordinator::start(
                Arc::clone(&local_storage),
                profile_for_server.clone(),
                indexer.clone(),
                shutdown_rx.clone(),
                Arc::clone(&activity_notify),
            );
            // Fan out filesystem watcher hints to both self-hosted sync and WebDAV sync.
            {
                let webdav_watch = Arc::clone(&webdav);
                let mut fanout_shutdown = shutdown_rx.clone();
                tokio::spawn(async move {
                    loop {
                        tokio::select! {
                            changed = fanout_shutdown.changed() => {
                                if changed.is_err() || *fanout_shutdown.borrow() {
                                    break;
                                }
                            }
                            hint = watch_rx.recv() => {
                                let Some(hint) = hint else {
                                    break;
                                };
                                webdav_watch.handle_watch_hint(&hint).await;
                                let _ = sync_watch_tx.try_send(hint);
                            }
                        }
                    }
                });
            }
            let state = Arc::new(DaemonState::new(
                profile_for_server,
                local_storage,
                storage,
                memory_service,
                indexer,
                sync,
                webdav,
                backup,
                index_init_error,
                initial_idle_timeout,
                idle_timeout_override,
                tray_disabled_by_cli,
                tray_action_tx,
                shutdown_tx.clone(),
                activity_notify,
            ));
            if start_with_tray {
                let state_for_tray = Arc::clone(&state);
                let _ =
                    tokio::task::spawn_blocking(move || state_for_tray.set_tray_mode(true)).await;
            }
            let res =
                run_windows_server(Arc::clone(&state), shutdown_tx, shutdown_rx, tray_action_rx)
                    .await;
            state.stop_tray();
            state.sync.cancel_all();
            state.webdav.cancel_all();
            state.backup.cancel_all();
            if let Some(coord) = &state.indexer {
                coord.cancel_all();
            }
            res
        });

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
async fn run_windows_server(
    state: Arc<DaemonState>,
    shutdown_tx: watch::Sender<bool>,
    mut shutdown_rx: watch::Receiver<bool>,
    mut tray_action_rx: mpsc::UnboundedReceiver<TrayAction>,
) -> Result<(), CoreError> {
    info!(
        instance_id = %state.instance_id,
        pid = std::process::id(),
        pipe = %state.profile.pipe_name,
        idle_timeout_secs = state.current_idle_timeout_secs(),
        tray_active = state.is_tray_active(),
        state_db_schema = state.storage.state_db_schema_version(),
        "weftleafd starting named pipe IPC server"
    );

    {
        let idle_state = Arc::clone(&state);
        let idle_shutdown = shutdown_tx.clone();
        tokio::spawn(async move {
            loop {
                let timeout_secs = idle_state.current_idle_timeout_secs();
                if timeout_secs == 0 || idle_state.is_tray_active() {
                    idle_state.activity_notify.notified().await;
                    continue;
                }
                if idle_state.active_clients.load(Ordering::SeqCst) == 0
                    && idle_state.pending_operations.load(Ordering::SeqCst) == 0
                    && !idle_state.has_active_background_work()
                {
                    let idle_dur = Duration::from_secs(timeout_secs);
                    let notified = idle_state.activity_notify.notified();
                    tokio::select! {
                        _ = notified => continue,
                        _ = tokio::time::sleep(idle_dur) => {
                            let latest_timeout = idle_state.current_idle_timeout_secs();
                            if latest_timeout > 0
                                && latest_timeout == timeout_secs
                                && !idle_state.is_tray_active()
                                && idle_state.active_clients.load(Ordering::SeqCst) == 0
                                && idle_state.pending_operations.load(Ordering::SeqCst) == 0
                                && !idle_state.has_active_background_work()
                            {
                                info!(
                                    idle_secs = latest_timeout,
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

    {
        let tray_state = Arc::clone(&state);
        let mut tray_shutdown_rx = shutdown_rx.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    changed = tray_shutdown_rx.changed() => {
                        if changed.is_err() || *tray_shutdown_rx.borrow() {
                            break;
                        }
                    }
                    action = tray_action_rx.recv() => {
                        let Some(action) = action else {
                            break;
                        };
                        match action {
                            TrayAction::OpenMainWindow => {
                                if tray_state.shutting_down.load(Ordering::SeqCst) {
                                    continue;
                                }
                                let pids = tray_state.active_desktop_pids();
                                let profile_dir = tray_state.profile.profile_dir.clone();
                                tokio::task::spawn_blocking(move || {
                                    if tray::focus_desktop_windows(&pids) {
                                        info!(?pids, "focused existing Weftleaf main window from tray");
                                    } else {
                                        match tray::launch_desktop_ui(&profile_dir) {
                                            Ok(pid) => info!(
                                                pid,
                                                profile = %profile_dir.display(),
                                                "launched Weftleaf main window from tray"
                                            ),
                                            Err(err) => warn!(
                                                error = %err,
                                                "failed to launch Weftleaf main window from tray"
                                            ),
                                        }
                                    }
                                });
                            }
                            TrayAction::OpenQuickCapture => {
                                if tray_state.shutting_down.load(Ordering::SeqCst) {
                                    continue;
                                }
                                let pids = tray_state.active_desktop_pids();
                                let profile_dir = tray_state.profile.profile_dir.clone();
                                let intent_state = Arc::clone(&tray_state);
                                tokio::task::spawn_blocking(move || {
                                    if !pids.is_empty() && tray::focus_desktop_windows(&pids) {
                                        intent_state.set_pending_desktop_intent(
                                            DesktopUiIntent::OpenQuickCapture,
                                        );
                                        info!(
                                            ?pids,
                                            "queued OpenQuickCapture intent for running desktop window"
                                        );
                                    } else {
                                        match tray::launch_desktop_ui_with_args(
                                            &profile_dir,
                                            &["--quick-capture"],
                                        ) {
                                            Ok(pid) => info!(
                                                pid,
                                                profile = %profile_dir.display(),
                                                "launched Weftleaf desktop in quick-capture mode"
                                            ),
                                            Err(err) => warn!(
                                                error = %err,
                                                "failed to launch Weftleaf desktop for quick-capture"
                                            ),
                                        }
                                    }
                                });
                            }
                            TrayAction::QuitAll => {
                                if tray_state.shutting_down.swap(true, Ordering::SeqCst) {
                                    continue;
                                }
                                info!("tray requested full Weftleaf exit; closing open desktop windows before stopping daemon");
                                let quit_state = Arc::clone(&tray_state);
                                tokio::spawn(async move {
                                    let pids = quit_state.active_desktop_pids();
                                    if !pids.is_empty() {
                                        let _ = tokio::task::spawn_blocking(move || {
                                            tray::request_close_desktop_windows(&pids)
                                        })
                                        .await
                                        .unwrap_or(0);
                                    }
                                    quit_state.finish_tray_quit(Instant::now() + Duration::from_secs(5)).await;
                                });
                            }
                        }
                    }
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

    let (mut auth_ctx, desktop_pid) = match first_frame.payload {
        MessagePayload::HandshakeRequest(hs) => {
            // Establish server-verified connection AuthContext.
            // Self-reported ClientKind NEVER grants privilege when client credentials are present,
            // and McpBridge ALWAYS requires a valid revocable AI client credential.
            let requires_client_auth = hs.client_kind == ClientKind::McpBridge
                || hs.client_slug.is_some()
                || hs.client_token.is_some();
            let resolved_auth = if requires_client_auth {
                match (hs.client_slug, hs.client_token) {
                    (Some(slug), Some(token)) => {
                        let mem = Arc::clone(&state.memory);
                        match tokio::task::spawn_blocking(move || {
                            mem.authenticate_client(&slug, &token)
                        })
                        .await
                        {
                            Ok(Ok(client)) => AuthContext::AiClient {
                                client,
                                session_project: SessionProjectContext::GlobalOnly {
                                    reason: "会话尚未完成项目探测，当前处于仅全局模式".to_string(),
                                },
                            },
                            Ok(Err(err)) => {
                                warn!(
                                    error_code = %err.code,
                                    "IPC handshake rejected: AI client auth failed"
                                );
                                let _ = write_frame(
                                    &mut pipe,
                                    &Envelope::new(
                                        first_frame.request_id,
                                        MessagePayload::Error(
                                            err.with_request_id(first_frame.request_id),
                                        ),
                                    ),
                                )
                                .await;
                                return;
                            }
                            Err(err) => {
                                let core_err = CoreError::new(
                                    ErrorCode::Internal,
                                    format!("client auth task failed: {err}"),
                                )
                                .with_request_id(first_frame.request_id);
                                let _ = write_frame(
                                    &mut pipe,
                                    &Envelope::new(
                                        first_frame.request_id,
                                        MessagePayload::Error(core_err),
                                    ),
                                )
                                .await;
                                return;
                            }
                        }
                    }
                    _ => {
                        warn!(
                            client_kind = ?hs.client_kind,
                            "IPC handshake rejected: missing client_slug or client_token for AI client connection"
                        );
                        let err = CoreError::new(
                            ErrorCode::PermissionDenied,
                            "AI/MCP 连接必须提供有效的 client_slug 与 client_token",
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
            } else {
                AuthContext::DesktopAdmin
            };

            info!(
                client_kind = ?hs.client_kind,
                client_version = %hs.client_version,
                is_admin = resolved_auth.is_desktop_admin(),
                request_id = %first_frame.request_id,
                "IPC handshake accepted"
            );
            let reply = Envelope::new(
                first_frame.request_id,
                MessagePayload::HandshakeResponse(HandshakeResponse {
                    daemon_instance_id: state.instance_id,
                    daemon_version: env!("CARGO_PKG_VERSION").to_string(),
                    protocol_version: PROTOCOL_MAJOR_VERSION,
                    capabilities: DAEMON_CAPABILITIES
                        .iter()
                        .map(|cap| (*cap).to_string())
                        .collect(),
                }),
            );
            if let Err(err) = write_frame(&mut pipe, &reply).await {
                warn!(error = %err, "failed to write handshake response");
                return;
            }
            let desktop_pid =
                if hs.client_kind == ClientKind::Desktop && resolved_auth.is_desktop_admin() {
                    hs.client_pid
                } else {
                    None
                };
            (resolved_auth, desktop_pid)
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
    };

    let mut conn_policy_epoch = state.policy_epoch.load(Ordering::SeqCst);
    let _client_guard = ClientGuard::enter(Arc::clone(&state), desktop_pid);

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
                        // Invalidate stale session project scope immediately if allowed dev roots
                        // or memory root changed since this connection resolved its project.
                        let live_epoch = state.policy_epoch.load(Ordering::SeqCst);
                        if live_epoch != conn_policy_epoch {
                            conn_policy_epoch = live_epoch;
                            if let AuthContext::AiClient { session_project, .. } = &mut auth_ctx {
                                *session_project = SessionProjectContext::GlobalOnly {
                                    reason: "授权目录或记忆库设置已变更，当前会话已回退为仅全局模式，等待重新定位项目".to_string(),
                                };
                            }
                        }

                        let (response, updated_session_project) =
                            handle_envelope(Arc::clone(&state), auth_ctx.clone(), frame).await;
                        if let Some(next_proj) = updated_session_project
                            && let AuthContext::AiClient { session_project, .. } = &mut auth_ctx
                        {
                            *session_project = next_proj;
                            conn_policy_epoch = state.policy_epoch.load(Ordering::SeqCst);
                        }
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

async fn handle_envelope(
    state: Arc<DaemonState>,
    auth: AuthContext,
    frame: Envelope,
) -> (Envelope, Option<SessionProjectContext>) {
    let request_id = frame.request_id;
    if frame.protocol_version != PROTOCOL_MAJOR_VERSION {
        return (
            Envelope::new(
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
            ),
            None,
        );
    }

    let req = match frame.payload {
        MessagePayload::Request(req) => req,
        other => {
            return (
                Envelope::new(
                    request_id,
                    MessagePayload::Error(
                        CoreError::new(
                            ErrorCode::ProtocolMismatch,
                            format!("unexpected message payload after handshake: {other:?}"),
                        )
                        .with_request_id(request_id),
                    ),
                ),
                None,
            );
        }
    };

    // Connection-level dispatcher hard guard:
    // External AI clients are strictly prohibited from calling any notes or admin IPC op.
    if !auth.is_desktop_admin() && !req.is_allowed_for_ai_client() {
        warn!(
            request_id = %request_id,
            client = ?auth.ai_client().map(|c| c.slug.as_str()),
            "rejected non-memory IPC request on AiClient connection"
        );
        return (
            Envelope::new(
                request_id,
                MessagePayload::Error(
                    CoreError::new(
                        ErrorCode::PermissionDenied,
                        "外部 AI 客户端连接无权调用管理或普通笔记接口（服务端连接级鉴权已拦截）",
                    )
                    .with_request_id(request_id),
                ),
            ),
            None,
        );
    }

    // Fast in-memory requests stay off the blocking thread pool.
    match req {
        ServiceRequest::Health => {
            return (
                Envelope::new(
                    request_id,
                    MessagePayload::Response(ServiceResponse::Health(state.health())),
                ),
                None,
            );
        }
        ServiceRequest::GetStatus => {
            return (
                Envelope::new(
                    request_id,
                    MessagePayload::Response(ServiceResponse::Status(Box::new(state.status()))),
                ),
                None,
            );
        }
        ServiceRequest::RebuildIndex { vault_id } => {
            let _op_guard = PendingOpGuard::enter(Arc::clone(&state));
            let res = match state.require_indexer() {
                Ok(coord) => coord.rebuild_vault(vault_id).await,
                Err(err) => Err(err),
            };
            return (
                match res {
                    Ok(report) => Envelope::new(
                        request_id,
                        MessagePayload::Response(ServiceResponse::IndexRebuilt(report)),
                    ),
                    Err(err) => Envelope::new(
                        request_id,
                        MessagePayload::Error(err.with_request_id(request_id)),
                    ),
                },
                None,
            );
        }
        ServiceRequest::TriggerIndexScan { vault_id } => {
            return (
                match state
                    .require_indexer()
                    .and_then(|coord| coord.trigger_scan(vault_id))
                {
                    Ok(()) => Envelope::new(
                        request_id,
                        MessagePayload::Response(ServiceResponse::IndexScanQueued { vault_id }),
                    ),
                    Err(err) => Envelope::new(
                        request_id,
                        MessagePayload::Error(err.with_request_id(request_id)),
                    ),
                },
                None,
            );
        }
        ServiceRequest::SetTrayMode { enabled } => {
            #[cfg(windows)]
            let tray_active = {
                let state_for_tray = Arc::clone(&state);
                tokio::task::spawn_blocking(move || state_for_tray.set_tray_mode(enabled))
                    .await
                    .unwrap_or(false)
            };
            #[cfg(not(windows))]
            let tray_active = {
                let _ = enabled;
                false
            };
            return (
                Envelope::new(
                    request_id,
                    MessagePayload::Response(ServiceResponse::TrayModeUpdated { tray_active }),
                ),
                None,
            );
        }
        ServiceRequest::TakePendingDesktopIntent => {
            let intent = state.take_pending_desktop_intent();
            return (
                Envelope::new(
                    request_id,
                    MessagePayload::Response(ServiceResponse::PendingDesktopIntent(intent)),
                ),
                None,
            );
        }
        ServiceRequest::ShutdownDaemon => {
            if !state.shutting_down.swap(true, Ordering::SeqCst) {
                info!(request_id = %request_id, "received explicit IPC ShutdownDaemon request");
                let shutdown_tx = state.shutdown_tx.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    let _ = shutdown_tx.send(true);
                });
            }
            return (
                Envelope::new(
                    request_id,
                    MessagePayload::Response(ServiceResponse::ShutdownScheduled),
                ),
                None,
            );
        }
        ServiceRequest::PairSyncVault(pair_req) => {
            let _op_guard = PendingOpGuard::enter(Arc::clone(&state));
            let res = state.sync.pair_vault(pair_req).await;
            return (
                match res {
                    Ok(status) => Envelope::new(
                        request_id,
                        MessagePayload::Response(ServiceResponse::SyncVaultPaired(Box::new(
                            status,
                        ))),
                    ),
                    Err(err) => Envelope::new(
                        request_id,
                        MessagePayload::Error(err.with_request_id(request_id)),
                    ),
                },
                None,
            );
        }
        ServiceRequest::WaitForSyncChange {
            vault_id,
            generation,
        } => {
            let is_webdav = state
                .local_storage
                .state_db()
                .get_webdav_sync_binding(vault_id)
                .ok()
                .flatten()
                .is_some();
            let next = if is_webdav {
                state.webdav.wait_for_change(vault_id, generation).await
            } else {
                state.sync.wait_for_change(vault_id, generation).await
            };
            return (
                Envelope::new(
                    request_id,
                    MessagePayload::Response(ServiceResponse::SyncChangeGeneration(next)),
                ),
                None,
            );
        }
        ServiceRequest::TriggerSyncNow { vault_id } => {
            let _op_guard = PendingOpGuard::enter(Arc::clone(&state));
            let res = state.sync.trigger_sync_now(vault_id).await;
            return (
                match res {
                    Ok(report) => Envelope::new(
                        request_id,
                        MessagePayload::Response(ServiceResponse::SyncTriggered(Box::new(report))),
                    ),
                    Err(err) => Envelope::new(
                        request_id,
                        MessagePayload::Error(err.with_request_id(request_id)),
                    ),
                },
                None,
            );
        }
        ServiceRequest::UnbindSyncVault(unbind_req) => {
            let _op_guard = PendingOpGuard::enter(Arc::clone(&state));
            let res = state.sync.unbind_vault(unbind_req).await;
            return (
                match res {
                    Ok(vault_id) => Envelope::new(
                        request_id,
                        MessagePayload::Response(ServiceResponse::SyncVaultUnbound { vault_id }),
                    ),
                    Err(err) => Envelope::new(
                        request_id,
                        MessagePayload::Error(err.with_request_id(request_id)),
                    ),
                },
                None,
            );
        }
        ServiceRequest::TestWebDavConnection(test_req) => {
            let _op_guard = PendingOpGuard::enter(Arc::clone(&state));
            let res = state.webdav.test_connection(test_req).await;
            return (
                match res {
                    Ok(resp) => Envelope::new(
                        request_id,
                        MessagePayload::Response(ServiceResponse::WebDavConnectionTested(resp)),
                    ),
                    Err(err) => Envelope::new(
                        request_id,
                        MessagePayload::Error(err.with_request_id(request_id)),
                    ),
                },
                None,
            );
        }
        ServiceRequest::ConfigureWebDavSync(cfg_req) => {
            let _op_guard = PendingOpGuard::enter(Arc::clone(&state));
            let res = state.webdav.configure(cfg_req).await;
            return (
                match res {
                    Ok(status) => Envelope::new(
                        request_id,
                        MessagePayload::Response(ServiceResponse::WebDavSyncStatusLoaded(
                            Box::new(status),
                        )),
                    ),
                    Err(err) => Envelope::new(
                        request_id,
                        MessagePayload::Error(err.with_request_id(request_id)),
                    ),
                },
                None,
            );
        }
        ServiceRequest::TriggerWebDavSyncNow { vault_id } => {
            let _op_guard = PendingOpGuard::enter(Arc::clone(&state));
            let res = state.webdav.trigger_sync_now(vault_id).await;
            return (
                match res {
                    Ok(report) => Envelope::new(
                        request_id,
                        MessagePayload::Response(ServiceResponse::WebDavSyncTriggered(Box::new(
                            report,
                        ))),
                    ),
                    Err(err) => Envelope::new(
                        request_id,
                        MessagePayload::Error(err.with_request_id(request_id)),
                    ),
                },
                None,
            );
        }
        ServiceRequest::CreateBackupNow(create_req) => {
            let _op_guard = PendingOpGuard::enter(Arc::clone(&state));
            let res = state
                .backup
                .create_backup(create_req, weftleaf_core::BackupTriggerKind::Manual)
                .await;
            return (
                match res {
                    Ok(resp) => Envelope::new(
                        request_id,
                        MessagePayload::Response(ServiceResponse::BackupCreated(Box::new(resp))),
                    ),
                    Err(err) => Envelope::new(
                        request_id,
                        MessagePayload::Error(err.with_request_id(request_id)),
                    ),
                },
                None,
            );
        }
        ServiceRequest::ListBackups(list_req) => {
            let _op_guard = PendingOpGuard::enter(Arc::clone(&state));
            let res = state.backup.list_backups(list_req).await;
            return (
                match res {
                    Ok(resp) => Envelope::new(
                        request_id,
                        MessagePayload::Response(ServiceResponse::BackupsListed(Box::new(resp))),
                    ),
                    Err(err) => Envelope::new(
                        request_id,
                        MessagePayload::Error(err.with_request_id(request_id)),
                    ),
                },
                None,
            );
        }
        ServiceRequest::DeleteBackup(del_req) => {
            let _op_guard = PendingOpGuard::enter(Arc::clone(&state));
            let res = state.backup.delete_backup(del_req).await;
            return (
                match res {
                    Ok(resp) => Envelope::new(
                        request_id,
                        MessagePayload::Response(ServiceResponse::BackupDeleted(resp)),
                    ),
                    Err(err) => Envelope::new(
                        request_id,
                        MessagePayload::Error(err.with_request_id(request_id)),
                    ),
                },
                None,
            );
        }
        ServiceRequest::RestoreBackup(restore_req) => {
            let _op_guard = PendingOpGuard::enter(Arc::clone(&state));
            let res = state.backup.restore_backup(restore_req).await;
            return (
                match res {
                    Ok(resp) => {
                        state.notify_local_vault_change(resp.vault_id);
                        Envelope::new(
                            request_id,
                            MessagePayload::Response(ServiceResponse::BackupRestored(Box::new(
                                resp,
                            ))),
                        )
                    }
                    Err(err) => Envelope::new(
                        request_id,
                        MessagePayload::Error(err.with_request_id(request_id)),
                    ),
                },
                None,
            );
        }
        _ => {}
    }

    // All filesystem & SQLite work executes on bounded blocking threads under a pending-op guard.
    let _op_guard = PendingOpGuard::enter(Arc::clone(&state));
    let state_for_blocking = Arc::clone(&state);
    let outcome = tokio::task::spawn_blocking(move || {
        dispatch_storage_request(&state_for_blocking, &auth, req)
    })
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
        Ok(resp) => {
            let next_proj = match &resp {
                ServiceResponse::SessionProjectResolved(ctx) => Some((**ctx).clone()),
                _ => None,
            };
            (
                Envelope::new(request_id, MessagePayload::Response(resp)),
                next_proj,
            )
        }
        Err(err) => (Envelope::new(request_id, MessagePayload::Error(err)), None),
    }
}

fn dispatch_storage_request(
    state: &DaemonState,
    auth: &AuthContext,
    req: ServiceRequest,
) -> Result<ServiceResponse, CoreError> {
    let storage = state.storage.as_ref();
    let memory = state.memory.as_ref();
    match req {
        ServiceRequest::GetDiagnostics => {
            Ok(ServiceResponse::Diagnostics(Box::new(state.diagnostics())))
        }
        ServiceRequest::OpenVault {
            root_path,
            kind,
            memory_scope,
        } => {
            let summary = match kind {
                Some(k) => storage.open_vault_with_kind(Path::new(&root_path), k, memory_scope)?,
                None => storage.open_vault(Path::new(&root_path))?,
            };
            if let Some(coord) = &state.indexer {
                coord.ensure_vault_watched_and_scanned(
                    summary.vault_id,
                    Path::new(&summary.root_path),
                );
            }
            Ok(ServiceResponse::VaultOpened(summary))
        }
        ServiceRequest::CreateVault(create_req) => {
            let summary = storage.create_vault(&create_req)?;
            if let Some(coord) = &state.indexer {
                coord.ensure_vault_watched_and_scanned(
                    summary.vault_id,
                    Path::new(&summary.root_path),
                );
            }
            Ok(ServiceResponse::VaultCreated(summary))
        }
        ServiceRequest::RemoveVault { vault_id } => {
            state.sync.stop_vault(vault_id);
            state.webdav.stop_vault(vault_id);
            state.profile.remove_webdav_sync_password(vault_id);
            state.profile.remove_webdav_backup_password(vault_id);
            state.profile.remove_sync_token(vault_id);
            if let Some(coord) = &state.indexer {
                coord.unwatch_and_clear_vault(vault_id);
            }
            storage.remove_vault(vault_id)?;
            Ok(ServiceResponse::VaultRemoved { vault_id })
        }
        ServiceRequest::ListVaults => {
            let vaults = storage.list_vaults()?;
            Ok(ServiceResponse::VaultsListed(vaults))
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
        ServiceRequest::ListVaultDirectories { vault_id } => {
            let dirs = storage.list_vault_directories(vault_id)?;
            Ok(ServiceResponse::VaultDirectoriesListed(dirs))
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
            if let Some(coord) = &state.indexer {
                coord.enqueue_high_priority_path(doc.vault_id, doc.relative_path.clone());
            }
            state.notify_local_vault_change(doc.vault_id);
            Ok(ServiceResponse::DocumentCreated(Box::new(doc)))
        }
        ServiceRequest::SaveDocument(save_req) => {
            let vault_id = save_req.vault_id;
            let source_id = save_req.source_id;
            let outcome = storage.save_document(save_req)?;
            let outcome = match outcome {
                SaveDocumentOutcome::Saved {
                    source_id: saved_sid,
                    new_revision,
                    new_relative_path,
                    ..
                } => {
                    let next_index_state = if let Some(coord) = &state.indexer {
                        coord.enqueue_high_priority_source(vault_id, source_id)
                    } else {
                        IndexState::Unavailable
                    };
                    state.notify_local_vault_change(vault_id);
                    SaveDocumentOutcome::Saved {
                        source_id: saved_sid,
                        new_revision,
                        index_state: next_index_state,
                        new_relative_path,
                    }
                }
                SaveDocumentOutcome::CommittedWithConflict {
                    source_id: saved_sid,
                    new_revision,
                    conflicting_backup_ref,
                    ..
                } => {
                    let next_index_state = if let Some(coord) = &state.indexer {
                        coord.enqueue_high_priority_source(vault_id, source_id)
                    } else {
                        IndexState::Unavailable
                    };
                    state.notify_local_vault_change(vault_id);
                    SaveDocumentOutcome::CommittedWithConflict {
                        source_id: saved_sid,
                        new_revision,
                        conflicting_backup_ref,
                        index_state: next_index_state,
                    }
                }
                other => other,
            };
            Ok(ServiceResponse::DocumentSaved(outcome))
        }
        ServiceRequest::RenameDocument(rename_req) => {
            let vault_id = rename_req.vault_id;
            let res = storage.rename_document(rename_req)?;
            if let Some(coord) = &state.indexer {
                if !res
                    .old_relative_path
                    .eq_ignore_ascii_case(&res.new_relative_path)
                {
                    coord.enqueue_high_priority_path(vault_id, res.old_relative_path.clone());
                }
                coord.enqueue_high_priority_path(vault_id, res.new_relative_path.clone());
            }
            state.notify_local_vault_change(vault_id);
            Ok(ServiceResponse::DocumentRenamed(Box::new(res)))
        }
        ServiceRequest::MoveDocument(move_req) => {
            let vault_id = move_req.vault_id;
            let res = storage.move_document(move_req)?;
            if let Some(coord) = &state.indexer {
                if !res
                    .old_relative_path
                    .eq_ignore_ascii_case(&res.new_relative_path)
                {
                    coord.enqueue_high_priority_path(vault_id, res.old_relative_path.clone());
                }
                coord.enqueue_high_priority_path(vault_id, res.new_relative_path.clone());
            }
            state.notify_local_vault_change(vault_id);
            Ok(ServiceResponse::DocumentMoved(Box::new(res)))
        }
        ServiceRequest::MergeDocuments(mut merge_req) => {
            let vault_id = merge_req.vault_id;
            let want_delete_source = merge_req.delete_source;
            let memory_source_id = if want_delete_source {
                memory
                    .list_memory_entries(&weftleaf_core::ListMemoryEntriesRequest {
                        vault_id: Some(vault_id),
                        ..Default::default()
                    })
                    .ok()
                    .and_then(|entries| {
                        entries
                            .into_iter()
                            .find(|e| {
                                e.relative_path == merge_req.source_relative_path
                                    || e.relative_path
                                        .eq_ignore_ascii_case(&merge_req.source_relative_path)
                            })
                            .map(|e| e.memory_id)
                    })
            } else {
                None
            };
            if memory_source_id.is_some() {
                merge_req.delete_source = false;
            }
            let mut res = storage.merge_documents(merge_req)?;
            if let Some(mem_id) = memory_source_id
                && memory.trash_memory(mem_id).is_ok()
            {
                res.source_deleted = true;
                res.source_moved_to_trash = true;
            }
            if let Some(coord) = &state.indexer {
                coord.enqueue_high_priority_path(vault_id, res.target_relative_path.clone());
                if res.source_deleted {
                    coord.enqueue_high_priority_path(vault_id, res.source_relative_path.clone());
                }
            }
            state.notify_local_vault_change(vault_id);
            Ok(ServiceResponse::DocumentsMerged(Box::new(res)))
        }
        ServiceRequest::DeleteDocument(delete_req) => {
            let vault_id = delete_req.vault_id;
            // For tracked Memory vault entries, route deletion through the Memory Trash so
            // `memory_entries`, activity history, and the in-app Memory Recycle Bin stay in sync.
            if let Ok(entries) =
                memory.list_memory_entries(&weftleaf_core::ListMemoryEntriesRequest {
                    vault_id: Some(vault_id),
                    ..Default::default()
                })
            {
                let matched = entries
                    .iter()
                    .find(|e| e.relative_path == delete_req.relative_path)
                    .or_else(|| {
                        entries.iter().find(|e| {
                            e.relative_path
                                .eq_ignore_ascii_case(&delete_req.relative_path)
                        })
                    });
                if let Some(entry) = matched {
                    let trashed = memory.trash_memory(entry.memory_id)?;
                    if let Some(coord) = &state.indexer {
                        coord.enqueue_high_priority_path(vault_id, trashed.relative_path.clone());
                    }
                    return Ok(ServiceResponse::DocumentDeleted(
                        weftleaf_core::DeleteDocumentResponse {
                            source_id: Some(trashed.source_id),
                            relative_path: trashed.relative_path,
                            moved_to_trash: true,
                        },
                    ));
                }
            }
            let res = storage.delete_document(delete_req)?;
            if let Some(coord) = &state.indexer {
                coord.enqueue_high_priority_path(vault_id, res.relative_path.clone());
            }
            state.notify_local_vault_change(vault_id);
            Ok(ServiceResponse::DocumentDeleted(res))
        }
        ServiceRequest::ListDocumentHistory {
            vault_id,
            relative_path,
        } => {
            let res = storage.list_document_history(vault_id, &relative_path)?;
            Ok(ServiceResponse::DocumentHistoryListed(Box::new(res)))
        }
        ServiceRequest::ReadDocumentSnapshot {
            vault_id,
            snapshot_id,
        } => {
            let res = storage.read_document_snapshot(vault_id, snapshot_id)?;
            Ok(ServiceResponse::DocumentSnapshotLoaded(Box::new(res)))
        }
        ServiceRequest::CreateDocumentSnapshot(snap_req) => {
            let res = storage.create_document_snapshot(snap_req)?;
            Ok(ServiceResponse::DocumentSnapshotCreated(res))
        }
        ServiceRequest::RestoreDocumentSnapshot(restore_req) => {
            let vault_id = restore_req.vault_id;
            let res = storage.restore_document_snapshot(restore_req)?;
            if let Some(coord) = &state.indexer {
                coord.enqueue_high_priority_path(vault_id, res.relative_path.clone());
            }
            state.notify_local_vault_change(vault_id);
            Ok(ServiceResponse::DocumentSnapshotRestored(Box::new(res)))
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
        ServiceRequest::ResolveRecoveries {
            vault_id,
            recovery_id,
        } => {
            let resolved_count = storage.resolve_recoveries(vault_id, recovery_id.as_deref())?;
            Ok(ServiceResponse::RecoveriesResolved { resolved_count })
        }
        ServiceRequest::OpenRecoveryPreview {
            vault_id,
            recovery_id,
        } => {
            let preview = state
                .local_storage
                .open_recovery_preview(vault_id, &recovery_id)?;
            Ok(ServiceResponse::FilePreviewOpened(Box::new(preview)))
        }
        ServiceRequest::LoadUserConfig => {
            let loaded = storage.load_user_config()?;
            Ok(ServiceResponse::UserConfigLoaded(Box::new(loaded)))
        }
        ServiceRequest::SaveUserConfig(config) => {
            let clean = config.sanitized();
            storage.save_user_config(&clean)?;
            state.apply_config_idle_timeout(clean.idle_shutdown_secs);
            #[cfg(windows)]
            if !clean.close_to_tray && state.is_tray_active() {
                state.stop_tray();
            } else if state.is_tray_active() {
                state.update_tray_hotkey(
                    clean.global_quick_capture_enabled,
                    &clean.global_quick_capture_hotkey,
                );
            }
            Ok(ServiceResponse::UserConfigSaved)
        }
        ServiceRequest::GetIndexStatus { vault_id } => {
            let coord = state.require_indexer()?;
            let status = coord.index().index_status(vault_id)?;
            Ok(ServiceResponse::IndexStatus(Box::new(status)))
        }
        ServiceRequest::SearchNotes(search_req) => {
            let coord = state.require_indexer()?;
            let resp = coord.index().search_notes(&search_req)?;
            Ok(ServiceResponse::NotesSearched(resp))
        }
        ServiceRequest::QuickOpen(qo_req) => {
            let coord = state.require_indexer()?;
            let items = coord.index().quick_open(&qo_req)?;
            Ok(ServiceResponse::QuickOpenListed(items))
        }
        ServiceRequest::ListTags { vault_id } => {
            let coord = state.require_indexer()?;
            let tags = coord.index().list_tags(vault_id)?;
            Ok(ServiceResponse::TagsListed(tags))
        }
        ServiceRequest::GetNoteMetadata {
            vault_id,
            source_id,
        } => {
            let coord = state.require_indexer()?;
            let meta = coord.index().get_note_metadata(vault_id, source_id)?;
            Ok(ServiceResponse::NoteMetadata(Box::new(meta)))
        }
        ServiceRequest::GetBacklinks {
            vault_id,
            source_id,
        } => {
            let coord = state.require_indexer()?;
            let backlinks = coord.index().get_backlinks(vault_id, source_id)?;
            Ok(ServiceResponse::BacklinksListed(backlinks))
        }
        ServiceRequest::ResolveLink(link_req) => {
            let coord = state.require_indexer()?;
            let resolved = coord.index().resolve_link(&link_req)?;
            Ok(ServiceResponse::LinkResolved(resolved))
        }
        ServiceRequest::LocateSource(loc_req) => {
            let coord = state.require_indexer()?;
            let located = coord.index().locate_source(&loc_req)?;
            Ok(ServiceResponse::SourceLocated(located))
        }
        ServiceRequest::ReadLocalImage {
            vault_id,
            from_relative_path,
            raw_target,
        } => {
            let asset = storage.read_local_image(vault_id, &from_relative_path, &raw_target)?;
            Ok(ServiceResponse::LocalImageLoaded(asset))
        }
        ServiceRequest::SaveLocalImage(image_req) => {
            let vault_id = image_req.vault_id;
            let saved = storage.save_local_image(image_req)?;
            state.notify_local_vault_change(vault_id);
            Ok(ServiceResponse::LocalImageSaved(saved))
        }
        ServiceRequest::ImportFiles(import_req) => {
            let vault_id = import_req.vault_id;
            let outcome = storage.import_files(import_req)?;
            if let Some(coord) = &state.indexer {
                let md_paths: Vec<&str> = outcome
                    .imported
                    .iter()
                    .filter(|entry| entry.is_markdown)
                    .map(|entry| entry.relative_path.as_str())
                    .collect();
                if md_paths.len() > 32 {
                    if let Err(err) = coord.trigger_scan(vault_id) {
                        warn!(vault_id = %vault_id, error = %err, "unable to queue post-import index scan");
                    }
                } else {
                    for path in md_paths {
                        coord.enqueue_high_priority_path(vault_id, path.to_string());
                    }
                }
            }
            if !outcome.imported.is_empty() {
                state.notify_local_vault_change(vault_id);
            }
            Ok(ServiceResponse::FilesImported(outcome))
        }
        ServiceRequest::OpenFilePreview {
            vault_id,
            relative_path,
        } => {
            let preview = storage.open_file_preview(vault_id, &relative_path)?;
            Ok(ServiceResponse::FilePreviewOpened(Box::new(preview)))
        }
        ServiceRequest::GetVaultGraph(graph_req) => {
            let coord = state.require_indexer()?;
            let graph = coord.index().get_vault_graph(&graph_req)?;
            Ok(ServiceResponse::VaultGraphLoaded(Box::new(graph)))
        }
        // Memory v2: Settings, Clients, Session Resolution & 5 AI Tools
        ServiceRequest::GetMemoryStorageStatus => {
            let status = memory.get_memory_storage_status()?;
            Ok(ServiceResponse::MemoryStorageStatusLoaded(status))
        }
        ServiceRequest::ConfigureMemoryStorage(cfg_req) => {
            let previous_mem_ids: Vec<_> = storage
                .list_vaults()
                .unwrap_or_default()
                .into_iter()
                .filter(|v| v.kind == weftleaf_core::VaultKind::Memory)
                .map(|v| v.vault_id)
                .collect();
            let status = memory.configure_memory_storage(&cfg_req)?;
            state.policy_epoch.fetch_add(1, Ordering::SeqCst);
            if let Some(coord) = &state.indexer {
                let mut active_ids = std::collections::HashSet::new();
                if let Some(g) = &status.global_vault {
                    active_ids.insert(g.vault_id);
                    coord.ensure_vault_watched_and_scanned(g.vault_id, Path::new(&g.root_path));
                }
                for pv in &status.project_vaults {
                    active_ids.insert(pv.vault_id);
                    coord.ensure_vault_watched_and_scanned(pv.vault_id, Path::new(&pv.root_path));
                }
                for old_id in previous_mem_ids {
                    if !active_ids.contains(&old_id) {
                        coord.unwatch_and_clear_vault(old_id);
                    }
                }
            }
            Ok(ServiceResponse::MemoryStorageStatusLoaded(status))
        }
        ServiceRequest::EnsureMemoryPartition(part_req) => {
            let summary = memory.ensure_memory_partition(&part_req)?;
            if let Some(coord) = &state.indexer {
                coord.ensure_vault_watched_and_scanned(
                    summary.vault_id,
                    Path::new(&summary.root_path),
                );
            }
            Ok(ServiceResponse::MemoryPartitionEnsured(summary))
        }
        ServiceRequest::ListProjects => {
            let projects = memory.list_projects()?;
            Ok(ServiceResponse::ProjectsListed(projects))
        }
        ServiceRequest::RelocateProject(rel_req) => {
            let proj = memory.relocate_project(&rel_req)?;
            Ok(ServiceResponse::ProjectRelocated(proj))
        }
        ServiceRequest::CreateAiClient(cli_req) => {
            let created = memory.create_ai_client(&cli_req)?;
            Ok(ServiceResponse::AiClientCreated(Box::new(created)))
        }
        ServiceRequest::RevokeAiClient { client_id } => {
            let revoked = memory.revoke_ai_client(client_id)?;
            state.policy_epoch.fetch_add(1, Ordering::SeqCst);
            Ok(ServiceResponse::AiClientRevoked(revoked))
        }
        ServiceRequest::ListAiClients => {
            let list = memory.list_ai_clients()?;
            Ok(ServiceResponse::AiClientsListed(list))
        }
        ServiceRequest::ResolveSessionProject(resolve_req) => {
            let ctx = memory.resolve_session_project(auth, &resolve_req)?;
            if let SessionProjectContext::Resolved { ref project, .. } = ctx
                && let Some(coord) = &state.indexer
                && let Ok(vaults) = storage.list_vaults()
            {
                for v in vaults {
                    if v.vault_id == project.project_memory_vault_id {
                        coord.ensure_vault_watched_and_scanned(v.vault_id, Path::new(&v.root_path));
                    }
                }
            }
            Ok(ServiceResponse::SessionProjectResolved(Box::new(ctx)))
        }
        ServiceRequest::ListMemories(list_req) => {
            let resp = memory.list_memories(auth, &list_req)?;
            Ok(ServiceResponse::MemoriesListed(Box::new(resp)))
        }
        ServiceRequest::ReadMemory(read_req) => {
            let resp = memory.read_memory(auth, &read_req)?;
            Ok(ServiceResponse::MemoryRead(Box::new(resp)))
        }
        ServiceRequest::Remember(rem_req) => {
            let resp = memory.remember(auth, &rem_req)?;
            Ok(ServiceResponse::MemoryRemembered(Box::new(resp)))
        }
        ServiceRequest::UpdateMemory(upd_req) => {
            let resp = memory.update_memory(auth, &upd_req)?;
            Ok(ServiceResponse::MemoryUpdated(Box::new(resp)))
        }
        ServiceRequest::ForgetMemory(fgt_req) => {
            let resp = memory.forget_memory(auth, &fgt_req)?;
            Ok(ServiceResponse::MemoryForgotten(resp))
        }
        ServiceRequest::GetMemoryEntry {
            vault_id,
            source_id,
        } => {
            let detail = memory.get_memory_entry(vault_id, source_id)?;
            Ok(ServiceResponse::MemoryEntryLoaded(detail.map(Box::new)))
        }
        ServiceRequest::GetMemoryEntryById { memory_id } => {
            let detail = memory.get_memory_entry_by_id(memory_id)?;
            Ok(ServiceResponse::MemoryEntryLoaded(Some(Box::new(detail))))
        }
        ServiceRequest::ListMemoryEntries(list_req) => {
            let list = memory.list_memory_entries(&list_req)?;
            Ok(ServiceResponse::MemoryEntriesListed(list))
        }
        ServiceRequest::SetMemoryProtected(prot_req) => {
            let entry = memory.set_memory_protected(&prot_req)?;
            Ok(ServiceResponse::MemoryProtectedUpdated(entry))
        }
        ServiceRequest::MoveMemory(move_req) => {
            let resp = memory.move_memory(&move_req)?;
            Ok(ServiceResponse::MemoryMoved(resp))
        }
        ServiceRequest::TrashMemory { memory_id } => {
            let entry = memory.trash_memory(memory_id)?;
            Ok(ServiceResponse::MemoryTrashed(entry))
        }
        ServiceRequest::RestoreMemory { memory_id } => {
            let entry = memory.restore_memory(memory_id)?;
            Ok(ServiceResponse::MemoryRestored(entry))
        }
        ServiceRequest::PurgeMemory { memory_id } => {
            memory.purge_memory(memory_id)?;
            Ok(ServiceResponse::MemoryPurged { memory_id })
        }
        ServiceRequest::RollbackMemory(rb_req) => {
            let resp = memory.rollback_memory(&rb_req)?;
            Ok(ServiceResponse::MemoryRolledBack(resp))
        }
        ServiceRequest::ListMemoryActivities { client_id, limit } => {
            let list = memory.list_memory_activities(client_id, limit)?;
            Ok(ServiceResponse::MemoryActivitiesListed(list))
        }
        ServiceRequest::UndoMemoryActivity { activity_id } => {
            let resp = memory.undo_memory_activity(activity_id)?;
            Ok(ServiceResponse::MemoryActivityUndone(resp))
        }
        ServiceRequest::GetSyncStatus { vault_id } => {
            let status = state.sync.get_sync_status(vault_id)?;
            Ok(ServiceResponse::SyncStatusLoaded(Box::new(status)))
        }
        ServiceRequest::ListSyncStatuses => {
            let list = state.sync.list_sync_statuses()?;
            Ok(ServiceResponse::SyncStatusesListed(list))
        }
        ServiceRequest::SetSyncEnabled(toggle_req) => {
            let status = state.sync.set_sync_enabled(toggle_req)?;
            Ok(ServiceResponse::SyncStatusLoaded(Box::new(status)))
        }
        ServiceRequest::CaptureQuickNote(capture_req) => {
            let vault_id = capture_req.vault_id;
            let index = state.indexer.as_ref().map(|c| c.index());
            let resp = weftleaf_storage::execute_capture_quick_note(
                &state.local_storage,
                index.as_ref().map(|arc| arc.as_ref()),
                &capture_req,
            )?;
            if let Some(coord) = &state.indexer {
                coord.enqueue_high_priority_path(vault_id, resp.document.relative_path.clone());
            }
            state.notify_local_vault_change(vault_id);
            Ok(ServiceResponse::QuickNoteCaptured(Box::new(resp)))
        }
        ServiceRequest::ListInboxNotes(list_req) => {
            let resp = weftleaf_storage::list_inbox_notes(&state.local_storage, &list_req)?;
            Ok(ServiceResponse::InboxNotesListed(resp))
        }
        ServiceRequest::InspectAttachmentGovernance {
            vault_id,
            filter,
            sort,
            limit,
        } => {
            let cache_dirs = vec![state.profile.sync_cache_dir().join(vault_id.to_string())];
            let query = AttachmentGovernanceQuery {
                evictable_cache_dirs: cache_dirs,
                remote_only_attachments: Vec::new(),
                filter,
                sort,
                limit,
            };
            let report = state
                .local_storage
                .inspect_attachment_governance_with_query(vault_id, &query)?;
            Ok(ServiceResponse::AttachmentGovernanceLoaded(Box::new(
                report,
            )))
        }
        ServiceRequest::ClearSyncCache { vault_id } => {
            let cache_dirs = vec![state.profile.sync_cache_dir().join(vault_id.to_string())];
            let resp = LocalVaultStorage::clear_evictable_cache_dirs(vault_id, &cache_dirs)?;
            Ok(ServiceResponse::SyncCacheCleared(resp))
        }
        ServiceRequest::GetWebDavSyncStatus { vault_id } => {
            let status = state.webdav.get_status(vault_id)?;
            Ok(ServiceResponse::WebDavSyncStatusLoaded(Box::new(status)))
        }
        ServiceRequest::SetWebDavSyncEnabled(toggle_req) => {
            let status = state.webdav.set_enabled(toggle_req)?;
            Ok(ServiceResponse::WebDavSyncStatusLoaded(Box::new(status)))
        }
        ServiceRequest::UnbindWebDavSync(unbind_req) => {
            let vault_id = state.webdav.unbind(unbind_req)?;
            Ok(ServiceResponse::WebDavSyncUnbound { vault_id })
        }
        ServiceRequest::GetBackupConfig { vault_id } => {
            let cfg = state.backup.get_config(vault_id)?;
            Ok(ServiceResponse::BackupConfigLoaded(Box::new(cfg)))
        }
        ServiceRequest::ConfigureBackup(cfg_req) => {
            let cfg = state.backup.configure(cfg_req)?;
            Ok(ServiceResponse::BackupConfigLoaded(Box::new(cfg)))
        }
        ServiceRequest::Health
        | ServiceRequest::GetStatus
        | ServiceRequest::RebuildIndex { .. }
        | ServiceRequest::TriggerIndexScan { .. }
        | ServiceRequest::SetTrayMode { .. }
        | ServiceRequest::TakePendingDesktopIntent
        | ServiceRequest::ShutdownDaemon
        | ServiceRequest::PairSyncVault(_)
        | ServiceRequest::TriggerSyncNow { .. }
        | ServiceRequest::WaitForSyncChange { .. }
        | ServiceRequest::UnbindSyncVault(_)
        | ServiceRequest::TestWebDavConnection(_)
        | ServiceRequest::ConfigureWebDavSync(_)
        | ServiceRequest::TriggerWebDavSyncNow { .. }
        | ServiceRequest::CreateBackupNow(_)
        | ServiceRequest::ListBackups(_)
        | ServiceRequest::DeleteBackup(_)
        | ServiceRequest::RestoreBackup(_) => {
            unreachable!("handled directly before blocking dispatch")
        }
    }
}

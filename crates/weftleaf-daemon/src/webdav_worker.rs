//! Background WebDAV bi-directional sync coordinator for `weftleafd`.
//!
//! Responsibilities:
//! - Enforces mutual exclusion with self-hosted `weftleaf-server` cloud sync per vault.
//! - Runs `WebDavSyncEngine` on a per-vault periodic schedule + short debounced local-change wake-ups.
//! - Keeps WebDAV passwords strictly outside `state.sqlite` and Vault folders (`<profile>/sync/webdav/`).
//! - Keeps non-tray idle shutdown compatible: only active sync passes block idle exit.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::sync::{Mutex as AsyncMutex, Notify, mpsc, watch};
use tracing::{debug, info, warn};
use weftleaf_core::{
    CoreError, ErrorCode, SyncStateKind, VaultId, VaultKind, WebDavCredentialScope,
    WebDavSyncConfigureRequest, WebDavSyncSetEnabledRequest, WebDavSyncStatus,
    WebDavSyncTriggerReport, WebDavSyncUnbindRequest, WebDavTestConnectionRequest,
    WebDavTestConnectionResponse, clamp_webdav_sync_interval_secs, normalize_webdav_remote_path,
    normalize_webdav_url,
};
use weftleaf_protocol::ProfilePaths;
use weftleaf_storage::path_security::resolve_within_vault;
use weftleaf_storage::{LocalVaultStorage, VaultWatchHint, WebDavSyncBindingRecord};
use weftleaf_sync::{SyncError, WebDavClient, WebDavSyncEngine};

use crate::indexer_worker::IndexerCoordinator;

const WEBDAV_LOCAL_DEBOUNCE_MS: u64 = 1_500;

#[derive(Debug, Clone, Copy)]
enum WebDavWake {
    LocalChanged,
    Immediate,
}

struct VaultWebDavRuntime {
    content_generation: watch::Sender<u64>,
    pass_lock: Arc<AsyncMutex<()>>,
    wake_tx: mpsc::Sender<WebDavWake>,
    stop_tx: watch::Sender<bool>,
    cancel_flag: Arc<AtomicBool>,
    syncing: Arc<AtomicBool>,
    auth_required: Arc<AtomicBool>,
}

struct WebDavPassGuard {
    active_passes: Arc<AtomicU32>,
    vault_syncing: Arc<AtomicBool>,
    activity_notify: Arc<Notify>,
}

impl WebDavPassGuard {
    fn enter(
        active_passes: Arc<AtomicU32>,
        vault_syncing: Arc<AtomicBool>,
        activity_notify: Arc<Notify>,
    ) -> Self {
        active_passes.fetch_add(1, Ordering::SeqCst);
        vault_syncing.store(true, Ordering::SeqCst);
        activity_notify.notify_waiters();
        Self {
            active_passes,
            vault_syncing,
            activity_notify,
        }
    }
}

impl Drop for WebDavPassGuard {
    fn drop(&mut self) {
        self.vault_syncing.store(false, Ordering::SeqCst);
        self.active_passes.fetch_sub(1, Ordering::SeqCst);
        self.activity_notify.notify_waiters();
    }
}

pub struct WebDavSyncCoordinator {
    storage: Arc<LocalVaultStorage>,
    profile: ProfilePaths,
    indexer: Option<Arc<IndexerCoordinator>>,
    engine: Arc<WebDavSyncEngine>,
    shutdown_rx: watch::Receiver<bool>,
    activity_notify: Arc<Notify>,
    active_passes: Arc<AtomicU32>,
    runtimes: Arc<Mutex<HashMap<VaultId, VaultWebDavRuntime>>>,
}

impl WebDavSyncCoordinator {
    pub fn start(
        storage: Arc<LocalVaultStorage>,
        profile: ProfilePaths,
        indexer: Option<Arc<IndexerCoordinator>>,
        shutdown_rx: watch::Receiver<bool>,
        activity_notify: Arc<Notify>,
    ) -> Arc<Self> {
        let engine = Arc::new(WebDavSyncEngine::new(
            Arc::clone(&storage),
            profile.sync_bases_dir(),
        ));
        let coord = Arc::new(Self {
            storage,
            profile,
            indexer,
            engine,
            shutdown_rx,
            activity_notify,
            active_passes: Arc::new(AtomicU32::new(0)),
            runtimes: Arc::new(Mutex::new(HashMap::new())),
        });

        if let Ok(bindings) = coord.storage.state_db().list_webdav_sync_bindings() {
            for binding in bindings {
                if binding.enabled {
                    coord.ensure_vault_worker_started(binding.vault_id);
                }
            }
        }

        coord
    }

    pub fn active_passes(&self) -> u32 {
        self.active_passes.load(Ordering::SeqCst)
    }

    pub fn cancel_all(&self) {
        if let Ok(mut map) = self.runtimes.lock() {
            for (_, rt) in map.drain() {
                rt.cancel_flag.store(true, Ordering::SeqCst);
                let _ = rt.stop_tx.send(true);
            }
        }
    }

    pub fn notify_local_change(&self, vault_id: VaultId) {
        if let Ok(map) = self.runtimes.lock()
            && let Some(rt) = map.get(&vault_id)
        {
            let _ = rt.wake_tx.try_send(WebDavWake::LocalChanged);
        }
    }

    pub fn stop_vault(&self, vault_id: VaultId) {
        if let Ok(mut map) = self.runtimes.lock()
            && let Some(rt) = map.remove(&vault_id)
        {
            rt.cancel_flag.store(true, Ordering::SeqCst);
            let _ = rt.stop_tx.send(true);
        }
    }

    pub async fn wait_for_change(
        &self,
        vault_id: VaultId,
        known_generation: Option<u64>,
    ) -> Option<u64> {
        let mut rx = {
            let map = self.runtimes.lock().ok()?;
            map.get(&vault_id)?.content_generation.subscribe()
        };
        let current = *rx.borrow_and_update();
        if let Some(known) = known_generation
            && current != known
        {
            return Some(current);
        }
        let mut shutdown_rx = self.shutdown_rx.clone();
        tokio::select! {
            changed = rx.changed() => changed.ok().map(|()| *rx.borrow()),
            _ = shutdown_rx.changed() => None,
        }
    }

    pub async fn handle_watch_hint(&self, hint: &VaultWatchHint) {
        match hint {
            VaultWatchHint::PathChanged {
                vault_id,
                relative_path,
                ..
            } => {
                let vault_id = *vault_id;
                let is_bound_enabled = self
                    .storage
                    .state_db()
                    .get_webdav_sync_binding(vault_id)
                    .ok()
                    .flatten()
                    .is_some_and(|b| b.enabled);
                if !is_bound_enabled {
                    return;
                }
                let storage = Arc::clone(&self.storage);
                let rel = relative_path.clone();
                let is_echo = tokio::task::spawn_blocking(move || {
                    let Ok(vault) = storage.state_db().get_vault(vault_id) else {
                        return false;
                    };
                    let Ok(abs) = resolve_within_vault(&vault.root_path, &rel, true) else {
                        return false;
                    };
                    let Ok(bytes) = std::fs::read(&abs) else {
                        return false;
                    };
                    let rev = weftleaf_core::SourceRevision::from_bytes(&bytes);
                    storage.is_remote_write_echo(vault_id, &rel, &rev)
                })
                .await
                .unwrap_or(false);

                if is_echo {
                    debug!(
                        vault_id = %vault_id,
                        path = %relative_path,
                        "suppressed WebDAV downlink watcher echo"
                    );
                } else {
                    self.notify_local_change(vault_id);
                }
            }
            VaultWatchHint::NeedsReconcile { vault_id, .. } => {
                let is_bound_enabled = self
                    .storage
                    .state_db()
                    .get_webdav_sync_binding(*vault_id)
                    .ok()
                    .flatten()
                    .is_some_and(|b| b.enabled);
                if is_bound_enabled {
                    self.notify_local_change(*vault_id);
                }
            }
        }
    }

    pub async fn test_connection(
        &self,
        req: WebDavTestConnectionRequest,
    ) -> Result<WebDavTestConnectionResponse, CoreError> {
        let url = normalize_webdav_url(&req.server_url)?;
        let remote_path = normalize_webdav_remote_path(&req.remote_path)?;
        let password = match req.password {
            Some(pw) => pw,
            None => match (req.fallback_vault_id, req.fallback_scope) {
                (Some(vid), Some(WebDavCredentialScope::Sync)) => self
                    .profile
                    .load_webdav_sync_password(vid)?
                    .unwrap_or_default(),
                (Some(vid), Some(WebDavCredentialScope::Backup)) => self
                    .profile
                    .load_webdav_backup_password(vid)?
                    .unwrap_or_default(),
                _ => String::new(),
            },
        };
        let client =
            WebDavClient::new(&url, req.username.trim(), password).map_err(map_webdav_err)?;
        client
            .test_connection(&remote_path)
            .await
            .map_err(map_webdav_err)
    }

    pub fn get_status(&self, vault_id: VaultId) -> Result<WebDavSyncStatus, CoreError> {
        let unresolved_recovery_count = self
            .storage
            .state_db()
            .list_unresolved_recoveries(vault_id)
            .map(|v| v.len())
            .unwrap_or(0);
        let Some(binding) = self.storage.state_db().get_webdav_sync_binding(vault_id)? else {
            return Ok(WebDavSyncStatus::unbound(
                vault_id,
                unresolved_recovery_count,
            ));
        };

        let tracked_file_count = self
            .storage
            .state_db()
            .count_webdav_sync_entries(vault_id)
            .unwrap_or(0);
        let has_password = self
            .profile
            .load_webdav_sync_password(vault_id)
            .ok()
            .flatten()
            .is_some_and(|s| !s.is_empty());

        let (syncing, auth_required) = self
            .runtimes
            .lock()
            .ok()
            .and_then(|map| {
                map.get(&vault_id).map(|rt| {
                    (
                        rt.syncing.load(Ordering::SeqCst),
                        rt.auth_required.load(Ordering::SeqCst),
                    )
                })
            })
            .unwrap_or((false, false));

        let state = if !binding.enabled {
            SyncStateKind::Paused
        } else if auth_required {
            SyncStateKind::AuthRequired
        } else if syncing {
            SyncStateKind::Syncing
        } else if binding.last_error.is_some() {
            SyncStateKind::Error
        } else {
            SyncStateKind::Idle
        };

        Ok(WebDavSyncStatus {
            vault_id,
            bound: true,
            state,
            enabled: binding.enabled,
            server_url: Some(binding.server_url),
            username: Some(binding.username),
            remote_path: Some(binding.remote_path),
            has_password,
            sync_interval_secs: clamp_webdav_sync_interval_secs(binding.sync_interval_secs),
            tracked_file_count,
            unresolved_recovery_count,
            last_synced_at_ms: binding.last_synced_at_ms,
            last_error: binding.last_error,
        })
    }

    pub async fn configure(
        self: &Arc<Self>,
        req: WebDavSyncConfigureRequest,
    ) -> Result<WebDavSyncStatus, CoreError> {
        let vault = self.storage.state_db().get_vault(req.vault_id)?;
        if vault.kind != VaultKind::Notes {
            return Err(CoreError::new(
                ErrorCode::PermissionDenied,
                "WebDAV 双向同步仅支持普通笔记库（Notes），AI 记忆库不参与同步",
            ));
        }

        // Enforce mutual exclusion with self-hosted cloud sync.
        if self
            .storage
            .state_db()
            .get_sync_binding(req.vault_id)?
            .is_some()
        {
            return Err(CoreError::new(
                ErrorCode::RevisionConflict,
                "当前笔记库已绑定自托管云同步服务，请先解绑后再启用 WebDAV 双向同步",
            ));
        }

        let server_url = normalize_webdav_url(&req.server_url)?;
        let remote_path = normalize_webdav_remote_path(&req.remote_path)?;
        let username = req.username.trim().to_string();
        let sync_interval_secs = clamp_webdav_sync_interval_secs(req.sync_interval_secs);

        // Save or preserve password.
        let effective_password = match req.password {
            Some(pw) if !pw.is_empty() => {
                self.profile.save_webdav_sync_password(req.vault_id, &pw)?;
                pw
            }
            Some(_) => {
                self.profile.remove_webdav_sync_password(req.vault_id);
                String::new()
            }
            None => self
                .profile
                .load_webdav_sync_password(req.vault_id)?
                .unwrap_or_default(),
        };

        // Verify connectivity & credentials before persisting.
        let client = WebDavClient::new(&server_url, &username, &effective_password)
            .map_err(map_webdav_err)?;
        let _probe = client
            .test_connection(&remote_path)
            .await
            .map_err(map_webdav_err)?;

        let existing = self
            .storage
            .state_db()
            .get_webdav_sync_binding(req.vault_id)?;
        let endpoint_changed = existing
            .as_ref()
            .is_some_and(|old| old.server_url != server_url || old.remote_path != remote_path);
        if endpoint_changed {
            self.storage
                .state_db()
                .clear_webdav_sync_entries(req.vault_id)?;
        }

        let record = WebDavSyncBindingRecord {
            vault_id: req.vault_id,
            server_url,
            username,
            remote_path,
            sync_interval_secs,
            enabled: req.enabled,
            last_synced_at_ms: existing.and_then(|e| e.last_synced_at_ms),
            last_error: None,
            updated_at_ms: now_unix_ms(),
        };
        self.storage
            .state_db()
            .upsert_webdav_sync_binding(&record)?;

        self.stop_vault(req.vault_id);
        if req.enabled {
            self.ensure_vault_worker_started(req.vault_id);
            if let Ok(map) = self.runtimes.lock()
                && let Some(rt) = map.get(&req.vault_id)
            {
                let _ = rt.wake_tx.try_send(WebDavWake::Immediate);
            }
        }

        self.get_status(req.vault_id)
    }

    pub fn set_enabled(
        self: &Arc<Self>,
        req: WebDavSyncSetEnabledRequest,
    ) -> Result<WebDavSyncStatus, CoreError> {
        let Some(mut binding) = self
            .storage
            .state_db()
            .get_webdav_sync_binding(req.vault_id)?
        else {
            return Err(CoreError::new(
                ErrorCode::NotFound,
                "当前笔记库尚未配置 WebDAV 双向同步",
            ));
        };
        binding.enabled = req.enabled;
        binding.updated_at_ms = now_unix_ms();
        if req.enabled {
            binding.last_error = None;
        }
        self.storage
            .state_db()
            .upsert_webdav_sync_binding(&binding)?;

        if req.enabled {
            self.ensure_vault_worker_started(req.vault_id);
            if let Ok(map) = self.runtimes.lock()
                && let Some(rt) = map.get(&req.vault_id)
            {
                let _ = rt.wake_tx.try_send(WebDavWake::Immediate);
            }
        } else {
            self.stop_vault(req.vault_id);
        }

        self.get_status(req.vault_id)
    }

    pub fn unbind(&self, req: WebDavSyncUnbindRequest) -> Result<VaultId, CoreError> {
        self.stop_vault(req.vault_id);
        self.profile.remove_webdav_sync_password(req.vault_id);
        self.storage
            .state_db()
            .delete_webdav_sync_binding(req.vault_id)?;
        info!(vault_id = %req.vault_id, "unbound vault from WebDAV sync");
        Ok(req.vault_id)
    }

    pub async fn trigger_sync_now(
        self: &Arc<Self>,
        vault_id: VaultId,
    ) -> Result<WebDavSyncTriggerReport, CoreError> {
        let binding = self
            .storage
            .state_db()
            .get_webdav_sync_binding(vault_id)?
            .ok_or_else(|| {
                CoreError::new(ErrorCode::NotFound, "当前笔记库尚未配置 WebDAV 双向同步")
            })?;
        if binding.enabled {
            self.ensure_vault_worker_started(vault_id);
        }
        self.execute_sync_pass(vault_id).await
    }

    fn ensure_vault_worker_started(self: &Arc<Self>, vault_id: VaultId) {
        let mut map = match self.runtimes.lock() {
            Ok(g) => g,
            Err(_) => return,
        };
        if map.contains_key(&vault_id) {
            return;
        }

        let (wake_tx, wake_rx) = mpsc::channel(16);
        let (stop_tx, stop_rx) = watch::channel(false);
        let (content_generation, _) = watch::channel(0u64);
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let syncing = Arc::new(AtomicBool::new(false));
        let auth_required = Arc::new(AtomicBool::new(false));
        let pass_lock = Arc::new(AsyncMutex::new(()));

        map.insert(
            vault_id,
            VaultWebDavRuntime {
                content_generation,
                pass_lock,
                wake_tx,
                stop_tx,
                cancel_flag,
                syncing,
                auth_required,
            },
        );
        drop(map);

        let coord = Arc::clone(self);
        let shutdown_rx = self.shutdown_rx.clone();
        tokio::spawn(async move {
            run_vault_webdav_loop(coord, vault_id, wake_rx, stop_rx, shutdown_rx).await;
        });
    }

    async fn execute_sync_pass(
        &self,
        vault_id: VaultId,
    ) -> Result<WebDavSyncTriggerReport, CoreError> {
        let Some(mut binding) = self.storage.state_db().get_webdav_sync_binding(vault_id)? else {
            return Err(CoreError::new(
                ErrorCode::NotFound,
                "当前笔记库尚未配置 WebDAV 双向同步",
            ));
        };

        let (pass_lock, cancel_flag, vault_syncing, auth_required) = self
            .runtimes
            .lock()
            .ok()
            .and_then(|map| {
                map.get(&vault_id).map(|rt| {
                    (
                        Arc::clone(&rt.pass_lock),
                        Arc::clone(&rt.cancel_flag),
                        Arc::clone(&rt.syncing),
                        Arc::clone(&rt.auth_required),
                    )
                })
            })
            .unwrap_or_else(|| {
                (
                    Arc::new(AsyncMutex::new(())),
                    Arc::new(AtomicBool::new(false)),
                    Arc::new(AtomicBool::new(false)),
                    Arc::new(AtomicBool::new(false)),
                )
            });

        let _pass_mutex_guard = pass_lock.lock().await;
        let _active_guard = WebDavPassGuard::enter(
            Arc::clone(&self.active_passes),
            vault_syncing,
            Arc::clone(&self.activity_notify),
        );

        let password = self
            .profile
            .load_webdav_sync_password(vault_id)?
            .unwrap_or_default();
        let client = WebDavClient::new(&binding.server_url, &binding.username, password)
            .map_err(map_webdav_err)?;

        let result = self
            .engine
            .run_sync_pass(vault_id, &client, &binding.remote_path, &cancel_flag)
            .await;

        match result {
            Ok(report) => {
                auth_required.store(false, Ordering::SeqCst);
                binding.last_synced_at_ms = Some(now_unix_ms());
                binding.last_error = None;
                binding.updated_at_ms = now_unix_ms();
                let _ = self.storage.state_db().upsert_webdav_sync_binding(&binding);

                if report.downloaded > 0 || report.merged > 0 || report.deleted_local > 0 {
                    if let Some(indexer) = &self.indexer
                        && let Err(err) = indexer.trigger_scan(vault_id)
                    {
                        warn!(
                            vault_id = %vault_id,
                            error = %err,
                            "unable to trigger post-WebDAV-sync index scan"
                        );
                    }
                    if let Ok(map) = self.runtimes.lock()
                        && let Some(rt) = map.get(&vault_id)
                    {
                        rt.content_generation.send_modify(|n| {
                            *n = n.wrapping_add(1);
                        });
                    }
                }
                Ok(report)
            }
            Err(err) => {
                if matches!(err, SyncError::Unauthorized(_) | SyncError::Forbidden(_)) {
                    auth_required.store(true, Ordering::SeqCst);
                }
                let core_err = map_webdav_err(err);
                binding.last_error = Some(core_err.message.clone());
                binding.updated_at_ms = now_unix_ms();
                let _ = self.storage.state_db().upsert_webdav_sync_binding(&binding);
                Err(core_err)
            }
        }
    }
}

async fn run_vault_webdav_loop(
    coord: Arc<WebDavSyncCoordinator>,
    vault_id: VaultId,
    mut wake_rx: mpsc::Receiver<WebDavWake>,
    mut stop_rx: watch::Receiver<bool>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let mut debounce_deadline: Option<tokio::time::Instant> = None;
    let mut consecutive_errors: u32 = 0;

    loop {
        let interval_secs = coord
            .storage
            .state_db()
            .get_webdav_sync_binding(vault_id)
            .ok()
            .flatten()
            .map(|b| clamp_webdav_sync_interval_secs(b.sync_interval_secs))
            .unwrap_or(300);
        let backoff_mult = 1u64 << consecutive_errors.min(4);
        let poll_dur = Duration::from_secs(interval_secs.saturating_mul(backoff_mult).min(3600));
        let poll_deadline = tokio::time::Instant::now() + poll_dur;
        let next_deadline = match debounce_deadline {
            Some(d) if d < poll_deadline => d,
            _ => poll_deadline,
        };

        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
            changed = stop_rx.changed() => {
                if changed.is_err() || *stop_rx.borrow() {
                    break;
                }
            }
            msg = wake_rx.recv() => {
                match msg {
                    None => break,
                    Some(WebDavWake::Immediate) => {
                        debounce_deadline = Some(tokio::time::Instant::now());
                    }
                    Some(WebDavWake::LocalChanged) => {
                        if debounce_deadline.is_none() {
                            debounce_deadline = Some(
                                tokio::time::Instant::now() + Duration::from_millis(WEBDAV_LOCAL_DEBOUNCE_MS),
                            );
                        }
                    }
                }
                continue;
            }
            _ = tokio::time::sleep_until(next_deadline) => {
                debounce_deadline = None;
                let enabled = coord
                    .storage
                    .state_db()
                    .get_webdav_sync_binding(vault_id)
                    .ok()
                    .flatten()
                    .is_some_and(|b| b.enabled);
                if !enabled {
                    break;
                }
                match coord.execute_sync_pass(vault_id).await {
                    Ok(_) => {
                        consecutive_errors = 0;
                    }
                    Err(err) => {
                        consecutive_errors = consecutive_errors.saturating_add(1);
                        warn!(vault_id = %vault_id, error = %err, "background WebDAV sync pass failed");
                    }
                }
            }
        }
    }
}

fn map_webdav_err(err: SyncError) -> CoreError {
    match err {
        SyncError::Unauthorized(msg) | SyncError::Forbidden(msg) => {
            CoreError::new(ErrorCode::PermissionDenied, msg)
        }
        SyncError::BadRequest(msg) => CoreError::new(ErrorCode::InvalidPath, msg),
        SyncError::Cancelled => CoreError::new(ErrorCode::Cancelled, "WebDAV 同步已取消"),
        SyncError::Storage(core) => core,
        SyncError::Io(io) => CoreError::new(ErrorCode::SourceUnreadable, io.to_string()),
        other => CoreError::new(ErrorCode::Internal, other.to_string()),
    }
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

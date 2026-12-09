//! Background cloud sync coordinator for `weftleafd` (Stage 2, CLOUD_SYNC_SPEC §05.3).
//!
//! Responsibilities:
//! - Runs `SyncEngine<LocalVaultSyncAdapter>` inside the daemon's bounded Tokio runtime.
//! - Maintains per-vault SSE wake-up listeners (`GET /v1/vaults/{vault_id}/events`) with jittered
//!   exponential backoff and periodic fallback polling when SSE is unavailable.
//! - Batches local saves and watcher hints in a short fixed window from the first change.
//! - Keeps non-tray idle shutdown compatible: only active sync passes (`SyncPassGuard`) block
//!   idle exit; idle SSE listeners and offline backoff timers never keep the daemon alive forever.

use std::collections::HashMap;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::{Mutex as AsyncMutex, Notify, mpsc, watch};
use tracing::{debug, info, warn};
use weftleaf_core::{
    CoreError, ErrorCode, SourceRevision, SyncBindingStatus, SyncPairingRequest,
    SyncSetEnabledRequest, SyncStateKind, SyncTriggerReport, SyncUnbindRequest, VaultId, VaultKind,
};
use weftleaf_protocol::ProfilePaths;
use weftleaf_storage::path_security::resolve_within_vault;
use weftleaf_storage::{LocalVaultStorage, SyncBindingRecord, VaultWatchHint};
use weftleaf_sync::{
    AttachmentSyncPolicy, LocalVaultSyncAdapter, OutboxStatus, PairDeviceRequest, PairingQrPayload,
    SyncEngine, SyncError, SyncPassReport, SyncStore,
};

use crate::indexer_worker::IndexerCoordinator;

const DEFAULT_LOCAL_DEBOUNCE_MS: u64 = 120;
const DEFAULT_FALLBACK_POLL_MS: u64 = 30_000;
const SSE_SAFETY_RECONCILE_SECS: u64 = 300;

#[derive(Debug, Clone, Copy)]
enum SyncWake {
    LocalChanged,
    Immediate,
}

struct VaultSyncRuntime {
    content_generation: watch::Sender<u64>,
    pass_lock: Arc<AsyncMutex<()>>,
    wake_tx: mpsc::Sender<SyncWake>,
    stop_tx: watch::Sender<bool>,
    cancel_flag: Arc<AtomicBool>,
    sse_connected: Arc<AtomicBool>,
    syncing: Arc<AtomicBool>,
    auth_required: Arc<AtomicBool>,
}

struct SyncPassGuard {
    active_passes: Arc<AtomicU32>,
    vault_syncing: Arc<AtomicBool>,
    activity_notify: Arc<Notify>,
}

impl SyncPassGuard {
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

impl Drop for SyncPassGuard {
    fn drop(&mut self) {
        self.vault_syncing.store(false, Ordering::SeqCst);
        self.active_passes.fetch_sub(1, Ordering::SeqCst);
        self.activity_notify.notify_waiters();
    }
}

/// Daemon-owned coordinator bridging `weftleaf-sync` to `LocalVaultStorage`, `IndexerCoordinator`,
/// IPC requests, and `weftleafd` lifecycle.
pub struct SyncCoordinator {
    storage: Arc<LocalVaultStorage>,
    profile: ProfilePaths,
    indexer: Option<Arc<IndexerCoordinator>>,
    engine: Arc<SyncEngine<LocalVaultSyncAdapter>>,
    shutdown_rx: watch::Receiver<bool>,
    activity_notify: Arc<Notify>,
    active_passes: Arc<AtomicU32>,
    runtimes: Arc<Mutex<HashMap<VaultId, VaultSyncRuntime>>>,
    debounce_duration: Duration,
    fallback_poll_duration: Duration,
}

impl SyncCoordinator {
    pub fn start(
        storage: Arc<LocalVaultStorage>,
        profile: ProfilePaths,
        indexer: Option<Arc<IndexerCoordinator>>,
        watch_rx: Option<mpsc::Receiver<VaultWatchHint>>,
        shutdown_rx: watch::Receiver<bool>,
        activity_notify: Arc<Notify>,
    ) -> Arc<Self> {
        let adapter = Arc::new(LocalVaultSyncAdapter::new(
            Arc::clone(&storage),
            profile.sync_bases_dir(),
            profile.sync_staging_dir(),
            profile.sync_cache_dir(),
        ));
        let engine = Arc::new(SyncEngine::new(adapter));

        let debounce_ms = std::env::var("WEFTLEAF_SYNC_DEBOUNCE_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .map(|v| v.clamp(50, 30_000))
            .unwrap_or(DEFAULT_LOCAL_DEBOUNCE_MS);
        let fallback_poll_ms = std::env::var("WEFTLEAF_SYNC_POLL_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .map(|v| v.clamp(500, 300_000))
            .unwrap_or(DEFAULT_FALLBACK_POLL_MS);

        let coord = Arc::new(Self {
            storage,
            profile,
            indexer,
            engine,
            shutdown_rx: shutdown_rx.clone(),
            activity_notify,
            active_passes: Arc::new(AtomicU32::new(0)),
            runtimes: Arc::new(Mutex::new(HashMap::new())),
            debounce_duration: Duration::from_millis(debounce_ms),
            fallback_poll_duration: Duration::from_millis(fallback_poll_ms),
        });

        // Boot background workers for every bound, enabled Notes vault.
        if let Ok(bindings) = coord.storage.state_db().list_sync_bindings() {
            for binding in bindings {
                if binding.sync_enabled {
                    coord.ensure_vault_worker_started(binding.vault_id);
                }
            }
        }

        // Consume filesystem watcher hints so external edits (Git/external editors) auto-sync
        // while downlink remote writes are filtered via `RemoteEchoSuppressor`.
        if let Some(mut rx) = watch_rx {
            let watch_coord = Arc::clone(&coord);
            let mut watch_shutdown = shutdown_rx;
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        changed = watch_shutdown.changed() => {
                            if changed.is_err() || *watch_shutdown.borrow() {
                                break;
                            }
                        }
                        hint = rx.recv() => {
                            let Some(hint) = hint else {
                                break;
                            };
                            watch_coord.handle_watch_hint(hint).await;
                        }
                    }
                }
            });
        }

        coord
    }

    pub fn active_passes(&self) -> u32 {
        self.active_passes.load(Ordering::SeqCst)
    }

    pub async fn wait_for_change(&self, vault_id: VaultId, generation: Option<u64>) -> Option<u64> {
        let mut changes = self
            .runtimes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&vault_id)?
            .content_generation
            .subscribe();
        let mut shutdown = self.shutdown_rx.clone();
        if Some(*changes.borrow_and_update()) == generation {
            tokio::select! {
                res = changes.changed() => { res.ok()?; }
                _ = shutdown.changed() => return None,
                _ = tokio::time::sleep(Duration::from_secs(30)) => {}
            }
        }
        Some(*changes.borrow())
    }

    pub fn cancel_all(&self) {
        let guard = self
            .runtimes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for rt in guard.values() {
            rt.cancel_flag.store(true, Ordering::SeqCst);
            let _ = rt.stop_tx.send(true);
        }
    }

    /// Schedules a debounced uplink pass when a local document/attachment changes via IPC.
    pub fn notify_local_change(&self, vault_id: VaultId) {
        let tx = {
            let guard = self
                .runtimes
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.get(&vault_id).map(|rt| rt.wake_tx.clone())
        };
        if let Some(tx) = tx {
            let _ = tx.try_send(SyncWake::LocalChanged);
        }
    }

    /// Stops any active worker for `vault_id` (used when removing or unbinding a vault).
    pub fn stop_vault(&self, vault_id: VaultId) {
        let removed = {
            let mut guard = self
                .runtimes
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.remove(&vault_id)
        };
        if let Some(rt) = removed {
            rt.cancel_flag.store(true, Ordering::SeqCst);
            let _ = rt.stop_tx.send(true);
        }
    }

    async fn handle_watch_hint(&self, hint: VaultWatchHint) {
        match hint {
            VaultWatchHint::PathChanged {
                vault_id,
                relative_path,
                ..
            } => {
                if !self.is_vault_runtime_active(vault_id) {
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
                    let rev = SourceRevision::from_bytes(&bytes);
                    storage.is_remote_write_echo(vault_id, &rel, &rev)
                })
                .await
                .unwrap_or(false);

                if is_echo {
                    debug!(
                        vault_id = %vault_id,
                        path = %relative_path,
                        "suppressed downlink remote-write watcher echo"
                    );
                } else {
                    self.notify_local_change(vault_id);
                }
            }
            VaultWatchHint::NeedsReconcile { vault_id, .. } => {
                if self.is_vault_runtime_active(vault_id) {
                    self.notify_local_change(vault_id);
                }
            }
        }
    }

    fn is_vault_runtime_active(&self, vault_id: VaultId) -> bool {
        let guard = self
            .runtimes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.contains_key(&vault_id)
    }

    fn ensure_vault_worker_started(self: &Arc<Self>, vault_id: VaultId) {
        let mut guard = self
            .runtimes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.contains_key(&vault_id) {
            return;
        }
        let (wake_tx, wake_rx) = mpsc::channel(32);
        let (stop_tx, stop_rx) = watch::channel(false);
        let pass_lock = Arc::new(AsyncMutex::new(()));
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let sse_connected = Arc::new(AtomicBool::new(false));
        let syncing = Arc::new(AtomicBool::new(false));
        let auth_required = Arc::new(AtomicBool::new(false));

        let rt = VaultSyncRuntime {
            content_generation: watch::channel(0).0,
            pass_lock: Arc::clone(&pass_lock),
            wake_tx: wake_tx.clone(),
            stop_tx,
            cancel_flag: Arc::clone(&cancel_flag),
            sse_connected: Arc::clone(&sse_connected),
            syncing: Arc::clone(&syncing),
            auth_required: Arc::clone(&auth_required),
        };
        guard.insert(vault_id, rt);
        drop(guard);

        let coord = Arc::clone(self);
        tokio::spawn(run_vault_sync_loop(
            coord,
            vault_id,
            wake_tx,
            wake_rx,
            stop_rx,
            pass_lock,
            cancel_flag,
            sse_connected,
            syncing,
            auth_required,
        ));
    }

    fn runtime_handles(
        &self,
        vault_id: VaultId,
    ) -> (
        Arc<AsyncMutex<()>>,
        Arc<AtomicBool>,
        Arc<AtomicBool>,
        Arc<AtomicBool>,
    ) {
        let guard = self
            .runtimes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(rt) = guard.get(&vault_id) {
            (
                Arc::clone(&rt.pass_lock),
                Arc::clone(&rt.cancel_flag),
                Arc::clone(&rt.syncing),
                Arc::clone(&rt.auth_required),
            )
        } else {
            (
                Arc::new(AsyncMutex::new(())),
                Arc::new(AtomicBool::new(false)),
                Arc::new(AtomicBool::new(false)),
                Arc::new(AtomicBool::new(false)),
            )
        }
    }

    /// Returns the live sync status for `vault_id`.
    pub fn get_sync_status(&self, vault_id: VaultId) -> Result<SyncBindingStatus, CoreError> {
        // Ensure vault exists.
        let _ = self.storage.state_db().get_vault(vault_id)?;
        let unresolved_recovery_count = self
            .storage
            .state_db()
            .list_unresolved_recoveries(vault_id)
            .map(|r| r.len())
            .unwrap_or(0);

        let Some(binding) = self.storage.state_db().get_sync_binding(vault_id)? else {
            return Ok(SyncBindingStatus::unbound(
                vault_id,
                unresolved_recovery_count,
            ));
        };

        let outbox = self
            .storage
            .state_db()
            .list_sync_outbox(vault_id)
            .unwrap_or_default();
        let conflict_outbox_count = outbox
            .iter()
            .filter(|i| i.status == OutboxStatus::Conflict.as_str())
            .count();
        let pending_outbox_count = outbox.len().saturating_sub(conflict_outbox_count);

        let (sse_connected, syncing, runtime_auth_required) = {
            let guard = self
                .runtimes
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.get(&vault_id).map_or((false, false, false), |rt| {
                (
                    rt.sse_connected.load(Ordering::SeqCst),
                    rt.syncing.load(Ordering::SeqCst),
                    rt.auth_required.load(Ordering::SeqCst),
                )
            })
        };

        let has_token = self
            .profile
            .load_sync_token(vault_id)
            .ok()
            .flatten()
            .is_some();
        let auth_error = runtime_auth_required
            || !has_token
            || binding
                .last_error
                .as_deref()
                .is_some_and(|e| e.contains("401"));

        let state = if !binding.sync_enabled {
            SyncStateKind::Paused
        } else if auth_error {
            SyncStateKind::AuthRequired
        } else if syncing {
            SyncStateKind::Syncing
        } else if binding.last_error.is_some() {
            SyncStateKind::Error
        } else {
            SyncStateKind::Idle
        };

        let remote_vault_id = VaultId::from_str(&binding.remote_vault_id).ok();

        Ok(SyncBindingStatus {
            vault_id,
            bound: true,
            state,
            sync_enabled: binding.sync_enabled,
            server_url: Some(binding.server_url),
            server_id: Some(binding.server_id),
            remote_vault_id,
            device_id: Some(binding.device_id),
            vault_epoch: binding.vault_epoch,
            enc_mode: Some(binding.enc_mode),
            applied_cursor: binding.applied_cursor,
            pending_outbox_count,
            conflict_outbox_count,
            unresolved_recovery_count,
            sse_connected,
            last_synced_at_ms: binding.last_synced_at_ms,
            last_error: if !has_token && binding.last_error.is_none() {
                Some("本地设备令牌缺失，请重新配对".to_string())
            } else {
                binding.last_error
            },
        })
    }

    /// Lists live sync statuses for all bound vaults.
    pub fn list_sync_statuses(&self) -> Result<Vec<SyncBindingStatus>, CoreError> {
        let bindings = self.storage.state_db().list_sync_bindings()?;
        let mut out = Vec::with_capacity(bindings.len());
        for b in bindings {
            if let Ok(st) = self.get_sync_status(b.vault_id) {
                out.push(st);
            }
        }
        Ok(out)
    }

    /// Pairs a local `VaultKind::Notes` vault with a remote `weftleaf-server` and executes an
    /// immediate initial bootstrap/sync pass.
    pub async fn pair_vault(
        self: &Arc<Self>,
        req: SyncPairingRequest,
    ) -> Result<SyncBindingStatus, CoreError> {
        let vault = self.storage.state_db().get_vault(req.vault_id)?;
        if vault.kind != VaultKind::Notes {
            return Err(CoreError::new(
                ErrorCode::PermissionDenied,
                "一期云同步仅支持普通笔记库（Notes），AI 记忆库暂不支持云同步",
            ));
        }
        if self
            .storage
            .state_db()
            .get_webdav_sync_binding(req.vault_id)?
            .is_some()
        {
            return Err(CoreError::new(
                ErrorCode::RevisionConflict,
                "当前笔记库已绑定 WebDAV 双向同步，请先解绑后再配对自托管云同步服务",
            ));
        }

        let (server_url, pairing_code, expected_server_id) = parse_pairing_input(&req)?;
        let device_name = req
            .device_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(default_device_name);

        let client = self
            .engine
            .http_client(&server_url, None)
            .map_err(map_sync_err)?;
        let paired = client
            .pair_device(&PairDeviceRequest {
                code: pairing_code,
                device_name,
            })
            .await
            .map_err(map_sync_err)?;

        if let Some(expected_id) = expected_server_id
            && !expected_id.is_empty()
            && paired.server_id != expected_id
        {
            return Err(CoreError::new(
                ErrorCode::PermissionDenied,
                format!(
                    "配对二维码中的 server_id ({expected_id}) 与服务端返回 ({}) 不一致，已中止绑定",
                    paired.server_id
                ),
            ));
        }

        let target_remote_vault = if let Some(requested_remote) = req.remote_vault_id {
            paired
                .vaults
                .iter()
                .find(|v| v.vault_id == requested_remote)
                .ok_or_else(|| {
                    CoreError::new(
                        ErrorCode::NotFound,
                        format!("配对码未授权访问远端笔记库 {requested_remote}"),
                    )
                })?
        } else {
            paired.vaults.first().ok_or_else(|| {
                CoreError::new(
                    ErrorCode::NotFound,
                    "服务端未返回任何可同步的远端笔记库，请先在服务端创建 Vault",
                )
            })?
        };

        // Stop any existing worker for this vault before rewriting binding/token.
        self.stop_vault(req.vault_id);

        // Save bearer token outside `state.sqlite` and Vault directory.
        self.profile
            .save_sync_token(req.vault_id, &paired.device_token)?;

        // Clear any stale objects/cursor from an older binding while keeping local notes untouched.
        let _ = self
            .storage
            .state_db()
            .clear_sync_objects_for_vault(req.vault_id);

        let record = SyncBindingRecord {
            vault_id: req.vault_id,
            server_url: server_url.clone(),
            server_id: paired.server_id,
            remote_vault_id: target_remote_vault.vault_id.to_string(),
            device_id: paired.device_id,
            vault_epoch: None,
            enc_mode: target_remote_vault.enc_mode.clone(),
            applied_cursor: 0,
            bootstrap_watermark: None,
            bootstrap_page_token: None,
            sync_enabled: true,
            last_synced_at_ms: None,
            last_error: None,
        };
        self.storage.state_db().upsert_sync_binding(&record)?;

        info!(
            vault_id = %req.vault_id,
            remote_vault_id = %target_remote_vault.vault_id,
            server_url = %server_url,
            "paired local vault with weftleaf sync server"
        );

        self.ensure_vault_worker_started(req.vault_id);

        // Run an immediate first pass so bootstrap & initial sync complete right away.
        if let Err(err) = self.trigger_sync_now(req.vault_id).await {
            warn!(
                vault_id = %req.vault_id,
                error = %err,
                "initial sync pass after pairing encountered an error (binding preserved)"
            );
        }

        self.get_sync_status(req.vault_id)
    }

    /// Runs a serialized bidirectional sync pass immediately for `vault_id`.
    pub async fn trigger_sync_now(
        self: &Arc<Self>,
        vault_id: VaultId,
    ) -> Result<SyncTriggerReport, CoreError> {
        let binding = self
            .storage
            .state_db()
            .get_sync_binding(vault_id)?
            .ok_or_else(|| CoreError::new(ErrorCode::NotFound, "当前笔记库尚未绑定云同步服务"))?;
        if !binding.sync_enabled {
            return Err(CoreError::new(
                ErrorCode::PermissionDenied,
                "当前笔记库已暂停云同步，请先恢复启用",
            ));
        }
        self.ensure_vault_worker_started(vault_id);
        let (pass_lock, cancel_flag, vault_syncing, auth_required) = self.runtime_handles(vault_id);
        let report = self
            .execute_sync_pass(
                vault_id,
                pass_lock,
                cancel_flag,
                vault_syncing,
                auth_required,
            )
            .await?;
        Ok(report_to_core(vault_id, report))
    }

    /// Pauses or resumes cloud sync for a bound vault without discarding binding/outbox.
    pub fn set_sync_enabled(
        self: &Arc<Self>,
        req: SyncSetEnabledRequest,
    ) -> Result<SyncBindingStatus, CoreError> {
        let mut binding = self
            .storage
            .state_db()
            .get_sync_binding(req.vault_id)?
            .ok_or_else(|| CoreError::new(ErrorCode::NotFound, "当前笔记库尚未绑定云同步服务"))?;
        binding.sync_enabled = req.enabled;
        self.storage.state_db().upsert_sync_binding(&binding)?;

        if req.enabled {
            self.ensure_vault_worker_started(req.vault_id);
            let tx = {
                let guard = self
                    .runtimes
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard.get(&req.vault_id).map(|rt| rt.wake_tx.clone())
            };
            if let Some(tx) = tx {
                let _ = tx.try_send(SyncWake::Immediate);
            }
        } else {
            self.stop_vault(req.vault_id);
        }

        self.get_sync_status(req.vault_id)
    }

    /// Unbinds a vault from its sync server, optionally revoking the remote device credential.
    /// Never deletes any local notes, attachments, or recovery files.
    pub async fn unbind_vault(&self, req: SyncUnbindRequest) -> Result<VaultId, CoreError> {
        self.stop_vault(req.vault_id);

        if req.revoke_remote_device
            && let Ok(Some(binding)) = self.storage.state_db().get_sync_binding(req.vault_id)
            && let Ok(Some(token)) = self.profile.load_sync_token(req.vault_id)
            && let Ok(client) = self.engine.http_client(&binding.server_url, Some(token))
            && let Err(err) = client.revoke_device(&binding.device_id).await
        {
            warn!(
                vault_id = %req.vault_id,
                device_id = %binding.device_id,
                error = %err,
                "best-effort remote device revocation failed during unbind; continuing local unbind"
            );
        }

        self.profile.remove_sync_token(req.vault_id);
        self.storage.state_db().delete_sync_binding(req.vault_id)?;
        info!(vault_id = %req.vault_id, "unbound vault from cloud sync (local files preserved)");
        Ok(req.vault_id)
    }

    async fn execute_sync_pass(
        &self,
        vault_id: VaultId,
        pass_lock: Arc<AsyncMutex<()>>,
        cancel_flag: Arc<AtomicBool>,
        vault_syncing: Arc<AtomicBool>,
        auth_required: Arc<AtomicBool>,
    ) -> Result<SyncPassReport, CoreError> {
        let _serial_guard = pass_lock.lock().await;
        if cancel_flag.load(Ordering::SeqCst) || *self.shutdown_rx.borrow() {
            return Err(CoreError::new(
                ErrorCode::Cancelled,
                "sync worker shutting down",
            ));
        }

        let binding = self
            .storage
            .state_db()
            .get_sync_binding(vault_id)?
            .ok_or_else(|| CoreError::new(ErrorCode::NotFound, "sync binding removed"))?;
        if !binding.sync_enabled {
            return Ok(SyncPassReport {
                applied_cursor: binding.applied_cursor,
                vault_epoch: binding.vault_epoch,
                ..SyncPassReport::default()
            });
        }

        let Some(token) = self.profile.load_sync_token(vault_id)? else {
            auth_required.store(true, Ordering::SeqCst);
            return Err(CoreError::new(
                ErrorCode::PermissionDenied,
                "本地设备同步凭据缺失，请重新配对",
            ));
        };

        let client = self
            .engine
            .http_client(&binding.server_url, Some(token))
            .map_err(map_sync_err)?;
        let _pass_guard = SyncPassGuard::enter(
            Arc::clone(&self.active_passes),
            Arc::clone(&vault_syncing),
            Arc::clone(&self.activity_notify),
        );

        let res = self
            .engine
            .run_sync_pass(vault_id, &client, AttachmentSyncPolicy::Eager, &cancel_flag)
            .await;

        match res {
            Ok(report) => {
                auth_required.store(false, Ordering::SeqCst);
                if (report.applied_cursor != binding.applied_cursor
                    || report.vault_epoch != binding.vault_epoch)
                    && let Some(rt) = self
                        .runtimes
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .get(&vault_id)
                {
                    rt.content_generation
                        .send_modify(|n| *n = n.wrapping_add(1));
                }
                if (report.pulled_changes > 0 || report.bootstrapped || report.auto_merged > 0)
                    && let Some(indexer) = &self.indexer
                    && let Err(err) = indexer.trigger_scan(vault_id)
                {
                    warn!(
                        vault_id = %vault_id,
                        error = %err,
                        "unable to trigger post-sync index scan"
                    );
                }
                Ok(report)
            }
            Err(SyncError::Unauthorized(msg)) => {
                auth_required.store(true, Ordering::SeqCst);
                Err(map_sync_err(SyncError::Unauthorized(msg)))
            }
            Err(err) => Err(map_sync_err(err)),
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_vault_sync_loop(
    coord: Arc<SyncCoordinator>,
    vault_id: VaultId,
    wake_tx: mpsc::Sender<SyncWake>,
    mut wake_rx: mpsc::Receiver<SyncWake>,
    mut stop_rx: watch::Receiver<bool>,
    pass_lock: Arc<AsyncMutex<()>>,
    cancel_flag: Arc<AtomicBool>,
    sse_connected: Arc<AtomicBool>,
    syncing: Arc<AtomicBool>,
    auth_required: Arc<AtomicBool>,
) {
    let mut shutdown_rx = coord.shutdown_rx.clone();

    // Spawn child SSE listener task for real-time wake-ups.
    let sse_coord = Arc::clone(&coord);
    let sse_wake_tx = wake_tx.clone();
    let sse_stop_rx = stop_rx.clone();
    let sse_shutdown_rx = shutdown_rx.clone();
    let sse_connected_child = Arc::clone(&sse_connected);
    let sse_auth_required = Arc::clone(&auth_required);
    tokio::spawn(async move {
        run_vault_sse_loop(
            sse_coord,
            vault_id,
            sse_wake_tx,
            sse_stop_rx,
            sse_shutdown_rx,
            sse_connected_child,
            sse_auth_required,
        )
        .await;
    });

    // Startup catch-up pass (non-blocking, serialized via `pass_lock`).
    let _ = wake_tx.try_send(SyncWake::Immediate);

    let mut debounce_deadline: Option<tokio::time::Instant> = None;
    let mut next_poll_at = tokio::time::Instant::now() + coord.fallback_poll_duration;

    loop {
        let debounce_fut = async {
            if let Some(dl) = debounce_deadline {
                tokio::time::sleep_until(dl).await;
            } else {
                std::future::pending::<()>().await;
            }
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
            wake = wake_rx.recv() => {
                let Some(wake) = wake else {
                    break;
                };
                if matches!(wake, SyncWake::LocalChanged) {
                    debounce_deadline.get_or_insert_with(|| tokio::time::Instant::now() + coord.debounce_duration);
                    continue;
                }
            }
            _ = debounce_fut => {}
            _ = tokio::time::sleep_until(next_poll_at) => {}
        }
        // One pass sees all hints already queued. Hints arriving during it stay queued.
        for _ in 0..wake_rx.len() {
            let _ = wake_rx.try_recv();
        }
        debounce_deadline = None;
        if !auth_required.load(Ordering::SeqCst)
            && let Err(err) = coord
                .execute_sync_pass(
                    vault_id,
                    Arc::clone(&pass_lock),
                    Arc::clone(&cancel_flag),
                    Arc::clone(&syncing),
                    Arc::clone(&auth_required),
                )
                .await
        {
            warn!(vault_id = %vault_id, error = %err, "background sync pass failed");
        }
        next_poll_at = next_poll_deadline(&coord, sse_connected.load(Ordering::SeqCst));
    }

    sse_connected.store(false, Ordering::SeqCst);
}

fn next_poll_deadline(coord: &SyncCoordinator, sse_connected: bool) -> tokio::time::Instant {
    let dur = if sse_connected {
        Duration::from_secs(SSE_SAFETY_RECONCILE_SECS)
    } else {
        coord.fallback_poll_duration
    };
    tokio::time::Instant::now() + dur
}

async fn run_vault_sse_loop(
    coord: Arc<SyncCoordinator>,
    vault_id: VaultId,
    wake_tx: mpsc::Sender<SyncWake>,
    mut stop_rx: watch::Receiver<bool>,
    mut shutdown_rx: watch::Receiver<bool>,
    sse_connected: Arc<AtomicBool>,
    auth_required: Arc<AtomicBool>,
) {
    let mut backoff_secs: u64 = 2;

    loop {
        if *stop_rx.borrow() || *shutdown_rx.borrow() {
            break;
        }
        if auth_required.load(Ordering::SeqCst) {
            sse_connected.store(false, Ordering::SeqCst);
            tokio::select! {
                _ = stop_rx.changed() => break,
                _ = shutdown_rx.changed() => break,
                _ = tokio::time::sleep(Duration::from_secs(15)) => continue,
            }
        }

        let binding = match coord.storage.state_db().get_sync_binding(vault_id) {
            Ok(Some(b)) if b.sync_enabled => b,
            _ => break,
        };
        let Ok(remote_vault_id) = VaultId::from_str(&binding.remote_vault_id) else {
            break;
        };
        let Ok(Some(token)) = coord.profile.load_sync_token(vault_id) else {
            auth_required.store(true, Ordering::SeqCst);
            continue;
        };
        let Ok(client) = coord.engine.http_client(&binding.server_url, Some(token)) else {
            break;
        };

        let connect_res = tokio::select! {
            _ = stop_rx.changed() => break,
            _ = shutdown_rx.changed() => break,
            res = client.subscribe_events(remote_vault_id) => res,
        };

        match connect_res {
            Ok(mut rx) => {
                sse_connected.store(true, Ordering::SeqCst);
                // Reconcile changes committed before the SSE subscription was established.
                let _ = wake_tx.try_send(SyncWake::Immediate);
                backoff_secs = 2;
                debug!(vault_id = %vault_id, %remote_vault_id, "sync SSE channel connected");
                loop {
                    tokio::select! {
                        _ = stop_rx.changed() => {
                            sse_connected.store(false, Ordering::SeqCst);
                            return;
                        }
                        _ = shutdown_rx.changed() => {
                            sse_connected.store(false, Ordering::SeqCst);
                            return;
                        }
                        ev = rx.recv() => {
                            let Some(ev) = ev else {
                                debug!(vault_id = %vault_id, "sync SSE stream closed; will reconnect");
                                break;
                            };
                            let should_pull = coord
                                .engine
                                .store()
                                .get_binding(vault_id)
                                .ok()
                                .flatten()
                                .is_none_or(|cur| {
                                    ev.latest_cursor > cur.applied_cursor
                                        || cur.vault_epoch.as_deref() != Some(ev.vault_epoch.as_str())
                                });
                            if should_pull {
                                let _ = wake_tx.try_send(SyncWake::Immediate);
                            }
                        }
                    }
                }
                sse_connected.store(false, Ordering::SeqCst);
                // Switch from the five-minute safety timer to the offline polling cadence.
                let _ = wake_tx.try_send(SyncWake::Immediate);
            }
            Err(SyncError::Unauthorized(_)) => {
                sse_connected.store(false, Ordering::SeqCst);
                auth_required.store(true, Ordering::SeqCst);
            }
            Err(err) => {
                sse_connected.store(false, Ordering::SeqCst);
                debug!(
                    vault_id = %vault_id,
                    error = %err,
                    backoff_secs,
                    "sync SSE connect failed; retrying with backoff"
                );
            }
        }

        // Jittered exponential backoff capped at 30s.
        let jitter_ms = (vault_id.as_uuid().as_bytes()[0] as u64 * 7) % 1000;
        let sleep_dur = Duration::from_secs(backoff_secs) + Duration::from_millis(jitter_ms);
        backoff_secs = (backoff_secs * 2).min(30);

        tokio::select! {
            _ = stop_rx.changed() => break,
            _ = shutdown_rx.changed() => break,
            _ = tokio::time::sleep(sleep_dur) => {}
        }
    }

    sse_connected.store(false, Ordering::SeqCst);
}

fn parse_pairing_input(
    req: &SyncPairingRequest,
) -> Result<(String, String, Option<String>), CoreError> {
    let raw_code = req.pairing_code.trim();
    if raw_code.is_empty() {
        return Err(CoreError::new(
            ErrorCode::InvalidPath,
            "请输入一次性配对码或粘贴服务端输出的配对 JSON",
        ));
    }

    let (server_url, code, expected_server_id) = if raw_code.starts_with('{') {
        let payload: PairingQrPayload = serde_json::from_str(raw_code).map_err(|err| {
            CoreError::new(ErrorCode::InvalidPath, format!("配对 JSON 解析失败：{err}"))
        })?;
        let url = if req.server_url.trim().is_empty() {
            payload.server_url
        } else {
            req.server_url.trim().to_string()
        };
        (url, payload.code, Some(payload.server_id))
    } else {
        (
            req.server_url.trim().to_string(),
            raw_code.to_string(),
            None,
        )
    };

    let clean_url = server_url.trim().trim_end_matches('/').to_string();
    if !(clean_url.starts_with("http://") || clean_url.starts_with("https://")) {
        return Err(CoreError::new(
            ErrorCode::InvalidPath,
            "服务器地址必须以 https:// 或 http:// 开头",
        ));
    }
    if code.trim().is_empty() {
        return Err(CoreError::new(ErrorCode::InvalidPath, "配对码不能为空"));
    }

    Ok((clean_url, code.trim().to_string(), expected_server_id))
}

fn default_device_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(|host| format!("Weftleaf ({host})"))
        .unwrap_or_else(|| "Weftleaf Desktop".to_string())
}

fn report_to_core(vault_id: VaultId, rep: SyncPassReport) -> SyncTriggerReport {
    SyncTriggerReport {
        vault_id,
        bootstrapped: rep.bootstrapped,
        enqueued_puts: rep.enqueued_puts,
        enqueued_deletes: rep.enqueued_deletes,
        pushed_commits: rep.pushed_commits,
        pulled_changes: rep.pulled_changes,
        auto_merged: rep.auto_merged,
        auto_composed_rename_edits: rep.auto_composed_rename_edits,
        conflicts_recorded: rep.conflicts_recorded,
        applied_cursor: rep.applied_cursor,
        vault_epoch: rep.vault_epoch,
    }
}

fn map_sync_err(err: SyncError) -> CoreError {
    match err {
        SyncError::Storage(core) => core,
        SyncError::Unauthorized(msg) => CoreError::new(
            ErrorCode::PermissionDenied,
            format!("同步鉴权失败 (401)：{msg}"),
        ),
        SyncError::Forbidden(msg) => CoreError::new(
            ErrorCode::PermissionDenied,
            format!("同步无权限 (403)：{msg}"),
        ),
        SyncError::NotFound(msg) => CoreError::new(ErrorCode::NotFound, msg),
        SyncError::BadRequest(msg) => CoreError::new(ErrorCode::InvalidPath, msg),
        SyncError::Cancelled => CoreError::new(ErrorCode::Cancelled, "同步操作已取消"),
        SyncError::RateLimited(msg) => {
            CoreError::new(ErrorCode::Busy, format!("服务端限流，请稍后重试：{msg}"))
        }
        SyncError::Transport(msg) => CoreError::new(
            ErrorCode::TransportDisconnected,
            format!("同步网络异常：{msg}"),
        ),
        other => CoreError::new(ErrorCode::Internal, other.to_string()),
    }
}

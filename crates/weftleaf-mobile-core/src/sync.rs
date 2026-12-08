//! Mobile cloud sync coordinator wiring `weftleaf-sync` into `MobileEngine` (Stage 3).
//!
//! Security & mobile invariants (CLOUD_SYNC_SPEC §05 & ANDROID_SPEC §02–05):
//! - Device bearer tokens stay strictly in memory (loaded from Android Keystore by Kotlin via
//!   `configure_vault_auth`); tokens are NEVER persisted into `state.sqlite` or Vault directories.
//! - HTTPS is enforced by default unless the caller explicitly passes `allow_insecure_http = true`.
//! - Mobile sync defaults to `AttachmentSyncPolicy::Lazy` (0 B of binary attachments downloaded
//!   until explicitly opened or pinned offline).
//! - Evictable attachment cache lives strictly in `cacheDir/blobs`, while `sync-bases` and
//!   `staging/outbox` live in persistent `filesDir`.

use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::future::Future;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::runtime::Runtime;
use tokio::sync::Mutex as AsyncMutex;
use tracing::{info, warn};
use weftleaf_core::{
    OperationId, RecoveryKind, SourceId, SourceRevision, VaultId, VaultIndexPort, VaultKind,
    VaultStoragePort, compute_path_fold_key,
};
use weftleaf_storage::path_security::{resolve_within_vault, validate_relative_path};
use weftleaf_storage::safe_replace::sync_parent_dir;
use weftleaf_storage::{
    AttachmentGovernanceQuery, LocalVaultIndex, LocalVaultStorage, RemoteAttachmentSnapshot,
    SyncBindingRecord, VaultFileKind, VaultScanScope, scan_vault_files,
};
use weftleaf_sync::{
    AttachmentSyncPolicy, ChangeKind, ENC_MODE_PLAIN_V1, LocalVaultSyncAdapter, MaterializedState,
    OutboxStatus, PAIRING_QR_VERSION, PairDeviceRequest, PairingQrPayload, SyncEngine, SyncError,
    SyncOutboxItem, SyncStore, is_eager_mobile_path,
};

use crate::error::MobileError;
use crate::layout::SandboxLayout;
use crate::sync_types::{
    AttachmentGovernanceEntryDto, AttachmentGovernanceInput, AttachmentGovernanceReportDto,
    AttachmentMetaDto, AttachmentStateDto, AttachmentSyncPolicyDto, BindVaultSyncInput,
    ClearSyncCacheResultDto, ConflictResolutionDto, DownloadAttachmentInput,
    DownloadAttachmentResultDto, ImportLocalFileInput, OutboxScanSummaryDto, PairDeviceInput,
    PairDeviceOutcome, PairingQrInfo, RecoveryPreviewDto, RemoteVaultInfo, ResolveConflictInput,
    ResolveConflictOutcome, RunSyncPassInput, SyncOutboxEntryDto, SyncPassSummaryDto, SyncStateDto,
    UnbindVaultSyncInput, UnpinAttachmentInput, VaultSyncStatusDto,
};
use crate::types::{ImportedAttachmentDto, RecoveryKindDto, SyncBadgeDto};

const DEFAULT_RECOVERY_PREVIEW_BYTES: usize = 64 * 1024;
const MAX_RECOVERY_PREVIEW_BYTES: usize = 512 * 1024;
const IMPORT_STREAM_BUF_BYTES: usize = 64 * 1024;
const MAX_IMPORT_ATTACHMENT_BYTES: u64 = 512 * 1024 * 1024;

#[derive(uniffi::Record)]
pub struct RemoteSyncChange {
    pub vault_epoch: String,
    pub latest_cursor: u64,
}

#[derive(uniffi::Object)]
pub struct MobileSyncEvents {
    events: AsyncMutex<tokio::sync::mpsc::Receiver<weftleaf_sync::SyncEventNotification>>,
}

#[uniffi::export]
impl MobileSyncEvents {
    pub async fn next_change(&self) -> Option<RemoteSyncChange> {
        let event = self.events.lock().await.recv().await?;
        Some(RemoteSyncChange {
            vault_epoch: event.vault_epoch,
            latest_cursor: event.latest_cursor,
        })
    }
}

struct VaultRuntimeState {
    pass_lock: Arc<AsyncMutex<()>>,
    syncing: AtomicBool,
    auth_required: AtomicBool,
    cancel_flag: AtomicBool,
}

impl VaultRuntimeState {
    fn new() -> Self {
        Self {
            pass_lock: Arc::new(AsyncMutex::new(())),
            syncing: AtomicBool::new(false),
            auth_required: AtomicBool::new(false),
            cancel_flag: AtomicBool::new(false),
        }
    }
}

pub(crate) struct MobileSyncCoordinator {
    runtime: Option<Runtime>,
    storage: Arc<LocalVaultStorage>,
    adapter: Arc<LocalVaultSyncAdapter>,
    engine: Arc<SyncEngine<LocalVaultSyncAdapter>>,
    layout: SandboxLayout,
    tokens: RwLock<HashMap<VaultId, String>>,
    vault_states: Mutex<HashMap<VaultId, Arc<VaultRuntimeState>>>,
}

impl Drop for MobileSyncCoordinator {
    fn drop(&mut self) {
        if let Some(rt) = self.runtime.take() {
            if tokio::runtime::Handle::try_current().is_ok() {
                rt.shutdown_background();
            } else {
                drop(rt);
            }
        }
    }
}

impl MobileSyncCoordinator {
    pub(crate) fn open_sync_events(
        &self,
        vault_id: VaultId,
        allow_insecure_http: bool,
    ) -> Result<Arc<MobileSyncEvents>, MobileError> {
        let binding = self
            .storage
            .state_db()
            .get_sync_binding(vault_id)?
            .ok_or_else(|| MobileError::not_found("当前笔记库尚未绑定云同步服务"))?;
        if !binding.sync_enabled {
            return Err(MobileError::permission_denied("当前笔记库已暂停云同步"));
        }
        let url = validate_server_url(&binding.server_url, allow_insecure_http)?;
        let token = self
            .get_token(vault_id)
            .ok_or_else(|| MobileError::unauthorized("本地设备同步凭据缺失"))?;
        let client = self.engine.http_client(&url, Some(token))?;
        let remote = parse_vault_id(&binding.remote_vault_id)?;
        let events = self.block_on(client.subscribe_events(remote))?;
        Ok(Arc::new(MobileSyncEvents {
            events: AsyncMutex::new(events),
        }))
    }

    pub(crate) fn new(
        storage: Arc<LocalVaultStorage>,
        layout: SandboxLayout,
        worker_threads: u32,
        max_blocking_threads: u32,
    ) -> Result<Self, MobileError> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(worker_threads.clamp(1, 8) as usize)
            .max_blocking_threads(max_blocking_threads.clamp(1, 16) as usize)
            .thread_name("weftleaf-mobile-sync")
            .enable_all()
            .build()
            .map_err(|err| {
                MobileError::internal(format!(
                    "failed to build bounded mobile Tokio runtime: {err}"
                ))
            })?;

        let adapter = Arc::new(LocalVaultSyncAdapter::new(
            Arc::clone(&storage),
            layout.sync_bases_dir.clone(),
            layout.staging_outbox_dir.clone(),
            layout.blobs_dir.clone(),
        ));
        let engine = Arc::new(SyncEngine::new(Arc::clone(&adapter)));

        Ok(Self {
            runtime: Some(runtime),
            storage,
            adapter,
            engine,
            layout,
            tokens: RwLock::new(HashMap::new()),
            vault_states: Mutex::new(HashMap::new()),
        })
    }

    pub(crate) fn shutdown_all(&self) {
        let states = self
            .vault_states
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for state in states.values() {
            state.cancel_flag.store(true, Ordering::SeqCst);
        }
    }

    fn vault_state(&self, vault_id: VaultId) -> Arc<VaultRuntimeState> {
        let mut states = self
            .vault_states
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Arc::clone(
            states
                .entry(vault_id)
                .or_insert_with(|| Arc::new(VaultRuntimeState::new())),
        )
    }

    /// Runs an async future on the engine's bounded Tokio runtime.
    ///
    /// On Android JVM / IO threads this calls `self.runtime.block_on` directly.
    /// If invoked from inside another Tokio runtime (e.g. Rust `#[tokio::test]`), it hops onto a
    /// scoped OS thread so `block_on` never panics.
    fn block_on<F>(&self, fut: F) -> F::Output
    where
        F: Future + Send,
        F::Output: Send,
    {
        let runtime = self
            .runtime
            .as_ref()
            .expect("mobile sync runtime alive while coordinator is borrowed");
        if tokio::runtime::Handle::try_current().is_ok() {
            std::thread::scope(|scope| {
                scope
                    .spawn(move || runtime.block_on(fut))
                    .join()
                    .expect("mobile sync runtime worker thread panicked")
            })
        } else {
            runtime.block_on(fut)
        }
    }

    // ── Pairing & Credential Injection ───────────────────────────────────────

    pub(crate) fn parse_pairing_qr(payload: &str) -> Result<PairingQrInfo, MobileError> {
        let trimmed = payload.trim();
        if trimmed.is_empty() {
            return Err(MobileError::invalid_input("配对二维码内容不能为空"));
        }
        let parsed: PairingQrPayload = serde_json::from_str(trimmed)
            .map_err(|err| MobileError::invalid_input(format!("无法解析配对二维码 JSON: {err}")))?;
        if parsed.v != PAIRING_QR_VERSION {
            return Err(MobileError::UnsupportedOperation {
                detail: format!("不支持的配对二维码协议版本 v{}", parsed.v),
            });
        }
        let server_url = parsed.server_url.trim().trim_end_matches('/').to_string();
        if !server_url.starts_with("https://") && !server_url.starts_with("http://") {
            return Err(MobileError::invalid_input(
                "配对二维码中的 server_url 必须以 https:// 或 http:// 开头",
            ));
        }
        let code = parsed.code.trim().to_string();
        if code.is_empty() {
            return Err(MobileError::invalid_input("配对二维码缺少 code"));
        }
        let server_id = parsed.server_id.trim().to_string();
        if server_id.is_empty() {
            return Err(MobileError::invalid_input("配对二维码缺少 server_id"));
        }
        Ok(PairingQrInfo {
            version: parsed.v,
            server_url,
            server_id,
            code,
        })
    }

    pub(crate) fn pair_device(
        &self,
        req: PairDeviceInput,
    ) -> Result<PairDeviceOutcome, MobileError> {
        let server_url = validate_server_url(&req.server_url, req.allow_insecure_http)?;
        let code = req.pairing_code.trim().to_string();
        if code.is_empty() {
            return Err(MobileError::invalid_input("配对码不能为空"));
        }
        let device_name = req.device_name.trim().to_string();
        let device_name = if device_name.is_empty() {
            "Weftleaf Android".to_string()
        } else {
            device_name
        };
        let expected_server_id = req
            .expected_server_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        let client = self.engine.http_client(&server_url, None)?;
        let resp = self.block_on(async {
            client
                .pair_device(&PairDeviceRequest { code, device_name })
                .await
        })?;

        if let Some(expected) = expected_server_id
            && resp.server_id != expected
        {
            return Err(MobileError::permission_denied(format!(
                "配对服务端 server_id ({}) 与二维码声明 ({expected}) 不一致，已拒绝配对",
                resp.server_id
            )));
        }

        let vaults = resp
            .vaults
            .into_iter()
            .map(|v| RemoteVaultInfo {
                vault_id: v.vault_id.to_string(),
                display_name: v.display_name,
                vault_epoch: v.vault_epoch,
                enc_mode: v.enc_mode,
            })
            .collect();

        Ok(PairDeviceOutcome {
            device_id: resp.device_id,
            device_token: resp.device_token,
            server_id: resp.server_id,
            server_url,
            vaults,
        })
    }

    pub(crate) fn bind_vault(
        &self,
        req: BindVaultSyncInput,
    ) -> Result<VaultSyncStatusDto, MobileError> {
        let vault_id = parse_vault_id(&req.vault_id)?;
        let remote_vault_id = parse_vault_id(&req.remote_vault_id)?;
        let server_url = validate_server_url(&req.server_url, req.allow_insecure_http)?;
        let server_id = req.server_id.trim().to_string();
        let device_id = req.device_id.trim().to_string();
        let token = req.device_token.trim().to_string();
        if server_id.is_empty() || device_id.is_empty() || token.is_empty() {
            return Err(MobileError::invalid_input(
                "server_id、device_id 与 device_token 均不能为空",
            ));
        }
        let enc_mode = {
            let trimmed = req.enc_mode.trim();
            if trimmed.is_empty() {
                ENC_MODE_PLAIN_V1.to_string()
            } else {
                trimmed.to_string()
            }
        };

        let vault = self.storage.state_db().get_vault(vault_id)?;
        if vault.kind != VaultKind::Notes {
            return Err(MobileError::permission_denied(
                "一期云同步仅支持普通笔记库（Notes），AI 记忆库暂不支持云同步",
            ));
        }

        // Clear any stale baseline objects from a prior binding while preserving local notes & outbox.
        let _ = self
            .storage
            .state_db()
            .clear_sync_objects_for_vault(vault_id);

        let record = SyncBindingRecord {
            vault_id,
            server_url,
            server_id,
            remote_vault_id: remote_vault_id.to_string(),
            device_id,
            vault_epoch: None,
            enc_mode,
            applied_cursor: 0,
            bootstrap_watermark: None,
            bootstrap_page_token: None,
            sync_enabled: true,
            last_synced_at_ms: None,
            last_error: None,
        };
        self.storage.state_db().upsert_sync_binding(&record)?;

        {
            let mut guard = self
                .tokens
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.insert(vault_id, token);
        }
        let state = self.vault_state(vault_id);
        state.auth_required.store(false, Ordering::SeqCst);
        state.cancel_flag.store(false, Ordering::SeqCst);

        info!(
            vault_id = %vault_id,
            remote_vault_id = %remote_vault_id,
            "bound mobile local vault for cloud sync"
        );
        self.get_sync_status(vault_id)
    }

    pub(crate) fn configure_vault_auth(
        &self,
        vault_id: VaultId,
        device_token: String,
    ) -> Result<(), MobileError> {
        // Ensure vault exists.
        let _ = self.storage.state_db().get_vault(vault_id)?;
        let token = device_token.trim().to_string();
        if token.is_empty() {
            return Err(MobileError::invalid_input("device_token 不能为空"));
        }
        {
            let mut guard = self
                .tokens
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.insert(vault_id, token);
        }
        let state = self.vault_state(vault_id);
        state.auth_required.store(false, Ordering::SeqCst);
        Ok(())
    }

    pub(crate) fn clear_vault_auth(&self, vault_id: VaultId) {
        let mut guard = self
            .tokens
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.remove(&vault_id);
    }

    pub(crate) fn set_sync_enabled(
        &self,
        vault_id: VaultId,
        enabled: bool,
    ) -> Result<VaultSyncStatusDto, MobileError> {
        let mut binding = self
            .storage
            .state_db()
            .get_sync_binding(vault_id)?
            .ok_or_else(|| MobileError::not_found("当前笔记库尚未绑定云同步服务"))?;
        binding.sync_enabled = enabled;
        self.storage.state_db().upsert_sync_binding(&binding)?;
        if !enabled {
            let state = self.vault_state(vault_id);
            state.cancel_flag.store(true, Ordering::SeqCst);
        } else {
            let state = self.vault_state(vault_id);
            state.cancel_flag.store(false, Ordering::SeqCst);
        }
        self.get_sync_status(vault_id)
    }

    pub(crate) fn unbind_vault(&self, req: UnbindVaultSyncInput) -> Result<(), MobileError> {
        let vault_id = parse_vault_id(&req.vault_id)?;
        let state = self.vault_state(vault_id);
        state.cancel_flag.store(true, Ordering::SeqCst);

        if req.revoke_remote_device
            && let Ok(Some(binding)) = self.storage.state_db().get_sync_binding(vault_id)
            && let Some(token) = self.get_token(vault_id)
            && let Ok(valid_url) = validate_server_url(&binding.server_url, req.allow_insecure_http)
            && let Ok(client) = self.engine.http_client(&valid_url, Some(token))
        {
            let device_id = binding.device_id.clone();
            if let Err(err) = self.block_on(async { client.revoke_device(&device_id).await }) {
                warn!(
                    vault_id = %vault_id,
                    device_id = %device_id,
                    error = %err,
                    "best-effort remote device revocation failed during mobile unbind; continuing local unbind"
                );
            }
        }

        // Remove staged outbox snapshot files belonging to this vault before clearing DB rows.
        if let Ok(items) = self.storage.state_db().list_sync_outbox(vault_id) {
            for item in items {
                if let Some(staged) = item.staged_blob_path {
                    let _ = self.adapter.remove_staged_bytes(&staged);
                }
            }
        }

        self.clear_vault_auth(vault_id);
        self.storage.state_db().delete_sync_binding(vault_id)?;
        state.auth_required.store(false, Ordering::SeqCst);
        info!(vault_id = %vault_id, "unbound mobile vault from cloud sync (local files preserved)");
        Ok(())
    }

    fn get_token(&self, vault_id: VaultId) -> Option<String> {
        let guard = self
            .tokens
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.get(&vault_id).cloned()
    }

    // ── Status, Outbox Staging & Sync Badges ─────────────────────────────────

    pub(crate) fn get_sync_status(
        &self,
        vault_id: VaultId,
    ) -> Result<VaultSyncStatusDto, MobileError> {
        let _ = self.storage.state_db().get_vault(vault_id)?;
        let unresolved_recovery_count = self
            .storage
            .state_db()
            .list_unresolved_recoveries(vault_id)
            .map(|r| r.len() as u64)
            .unwrap_or(0);

        let Some(binding) = self.storage.state_db().get_sync_binding(vault_id)? else {
            return Ok(VaultSyncStatusDto {
                vault_id: vault_id.to_string(),
                bound: false,
                state: SyncStateDto::Unbound,
                sync_enabled: false,
                server_url: None,
                server_id: None,
                remote_vault_id: None,
                device_id: None,
                vault_epoch: None,
                enc_mode: None,
                applied_cursor: 0,
                pending_outbox_count: 0,
                conflict_outbox_count: 0,
                unresolved_recovery_count,
                has_auth_token: false,
                last_synced_at_ms: None,
                last_error: None,
            });
        };

        let outbox = self
            .storage
            .state_db()
            .list_sync_outbox(vault_id)
            .unwrap_or_default();
        let conflict_outbox_count = outbox
            .iter()
            .filter(|i| i.status == OutboxStatus::Conflict.as_str())
            .count() as u64;
        let pending_outbox_count = (outbox.len() as u64).saturating_sub(conflict_outbox_count);

        let has_auth_token = self.get_token(vault_id).is_some();
        let (syncing, runtime_auth_required) = {
            let states = self
                .vault_states
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            states.get(&vault_id).map_or((false, false), |st| {
                (
                    st.syncing.load(Ordering::SeqCst),
                    st.auth_required.load(Ordering::SeqCst),
                )
            })
        };

        let auth_error = runtime_auth_required
            || !has_auth_token
            || binding.last_error.as_deref().is_some_and(|e| {
                e.contains("401") || e.to_ascii_lowercase().contains("unauthorized")
            });

        let state = if !binding.sync_enabled {
            SyncStateDto::Paused
        } else if auth_error {
            SyncStateDto::AuthRequired
        } else if syncing {
            SyncStateDto::Syncing
        } else if binding.last_error.is_some() {
            SyncStateDto::Error
        } else {
            SyncStateDto::Idle
        };

        Ok(VaultSyncStatusDto {
            vault_id: vault_id.to_string(),
            bound: true,
            state,
            sync_enabled: binding.sync_enabled,
            server_url: Some(binding.server_url),
            server_id: Some(binding.server_id),
            remote_vault_id: Some(binding.remote_vault_id),
            device_id: Some(binding.device_id),
            vault_epoch: binding.vault_epoch,
            enc_mode: Some(binding.enc_mode),
            applied_cursor: binding.applied_cursor,
            pending_outbox_count,
            conflict_outbox_count,
            unresolved_recovery_count,
            has_auth_token,
            last_synced_at_ms: binding.last_synced_at_ms,
            last_error: if !has_auth_token && binding.last_error.is_none() {
                Some("设备凭据尚未从 Keystore 注入或已清除，请解锁或重新配对".to_string())
            } else {
                binding.last_error
            },
        })
    }

    pub(crate) fn list_outbox(
        &self,
        vault_id: VaultId,
    ) -> Result<Vec<SyncOutboxEntryDto>, MobileError> {
        let _ = self.storage.state_db().get_vault(vault_id)?;
        let rows = self.storage.state_db().list_sync_outbox(vault_id)?;
        Ok(rows
            .into_iter()
            .map(|row| SyncOutboxEntryDto {
                op_id: row.op_id.to_string(),
                vault_id: row.vault_id.to_string(),
                source_id: row.source_id.to_string(),
                kind: row.kind,
                target_path: row.target_path,
                blob_id: row.blob_id,
                byte_length: row.byte_length,
                status: row.status,
                attempt_count: row.attempt_count,
                last_error_code: row.last_error_code,
                last_error: row.last_error,
                created_at_ms: row.created_at_ms,
                updated_at_ms: row.updated_at_ms,
            })
            .collect())
    }

    pub(crate) fn scan_outbox(
        &self,
        vault_id: VaultId,
    ) -> Result<OutboxScanSummaryDto, MobileError> {
        let _ = self.storage.state_db().get_vault(vault_id)?;
        let (enqueued_puts, enqueued_deletes) = self.engine.scan_and_enqueue(vault_id)?;
        let total_pending = self
            .storage
            .state_db()
            .list_sync_outbox(vault_id)?
            .into_iter()
            .filter(|i| i.status != OutboxStatus::Conflict.as_str())
            .count() as u64;
        Ok(OutboxScanSummaryDto {
            vault_id: vault_id.to_string(),
            enqueued_puts: enqueued_puts as u64,
            enqueued_deletes: enqueued_deletes as u64,
            total_pending,
        })
    }

    /// Best-effort immediate O(1) outbox staging right after a local write (offline-first!).
    ///
    /// Guarantees that even if Android kills the app milliseconds after `save_document` while
    /// offline, `sync_outbox` and `staging/outbox/` already hold the immutable snapshot + `op_id`.
    pub(crate) fn enqueue_local_put_if_bound(
        &self,
        vault_id: VaultId,
        source_id: SourceId,
        relative_path: &str,
        preferred_op_id: Option<OperationId>,
    ) {
        let Ok(Some(_binding)) = self.storage.state_db().get_sync_binding(vault_id) else {
            return;
        };
        let Ok(Some(raw_bytes)) = self.adapter.read_local_file(vault_id, relative_path) else {
            return;
        };
        let rev = SourceRevision::from_bytes(&raw_bytes);

        let base = self.adapter.get_object(vault_id, source_id).ok().flatten();
        let matches_base = base.as_ref().is_some_and(|b| {
            !b.base_deleted
                && b.base_path.as_deref() == Some(relative_path)
                && b.base_blob_id.as_deref() == Some(rev.as_str())
        });
        if matches_base {
            return;
        }

        let existing_outbox = self.adapter.list_outbox(vault_id).unwrap_or_default();
        let existing_for_source = existing_outbox
            .iter()
            .find(|item| item.source_id == source_id);
        if let Some(pending) = existing_for_source
            && pending.kind == ChangeKind::Put
            && pending.status != OutboxStatus::Conflict
            && pending.target_path.as_deref() == Some(relative_path)
            && pending.blob_id.as_deref() == Some(rev.as_str())
        {
            return;
        }

        // Choose a conflict-free `op_id` (preferring caller-supplied `operation_id` if unused).
        let op_id = match preferred_op_id {
            Some(candidate)
                if !existing_outbox
                    .iter()
                    .any(|item| item.op_id == candidate && item.source_id != source_id) =>
            {
                candidate
            }
            _ => OperationId::new(),
        };

        let Ok(staged_path) = self.adapter.stage_outbox_bytes(vault_id, op_id, &raw_bytes) else {
            warn!(vault_id = %vault_id, source_id = %source_id, "failed to stage outbox bytes after local write");
            return;
        };

        if let Some(old) = existing_for_source
            && old.op_id != op_id
        {
            if let Some(old_staged) = &old.staged_blob_path {
                let _ = self.adapter.remove_staged_bytes(old_staged);
            }
            let _ = self.adapter.delete_outbox(old.op_id);
        }

        let now = now_unix_ms();
        let expected_head = base.map_or(0, |b| b.base_head_version);
        let item = SyncOutboxItem {
            op_id,
            vault_id,
            source_id,
            expected_head_version: expected_head,
            kind: ChangeKind::Put,
            target_path: Some(relative_path.to_string()),
            target_path_fold_key: Some(compute_path_fold_key(relative_path)),
            blob_id: Some(rev.as_str().to_string()),
            byte_length: Some(raw_bytes.len() as u64),
            staged_blob_path: Some(staged_path),
            status: OutboxStatus::Pending,
            attempt_count: 0,
            next_attempt_at_ms: None,
            last_error_code: None,
            last_error: None,
            created_at_ms: now,
            updated_at_ms: now,
        };
        if let Err(err) = self.adapter.upsert_outbox(&item) {
            warn!(vault_id = %vault_id, source_id = %source_id, error = %err, "failed to upsert sync_outbox after local write");
        }
    }

    pub(crate) fn enqueue_local_delete_if_bound(
        &self,
        vault_id: VaultId,
        source_id: SourceId,
        preferred_op_id: Option<OperationId>,
    ) {
        let Ok(Some(_binding)) = self.storage.state_db().get_sync_binding(vault_id) else {
            return;
        };
        let base = self.adapter.get_object(vault_id, source_id).ok().flatten();
        let existing_outbox = self.adapter.list_outbox(vault_id).unwrap_or_default();
        let existing_for_source = existing_outbox
            .iter()
            .find(|item| item.source_id == source_id);

        // If the server has never seen this source, simply drop any pending local Put!
        let Some(base_obj) = base.filter(|b| !b.base_deleted) else {
            if let Some(old) = existing_for_source {
                if let Some(old_staged) = &old.staged_blob_path {
                    let _ = self.adapter.remove_staged_bytes(old_staged);
                }
                let _ = self.adapter.delete_outbox(old.op_id);
            }
            return;
        };

        if let Some(pending) = existing_for_source
            && pending.kind == ChangeKind::Delete
            && pending.status != OutboxStatus::Conflict
        {
            return;
        }

        if let Some(old) = existing_for_source {
            if let Some(old_staged) = &old.staged_blob_path {
                let _ = self.adapter.remove_staged_bytes(old_staged);
            }
            let _ = self.adapter.delete_outbox(old.op_id);
        }

        let op_id = match preferred_op_id {
            Some(candidate) if !existing_outbox.iter().any(|i| i.op_id == candidate) => candidate,
            _ => OperationId::new(),
        };
        let now = now_unix_ms();
        let item = SyncOutboxItem {
            op_id,
            vault_id,
            source_id,
            expected_head_version: base_obj.base_head_version,
            kind: ChangeKind::Delete,
            target_path: None,
            target_path_fold_key: None,
            blob_id: None,
            byte_length: None,
            staged_blob_path: None,
            status: OutboxStatus::Pending,
            attempt_count: 0,
            next_attempt_at_ms: None,
            last_error_code: None,
            last_error: None,
            created_at_ms: now,
            updated_at_ms: now,
        };
        if let Err(err) = self.adapter.upsert_outbox(&item) {
            warn!(vault_id = %vault_id, source_id = %source_id, error = %err, "failed to upsert delete in sync_outbox");
        }
    }

    /// Computes the four-state `SyncBadgeDto` (ANDROID_SPEC §05.1) for a document.
    pub(crate) fn compute_document_sync_badge(
        &self,
        vault_id: VaultId,
        source_id: SourceId,
        relative_path: &str,
        current_revision: &str,
        has_conflict_recovery: bool,
    ) -> SyncBadgeDto {
        if has_conflict_recovery {
            return SyncBadgeDto::Conflict;
        }
        let has_unresolved_conflict = self
            .storage
            .state_db()
            .latest_unresolved_recovery_for_source(source_id)
            .ok()
            .flatten()
            .is_some_and(|rec| rec.kind == RecoveryKind::ConflictCopy);
        if has_unresolved_conflict {
            return SyncBadgeDto::Conflict;
        }

        let Ok(Some(_binding)) = self.storage.state_db().get_sync_binding(vault_id) else {
            return SyncBadgeDto::SavedLocal;
        };

        if let Ok(outbox) = self.storage.state_db().list_sync_outbox(vault_id)
            && let Some(item) = outbox.into_iter().find(|i| i.source_id == source_id)
        {
            return if item.status == OutboxStatus::Conflict.as_str() {
                SyncBadgeDto::Conflict
            } else {
                SyncBadgeDto::PendingSync
            };
        }

        if let Ok(Some(obj)) = self.storage.state_db().get_sync_object(vault_id, source_id)
            && !obj.base_deleted
            && obj.base_path.as_deref() == Some(relative_path)
            && obj.base_blob_id.as_deref() == Some(current_revision)
        {
            return SyncBadgeDto::Synced;
        }

        SyncBadgeDto::PendingSync
    }

    // ── Serialized Bidirectional Sync Pass ───────────────────────────────────

    pub(crate) fn run_sync_pass(
        &self,
        req: RunSyncPassInput,
        index: &LocalVaultIndex,
        external_cancel: Option<&AtomicBool>,
        engine_shutdown: &AtomicBool,
    ) -> Result<SyncPassSummaryDto, MobileError> {
        let vault_id = parse_vault_id(&req.vault_id)?;
        let binding = self
            .storage
            .state_db()
            .get_sync_binding(vault_id)?
            .ok_or_else(|| MobileError::not_found("当前笔记库尚未绑定云同步服务"))?;
        if !binding.sync_enabled {
            return Err(MobileError::permission_denied(
                "当前笔记库已暂停云同步，请先恢复启用",
            ));
        }

        let server_url = validate_server_url(&binding.server_url, req.allow_insecure_http)?;
        let state = self.vault_state(vault_id);
        let Some(token) = self.get_token(vault_id) else {
            state.auth_required.store(true, Ordering::SeqCst);
            return Err(MobileError::unauthorized(
                "本地设备凭据未注入，请先调用 configure_vault_auth 或重新配对",
            ));
        };

        let policy = match req.attachment_policy.unwrap_or_default() {
            AttachmentSyncPolicyDto::Lazy => AttachmentSyncPolicy::Lazy,
            AttachmentSyncPolicyDto::Eager => AttachmentSyncPolicy::Eager,
        };
        let client = self.engine.http_client(&server_url, Some(token))?;
        let combined_cancel = Arc::new(AtomicBool::new(false));
        let deadline = req.deadline_ms.map(Duration::from_millis);
        let sync_engine = Arc::clone(&self.engine);
        let state_ref = Arc::clone(&state);

        // Pre-check cancellation before acquiring pass lock.
        if engine_shutdown.load(Ordering::SeqCst)
            || external_cancel.is_some_and(|c| c.load(Ordering::SeqCst))
        {
            return Err(MobileError::cancelled("sync pass cancelled before start"));
        }

        let pass_result = self.block_on(async {
            let _serial = state_ref.pass_lock.lock().await;
            state_ref.cancel_flag.store(false, Ordering::SeqCst);
            state_ref.syncing.store(true, Ordering::SeqCst);

            struct SyncingGuard(Arc<VaultRuntimeState>);
            impl Drop for SyncingGuard {
                fn drop(&mut self) {
                    self.0.syncing.store(false, Ordering::SeqCst);
                }
            }
            let _syncing_guard = SyncingGuard(Arc::clone(&state_ref));

            let sync_fut = sync_engine.run_sync_pass(vault_id, &client, policy, &combined_cancel);
            tokio::pin!(sync_fut);

            let mut poll_interval = tokio::time::interval(Duration::from_millis(25));
            let deadline_sleep = async {
                match deadline {
                    Some(d) => tokio::time::sleep(d).await,
                    None => std::future::pending::<()>().await,
                }
            };
            tokio::pin!(deadline_sleep);

            loop {
                tokio::select! {
                    res = &mut sync_fut => break res,
                    _ = &mut deadline_sleep => {
                        combined_cancel.store(true, Ordering::SeqCst);
                        break Err(SyncError::Cancelled);
                    }
                    _ = poll_interval.tick() => {
                        let should_cancel = engine_shutdown.load(Ordering::SeqCst)
                            || state_ref.cancel_flag.load(Ordering::SeqCst)
                            || external_cancel.is_some_and(|c| c.load(Ordering::SeqCst));
                        if should_cancel {
                            combined_cancel.store(true, Ordering::SeqCst);
                            break Err(SyncError::Cancelled);
                        }
                    }
                }
            }
        });

        let report = match pass_result {
            Ok(report) => {
                state.auth_required.store(false, Ordering::SeqCst);
                report
            }
            Err(SyncError::Unauthorized(msg)) => {
                state.auth_required.store(true, Ordering::SeqCst);
                return Err(MobileError::unauthorized(msg));
            }
            Err(err) => return Err(MobileError::from(err)),
        };

        // Immediately refresh FTS5 index when remote changes or merges updated local vault files
        // so synced notes are searchable offline right away.
        let mut indexed_after_pull = false;
        if report.pulled_changes > 0 || report.bootstrapped || report.auto_merged > 0 {
            let fallback_cancel = AtomicBool::new(false);
            let cancel_ref = external_cancel.unwrap_or(&fallback_cancel);
            match index.scan_vault_incremental(vault_id, cancel_ref) {
                Ok(_) => indexed_after_pull = true,
                Err(err) => {
                    warn!(
                        vault_id = %vault_id,
                        error = %err,
                        "post-sync incremental FTS5 scan failed; marking vault index stale"
                    );
                    index.mark_vault_stale(vault_id);
                }
            }
        }

        let status = self.get_sync_status(vault_id)?;
        Ok(SyncPassSummaryDto {
            vault_id: vault_id.to_string(),
            bootstrapped: report.bootstrapped,
            enqueued_puts: report.enqueued_puts as u64,
            enqueued_deletes: report.enqueued_deletes as u64,
            pushed_commits: report.pushed_commits as u64,
            pulled_changes: report.pulled_changes as u64,
            auto_merged: report.auto_merged as u64,
            auto_composed_rename_edits: report.auto_composed_rename_edits as u64,
            conflicts_recorded: report.conflicts_recorded as u64,
            lazy_metadata_only: report.lazy_metadata_only as u64,
            applied_cursor: report.applied_cursor,
            vault_epoch: report.vault_epoch,
            indexed_after_pull,
            status,
        })
    }

    // ── Conflict Recovery Preview & Resolution ───────────────────────────────

    pub(crate) fn read_recovery_preview(
        &self,
        vault_id: VaultId,
        recovery_id: &str,
        max_bytes: Option<u64>,
    ) -> Result<RecoveryPreviewDto, MobileError> {
        let recoveries = self
            .storage
            .state_db()
            .list_unresolved_recoveries(vault_id)?;
        let rec = recoveries
            .into_iter()
            .find(|r| r.recovery_id == recovery_id)
            .ok_or_else(|| MobileError::not_found(format!("recovery `{recovery_id}` not found")))?;

        let path = PathBuf::from(&rec.recovery_path);
        let meta = std::fs::metadata(&path).map_err(|err| MobileError::SourceUnreadable {
            detail: format!("无法读取恢复副本 `{}`: {err}", rec.recovery_path),
        })?;
        let size_bytes = meta.len();
        let cap = max_bytes
            .map(|m| (m as usize).clamp(1024, MAX_RECOVERY_PREVIEW_BYTES))
            .unwrap_or(DEFAULT_RECOVERY_PREVIEW_BYTES);

        let mut file = File::open(&path).map_err(|err| MobileError::SourceUnreadable {
            detail: format!("无法打开恢复副本 `{}`: {err}", rec.recovery_path),
        })?;
        let to_read = (size_bytes as usize).min(cap);
        let mut buf = vec![0u8; to_read];
        file.read_exact(&mut buf)
            .map_err(|err| MobileError::SourceUnreadable {
                detail: format!("读取恢复副本失败: {err}"),
            })?;
        let truncated = size_bytes > to_read as u64;

        let (is_text, text_preview) = match std::str::from_utf8(&buf) {
            Ok(s) => (
                true,
                Some(s.strip_prefix('\u{feff}').unwrap_or(s).to_string()),
            ),
            Err(err) if truncated && err.valid_up_to() > 0 => {
                let valid = std::str::from_utf8(&buf[..err.valid_up_to()]).ok();
                (
                    valid.is_some(),
                    valid.map(|s| s.strip_prefix('\u{feff}').unwrap_or(s).to_string()),
                )
            }
            Err(_) => (false, None),
        };

        Ok(RecoveryPreviewDto {
            recovery_id: rec.recovery_id,
            source_id: rec.source_id.to_string(),
            relative_path: rec.relative_path,
            recovery_path: rec.recovery_path,
            kind: RecoveryKindDto::from(rec.kind),
            size_bytes,
            is_text,
            text_preview,
            truncated,
        })
    }

    pub(crate) fn resolve_conflict(
        &self,
        req: ResolveConflictInput,
        index: &LocalVaultIndex,
    ) -> Result<ResolveConflictOutcome, MobileError> {
        let vault_id = parse_vault_id(&req.vault_id)?;
        let recoveries = self
            .storage
            .state_db()
            .list_unresolved_recoveries(vault_id)?;
        let rec = recoveries
            .into_iter()
            .find(|r| r.recovery_id == req.recovery_id)
            .ok_or_else(|| {
                MobileError::not_found(format!("recovery `{}` not found", req.recovery_id))
            })?;

        let (updated_path, new_revision, badge_source_id) = match req.resolution {
            ConflictResolutionDto::KeepCurrent => {
                // Clear any conflict status in outbox so local version can be re-pushed if needed.
                self.clear_conflict_outbox_for_source(vault_id, rec.source_id);
                if let Ok(Some(bytes)) = self.adapter.read_local_file(vault_id, &rec.relative_path)
                {
                    let rev = SourceRevision::from_bytes(&bytes);
                    self.enqueue_local_put_if_bound(
                        vault_id,
                        rec.source_id,
                        &rec.relative_path,
                        None,
                    );
                    (
                        Some(rec.relative_path.clone()),
                        Some(rev.to_string()),
                        rec.source_id,
                    )
                } else {
                    (Some(rec.relative_path.clone()), None, rec.source_id)
                }
            }
            ConflictResolutionDto::RestoreRecoveryCopy => {
                let bytes = std::fs::read(&rec.recovery_path).map_err(|err| {
                    MobileError::SourceUnreadable {
                        detail: format!("无法读取恢复副本 `{}`: {err}", rec.recovery_path),
                    }
                })?;
                let current_local_rev = self
                    .adapter
                    .read_local_file(vault_id, &rec.relative_path)
                    .ok()
                    .flatten()
                    .map(|existing| SourceRevision::from_bytes(&existing));
                let op_id = OperationId::new();
                let apply = self.storage.apply_remote_bytes(
                    vault_id,
                    rec.source_id,
                    &rec.relative_path,
                    current_local_rev.as_ref(),
                    &bytes,
                    op_id,
                )?;
                let rev = match apply {
                    weftleaf_core::ApplyRemoteBytesOutcome::Applied { new_revision, .. }
                    | weftleaf_core::ApplyRemoteBytesOutcome::AppliedWithConflict {
                        new_revision,
                        ..
                    } => new_revision,
                    weftleaf_core::ApplyRemoteBytesOutcome::Conflict { reason, .. } => {
                        return Err(MobileError::RevisionConflict { detail: reason });
                    }
                };
                self.clear_conflict_outbox_for_source(vault_id, rec.source_id);
                self.enqueue_local_put_if_bound(vault_id, rec.source_id, &rec.relative_path, None);
                let _ = index.index_single_path(vault_id, &rec.relative_path);
                (
                    Some(rec.relative_path.clone()),
                    Some(rev.to_string()),
                    rec.source_id,
                )
            }
            ConflictResolutionDto::SaveAsCopy {
                target_relative_path,
            } => {
                let clean_rel = validate_relative_path(target_relative_path.trim(), false)?;
                let vault = self.storage.state_db().get_vault(vault_id)?;
                let dest_abs = resolve_within_vault(&vault.root_path, &clean_rel, false)?;
                if dest_abs.exists() {
                    return Err(MobileError::RevisionConflict {
                        detail: format!("目标路径 `{clean_rel}` 已存在文件，请更换文件名"),
                    });
                }
                if let Some(parent) = dest_abs.parent() {
                    std::fs::create_dir_all(parent).map_err(|err| {
                        MobileError::permission_denied(format!("无法创建目标目录: {err}"))
                    })?;
                }
                let bytes = std::fs::read(&rec.recovery_path).map_err(|err| {
                    MobileError::SourceUnreadable {
                        detail: format!("无法读取恢复副本 `{}`: {err}", rec.recovery_path),
                    }
                })?;
                let mut f = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&dest_abs)
                    .map_err(|err| {
                        MobileError::permission_denied(format!("写入副本失败: {err}"))
                    })?;
                f.write_all(&bytes)
                    .and_then(|()| f.sync_all())
                    .map_err(|err| MobileError::internal(format!("刷盘副本失败: {err}")))?;
                drop(f);
                let _ = sync_parent_dir(&dest_abs);

                let rev = SourceRevision::from_bytes(&bytes);
                let new_identity = self.storage.state_db().get_or_create_source_identity(
                    vault_id,
                    &clean_rel,
                    Some(&rev),
                )?;
                self.enqueue_local_put_if_bound(vault_id, new_identity.source_id, &clean_rel, None);
                let _ = index.index_single_path(vault_id, &clean_rel);
                self.clear_conflict_outbox_for_source(vault_id, rec.source_id);
                (
                    Some(clean_rel),
                    Some(rev.to_string()),
                    new_identity.source_id,
                )
            }
        };

        let resolved_count = self
            .storage
            .resolve_recoveries(vault_id, Some(&rec.recovery_id))?;

        let sync_badge = match (updated_path.as_deref(), new_revision.as_deref()) {
            (Some(path), Some(rev)) => {
                self.compute_document_sync_badge(vault_id, badge_source_id, path, rev, false)
            }
            _ => SyncBadgeDto::SavedLocal,
        };

        Ok(ResolveConflictOutcome {
            recovery_id: rec.recovery_id,
            resolved: resolved_count > 0,
            updated_path,
            new_revision,
            sync_badge,
        })
    }

    fn clear_conflict_outbox_for_source(&self, vault_id: VaultId, source_id: SourceId) {
        if let Ok(items) = self.adapter.list_outbox(vault_id) {
            for item in items {
                if item.source_id == source_id && item.status == OutboxStatus::Conflict {
                    if let Some(staged) = &item.staged_blob_path {
                        let _ = self.adapter.remove_staged_bytes(staged);
                    }
                    let _ = self.adapter.delete_outbox(item.op_id);
                }
            }
        }
    }

    // ── Attachments: Lazy 0 B Inspection, Range Resumable Download, Streaming Import ──

    pub(crate) fn inspect_attachment(
        &self,
        vault_id: VaultId,
        source_id: SourceId,
    ) -> Result<AttachmentMetaDto, MobileError> {
        let vault = self.storage.state_db().get_vault(vault_id)?;
        let sync_obj = self.adapter.get_object(vault_id, source_id)?;
        let outbox = self
            .adapter
            .list_outbox(vault_id)?
            .into_iter()
            .find(|i| i.source_id == source_id);

        if let Some(obj) = sync_obj
            && !obj.base_deleted
        {
            return self.build_attachment_meta_from_sync_object(
                vault_id,
                &vault.root_path,
                &obj,
                outbox.as_ref(),
            );
        }

        // Fallback to local-only vault file (not yet pushed to server).
        let identity = self
            .storage
            .state_db()
            .get_source_identity(vault_id, source_id)?;
        let abs = resolve_within_vault(&vault.root_path, &identity.relative_path, true)?;
        let meta = std::fs::metadata(&abs).map_err(|err| MobileError::NotFound {
            detail: format!("附件 `{}` 不存在: {err}", identity.relative_path),
        })?;
        Ok(AttachmentMetaDto {
            vault_id: vault_id.to_string(),
            source_id: source_id.to_string(),
            relative_path: identity.relative_path,
            state: AttachmentStateDto::LocalPending,
            byte_length: meta.len(),
            blob_id: identity.last_known_revision.map(|r| r.to_string()),
            local_path: Some(abs.to_string_lossy().into_owned()),
            has_partial_download: false,
            downloaded_bytes: meta.len(),
        })
    }

    pub(crate) fn list_attachments(
        &self,
        vault_id: VaultId,
    ) -> Result<Vec<AttachmentMetaDto>, MobileError> {
        let vault = self.storage.state_db().get_vault(vault_id)?;
        let outbox_by_source: HashMap<SourceId, SyncOutboxItem> = self
            .adapter
            .list_outbox(vault_id)?
            .into_iter()
            .map(|item| (item.source_id, item))
            .collect();

        let mut results = Vec::new();
        let mut seen_sources = HashSet::new();

        // 1. All remote/tracked non-markdown/non-canvas sync objects (includes 0 B MetadataOnly!).
        for obj in self.adapter.list_objects(vault_id)? {
            if obj.base_deleted {
                continue;
            }
            let Some(ref path) = obj.base_path else {
                continue;
            };
            if is_eager_mobile_path(path) {
                continue;
            }
            seen_sources.insert(obj.source_id);
            if let Ok(dto) = self.build_attachment_meta_from_sync_object(
                vault_id,
                &vault.root_path,
                &obj,
                outbox_by_source.get(&obj.source_id),
            ) {
                results.push(dto);
            }
        }

        // 2. Any local-only attachments on disk not yet in `sync_objects`.
        let cancel = AtomicBool::new(false);
        if let Ok(scan) = scan_vault_files(
            &vault.root_path,
            Some(vault_id),
            VaultScanScope::AllSyncable,
            &cancel,
        ) {
            for entry in scan.files {
                if entry.kind != VaultFileKind::Attachment {
                    continue;
                }
                let Ok(abs) = resolve_within_vault(&vault.root_path, &entry.relative_path, true)
                else {
                    continue;
                };
                let identity = self
                    .storage
                    .state_db()
                    .find_source_identity_by_path(vault_id, &entry.relative_path)
                    .ok()
                    .flatten();
                let source_id = match identity {
                    Some(id) => id.source_id,
                    None => {
                        let Ok(id) = self.storage.state_db().get_or_create_source_identity(
                            vault_id,
                            &entry.relative_path,
                            None,
                        ) else {
                            continue;
                        };
                        id.source_id
                    }
                };
                if !seen_sources.insert(source_id) {
                    continue;
                }
                results.push(AttachmentMetaDto {
                    vault_id: vault_id.to_string(),
                    source_id: source_id.to_string(),
                    relative_path: entry.relative_path,
                    state: AttachmentStateDto::LocalPending,
                    byte_length: entry.file_size,
                    blob_id: outbox_by_source
                        .get(&source_id)
                        .and_then(|o| o.blob_id.clone()),
                    local_path: Some(abs.to_string_lossy().into_owned()),
                    has_partial_download: false,
                    downloaded_bytes: entry.file_size,
                });
            }
        }

        results.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
        Ok(results)
    }

    fn build_attachment_meta_from_sync_object(
        &self,
        vault_id: VaultId,
        vault_root: &Path,
        obj: &weftleaf_sync::SyncObject,
        outbox: Option<&SyncOutboxItem>,
    ) -> Result<AttachmentMetaDto, MobileError> {
        let rel_path = obj
            .base_path
            .clone()
            .ok_or_else(|| MobileError::not_found("sync object missing path"))?;
        let byte_length = obj.base_byte_length.unwrap_or(0);
        let blob_id = obj.base_blob_id.clone();

        let vault_abs = resolve_within_vault(vault_root, &rel_path, false).ok();
        let vault_file_exists = vault_abs.as_ref().is_some_and(|p| p.is_file());

        if outbox.is_some_and(|o| o.kind == ChangeKind::Put) && vault_file_exists {
            let len = vault_abs
                .as_ref()
                .and_then(|p| std::fs::metadata(p).ok())
                .map_or(byte_length, |m| m.len());
            return Ok(AttachmentMetaDto {
                vault_id: vault_id.to_string(),
                source_id: obj.source_id.to_string(),
                relative_path: rel_path,
                state: AttachmentStateDto::LocalPending,
                byte_length: len,
                blob_id: outbox.and_then(|o| o.blob_id.clone()).or(blob_id),
                local_path: vault_abs.map(|p| p.to_string_lossy().into_owned()),
                has_partial_download: false,
                downloaded_bytes: len,
            });
        }

        if vault_file_exists && obj.materialized_state != MaterializedState::MetadataOnly {
            return Ok(AttachmentMetaDto {
                vault_id: vault_id.to_string(),
                source_id: obj.source_id.to_string(),
                relative_path: rel_path,
                state: AttachmentStateDto::Pinned,
                byte_length,
                blob_id,
                local_path: vault_abs.map(|p| p.to_string_lossy().into_owned()),
                has_partial_download: false,
                downloaded_bytes: byte_length,
            });
        }

        if let Some(ref bid) = blob_id {
            let cache_path = self.cache_blob_path(vault_id, bid);
            if cache_path.is_file() {
                return Ok(AttachmentMetaDto {
                    vault_id: vault_id.to_string(),
                    source_id: obj.source_id.to_string(),
                    relative_path: rel_path,
                    state: AttachmentStateDto::Cached,
                    byte_length,
                    blob_id,
                    local_path: Some(cache_path.to_string_lossy().into_owned()),
                    has_partial_download: false,
                    downloaded_bytes: byte_length,
                });
            }

            let transfer_id = format!("dl-{vault_id}-{}-{bid}", obj.source_id);
            if let Ok(Some(transfer)) = self.adapter.get_transfer(&transfer_id) {
                let partial_bytes = std::fs::metadata(&transfer.temp_file_path)
                    .map(|m| m.len())
                    .unwrap_or(0);
                if partial_bytes > 0 {
                    return Ok(AttachmentMetaDto {
                        vault_id: vault_id.to_string(),
                        source_id: obj.source_id.to_string(),
                        relative_path: rel_path,
                        state: AttachmentStateDto::RemoteOnly,
                        byte_length,
                        blob_id,
                        local_path: None,
                        has_partial_download: true,
                        downloaded_bytes: partial_bytes,
                    });
                }
            }
        }

        Ok(AttachmentMetaDto {
            vault_id: vault_id.to_string(),
            source_id: obj.source_id.to_string(),
            relative_path: rel_path,
            state: AttachmentStateDto::RemoteOnly,
            byte_length,
            blob_id,
            local_path: None,
            has_partial_download: false,
            downloaded_bytes: 0,
        })
    }

    pub(crate) fn download_attachment(
        &self,
        req: DownloadAttachmentInput,
        external_cancel: Option<&AtomicBool>,
        engine_shutdown: &AtomicBool,
    ) -> Result<DownloadAttachmentResultDto, MobileError> {
        let vault_id = parse_vault_id(&req.vault_id)?;
        let source_id = parse_source_id(&req.source_id)?;
        if engine_shutdown.load(Ordering::SeqCst)
            || external_cancel.is_some_and(|c| c.load(Ordering::SeqCst))
        {
            return Err(MobileError::cancelled("attachment download cancelled"));
        }

        let mut obj = self
            .adapter
            .get_object(vault_id, source_id)?
            .ok_or_else(|| MobileError::not_found(format!("未找到远端附件 {source_id}")))?;
        if obj.base_deleted {
            return Err(MobileError::not_found("该远端附件已被删除"));
        }
        let rel_path = obj
            .base_path
            .clone()
            .ok_or_else(|| MobileError::not_found("远端附件缺少路径信息"))?;
        let blob_id = obj
            .base_blob_id
            .clone()
            .ok_or_else(|| MobileError::not_found("远端附件缺少内容摘要"))?;
        let total_bytes = obj.base_byte_length.unwrap_or(0);
        let vault = self.storage.state_db().get_vault(vault_id)?;
        let vault_abs = resolve_within_vault(&vault.root_path, &rel_path, false)?;

        // Fast-path 1: Already pinned and verified in persistent `filesDir/vaults/` (0 network bytes).
        if vault_abs.is_file()
            && obj.materialized_state != MaterializedState::MetadataOnly
            && stream_hash_file(&vault_abs)
                .map(|rev| rev.as_str() == blob_id)
                .unwrap_or(false)
        {
            return Ok(DownloadAttachmentResultDto {
                vault_id: vault_id.to_string(),
                source_id: source_id.to_string(),
                completed: true,
                state: AttachmentStateDto::Pinned,
                local_path: Some(vault_abs.to_string_lossy().into_owned()),
                downloaded_bytes: total_bytes,
                total_bytes,
            });
        }

        // Fast-path 2: Already verified in evictable `cacheDir/blobs/` (0 network bytes; works offline!).
        let cache_path = self.cache_blob_path(vault_id, &blob_id);
        if cache_path.is_file()
            && stream_hash_file(&cache_path)
                .map(|rev| rev.as_str() == blob_id)
                .unwrap_or(false)
        {
            if !req.pin_offline {
                return Ok(DownloadAttachmentResultDto {
                    vault_id: vault_id.to_string(),
                    source_id: source_id.to_string(),
                    completed: true,
                    state: AttachmentStateDto::Cached,
                    local_path: Some(cache_path.to_string_lossy().into_owned()),
                    downloaded_bytes: total_bytes,
                    total_bytes,
                });
            }

            let pinned_path = self.promote_cached_blob_to_pinned(
                vault_id,
                source_id,
                &mut obj,
                &rel_path,
                &blob_id,
                &cache_path,
                &vault_abs,
            )?;
            let transfer_id = format!("dl-{vault_id}-{source_id}-{blob_id}");
            let _ = self.adapter.delete_transfer(&transfer_id);
            return Ok(DownloadAttachmentResultDto {
                vault_id: vault_id.to_string(),
                source_id: source_id.to_string(),
                completed: true,
                state: AttachmentStateDto::Pinned,
                local_path: Some(pinned_path.to_string_lossy().into_owned()),
                downloaded_bytes: total_bytes,
                total_bytes,
            });
        }

        let binding = self
            .storage
            .state_db()
            .get_sync_binding(vault_id)?
            .ok_or_else(|| MobileError::not_found("当前笔记库尚未绑定云同步服务"))?;
        let server_url = validate_server_url(&binding.server_url, req.allow_insecure_http)?;
        let state = self.vault_state(vault_id);
        let Some(token) = self.get_token(vault_id) else {
            state.auth_required.store(true, Ordering::SeqCst);
            return Err(MobileError::unauthorized(
                "本地设备凭据未注入，请先调用 configure_vault_auth 或重新配对",
            ));
        };

        let client = self.engine.http_client(&server_url, Some(token))?;
        let sync_engine = Arc::clone(&self.engine);
        let transfer_id = format!("dl-{vault_id}-{source_id}-{blob_id}");

        let result = self.block_on(async {
            let dl_fut = sync_engine.download_attachment(
                vault_id,
                source_id,
                &client,
                req.pin_offline,
                req.max_bytes_this_call,
            );
            tokio::pin!(dl_fut);
            let mut poll_interval = tokio::time::interval(Duration::from_millis(25));
            loop {
                tokio::select! {
                    res = &mut dl_fut => break res,
                    _ = poll_interval.tick() => {
                        if engine_shutdown.load(Ordering::SeqCst)
                            || external_cancel.is_some_and(|c| c.load(Ordering::SeqCst))
                        {
                            break Err(SyncError::Cancelled);
                        }
                    }
                }
            }
        });

        match result {
            Ok(Some(final_path)) => {
                state.auth_required.store(false, Ordering::SeqCst);
                if req.pin_offline {
                    self.cleanup_redundant_cache_blob(vault_id, source_id, &blob_id, &cache_path);
                }
                Ok(DownloadAttachmentResultDto {
                    vault_id: vault_id.to_string(),
                    source_id: source_id.to_string(),
                    completed: true,
                    state: if req.pin_offline {
                        AttachmentStateDto::Pinned
                    } else {
                        AttachmentStateDto::Cached
                    },
                    local_path: Some(final_path.to_string_lossy().into_owned()),
                    downloaded_bytes: total_bytes,
                    total_bytes,
                })
            }
            Ok(None) => {
                let meta = self.inspect_attachment(vault_id, source_id)?;
                Ok(DownloadAttachmentResultDto {
                    vault_id: vault_id.to_string(),
                    source_id: source_id.to_string(),
                    completed: false,
                    state: meta.state,
                    local_path: None,
                    downloaded_bytes: meta.downloaded_bytes,
                    total_bytes,
                })
            }
            Err(SyncError::Cancelled) => {
                if let Ok(Some(mut tr)) = self.adapter.get_transfer(&transfer_id) {
                    tr.completed_bytes = std::fs::metadata(&tr.temp_file_path)
                        .map(|m| m.len())
                        .unwrap_or(0);
                    tr.status = weftleaf_sync::TransferStatus::Paused;
                    tr.updated_at_ms = now_unix_ms();
                    let _ = self.adapter.upsert_transfer(&tr);
                }
                Err(MobileError::cancelled("attachment download cancelled"))
            }
            Err(SyncError::Unauthorized(msg)) => {
                state.auth_required.store(true, Ordering::SeqCst);
                Err(MobileError::unauthorized(msg))
            }
            Err(err) => Err(MobileError::from(err)),
        }
    }

    /// Safely unpins an already-synced offline attachment from persistent `filesDir/vaults/`.
    ///
    /// Hard invariants:
    /// - Refuses to unpin any file that is unsynced, has pending/conflict outbox changes, or whose
    ///   local disk bytes diverge from the synced `base_blob_id`.
    /// - Persists `materialized_state = MetadataOnly` in `state.sqlite` BEFORE removing the
    ///   persistent vault copy so subsequent sync passes NEVER infer a remote delete.
    pub(crate) fn unpin_attachment(
        &self,
        req: UnpinAttachmentInput,
    ) -> Result<AttachmentMetaDto, MobileError> {
        let vault_id = parse_vault_id(&req.vault_id)?;
        let source_id = parse_source_id(&req.source_id)?;
        let vault = self.storage.state_db().get_vault(vault_id)?;

        let mut obj = self
            .adapter
            .get_object(vault_id, source_id)?
            .filter(|o| !o.base_deleted)
            .ok_or_else(|| {
                MobileError::permission_denied("该附件尚未完成云端同步，禁止取消固定或移除本机原件")
            })?;
        let rel_path = obj
            .base_path
            .clone()
            .ok_or_else(|| MobileError::not_found("同步对象缺少附件路径"))?;
        if is_eager_mobile_path(&rel_path) {
            return Err(MobileError::permission_denied(
                "Markdown 与 Canvas 文档不支持取消固定离线",
            ));
        }
        let blob_id = obj.base_blob_id.clone().ok_or_else(|| {
            MobileError::permission_denied("该附件缺少远端内容摘要，禁止取消固定")
        })?;

        let has_pending_outbox = self
            .adapter
            .list_outbox(vault_id)?
            .into_iter()
            .any(|item| item.source_id == source_id);
        if has_pending_outbox {
            return Err(MobileError::permission_denied(
                "该附件存在待同步变更，请先完成云同步后再取消固定",
            ));
        }

        let vault_abs = resolve_within_vault(&vault.root_path, &rel_path, false)?;
        if vault_abs.is_file() {
            let disk_rev = stream_hash_file(&vault_abs)?;
            if disk_rev.as_str() != blob_id {
                return Err(MobileError::permission_denied(
                    "本机附件内容与云端已同步版本不一致，禁止取消固定以保护未上传修改",
                ));
            }
            if req.keep_cached_copy {
                let cache_path = self.cache_blob_path(vault_id, &blob_id);
                if !cache_path.is_file() {
                    stream_copy_atomic(&vault_abs, &cache_path)?;
                }
            }
        }

        // CRITICAL ORDERING: mark `MetadataOnly` in SQLite BEFORE removing the persistent file.
        obj.materialized_state = MaterializedState::MetadataOnly;
        obj.updated_at_ms = now_unix_ms();
        self.adapter.upsert_object(&obj)?;

        if vault_abs.is_file() {
            std::fs::remove_file(&vault_abs).map_err(|err| {
                MobileError::permission_denied(format!("移除持久区固定副本失败: {err}"))
            })?;
            let _ = sync_parent_dir(&vault_abs);
        }

        self.inspect_attachment(vault_id, source_id)
    }

    #[allow(clippy::too_many_arguments)]
    fn promote_cached_blob_to_pinned(
        &self,
        vault_id: VaultId,
        source_id: SourceId,
        obj: &mut weftleaf_sync::SyncObject,
        rel_path: &str,
        blob_id: &str,
        cache_path: &Path,
        vault_abs: &Path,
    ) -> Result<PathBuf, MobileError> {
        stream_copy_atomic(cache_path, vault_abs)?;
        let rev = SourceRevision::parse(blob_id.to_string())?;
        let _ = self.storage.state_db().get_or_create_source_identity(
            vault_id,
            rel_path,
            Some(&rev),
        )?;
        obj.materialized_state = MaterializedState::Pinned;
        obj.updated_at_ms = now_unix_ms();
        self.adapter.upsert_object(obj)?;
        self.cleanup_redundant_cache_blob(vault_id, source_id, blob_id, cache_path);
        Ok(vault_abs.to_path_buf())
    }

    fn cleanup_redundant_cache_blob(
        &self,
        vault_id: VaultId,
        pinned_source_id: SourceId,
        blob_id: &str,
        cache_path: &Path,
    ) {
        if !cache_path.is_file() {
            return;
        }
        let shared_by_other_lazy = self
            .adapter
            .list_objects(vault_id)
            .map(|objs| {
                objs.into_iter().any(|o| {
                    o.source_id != pinned_source_id
                        && !o.base_deleted
                        && o.materialized_state == MaterializedState::MetadataOnly
                        && o.base_blob_id.as_deref() == Some(blob_id)
                })
            })
            .unwrap_or(true);
        if !shared_by_other_lazy {
            let _ = std::fs::remove_file(cache_path);
        }
    }

    pub(crate) fn import_local_file(
        &self,
        req: ImportLocalFileInput,
    ) -> Result<ImportedAttachmentDto, MobileError> {
        let vault_id = parse_vault_id(&req.vault_id)?;
        let vault = self.storage.state_db().get_vault(vault_id)?;

        let src_path = PathBuf::from(req.source_temp_path.trim());
        let src_meta =
            std::fs::symlink_metadata(&src_path).map_err(|err| MobileError::SourceUnreadable {
                detail: format!("无法访问待导入文件 `{}`: {err}", src_path.display()),
            })?;
        if src_meta.file_type().is_symlink() || !src_meta.is_file() {
            return Err(MobileError::invalid_input(
                "仅支持导入普通本地文件，不支持目录或符号链接",
            ));
        }
        if src_meta.len() > MAX_IMPORT_ATTACHMENT_BYTES {
            return Err(MobileError::TooLarge {
                detail: format!("附件超过单文件大小上限（{MAX_IMPORT_ATTACHMENT_BYTES} 字节）"),
            });
        }

        let requested_rel = validate_relative_path(req.target_relative_path.trim(), false)?;
        let (final_rel, dest_abs) = allocate_import_target(
            &vault.root_path,
            &requested_rel,
            req.auto_rename_on_conflict,
        )?;
        if let Some(parent) = dest_abs.parent() {
            std::fs::create_dir_all(parent).map_err(|err| {
                MobileError::permission_denied(format!("无法创建目标目录: {err}"))
            })?;
        }

        let mut dest_file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&dest_abs)
            .map_err(|err| MobileError::permission_denied(format!("创建目标文件失败: {err}")))?;

        let copy_res = stream_copy_and_hash(&src_path, &mut dest_file);
        let (byte_len, revision) = match copy_res {
            Ok(pair) => {
                if let Err(err) = dest_file.sync_all() {
                    drop(dest_file);
                    let _ = std::fs::remove_file(&dest_abs);
                    return Err(MobileError::internal(format!("导入文件刷盘失败: {err}")));
                }
                drop(dest_file);
                let _ = sync_parent_dir(&dest_abs);
                pair
            }
            Err(err) => {
                drop(dest_file);
                let _ = std::fs::remove_file(&dest_abs);
                return Err(err);
            }
        };

        let identity = self.storage.state_db().get_or_create_source_identity(
            vault_id,
            &final_rel,
            Some(&revision),
        )?;
        self.enqueue_local_put_if_bound(vault_id, identity.source_id, &final_rel, None);

        let original_name = src_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| final_rel.clone());
        let is_image = is_image_ext(&final_rel);

        Ok(ImportedAttachmentDto {
            source_id: Some(identity.source_id.to_string()),
            vault_relative_path: final_rel.clone(),
            markdown_relative_path: final_rel,
            original_name,
            byte_len,
            revision: revision.to_string(),
            is_image,
        })
    }

    /// Runs the cross-platform shared attachment & evictable local cache governance analyzer
    /// (`CLOUD_SYNC_SPEC` §01.4, §07.3).
    ///
    /// Strictly separates `cacheDir/{blobs,thumbnails}/<vault_id>` from persistent Vault originals
    /// and optionally folds lazy 0 B `RemoteOnly` sync objects into duplicate & reference analysis
    /// without downloading a single byte.
    pub(crate) fn inspect_attachment_governance(
        &self,
        req: AttachmentGovernanceInput,
    ) -> Result<AttachmentGovernanceReportDto, MobileError> {
        let vault_id = parse_vault_id(&req.vault_id)?;
        let vid_str = vault_id.to_string();
        let evictable_cache_dirs = vec![
            self.layout.blobs_dir.join(&vid_str),
            self.layout.thumbnails_dir.join(&vid_str),
        ];

        let mut remote_only_attachments = Vec::new();
        if req.include_remote_only {
            for obj in self.adapter.list_objects(vault_id)? {
                if obj.base_deleted {
                    continue;
                }
                let Some(path) = obj.base_path else {
                    continue;
                };
                if is_eager_mobile_path(&path) {
                    continue;
                }
                let Some(blob_id) = obj.base_blob_id else {
                    continue;
                };
                remote_only_attachments.push(RemoteAttachmentSnapshot {
                    source_id: obj.source_id,
                    relative_path: path,
                    size_bytes: obj.base_byte_length.unwrap_or(0),
                    blake3_hash: blob_id,
                    modified_unix_ms: Some(obj.updated_at_ms),
                });
            }
        }

        let query = AttachmentGovernanceQuery {
            evictable_cache_dirs,
            remote_only_attachments,
            filter: req.filter.unwrap_or_default().into(),
            sort: req.sort.unwrap_or_default().into(),
            limit: req.limit.map(|n| n as usize),
        };
        let report = self
            .storage
            .inspect_attachment_governance_with_query(vault_id, &query)?;

        Ok(AttachmentGovernanceReportDto {
            vault_id: report.vault_id.to_string(),
            evictable_cache_bytes: report.evictable_cache_bytes,
            evictable_cache_files: report.evictable_cache_files as u64,
            vault_attachment_bytes: report.vault_attachment_bytes,
            vault_attachment_count: report.vault_attachment_count as u64,
            remote_only_attachment_count: report.remote_only_attachment_count as u64,
            remote_only_attachment_bytes: report.remote_only_attachment_bytes,
            total_analyzed_attachments: report.total_analyzed_attachments as u64,
            duplicate_reclaimable_bytes: report.duplicate_reclaimable_bytes,
            duplicate_attachment_count: report.duplicate_attachment_count as u64,
            unreferenced_attachment_count: report.unreferenced_attachment_count as u64,
            unreferenced_attachment_bytes: report.unreferenced_attachment_bytes,
            filter_applied: report.filter_applied.into(),
            entries: report
                .entries
                .into_iter()
                .map(|e| AttachmentGovernanceEntryDto {
                    source_id: e.source_id.map(|id| id.to_string()),
                    relative_path: e.relative_path,
                    size_bytes: e.size_bytes,
                    blake3_hash: e.blake3_hash,
                    modified_unix_ms: e.modified_unix_ms,
                    referenced_by_count: e.referenced_by_count as u64,
                    duplicate_group_size: e.duplicate_group_size as u64,
                    materialized_locally: e.materialized_locally,
                })
                .collect(),
            truncated: report.truncated,
        })
    }

    /// Clears only evictable local sync cache files under `cacheDir/{blobs,thumbnails}/<vault_id>`.
    /// Never touches Vault originals, `state.sqlite`, recovery copies, or pending outbox staging.
    pub(crate) fn clear_evictable_sync_cache(
        &self,
        vault_id: VaultId,
    ) -> Result<ClearSyncCacheResultDto, MobileError> {
        let _vault = self.storage.state_db().get_vault(vault_id)?;
        let vid_str = vault_id.to_string();
        let cache_dirs = vec![
            self.layout.blobs_dir.join(&vid_str),
            self.layout.thumbnails_dir.join(&vid_str),
        ];
        let res = LocalVaultStorage::clear_evictable_cache_dirs(vault_id, &cache_dirs)?;
        Ok(ClearSyncCacheResultDto {
            vault_id: res.vault_id.to_string(),
            freed_bytes: res.freed_bytes,
            removed_files: res.removed_files as u64,
        })
    }

    fn cache_blob_path(&self, vault_id: VaultId, blob_id: &str) -> PathBuf {
        let safe_name = blob_id.replace(':', "_");
        self.layout
            .blobs_dir
            .join(vault_id.to_string())
            .join(safe_name)
    }
}

fn validate_server_url(raw: &str, allow_insecure_http: bool) -> Result<String, MobileError> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err(MobileError::invalid_input("同步服务器地址不能为空"));
    }
    if trimmed.starts_with("https://") {
        return Ok(trimmed.to_string());
    }
    if trimmed.starts_with("http://") {
        if allow_insecure_http {
            return Ok(trimmed.to_string());
        }
        return Err(MobileError::permission_denied(
            "安全策略默认仅允许 HTTPS 同步服务器；如需局域网或本机调试 HTTP，请显式启用 allow_insecure_http",
        ));
    }
    Err(MobileError::invalid_input(
        "同步服务器地址必须以 https:// 或 http:// 开头",
    ))
}

fn parse_vault_id(raw: &str) -> Result<VaultId, MobileError> {
    VaultId::from_str(raw.trim()).map_err(MobileError::from)
}

fn parse_source_id(raw: &str) -> Result<SourceId, MobileError> {
    SourceId::from_str(raw.trim()).map_err(MobileError::from)
}

fn allocate_import_target(
    vault_root: &Path,
    requested_rel: &str,
    auto_rename: bool,
) -> Result<(String, PathBuf), MobileError> {
    let first_abs = resolve_within_vault(vault_root, requested_rel, false)?;
    if !first_abs.exists() {
        return Ok((requested_rel.to_string(), first_abs));
    }
    if !auto_rename {
        return Err(MobileError::RevisionConflict {
            detail: format!("目标路径 `{requested_rel}` 已存在文件"),
        });
    }

    let (parent_dir, file_name) = match requested_rel.rsplit_once('/') {
        Some((dir, name)) => (Some(dir), name),
        None => (None, requested_rel),
    };
    let (stem, ext) = match file_name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, Some(e)),
        _ => (file_name, None),
    };

    for attempt in 1..=1000u32 {
        let candidate_name = match ext {
            Some(e) => format!("{stem}-{attempt}.{e}"),
            None => format!("{stem}-{attempt}"),
        };
        let candidate_rel = match parent_dir {
            Some(dir) => format!("{dir}/{candidate_name}"),
            None => candidate_name,
        };
        let clean = validate_relative_path(&candidate_rel, false)?;
        let abs = resolve_within_vault(vault_root, &clean, false)?;
        if !abs.exists() {
            return Ok((clean, abs));
        }
    }

    Err(MobileError::busy(format!(
        "无法为 `{requested_rel}` 分配不冲突的目标文件名"
    )))
}

fn stream_copy_and_hash(
    src_path: &Path,
    dest_file: &mut File,
) -> Result<(u64, SourceRevision), MobileError> {
    let mut reader = File::open(src_path).map_err(|err| MobileError::SourceUnreadable {
        detail: format!("无法打开待导入文件 `{}`: {err}", src_path.display()),
    })?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; IMPORT_STREAM_BUF_BYTES];
    let mut total = 0u64;

    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|err| MobileError::SourceUnreadable {
                detail: format!("读取待导入文件失败: {err}"),
            })?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > MAX_IMPORT_ATTACHMENT_BYTES {
            return Err(MobileError::TooLarge {
                detail: format!("附件超过单文件大小上限（{MAX_IMPORT_ATTACHMENT_BYTES} 字节）"),
            });
        }
        hasher.update(&buf[..n]);
        dest_file
            .write_all(&buf[..n])
            .map_err(|err| MobileError::internal(format!("写入目标文件失败: {err}")))?;
    }

    let rev = SourceRevision::parse(format!("b3:{}", hasher.finalize().to_hex()))?;
    Ok((total, rev))
}

fn stream_hash_file(path: &Path) -> Result<SourceRevision, MobileError> {
    let mut reader = File::open(path).map_err(|err| MobileError::SourceUnreadable {
        detail: format!("无法打开文件 `{}`: {err}", path.display()),
    })?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; IMPORT_STREAM_BUF_BYTES];
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|err| MobileError::SourceUnreadable {
                detail: format!("读取文件失败 `{}`: {err}", path.display()),
            })?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    SourceRevision::parse(format!("b3:{}", hasher.finalize().to_hex())).map_err(MobileError::from)
}

fn stream_copy_atomic(src_path: &Path, dest_path: &Path) -> Result<(), MobileError> {
    if let Some(parent) = dest_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|err| MobileError::permission_denied(format!("无法创建目标目录: {err}")))?;
    }
    let file_name = dest_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "blob".to_string());
    let tmp_path = dest_path.with_file_name(format!(".{file_name}.tmp-{}", uuid::Uuid::new_v4()));
    let mut reader = File::open(src_path).map_err(|err| MobileError::SourceUnreadable {
        detail: format!("无法读取源文件 `{}`: {err}", src_path.display()),
    })?;
    let mut writer = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)
        .map_err(|err| MobileError::permission_denied(format!("创建临时文件失败: {err}")))?;
    let mut buf = vec![0u8; IMPORT_STREAM_BUF_BYTES];
    let copy_res = (|| -> Result<(), MobileError> {
        loop {
            let n = reader
                .read(&mut buf)
                .map_err(|err| MobileError::SourceUnreadable {
                    detail: format!("读取源文件失败: {err}"),
                })?;
            if n == 0 {
                break;
            }
            writer
                .write_all(&buf[..n])
                .map_err(|err| MobileError::internal(format!("写入临时文件失败: {err}")))?;
        }
        writer
            .sync_all()
            .map_err(|err| MobileError::internal(format!("刷盘临时文件失败: {err}")))?;
        Ok(())
    })();
    drop(writer);
    if let Err(err) = copy_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err);
    }
    if let Err(err) = std::fs::rename(&tmp_path, dest_path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(MobileError::permission_denied(format!(
            "原子替换目标附件失败: {err}"
        )));
    }
    let _ = sync_parent_dir(dest_path);
    Ok(())
}

fn is_image_ext(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".png")
        || lower.ends_with(".jpg")
        || lower.ends_with(".jpeg")
        || lower.ends_with(".webp")
        || lower.ends_with(".gif")
        || lower.ends_with(".bmp")
        || lower.ends_with(".heic")
        || lower.ends_with(".heif")
        || lower.ends_with(".avif")
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

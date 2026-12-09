use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use tracing::warn;
use weftleaf_core::{OperationId, SourceId, SourceRevision, VaultId, compute_path_fold_key};

use crate::client::SyncHttpClient;
use crate::error::SyncError;
use crate::merge::{MergeOutcome, three_way_merge_markdown, try_compose_rename_and_edit};
use crate::protocol::{
    BootstrapQuery, ChangeKind, ChangesQuery, CommitRequest, ConflictCode, ConflictObjectSnapshot,
    ConflictResponse, DEFAULT_INLINE_MAX_BYTES, DEFAULT_PART_SIZE, SyncChange, UploadAction,
    UploadControlRequest, decode_inline_base64, encode_inline_base64,
};
use crate::store::{
    AttachmentSyncPolicy, ConflictCopyInput, MaterializedState, OutboxStatus, RemoteApplyResult,
    SyncBinding, SyncObject, SyncOutboxItem, SyncStore, SyncTransfer, TransferStatus,
    is_eager_document_path, is_text_sync_path,
};

/// Deterministic crash/fault injection hooks used by the black-box Conformance Test Suite to
/// verify crash safety across network/disk/SQLite commit boundaries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FaultPoint {
    AfterServerCommitBeforeAck { op_id: OperationId },
    AfterDownlinkWriteBeforeCursorAdvance { next_cursor: u64 },
    AfterUploadPart { upload_id: String, part_no: u32 },
}

pub trait SyncFaultInjector: Send + Sync {
    fn check(&self, point: FaultPoint) -> Result<(), SyncError>;
}

#[derive(Debug, Default)]
pub struct NoopFaultInjector;

impl SyncFaultInjector for NoopFaultInjector {
    fn check(&self, _point: FaultPoint) -> Result<(), SyncError> {
        Ok(())
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SyncPassReport {
    pub bootstrapped: bool,
    pub enqueued_puts: usize,
    pub enqueued_deletes: usize,
    pub pushed_commits: usize,
    pub pulled_changes: usize,
    pub auto_merged: usize,
    pub auto_composed_rename_edits: usize,
    pub conflicts_recorded: usize,
    pub lazy_metadata_only: usize,
    pub applied_cursor: u64,
    pub vault_epoch: Option<String>,
}

pub struct SyncEngine<S: SyncStore> {
    store: Arc<S>,
    http: OnceLock<reqwest::Client>,
    faults: Arc<dyn SyncFaultInjector>,
    inline_max_bytes: u64,
    preferred_part_size: u64,
}

impl<S: SyncStore> SyncEngine<S> {
    pub fn new(store: Arc<S>) -> Self {
        Self {
            store,
            http: OnceLock::new(),
            faults: Arc::new(NoopFaultInjector),
            inline_max_bytes: DEFAULT_INLINE_MAX_BYTES,
            preferred_part_size: DEFAULT_PART_SIZE,
        }
    }

    pub fn with_fault_injector(mut self, faults: Arc<dyn SyncFaultInjector>) -> Self {
        self.faults = faults;
        self
    }

    pub fn with_part_size(mut self, part_size: u64) -> Self {
        self.preferred_part_size = part_size.max(1024);
        self
    }

    pub fn with_inline_max_bytes(mut self, inline_max_bytes: u64) -> Self {
        self.inline_max_bytes = inline_max_bytes;
        self
    }

    pub fn store(&self) -> &Arc<S> {
        &self.store
    }

    /// Reuses transport connections across passes; each request keeps its own vault credential.
    pub fn http_client(
        &self,
        url: &str,
        token: Option<String>,
    ) -> Result<SyncHttpClient, SyncError> {
        SyncHttpClient::pooled(url, token, &self.http)
    }

    /// Scans local vault files and enqueues any new/edited/renamed/deleted objects into `sync_outbox`.
    ///
    /// Enforces the zero-accidental-delete invariant: if `.weftleaf/vault.json` is missing or any
    /// traversal error occurs, NO delete operations are ever generated.
    pub fn scan_and_enqueue(&self, vault_id: VaultId) -> Result<(usize, usize), SyncError> {
        let scan = self.store.scan_vault(vault_id)?;
        if !scan.mount_marker_ok {
            warn!(
                %vault_id,
                "skipping sync scan because vault mount marker is missing or invalid"
            );
            return Ok((0, 0));
        }

        let existing_objects: HashMap<SourceId, SyncObject> = self
            .store
            .list_objects(vault_id)?
            .into_iter()
            .map(|obj| (obj.source_id, obj))
            .collect();
        let existing_outbox = self.store.list_outbox(vault_id)?;
        let mut outbox_by_source: HashMap<SourceId, SyncOutboxItem> = HashMap::new();
        for item in existing_outbox {
            outbox_by_source.insert(item.source_id, item);
        }

        let mut seen_sources = HashSet::new();
        let mut enqueued_puts = 0usize;
        let mut enqueued_deletes = 0usize;
        let now = now_unix_ms();

        for file in &scan.files {
            seen_sources.insert(file.source_id);
            let base = existing_objects.get(&file.source_id);
            let matches_base = base.is_some_and(|b| {
                !b.base_deleted
                    && b.base_path.as_deref() == Some(file.relative_path.as_str())
                    && b.base_blob_id.as_deref() == Some(file.revision.as_str())
            });
            if matches_base {
                continue;
            }

            // If an identical pending outbox entry already exists for this source, keep its `op_id`
            // intact so retries remain idempotent across crashes/scans.
            if let Some(pending) = outbox_by_source.get(&file.source_id)
                && pending.kind == ChangeKind::Put
                && pending.status != OutboxStatus::Conflict
                && pending.target_path.as_deref() == Some(file.relative_path.as_str())
                && pending.blob_id.as_deref() == Some(file.revision.as_str())
            {
                continue;
            }

            let Some(raw_bytes) = self.store.read_local_file(vault_id, &file.relative_path)? else {
                continue;
            };
            let actual_rev = SourceRevision::from_bytes(&raw_bytes);
            let op_id = OperationId::new();
            let staged_path = self.store.stage_outbox_bytes(vault_id, op_id, &raw_bytes)?;
            let fold_key = compute_path_fold_key(&file.relative_path);
            let expected_head = base.map_or(0, |b| b.base_head_version);

            // Replace any superseded outbox item for this source.
            if let Some(old) = outbox_by_source.get(&file.source_id) {
                if let Some(old_staged) = &old.staged_blob_path {
                    let _ = self.store.remove_staged_bytes(old_staged);
                }
                self.store.delete_outbox(old.op_id)?;
            }

            self.store.upsert_outbox(&SyncOutboxItem {
                op_id,
                vault_id,
                source_id: file.source_id,
                expected_head_version: expected_head,
                kind: ChangeKind::Put,
                target_path: Some(file.relative_path.clone()),
                target_path_fold_key: Some(fold_key),
                blob_id: Some(actual_rev.as_str().to_string()),
                byte_length: Some(raw_bytes.len() as u64),
                staged_blob_path: Some(staged_path),
                status: OutboxStatus::Pending,
                attempt_count: 0,
                next_attempt_at_ms: None,
                last_error_code: None,
                last_error: None,
                created_at_ms: now,
                updated_at_ms: now,
            })?;
            enqueued_puts += 1;
        }

        // Only emit deletes when the vault mount marker is valid AND scan had zero traversal errors.
        if scan.may_infer_deletes() {
            for (source_id, base) in &existing_objects {
                if base.base_deleted || base.materialized_state == MaterializedState::MetadataOnly {
                    continue;
                }
                if seen_sources.contains(source_id) {
                    continue;
                }
                if let Some(pending) = outbox_by_source.get(source_id)
                    && pending.kind == ChangeKind::Delete
                    && pending.status != OutboxStatus::Conflict
                {
                    continue;
                }
                if let Some(old) = outbox_by_source.get(source_id) {
                    if let Some(old_staged) = &old.staged_blob_path {
                        let _ = self.store.remove_staged_bytes(old_staged);
                    }
                    self.store.delete_outbox(old.op_id)?;
                }
                let op_id = OperationId::new();
                self.store.upsert_outbox(&SyncOutboxItem {
                    op_id,
                    vault_id,
                    source_id: *source_id,
                    expected_head_version: base.base_head_version,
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
                })?;
                enqueued_deletes += 1;
            }
        }

        Ok((enqueued_puts, enqueued_deletes))
    }

    /// Executes a complete bidirectional sync pass:
    /// 1. Bootstrap (if fresh or interrupted or after epoch change/resync), preserving local outbox.
    /// 2. Scan local vault changes and enqueue to persistent outbox.
    /// 3. Push outbox (small text first, inline/direct/chunked upload, 3-way merge & rename+edit auto-compose).
    /// 4. Pull incremental changes from `applied_cursor` (handling lazy attachments, conflict copies, and epoch/410 resets).
    pub async fn run_sync_pass(
        &self,
        vault_id: VaultId,
        client: &SyncHttpClient,
        policy: AttachmentSyncPolicy,
        cancel: &AtomicBool,
    ) -> Result<SyncPassReport, SyncError> {
        let mut binding = self.store.get_binding(vault_id)?.ok_or_else(|| {
            SyncError::NotFound(format!("vault {vault_id} is not bound for sync"))
        })?;
        if !binding.sync_enabled {
            return Ok(SyncPassReport {
                applied_cursor: binding.applied_cursor,
                vault_epoch: binding.vault_epoch,
                ..SyncPassReport::default()
            });
        }

        let mut report = SyncPassReport::default();
        let mut confirmed_ops = HashSet::new();

        // Step 1: Bootstrap if never initialized or interrupted mid-bootstrap.
        if binding.vault_epoch.is_none() || binding.bootstrap_watermark.is_some() {
            self.run_bootstrap(vault_id, &mut binding, client, policy, cancel, &mut report)
                .await?;
        }

        check_cancel(cancel)?;

        // Step 2: Scan local changes into persistent outbox.
        let (puts, deletes) = self.scan_and_enqueue(vault_id)?;
        report.enqueued_puts = puts;
        report.enqueued_deletes = deletes;

        check_cancel(cancel)?;

        // Step 3: Push outbox.
        let push_res = self
            .push_outbox(
                vault_id,
                &mut binding,
                client,
                policy,
                cancel,
                &mut confirmed_ops,
                &mut report,
            )
            .await;

        match push_res {
            Ok(()) => {}
            Err(SyncError::EpochChanged { .. }) => {
                // Server rotated vault_epoch (e.g. restore from backup). Preserve unsubmitted outbox
                // and perform safe re-bootstrap, then re-push!
                self.reset_for_rebootstrap(vault_id, &mut binding)?;
                self.run_bootstrap(vault_id, &mut binding, client, policy, cancel, &mut report)
                    .await?;
                self.realign_outbox_after_rebootstrap(vault_id)?;
                self.push_outbox(
                    vault_id,
                    &mut binding,
                    client,
                    policy,
                    cancel,
                    &mut confirmed_ops,
                    &mut report,
                )
                .await?;
            }
            Err(SyncError::Unauthorized(msg)) => {
                binding.last_error = Some(format!("401 unauthorized: {msg}"));
                let _ = self.store.upsert_binding(&binding);
                return Err(SyncError::Unauthorized(msg));
            }
            Err(err) => {
                binding.last_error = Some(err.to_string());
                let _ = self.store.upsert_binding(&binding);
                return Err(err);
            }
        }

        check_cancel(cancel)?;

        // Step 4: Pull incremental changes from `applied_cursor`.
        let pull_res = self
            .pull_changes(
                vault_id,
                &mut binding,
                client,
                policy,
                cancel,
                &confirmed_ops,
                &mut report,
            )
            .await;

        match pull_res {
            Ok(()) => {}
            Err(SyncError::EpochChanged { .. }) | Err(SyncError::ResyncRequired(_)) => {
                self.reset_for_rebootstrap(vault_id, &mut binding)?;
                self.run_bootstrap(vault_id, &mut binding, client, policy, cancel, &mut report)
                    .await?;
            }
            Err(SyncError::Unauthorized(msg)) => {
                binding.last_error = Some(format!("401 unauthorized: {msg}"));
                let _ = self.store.upsert_binding(&binding);
                return Err(SyncError::Unauthorized(msg));
            }
            Err(err) => {
                binding.last_error = Some(err.to_string());
                let _ = self.store.upsert_binding(&binding);
                return Err(err);
            }
        }

        binding.last_synced_at_ms = Some(now_unix_ms());
        binding.last_error = None;
        self.store.upsert_binding(&binding)?;

        report.applied_cursor = binding.applied_cursor;
        report.vault_epoch = binding.vault_epoch;
        Ok(report)
    }

    /// Resumable on-demand attachment download using HTTP `Range` requests.
    pub async fn download_attachment(
        &self,
        vault_id: VaultId,
        source_id: SourceId,
        client: &SyncHttpClient,
        pin_offline: bool,
        max_bytes_this_call: Option<u64>,
    ) -> Result<Option<PathBuf>, SyncError> {
        let binding = self
            .store
            .get_binding(vault_id)?
            .ok_or_else(|| SyncError::NotFound(format!("vault {vault_id} not bound")))?;
        let mut obj = self
            .store
            .get_object(vault_id, source_id)?
            .ok_or_else(|| SyncError::NotFound(format!("sync object {source_id} not found")))?;
        let blob_id = obj
            .base_blob_id
            .clone()
            .ok_or_else(|| SyncError::BadRequest("sync object has no blob_id".to_string()))?;
        let rel_path = obj
            .base_path
            .clone()
            .ok_or_else(|| SyncError::BadRequest("sync object has no path".to_string()))?;
        let total_bytes = obj.base_byte_length.unwrap_or(0);

        let transfer_id = format!("dl-{vault_id}-{source_id}-{blob_id}");
        let temp_path = self
            .store
            .get_transfer(&transfer_id)?
            .map(|t| PathBuf::from(t.temp_file_path))
            .unwrap_or_else(|| {
                self.store
                    .allocate_download_temp_path(vault_id, &transfer_id)
            });

        // Persist Running transfer BEFORE hitting network so even a mid-chunk crash/SIGKILL or
        // network drop leaves a tracked `.part` file for Range resumption.
        let pre_existing_len = std::fs::metadata(&temp_path).map(|m| m.len()).unwrap_or(0);
        self.store.upsert_transfer(&SyncTransfer {
            transfer_id: transfer_id.clone(),
            vault_id,
            direction: "download".to_string(),
            op_id: None,
            blob_id: blob_id.clone(),
            upload_id: None,
            total_bytes,
            completed_bytes: pre_existing_len,
            part_size: None,
            completed_parts: Vec::new(),
            temp_file_path: temp_path.to_string_lossy().into_owned(),
            os_task_id: None,
            status: TransferStatus::Running,
            expires_at_ms: None,
            updated_at_ms: now_unix_ms(),
        })?;

        let download_res = client
            .download_blob_resumable_to_file(
                binding.remote_vault_id,
                &blob_id,
                &temp_path,
                Some(total_bytes),
                max_bytes_this_call,
            )
            .await;

        let (completed_bytes, is_complete) = match download_res {
            Ok(pair) => pair,
            Err(err) => {
                let partial_len = std::fs::metadata(&temp_path).map(|m| m.len()).unwrap_or(0);
                let _ = self.store.upsert_transfer(&SyncTransfer {
                    transfer_id: transfer_id.clone(),
                    vault_id,
                    direction: "download".to_string(),
                    op_id: None,
                    blob_id: blob_id.clone(),
                    upload_id: None,
                    total_bytes,
                    completed_bytes: partial_len,
                    part_size: None,
                    completed_parts: Vec::new(),
                    temp_file_path: temp_path.to_string_lossy().into_owned(),
                    os_task_id: None,
                    status: TransferStatus::Paused,
                    expires_at_ms: None,
                    updated_at_ms: now_unix_ms(),
                });
                return Err(err);
            }
        };

        self.store.upsert_transfer(&SyncTransfer {
            transfer_id: transfer_id.clone(),
            vault_id,
            direction: "download".to_string(),
            op_id: None,
            blob_id: blob_id.clone(),
            upload_id: None,
            total_bytes,
            completed_bytes,
            part_size: None,
            completed_parts: Vec::new(),
            temp_file_path: temp_path.to_string_lossy().into_owned(),
            os_task_id: None,
            status: if is_complete {
                TransferStatus::Completed
            } else {
                TransferStatus::Paused
            },
            expires_at_ms: None,
            updated_at_ms: now_unix_ms(),
        })?;

        if !is_complete {
            return Ok(None);
        }

        let final_path = self.store.publish_downloaded_attachment(
            vault_id,
            source_id,
            &rel_path,
            &blob_id,
            &temp_path,
            pin_offline,
        )?;
        if pin_offline {
            obj.materialized_state = MaterializedState::Pinned;
        } else if obj.materialized_state != MaterializedState::Pinned {
            // Cached-only downloads live in evictable `cacheDir/blobs`, not inside `vault_root`.
            // Keep `MetadataOnly` so subsequent vault scans and cache eviction never infer a delete.
            obj.materialized_state = MaterializedState::MetadataOnly;
        }
        obj.updated_at_ms = now_unix_ms();
        self.store.upsert_object(&obj)?;
        let _ = self.store.delete_transfer(&transfer_id);
        Ok(Some(final_path))
    }

    fn reset_for_rebootstrap(
        &self,
        vault_id: VaultId,
        binding: &mut SyncBinding,
    ) -> Result<(), SyncError> {
        // Preserve `sync_outbox` intact! Only clear cached server object baselines and cursor.
        self.store.clear_objects(vault_id)?;
        binding.vault_epoch = None;
        binding.applied_cursor = 0;
        binding.bootstrap_watermark = None;
        binding.bootstrap_page_token = None;
        self.store.upsert_binding(binding)?;
        Ok(())
    }

    /// After a backup restore / epoch rotation, re-aligns pending outbox items' `expected_head_version`
    /// with the newly bootstrapped server baseline so preserved local edits can push cleanly (or
    /// enter normal 3-way merge if the restored server still had a different version).
    fn realign_outbox_after_rebootstrap(&self, vault_id: VaultId) -> Result<(), SyncError> {
        let objects: HashMap<SourceId, SyncObject> = self
            .store
            .list_objects(vault_id)?
            .into_iter()
            .map(|o| (o.source_id, o))
            .collect();
        for mut item in self.store.list_outbox(vault_id)? {
            let new_expected = objects
                .get(&item.source_id)
                .map_or(0, |o| o.base_head_version);
            if item.expected_head_version != new_expected {
                item.expected_head_version = new_expected;
                // Generate fresh op_id under the new vault_epoch.
                let old_op = item.op_id;
                item.op_id = OperationId::new();
                item.updated_at_ms = now_unix_ms();
                self.store.delete_outbox(old_op)?;
                self.store.upsert_outbox(&item)?;
            }
        }
        Ok(())
    }

    async fn run_bootstrap(
        &self,
        vault_id: VaultId,
        binding: &mut SyncBinding,
        client: &SyncHttpClient,
        policy: AttachmentSyncPolicy,
        cancel: &AtomicBool,
        report: &mut SyncPassReport,
    ) -> Result<(), SyncError> {
        let remote_vault_id = binding.remote_vault_id;
        let outbox_sources: HashSet<SourceId> = self
            .store
            .list_outbox(vault_id)?
            .into_iter()
            .map(|i| i.source_id)
            .collect();

        // Phase A: Paginate GET /bootstrap locking `(vault_epoch, W)`.
        let watermark: u64;
        loop {
            check_cancel(cancel)?;
            let resp = client
                .bootstrap(
                    remote_vault_id,
                    &BootstrapQuery {
                        page_token: binding.bootstrap_page_token.clone(),
                        limit: None,
                        inline_max_bytes: Some(self.inline_max_bytes),
                    },
                )
                .await?;

            if let Some(prev_epoch) = &binding.vault_epoch
                && prev_epoch != &resp.vault_epoch
            {
                // Epoch changed mid-bootstrap -> restart cleanly from page 1.
                self.reset_for_rebootstrap(vault_id, binding)?;
                continue;
            }

            binding.vault_epoch = Some(resp.vault_epoch.clone());
            binding.enc_mode = resp.enc_mode.clone();
            binding.bootstrap_watermark = Some(resp.watermark_cursor);

            for obj in resp.objects {
                let should_materialize = match policy {
                    AttachmentSyncPolicy::Eager => true,
                    AttachmentSyncPolicy::Lazy => is_eager_document_path(&obj.path),
                };

                let mut materialized_state = MaterializedState::MetadataOnly;
                let mut ancestor_blob_id = None;

                if should_materialize {
                    // If local outbox already holds unsubmitted changes for this source, do not
                    // clobber local disk; leave reconciliation to push/conflict handling.
                    if !outbox_sources.contains(&obj.source_id) {
                        let bytes = self
                            .fetch_or_decode_bytes(
                                remote_vault_id,
                                client,
                                &obj.blob_id,
                                obj.inline_content_base64.as_deref(),
                            )
                            .await?;
                        let op_id = OperationId::new();
                        let apply_res = self.store.apply_remote_bytes(
                            vault_id,
                            obj.source_id,
                            &obj.path,
                            None,
                            &bytes,
                            op_id,
                        )?;
                        match apply_res {
                            RemoteApplyResult::Applied { .. } => {
                                materialized_state = MaterializedState::Materialized;
                                if is_text_sync_path(&obj.path) {
                                    self.store.save_ancestor_bytes(
                                        vault_id,
                                        &obj.blob_id,
                                        &bytes,
                                    )?;
                                    ancestor_blob_id = Some(obj.blob_id.clone());
                                }
                            }
                            RemoteApplyResult::Conflict { .. } => {
                                materialized_state = MaterializedState::Materialized;
                                report.conflicts_recorded += 1;
                            }
                        }
                    } else {
                        materialized_state = MaterializedState::Materialized;
                    }
                } else {
                    report.lazy_metadata_only += 1;
                }

                self.store.upsert_object(&SyncObject {
                    vault_id,
                    source_id: obj.source_id,
                    base_head_version: obj.head_version,
                    base_path: Some(obj.path),
                    base_path_fold_key: Some(obj.path_fold_key),
                    base_blob_id: Some(obj.blob_id),
                    base_byte_length: Some(obj.byte_length),
                    base_deleted: false,
                    ancestor_blob_id,
                    materialized_state,
                    updated_at_ms: now_unix_ms(),
                })?;
            }

            binding.bootstrap_page_token = resp.next_page_token.clone();
            self.store.upsert_binding(binding)?;

            if resp.next_page_token.is_none() {
                watermark = resp.watermark_cursor;
                break;
            }
        }

        // Phase B: Immediately catch up `GET /changes?after=W` so mutations that occurred during
        // bootstrap pagination are never lost ("清单 + 补拉" invariant).
        binding.applied_cursor = watermark;
        self.store.upsert_binding(binding)?;

        let empty_confirmed = HashSet::new();
        self.pull_changes(
            vault_id,
            binding,
            client,
            policy,
            cancel,
            &empty_confirmed,
            report,
        )
        .await?;

        binding.bootstrap_watermark = None;
        binding.bootstrap_page_token = None;
        self.store.upsert_binding(binding)?;
        report.bootstrapped = true;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn push_outbox(
        &self,
        vault_id: VaultId,
        binding: &mut SyncBinding,
        client: &SyncHttpClient,
        policy: AttachmentSyncPolicy,
        cancel: &AtomicBool,
        confirmed_ops: &mut HashSet<OperationId>,
        report: &mut SyncPassReport,
    ) -> Result<(), SyncError> {
        let remote_vault_id = binding.remote_vault_id;
        let vault_epoch = binding
            .vault_epoch
            .clone()
            .ok_or_else(|| SyncError::Internal("missing vault_epoch before push".to_string()))?;

        // Bounded loop because conflict resolution (3-way merge / rename+edit compose) may replace
        // an outbox item and retry it in the same pass.
        for _round in 0..8 {
            let items = self.store.list_outbox(vault_id)?;
            let mut progressed = false;
            let mut retried_after_merge = false;

            for item in items {
                check_cancel(cancel)?;
                if item.status == OutboxStatus::Conflict {
                    continue;
                }

                let mut inline_b64 = None;
                let staged_bytes = if item.kind == ChangeKind::Put {
                    let staged_path = item.staged_blob_path.as_deref().ok_or_else(|| {
                        SyncError::Internal(format!(
                            "outbox {} missing staged_blob_path",
                            item.op_id
                        ))
                    })?;
                    let bytes = self.store.read_staged_bytes(staged_path)?;
                    let blob_id = item.blob_id.as_deref().ok_or_else(|| {
                        SyncError::Internal(format!("outbox {} missing blob_id", item.op_id))
                    })?;
                    let actual = SourceRevision::from_bytes(&bytes);
                    if actual.as_str() != blob_id {
                        return Err(SyncError::IntegrityMismatch(format!(
                            "staged outbox {} hash mismatch: expected {blob_id}, got {actual}",
                            item.op_id
                        )));
                    }

                    if (bytes.len() as u64) <= self.inline_max_bytes {
                        inline_b64 = Some(encode_inline_base64(&bytes));
                    } else {
                        self.ensure_blob_uploaded(
                            vault_id,
                            remote_vault_id,
                            &item,
                            blob_id,
                            &bytes,
                            client,
                            cancel,
                        )
                        .await?;
                    }
                    Some(bytes)
                } else {
                    None
                };

                let commit_req = CommitRequest {
                    vault_epoch: vault_epoch.clone(),
                    op_id: item.op_id,
                    source_id: item.source_id,
                    expected_head_version: item.expected_head_version,
                    kind: item.kind,
                    path: item.target_path.clone(),
                    path_fold_key: item.target_path_fold_key.clone(),
                    mime_hint: item.target_path.as_deref().map(guess_mime_hint),
                    blob_id: item.blob_id.clone(),
                    byte_length: item.byte_length,
                    inline_content_base64: inline_b64,
                };

                match client.commit(remote_vault_id, &commit_req).await {
                    Ok(receipt) => {
                        // Fault injection point: crash right after server committed, before local ack!
                        self.faults
                            .check(FaultPoint::AfterServerCommitBeforeAck { op_id: item.op_id })?;

                        // Update `sync_objects` baseline and clear outbox.
                        // CRITICAL INVARIANT: NEVER advance `binding.applied_cursor` from `receipt.cursor`!
                        let mut ancestor_blob_id = None;
                        if item.kind == ChangeKind::Put
                            && let (Some(path), Some(blob_id), Some(bytes)) = (
                                item.target_path.as_deref(),
                                item.blob_id.as_deref(),
                                staged_bytes.as_deref(),
                            )
                            && is_text_sync_path(path)
                        {
                            self.store.save_ancestor_bytes(vault_id, blob_id, bytes)?;
                            ancestor_blob_id = Some(blob_id.to_string());
                        }

                        self.store.upsert_object(&SyncObject {
                            vault_id,
                            source_id: item.source_id,
                            base_head_version: receipt.head_version,
                            base_path: if item.kind == ChangeKind::Put {
                                item.target_path.clone()
                            } else {
                                None
                            },
                            base_path_fold_key: if item.kind == ChangeKind::Put {
                                item.target_path_fold_key.clone()
                            } else {
                                None
                            },
                            base_blob_id: if item.kind == ChangeKind::Put {
                                item.blob_id.clone()
                            } else {
                                None
                            },
                            base_byte_length: if item.kind == ChangeKind::Put {
                                item.byte_length
                            } else {
                                None
                            },
                            base_deleted: item.kind == ChangeKind::Delete,
                            ancestor_blob_id,
                            materialized_state: MaterializedState::Materialized,
                            updated_at_ms: now_unix_ms(),
                        })?;

                        if let Some(staged_path) = &item.staged_blob_path {
                            let _ = self.store.remove_staged_bytes(staged_path);
                        }
                        self.store.delete_outbox(item.op_id)?;
                        confirmed_ops.insert(receipt.op_id);
                        report.pushed_commits += 1;
                        progressed = true;
                    }
                    Err(SyncError::Conflict(conflict, _)) => {
                        let resolved_for_retry = self
                            .handle_push_conflict(
                                vault_id,
                                remote_vault_id,
                                &item,
                                staged_bytes.as_deref(),
                                *conflict,
                                client,
                                policy,
                                report,
                            )
                            .await?;
                        if resolved_for_retry {
                            retried_after_merge = true;
                        }
                        progressed = true;
                    }
                    Err(err) => return Err(err),
                }
            }

            if !retried_after_merge || !progressed {
                break;
            }
        }

        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn ensure_blob_uploaded(
        &self,
        vault_id: VaultId,
        remote_vault_id: VaultId,
        item: &SyncOutboxItem,
        blob_id: &str,
        bytes: &[u8],
        client: &SyncHttpClient,
        cancel: &AtomicBool,
    ) -> Result<(), SyncError> {
        let missing = client
            .missing_blobs(remote_vault_id, &[blob_id.to_string()])
            .await?;
        if missing.is_empty() {
            return Ok(());
        }

        let total_bytes = bytes.len() as u64;
        if total_bytes <= self.preferred_part_size {
            client
                .put_blob(remote_vault_id, blob_id, bytes.to_vec())
                .await?;
            return Ok(());
        }

        // Resumable multipart upload via `POST /uploads` + `PUT /blobs/{blob_id}?upload_id=&part_no=`.
        let transfer_id = format!("ul-{}-{}", item.op_id, blob_id);
        let existing_transfer = self.store.get_transfer(&transfer_id)?;

        let session = if let Some(ref tr) = existing_transfer
            && let Some(ref upload_id) = tr.upload_id
        {
            match client
                .upload_control(
                    remote_vault_id,
                    &UploadControlRequest {
                        action: UploadAction::Status,
                        upload_id: Some(upload_id.clone()),
                        blob_id: Some(blob_id.to_string()),
                        expected_size: Some(total_bytes),
                        preferred_part_size: Some(self.preferred_part_size),
                    },
                )
                .await
            {
                Ok(s) if s.status == "open" => s,
                _ => {
                    client
                        .upload_control(
                            remote_vault_id,
                            &UploadControlRequest {
                                action: UploadAction::Begin,
                                upload_id: None,
                                blob_id: Some(blob_id.to_string()),
                                expected_size: Some(total_bytes),
                                preferred_part_size: Some(self.preferred_part_size),
                            },
                        )
                        .await?
                }
            }
        } else {
            client
                .upload_control(
                    remote_vault_id,
                    &UploadControlRequest {
                        action: UploadAction::Begin,
                        upload_id: None,
                        blob_id: Some(blob_id.to_string()),
                        expected_size: Some(total_bytes),
                        preferred_part_size: Some(self.preferred_part_size),
                    },
                )
                .await?
        };

        let part_size = usize::try_from(session.part_size.max(1024)).unwrap_or(usize::MAX);
        let mut completed_set: HashSet<u32> =
            session.completed_parts.iter().map(|p| p.part_no).collect();
        let mut completed_bytes: u64 = session.completed_parts.iter().map(|p| p.byte_length).sum();

        for (idx, chunk) in bytes.chunks(part_size).enumerate() {
            check_cancel(cancel)?;
            let part_no = (idx + 1) as u32;
            if completed_set.contains(&part_no) {
                continue;
            }
            client
                .put_upload_part(
                    remote_vault_id,
                    blob_id,
                    &session.upload_id,
                    part_no,
                    chunk.to_vec(),
                )
                .await?;
            completed_set.insert(part_no);
            completed_bytes = completed_bytes.saturating_add(chunk.len() as u64);

            let mut parts_vec: Vec<u32> = completed_set.iter().copied().collect();
            parts_vec.sort_unstable();
            self.store.upsert_transfer(&SyncTransfer {
                transfer_id: transfer_id.clone(),
                vault_id,
                direction: "upload".to_string(),
                op_id: Some(item.op_id),
                blob_id: blob_id.to_string(),
                upload_id: Some(session.upload_id.clone()),
                total_bytes,
                completed_bytes,
                part_size: Some(session.part_size),
                completed_parts: parts_vec,
                temp_file_path: item.staged_blob_path.clone().unwrap_or_default(),
                os_task_id: None,
                status: TransferStatus::Running,
                expires_at_ms: Some(session.expires_at_ms),
                updated_at_ms: now_unix_ms(),
            })?;

            self.faults.check(FaultPoint::AfterUploadPart {
                upload_id: session.upload_id.clone(),
                part_no,
            })?;
        }

        client
            .upload_control(
                remote_vault_id,
                &UploadControlRequest {
                    action: UploadAction::Complete,
                    upload_id: Some(session.upload_id),
                    blob_id: Some(blob_id.to_string()),
                    expected_size: Some(total_bytes),
                    preferred_part_size: None,
                },
            )
            .await?;
        let _ = self.store.delete_transfer(&transfer_id);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn handle_push_conflict(
        &self,
        vault_id: VaultId,
        remote_vault_id: VaultId,
        item: &SyncOutboxItem,
        local_bytes: Option<&[u8]>,
        conflict: ConflictResponse,
        client: &SyncHttpClient,
        _policy: AttachmentSyncPolicy,
        report: &mut SyncPassReport,
    ) -> Result<bool, SyncError> {
        let now = now_unix_ms();

        // Path conflict with a distinct active `source_id` on server -> never overwrite; preserve
        // local raw bytes in `.weftleaf/recovery/` with original extension and mark conflict.
        if conflict.code == ConflictCode::PathConflict {
            if let (Some(bytes), Some(path), Some(blob_id)) = (
                local_bytes,
                item.target_path.as_deref(),
                item.blob_id.as_deref(),
            ) {
                let rev = SourceRevision::parse(blob_id.to_string())
                    .unwrap_or_else(|_| SourceRevision::from_bytes(bytes));
                self.store.record_conflict_copy(ConflictCopyInput {
                    vault_id,
                    source_id: item.source_id,
                    relative_path: path,
                    base_revision: rev,
                    recovery_id: format!("sync-path-conflict-{}", item.op_id),
                    bytes,
                })?;
            }
            let mut updated = item.clone();
            updated.status = OutboxStatus::Conflict;
            updated.last_error_code = Some("path_conflict".to_string());
            updated.last_error = conflict.message;
            updated.updated_at_ms = now;
            self.store.upsert_outbox(&updated)?;
            report.conflicts_recorded += 1;
            return Ok(false);
        }

        let Some(remote) = conflict.current else {
            let mut updated = item.clone();
            updated.status = OutboxStatus::Conflict;
            updated.last_error_code = Some("head_conflict".to_string());
            updated.last_error = conflict.message;
            updated.updated_at_ms = now;
            self.store.upsert_outbox(&updated)?;
            report.conflicts_recorded += 1;
            return Ok(false);
        };

        let base = self.store.get_object(vault_id, item.source_id)?;

        // Case 1: Local Delete vs Remote Put -> preserve remote edit on disk, record conflict.
        if item.kind == ChangeKind::Delete && remote.kind == ChangeKind::Put {
            if let (Some(remote_path), Some(remote_blob_id)) =
                (remote.path.as_deref(), remote.blob_id.as_deref())
            {
                let remote_bytes = client
                    .download_blob(remote_vault_id, remote_blob_id)
                    .await?;
                let _ = self.store.apply_remote_bytes(
                    vault_id,
                    item.source_id,
                    remote_path,
                    None,
                    &remote_bytes,
                    OperationId::new(),
                )?;
                let rev = SourceRevision::from_bytes(&remote_bytes);
                self.store.record_conflict_copy(ConflictCopyInput {
                    vault_id,
                    source_id: item.source_id,
                    relative_path: remote_path,
                    base_revision: rev,
                    recovery_id: format!("sync-delete-vs-edit-{}", item.op_id),
                    bytes: &remote_bytes,
                })?;
                self.update_object_from_snapshot(vault_id, &remote, Some(&remote_bytes))?;
            }
            self.store.delete_outbox(item.op_id)?;
            report.conflicts_recorded += 1;
            return Ok(false);
        }

        // Case 2: Local Put vs Remote Delete -> keep local file on disk, write conflict copy to
        // `.weftleaf/recovery/` with original extension, mark outbox Conflict.
        if item.kind == ChangeKind::Put && remote.kind == ChangeKind::Delete {
            if let (Some(bytes), Some(path)) = (local_bytes, item.target_path.as_deref()) {
                let rev = SourceRevision::from_bytes(bytes);
                self.store.record_conflict_copy(ConflictCopyInput {
                    vault_id,
                    source_id: item.source_id,
                    relative_path: path,
                    base_revision: rev,
                    recovery_id: format!("sync-edit-vs-delete-{}", item.op_id),
                    bytes,
                })?;
            }
            self.update_object_from_snapshot(vault_id, &remote, None)?;
            let mut updated = item.clone();
            updated.status = OutboxStatus::Conflict;
            updated.last_error_code = Some("delete_vs_edit".to_string());
            updated.last_error = Some("remote deleted while local edited".to_string());
            updated.updated_at_ms = now;
            self.store.upsert_outbox(&updated)?;
            report.conflicts_recorded += 1;
            return Ok(false);
        }

        // Case 3: Both Delete -> already converged!
        if item.kind == ChangeKind::Delete && remote.kind == ChangeKind::Delete {
            self.update_object_from_snapshot(vault_id, &remote, None)?;
            self.store.delete_outbox(item.op_id)?;
            return Ok(false);
        }

        // Case 4: Both Put on the same `source_id`.
        let local_bytes = local_bytes.unwrap_or(&[]);
        let local_rev = SourceRevision::from_bytes(local_bytes);
        let local_path = item.target_path.as_deref().unwrap_or("");
        let local_blob_id = item.blob_id.as_deref().unwrap_or("");
        let remote_path = remote.path.as_deref().unwrap_or("");
        let remote_blob_id = remote.blob_id.as_deref().unwrap_or("");
        let remote_len = remote.byte_length.unwrap_or(0);

        // 4a. Identical path & content -> already converged!
        if local_path == remote_path && local_blob_id == remote_blob_id {
            self.update_object_from_snapshot(vault_id, &remote, Some(local_bytes))?;
            if let Some(staged) = &item.staged_blob_path {
                let _ = self.store.remove_staged_bytes(staged);
            }
            self.store.delete_outbox(item.op_id)?;
            return Ok(false);
        }

        // 4b. Check Rename vs Edit auto-composition.
        if let Some(ref base_obj) = base
            && let (Some(base_path), Some(base_blob_id)) = (
                base_obj.base_path.as_deref(),
                base_obj.base_blob_id.as_deref(),
            )
            && let Some(composed) = try_compose_rename_and_edit(
                base_path,
                base_blob_id,
                local_path,
                local_blob_id,
                local_bytes.len() as u64,
                remote_path,
                remote_blob_id,
                remote_len,
            )
        {
            let composed_bytes = if composed.blob_id == remote_blob_id {
                client
                    .download_blob(remote_vault_id, remote_blob_id)
                    .await?
            } else {
                local_bytes.to_vec()
            };
            let apply_res = self.store.apply_remote_bytes(
                vault_id,
                item.source_id,
                &composed.path,
                Some(&local_rev),
                &composed_bytes,
                OperationId::new(),
            )?;
            if matches!(apply_res, RemoteApplyResult::Applied { .. }) {
                self.update_object_from_snapshot(vault_id, &remote, None)?;
                let new_op_id = OperationId::new();
                let new_staged =
                    self.store
                        .stage_outbox_bytes(vault_id, new_op_id, &composed_bytes)?;
                if let Some(old_staged) = &item.staged_blob_path {
                    let _ = self.store.remove_staged_bytes(old_staged);
                }
                self.store.delete_outbox(item.op_id)?;
                self.store.upsert_outbox(&SyncOutboxItem {
                    op_id: new_op_id,
                    vault_id,
                    source_id: item.source_id,
                    expected_head_version: remote.head_version,
                    kind: ChangeKind::Put,
                    target_path: Some(composed.path.clone()),
                    target_path_fold_key: Some(compute_path_fold_key(&composed.path)),
                    blob_id: Some(composed.blob_id),
                    byte_length: Some(composed_bytes.len() as u64),
                    staged_blob_path: Some(new_staged),
                    status: OutboxStatus::Pending,
                    attempt_count: 0,
                    next_attempt_at_ms: None,
                    last_error_code: None,
                    last_error: None,
                    created_at_ms: now,
                    updated_at_ms: now,
                })?;
                report.auto_composed_rename_edits += 1;
                return Ok(true);
            }
        }

        // Download remote bytes for 3-way merge or lossless conflict retention.
        let remote_bytes = client
            .download_blob(remote_vault_id, remote_blob_id)
            .await?;

        // 4c. Lossless 3-way merge for Markdown when paths agree (or only one renamed) and real ancestor exists.
        let merged_path = if local_path == remote_path {
            Some(local_path.to_string())
        } else if let Some(ref base_obj) = base
            && let Some(base_path) = base_obj.base_path.as_deref()
        {
            if local_path == base_path {
                Some(remote_path.to_string())
            } else if remote_path == base_path {
                Some(local_path.to_string())
            } else {
                None
            }
        } else {
            None
        };

        if let Some(target_path) = merged_path
            && is_text_sync_path(&target_path)
            && let Some(ref base_obj) = base
            && let Some(ref ancestor_id) = base_obj.ancestor_blob_id
            && let Some(ancestor_bytes) = self.store.load_ancestor_bytes(vault_id, ancestor_id)?
            && let MergeOutcome::Merged(merged_bytes) =
                three_way_merge_markdown(&ancestor_bytes, local_bytes, &remote_bytes)
        {
            let merged_rev = SourceRevision::from_bytes(&merged_bytes);
            let apply_res = self.store.apply_remote_bytes(
                vault_id,
                item.source_id,
                &target_path,
                Some(&local_rev),
                &merged_bytes,
                OperationId::new(),
            )?;
            if matches!(apply_res, RemoteApplyResult::Applied { .. }) {
                self.update_object_from_snapshot(vault_id, &remote, Some(&remote_bytes))?;
                let new_op_id = OperationId::new();
                let new_staged =
                    self.store
                        .stage_outbox_bytes(vault_id, new_op_id, &merged_bytes)?;
                if let Some(old_staged) = &item.staged_blob_path {
                    let _ = self.store.remove_staged_bytes(old_staged);
                }
                self.store.delete_outbox(item.op_id)?;
                self.store.upsert_outbox(&SyncOutboxItem {
                    op_id: new_op_id,
                    vault_id,
                    source_id: item.source_id,
                    expected_head_version: remote.head_version,
                    kind: ChangeKind::Put,
                    target_path: Some(target_path.clone()),
                    target_path_fold_key: Some(compute_path_fold_key(&target_path)),
                    blob_id: Some(merged_rev.as_str().to_string()),
                    byte_length: Some(merged_bytes.len() as u64),
                    staged_blob_path: Some(new_staged),
                    status: OutboxStatus::Pending,
                    attempt_count: 0,
                    next_attempt_at_ms: None,
                    last_error_code: None,
                    last_error: None,
                    created_at_ms: now,
                    updated_at_ms: now,
                })?;
                report.auto_merged += 1;
                return Ok(true);
            }
        }

        // 4d. Irreconcilable conflict (overlapping edit, mixed EOL, missing ancestor, dual rename,
        // `.canvas` or binary attachment dual edit): preserve BOTH raw byte streams!
        // Save local bytes into `.weftleaf/recovery/` with original extension and apply remote bytes
        // to the vault path so local & remote are both 100% preserved and baseline converges.
        self.store.record_conflict_copy(ConflictCopyInput {
            vault_id,
            source_id: item.source_id,
            relative_path: local_path,
            base_revision: local_rev.clone(),
            recovery_id: format!("sync-conflict-{}", item.op_id),
            bytes: local_bytes,
        })?;
        let _ = self.store.apply_remote_bytes(
            vault_id,
            item.source_id,
            remote_path,
            Some(&local_rev),
            &remote_bytes,
            OperationId::new(),
        )?;
        self.update_object_from_snapshot(vault_id, &remote, Some(&remote_bytes))?;
        if let Some(old_staged) = &item.staged_blob_path {
            let _ = self.store.remove_staged_bytes(old_staged);
        }
        self.store.delete_outbox(item.op_id)?;
        report.conflicts_recorded += 1;
        Ok(false)
    }

    fn update_object_from_snapshot(
        &self,
        vault_id: VaultId,
        snap: &ConflictObjectSnapshot,
        bytes: Option<&[u8]>,
    ) -> Result<(), SyncError> {
        let mut ancestor_blob_id = None;
        if snap.kind == ChangeKind::Put
            && let (Some(path), Some(blob_id), Some(raw)) =
                (snap.path.as_deref(), snap.blob_id.as_deref(), bytes)
            && is_text_sync_path(path)
        {
            self.store.save_ancestor_bytes(vault_id, blob_id, raw)?;
            ancestor_blob_id = Some(blob_id.to_string());
        }
        self.store.upsert_object(&SyncObject {
            vault_id,
            source_id: snap.source_id,
            base_head_version: snap.head_version,
            base_path: snap.path.clone(),
            base_path_fold_key: snap.path_fold_key.clone(),
            base_blob_id: snap.blob_id.clone(),
            base_byte_length: snap.byte_length,
            base_deleted: snap.kind == ChangeKind::Delete,
            ancestor_blob_id,
            materialized_state: MaterializedState::Materialized,
            updated_at_ms: now_unix_ms(),
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn pull_changes(
        &self,
        vault_id: VaultId,
        binding: &mut SyncBinding,
        client: &SyncHttpClient,
        policy: AttachmentSyncPolicy,
        cancel: &AtomicBool,
        confirmed_ops: &HashSet<OperationId>,
        report: &mut SyncPassReport,
    ) -> Result<(), SyncError> {
        let remote_vault_id = binding.remote_vault_id;
        loop {
            check_cancel(cancel)?;
            let resp = client
                .changes(
                    remote_vault_id,
                    &ChangesQuery {
                        after: binding.applied_cursor,
                        until: None,
                        limit: None,
                        inline_max_bytes: Some(self.inline_max_bytes),
                        expected_epoch: binding.vault_epoch.clone(),
                    },
                )
                .await?;

            if let Some(local_epoch) = &binding.vault_epoch
                && local_epoch != &resp.vault_epoch
            {
                return Err(SyncError::EpochChanged {
                    vault_epoch: Some(resp.vault_epoch),
                });
            }
            binding.vault_epoch = Some(resp.vault_epoch.clone());

            let outbox_by_op: HashMap<OperationId, SyncOutboxItem> = self
                .store
                .list_outbox(vault_id)?
                .into_iter()
                .map(|i| (i.op_id, i))
                .collect();

            for change in &resp.changes {
                self.apply_single_change(
                    vault_id,
                    remote_vault_id,
                    change,
                    client,
                    policy,
                    confirmed_ops,
                    &outbox_by_op,
                    report,
                )
                .await?;
            }

            // Fault injection point: crash after writing remote files to disk, BEFORE advancing cursor!
            self.faults
                .check(FaultPoint::AfterDownlinkWriteBeforeCursorAdvance {
                    next_cursor: resp.next_cursor,
                })?;

            if resp.next_cursor > binding.applied_cursor {
                binding.applied_cursor = resp.next_cursor;
                self.store.upsert_binding(binding)?;
            }

            if !resp.has_more {
                break;
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn apply_single_change(
        &self,
        vault_id: VaultId,
        remote_vault_id: VaultId,
        change: &SyncChange,
        client: &SyncHttpClient,
        policy: AttachmentSyncPolicy,
        confirmed_ops: &HashSet<OperationId>,
        outbox_by_op: &HashMap<OperationId, SyncOutboxItem>,
        report: &mut SyncPassReport,
    ) -> Result<(), SyncError> {
        let now = now_unix_ms();

        // Filter our own confirmed op_ids.
        if confirmed_ops.contains(&change.op_id) {
            return Ok(());
        }

        // If our own un-acked outbox item already made it to the server before a crash, reconcile cleanly!
        if let Some(own_item) = outbox_by_op.get(&change.op_id) {
            if let Some(staged) = &own_item.staged_blob_path {
                let _ = self.store.remove_staged_bytes(staged);
            }
            self.store.delete_outbox(own_item.op_id)?;
            self.store.upsert_object(&SyncObject {
                vault_id,
                source_id: change.source_id,
                base_head_version: change.head_version,
                base_path: change.path.clone(),
                base_path_fold_key: change.path_fold_key.clone(),
                base_blob_id: change.blob_id.clone(),
                base_byte_length: change.byte_length,
                base_deleted: change.kind == ChangeKind::Delete,
                ancestor_blob_id: None,
                materialized_state: MaterializedState::Materialized,
                updated_at_ms: now,
            })?;
            return Ok(());
        }

        let existing = self.store.get_object(vault_id, change.source_id)?;
        if let Some(ref obj) = existing
            && obj.base_head_version >= change.head_version
        {
            return Ok(());
        }

        match change.kind {
            ChangeKind::Put => {
                let rel_path = change.path.as_deref().ok_or_else(|| {
                    SyncError::BadRequest(format!("change {} missing path", change.cursor))
                })?;
                let blob_id = change.blob_id.as_deref().ok_or_else(|| {
                    SyncError::BadRequest(format!("change {} missing blob_id", change.cursor))
                })?;
                let fold_key = change
                    .path_fold_key
                    .clone()
                    .unwrap_or_else(|| compute_path_fold_key(rel_path));

                let should_materialize = match policy {
                    AttachmentSyncPolicy::Eager => true,
                    AttachmentSyncPolicy::Lazy => {
                        is_eager_document_path(rel_path)
                            || existing
                                .as_ref()
                                .is_some_and(|e| e.materialized_state == MaterializedState::Pinned)
                    }
                };

                if !should_materialize {
                    self.store.upsert_object(&SyncObject {
                        vault_id,
                        source_id: change.source_id,
                        base_head_version: change.head_version,
                        base_path: Some(rel_path.to_string()),
                        base_path_fold_key: Some(fold_key),
                        base_blob_id: Some(blob_id.to_string()),
                        base_byte_length: change.byte_length,
                        base_deleted: false,
                        ancestor_blob_id: None,
                        materialized_state: MaterializedState::MetadataOnly,
                        updated_at_ms: now,
                    })?;
                    report.lazy_metadata_only += 1;
                    report.pulled_changes += 1;
                    return Ok(());
                }

                let bytes = self
                    .fetch_or_decode_bytes(
                        remote_vault_id,
                        client,
                        blob_id,
                        change.inline_content_base64.as_deref(),
                    )
                    .await?;

                let expected_local_rev = existing
                    .as_ref()
                    .and_then(|e| e.base_blob_id.as_deref())
                    .and_then(|b| SourceRevision::parse(b.to_string()).ok());

                let apply_res = self.store.apply_remote_bytes(
                    vault_id,
                    change.source_id,
                    rel_path,
                    expected_local_rev.as_ref(),
                    &bytes,
                    change.op_id,
                )?;

                let mut ancestor_blob_id = None;
                match apply_res {
                    RemoteApplyResult::Applied { .. } => {
                        if is_text_sync_path(rel_path) {
                            self.store.save_ancestor_bytes(vault_id, blob_id, &bytes)?;
                            ancestor_blob_id = Some(blob_id.to_string());
                        }
                    }
                    RemoteApplyResult::Conflict { .. } => {
                        report.conflicts_recorded += 1;
                    }
                }

                self.store.upsert_object(&SyncObject {
                    vault_id,
                    source_id: change.source_id,
                    base_head_version: change.head_version,
                    base_path: Some(rel_path.to_string()),
                    base_path_fold_key: Some(fold_key),
                    base_blob_id: Some(blob_id.to_string()),
                    base_byte_length: change.byte_length,
                    base_deleted: false,
                    ancestor_blob_id,
                    materialized_state: existing.as_ref().map_or(
                        MaterializedState::Materialized,
                        |e| {
                            if e.materialized_state == MaterializedState::Pinned {
                                MaterializedState::Pinned
                            } else {
                                MaterializedState::Materialized
                            }
                        },
                    ),
                    updated_at_ms: now,
                })?;
                report.pulled_changes += 1;
            }
            ChangeKind::Delete => {
                if let Some(ref obj) = existing
                    && let Some(ref base_path) = obj.base_path
                    && obj.materialized_state != MaterializedState::MetadataOnly
                {
                    let expected_rev = obj
                        .base_blob_id
                        .as_deref()
                        .and_then(|b| SourceRevision::parse(b.to_string()).ok());
                    let removed = self.store.apply_remote_delete(
                        vault_id,
                        change.source_id,
                        base_path,
                        expected_rev.as_ref(),
                    )?;
                    if !removed {
                        // Local file was modified while remote deleted (Delete vs Edit): preserve
                        // local file on disk AND record conflict copy in `.weftleaf/recovery/`.
                        if let Some(local_bytes) =
                            self.store.read_local_file(vault_id, base_path)?
                        {
                            let local_rev = SourceRevision::from_bytes(&local_bytes);
                            self.store.record_conflict_copy(ConflictCopyInput {
                                vault_id,
                                source_id: change.source_id,
                                relative_path: base_path,
                                base_revision: local_rev,
                                recovery_id: format!("sync-remote-delete-vs-edit-{}", change.op_id),
                                bytes: &local_bytes,
                            })?;
                        }
                        report.conflicts_recorded += 1;
                    }
                }

                self.store.upsert_object(&SyncObject {
                    vault_id,
                    source_id: change.source_id,
                    base_head_version: change.head_version,
                    base_path: None,
                    base_path_fold_key: None,
                    base_blob_id: None,
                    base_byte_length: None,
                    base_deleted: true,
                    ancestor_blob_id: None,
                    materialized_state: MaterializedState::MetadataOnly,
                    updated_at_ms: now,
                })?;
                report.pulled_changes += 1;
            }
        }
        Ok(())
    }

    async fn fetch_or_decode_bytes(
        &self,
        remote_vault_id: VaultId,
        client: &SyncHttpClient,
        blob_id: &str,
        inline_b64: Option<&str>,
    ) -> Result<Vec<u8>, SyncError> {
        if let Some(encoded) = inline_b64 {
            let bytes = decode_inline_base64(encoded).map_err(SyncError::IntegrityMismatch)?;
            let actual = SourceRevision::from_bytes(&bytes);
            if actual.as_str() != blob_id {
                return Err(SyncError::IntegrityMismatch(format!(
                    "inline payload hash mismatch: expected {blob_id}, got {actual}"
                )));
            }
            return Ok(bytes);
        }
        client.download_blob(remote_vault_id, blob_id).await
    }
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), SyncError> {
    if cancel.load(Ordering::Relaxed) {
        Err(SyncError::Cancelled)
    } else {
        Ok(())
    }
}

fn guess_mime_hint(relative_path: &str) -> String {
    let lower = relative_path.to_ascii_lowercase();
    if lower.ends_with(".md") || lower.ends_with(".markdown") {
        "text/markdown".to_string()
    } else if lower.ends_with(".canvas") || lower.ends_with(".json") {
        "application/json".to_string()
    } else if lower.ends_with(".png") {
        "image/png".to_string()
    } else if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        "image/jpeg".to_string()
    } else if lower.ends_with(".webp") {
        "image/webp".to_string()
    } else if lower.ends_with(".pdf") {
        "application/pdf".to_string()
    } else if lower.ends_with(".svg") {
        "image/svg+xml".to_string()
    } else {
        "application/octet-stream".to_string()
    }
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

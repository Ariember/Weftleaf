use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{SystemTime, UNIX_EPOCH};

use weftleaf_core::{
    ApplyRemoteBytesOutcome, BufferRevision, OperationId, RecoveryDraftSummary, RecoveryKind,
    SourceId, SourceRevision, VaultId,
};
use weftleaf_storage::path_security::resolve_within_vault;
use weftleaf_storage::safe_replace::sync_parent_dir;
use weftleaf_storage::storage::recovery_extension_for_path;
use weftleaf_storage::{
    LocalVaultStorage, SyncBindingRecord, SyncObjectRecord, SyncOutboxRecord, SyncTransferRecord,
    VaultFileKind, VaultScanScope, scan_vault_files,
};

use crate::error::SyncError;
use crate::protocol::ChangeKind;
use crate::store::{
    ConflictCopyInput, LocalScanResult, LocalVaultFile, MaterializedState, OutboxStatus,
    RemoteApplyResult, SyncBinding, SyncObject, SyncOutboxItem, SyncStore, SyncTransfer,
    TransferStatus,
};

/// Bridges `SyncEngine` to `weftleaf-storage`'s `LocalVaultStorage` + `state.sqlite` v6 tables.
pub struct LocalVaultSyncAdapter {
    storage: Arc<LocalVaultStorage>,
    sync_bases_dir: PathBuf,
    staging_dir: PathBuf,
    cache_blobs_dir: PathBuf,
}

impl LocalVaultSyncAdapter {
    pub fn new(
        storage: Arc<LocalVaultStorage>,
        sync_bases_dir: PathBuf,
        staging_dir: PathBuf,
        cache_blobs_dir: PathBuf,
    ) -> Self {
        Self {
            storage,
            sync_bases_dir,
            staging_dir,
            cache_blobs_dir,
        }
    }

    pub fn storage(&self) -> &Arc<LocalVaultStorage> {
        &self.storage
    }

    fn ancestor_path(&self, vault_id: VaultId, blob_id: &str) -> PathBuf {
        let safe_name = blob_id.replace(':', "_");
        self.sync_bases_dir
            .join(vault_id.to_string())
            .join(safe_name)
    }

    fn cache_blob_path(&self, vault_id: VaultId, blob_id: &str) -> PathBuf {
        let safe_name = blob_id.replace(':', "_");
        self.cache_blobs_dir
            .join(vault_id.to_string())
            .join(safe_name)
    }
}

impl SyncStore for LocalVaultSyncAdapter {
    fn get_binding(&self, vault_id: VaultId) -> Result<Option<SyncBinding>, SyncError> {
        let Some(rec) = self.storage.state_db().get_sync_binding(vault_id)? else {
            return Ok(None);
        };
        let remote_vault_id = VaultId::from_str(&rec.remote_vault_id)?;
        Ok(Some(SyncBinding {
            vault_id: rec.vault_id,
            server_url: rec.server_url,
            server_id: rec.server_id,
            remote_vault_id,
            device_id: rec.device_id,
            vault_epoch: rec.vault_epoch,
            enc_mode: rec.enc_mode,
            applied_cursor: rec.applied_cursor,
            bootstrap_watermark: rec.bootstrap_watermark,
            bootstrap_page_token: rec.bootstrap_page_token,
            sync_enabled: rec.sync_enabled,
            last_synced_at_ms: rec.last_synced_at_ms,
            last_error: rec.last_error,
        }))
    }

    fn upsert_binding(&self, binding: &SyncBinding) -> Result<(), SyncError> {
        self.storage
            .state_db()
            .upsert_sync_binding(&SyncBindingRecord {
                vault_id: binding.vault_id,
                server_url: binding.server_url.clone(),
                server_id: binding.server_id.clone(),
                remote_vault_id: binding.remote_vault_id.to_string(),
                device_id: binding.device_id.clone(),
                vault_epoch: binding.vault_epoch.clone(),
                enc_mode: binding.enc_mode.clone(),
                applied_cursor: binding.applied_cursor,
                bootstrap_watermark: binding.bootstrap_watermark,
                bootstrap_page_token: binding.bootstrap_page_token.clone(),
                sync_enabled: binding.sync_enabled,
                last_synced_at_ms: binding.last_synced_at_ms,
                last_error: binding.last_error.clone(),
            })?;
        Ok(())
    }

    fn get_object(
        &self,
        vault_id: VaultId,
        source_id: SourceId,
    ) -> Result<Option<SyncObject>, SyncError> {
        Ok(self
            .storage
            .state_db()
            .get_sync_object(vault_id, source_id)?
            .map(from_storage_object))
    }

    fn list_objects(&self, vault_id: VaultId) -> Result<Vec<SyncObject>, SyncError> {
        Ok(self
            .storage
            .state_db()
            .list_sync_objects(vault_id)?
            .into_iter()
            .map(from_storage_object)
            .collect())
    }

    fn upsert_object(&self, object: &SyncObject) -> Result<(), SyncError> {
        self.storage
            .state_db()
            .upsert_sync_object(&SyncObjectRecord {
                vault_id: object.vault_id,
                source_id: object.source_id,
                base_head_version: object.base_head_version,
                base_path: object.base_path.clone(),
                base_path_fold_key: object.base_path_fold_key.clone(),
                base_blob_id: object.base_blob_id.clone(),
                base_byte_length: object.base_byte_length,
                base_deleted: object.base_deleted,
                ancestor_blob_id: object.ancestor_blob_id.clone(),
                materialized_state: object.materialized_state.as_str().to_string(),
                updated_at_ms: object.updated_at_ms,
            })?;
        Ok(())
    }

    fn clear_objects(&self, vault_id: VaultId) -> Result<(), SyncError> {
        self.storage
            .state_db()
            .clear_sync_objects_for_vault(vault_id)?;
        Ok(())
    }

    fn list_outbox(&self, vault_id: VaultId) -> Result<Vec<SyncOutboxItem>, SyncError> {
        let rows = self.storage.state_db().list_sync_outbox(vault_id)?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let kind = ChangeKind::parse(&row.kind).ok_or_else(|| {
                SyncError::Internal(format!("invalid outbox kind `{}`", row.kind))
            })?;
            out.push(SyncOutboxItem {
                op_id: row.op_id,
                vault_id: row.vault_id,
                source_id: row.source_id,
                expected_head_version: row.expected_head_version,
                kind,
                target_path: row.target_path,
                target_path_fold_key: row.target_path_fold_key,
                blob_id: row.blob_id,
                byte_length: row.byte_length,
                staged_blob_path: row.staged_blob_path,
                status: OutboxStatus::parse(&row.status),
                attempt_count: row.attempt_count,
                next_attempt_at_ms: row.next_attempt_at_ms,
                last_error_code: row.last_error_code,
                last_error: row.last_error,
                created_at_ms: row.created_at_ms,
                updated_at_ms: row.updated_at_ms,
            });
        }
        Ok(out)
    }

    fn upsert_outbox(&self, item: &SyncOutboxItem) -> Result<(), SyncError> {
        self.storage
            .state_db()
            .upsert_sync_outbox(&SyncOutboxRecord {
                op_id: item.op_id,
                vault_id: item.vault_id,
                source_id: item.source_id,
                expected_head_version: item.expected_head_version,
                kind: item.kind.as_str().to_string(),
                target_path: item.target_path.clone(),
                target_path_fold_key: item.target_path_fold_key.clone(),
                blob_id: item.blob_id.clone(),
                byte_length: item.byte_length,
                staged_blob_path: item.staged_blob_path.clone(),
                status: item.status.as_str().to_string(),
                attempt_count: item.attempt_count,
                next_attempt_at_ms: item.next_attempt_at_ms,
                last_error_code: item.last_error_code.clone(),
                last_error: item.last_error.clone(),
                created_at_ms: item.created_at_ms,
                updated_at_ms: item.updated_at_ms,
            })?;
        Ok(())
    }

    fn delete_outbox(&self, op_id: OperationId) -> Result<(), SyncError> {
        self.storage.state_db().delete_sync_outbox_entry(op_id)?;
        Ok(())
    }

    fn delete_outbox_for_source(
        &self,
        vault_id: VaultId,
        source_id: SourceId,
    ) -> Result<(), SyncError> {
        self.storage
            .state_db()
            .delete_sync_outbox_for_source(vault_id, source_id)?;
        Ok(())
    }

    fn get_transfer(&self, transfer_id: &str) -> Result<Option<SyncTransfer>, SyncError> {
        let Some(rec) = self.storage.state_db().get_sync_transfer(transfer_id)? else {
            return Ok(None);
        };
        let completed_parts: Vec<u32> = rec
            .completed_parts_json
            .as_deref()
            .and_then(|j| serde_json::from_str(j).ok())
            .unwrap_or_default();
        Ok(Some(SyncTransfer {
            transfer_id: rec.transfer_id,
            vault_id: rec.vault_id,
            direction: rec.direction,
            op_id: rec.op_id,
            blob_id: rec.blob_id,
            upload_id: rec.upload_id,
            total_bytes: rec.total_bytes,
            completed_bytes: rec.completed_bytes,
            part_size: rec.part_size,
            completed_parts,
            temp_file_path: rec.temp_file_path,
            os_task_id: rec.os_task_id,
            status: TransferStatus::parse(&rec.status),
            expires_at_ms: rec.expires_at_ms,
            updated_at_ms: rec.updated_at_ms,
        }))
    }

    fn upsert_transfer(&self, transfer: &SyncTransfer) -> Result<(), SyncError> {
        let parts_json = serde_json::to_string(&transfer.completed_parts).ok();
        self.storage
            .state_db()
            .upsert_sync_transfer(&SyncTransferRecord {
                transfer_id: transfer.transfer_id.clone(),
                vault_id: transfer.vault_id,
                direction: transfer.direction.clone(),
                op_id: transfer.op_id,
                blob_id: transfer.blob_id.clone(),
                upload_id: transfer.upload_id.clone(),
                total_bytes: transfer.total_bytes,
                completed_bytes: transfer.completed_bytes,
                part_size: transfer.part_size,
                completed_parts_json: parts_json,
                temp_file_path: transfer.temp_file_path.clone(),
                os_task_id: transfer.os_task_id.clone(),
                status: transfer.status.as_str().to_string(),
                expires_at_ms: transfer.expires_at_ms,
                updated_at_ms: transfer.updated_at_ms,
            })?;
        Ok(())
    }

    fn delete_transfer(&self, transfer_id: &str) -> Result<(), SyncError> {
        self.storage.state_db().delete_sync_transfer(transfer_id)?;
        Ok(())
    }

    fn scan_vault(&self, vault_id: VaultId) -> Result<LocalScanResult, SyncError> {
        let vault = self.storage.state_db().get_vault(vault_id)?;
        let cancel = AtomicBool::new(false);
        let report = match scan_vault_files(
            &vault.root_path,
            Some(vault_id),
            VaultScanScope::AllSyncable,
            &cancel,
        ) {
            Ok(rep) => rep,
            Err(err) => {
                return Ok(LocalScanResult {
                    mount_marker_ok: false,
                    files: Vec::new(),
                    scan_errors: vec![err.message],
                });
            }
        };

        let mut scan_errors = Vec::new();
        if let Some(err) = &report.mount_marker_error {
            scan_errors.push(err.message.clone());
        }
        if let Some(err) = &report.traversal_error {
            scan_errors.push(err.message.clone());
        }

        if !report.mount_marker_valid {
            return Ok(LocalScanResult {
                mount_marker_ok: false,
                files: Vec::new(),
                scan_errors,
            });
        }

        let mut hashed_entries = Vec::with_capacity(report.files.len());
        let mut raw_meta = Vec::with_capacity(report.files.len());
        for entry in &report.files {
            let abs = match resolve_within_vault(&vault.root_path, &entry.relative_path, true) {
                Ok(p) => p,
                Err(err) => {
                    scan_errors.push(err.message);
                    continue;
                }
            };
            let bytes = match std::fs::read(&abs) {
                Ok(b) => b,
                Err(err) => {
                    scan_errors.push(format!("failed to read `{}`: {err}", entry.relative_path));
                    continue;
                }
            };
            let rev = SourceRevision::from_bytes(&bytes);
            let mime = match entry.kind {
                VaultFileKind::Markdown => "text/markdown",
                VaultFileKind::Canvas => "application/json",
                VaultFileKind::Attachment => "application/octet-stream",
            };
            hashed_entries.push((entry.relative_path.clone(), rev.clone()));
            raw_meta.push((entry.relative_path.clone(), rev, bytes.len() as u64, mime));
        }

        let source_ids = self
            .storage
            .state_db()
            .get_or_create_source_identities_batch(vault_id, &hashed_entries)?;

        let mut files = Vec::with_capacity(source_ids.len());
        for (source_id, (relative_path, revision, byte_length, mime)) in
            source_ids.into_iter().zip(raw_meta)
        {
            files.push(LocalVaultFile {
                source_id,
                relative_path,
                revision,
                byte_length,
                mime_hint: mime.to_string(),
            });
        }

        Ok(LocalScanResult {
            mount_marker_ok: report.mount_marker_valid,
            files,
            scan_errors,
        })
    }

    fn read_local_file(
        &self,
        vault_id: VaultId,
        relative_path: &str,
    ) -> Result<Option<Vec<u8>>, SyncError> {
        let vault = self.storage.state_db().get_vault(vault_id)?;
        let abs = resolve_within_vault(&vault.root_path, relative_path, false)?;
        match std::fs::read(&abs) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(SyncError::Io(err)),
        }
    }

    fn stage_outbox_bytes(
        &self,
        vault_id: VaultId,
        op_id: OperationId,
        bytes: &[u8],
    ) -> Result<String, SyncError> {
        let dir = self.staging_dir.join(vault_id.to_string());
        std::fs::create_dir_all(&dir)?;
        let dest = dir.join(format!("{op_id}.bin"));
        let tmp = dir.join(format!(".{op_id}.tmp"));
        write_atomic(&tmp, &dest, bytes)?;
        Ok(dest.to_string_lossy().into_owned())
    }

    fn read_staged_bytes(&self, staged_path: &str) -> Result<Vec<u8>, SyncError> {
        Ok(std::fs::read(staged_path)?)
    }

    fn remove_staged_bytes(&self, staged_path: &str) -> Result<(), SyncError> {
        match std::fs::remove_file(staged_path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(SyncError::Io(err)),
        }
    }

    fn save_ancestor_bytes(
        &self,
        vault_id: VaultId,
        blob_id: &str,
        bytes: &[u8],
    ) -> Result<(), SyncError> {
        let dest = self.ancestor_path(vault_id, blob_id);
        if dest.exists() {
            return Ok(());
        }
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = dest.with_extension(format!("tmp-{}", uuid::Uuid::new_v4()));
        write_atomic(&tmp, &dest, bytes)?;
        Ok(())
    }

    fn load_ancestor_bytes(
        &self,
        vault_id: VaultId,
        blob_id: &str,
    ) -> Result<Option<Vec<u8>>, SyncError> {
        let dest = self.ancestor_path(vault_id, blob_id);
        match std::fs::read(&dest) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(SyncError::Io(err)),
        }
    }

    fn apply_remote_bytes(
        &self,
        vault_id: VaultId,
        source_id: SourceId,
        target_path: &str,
        expected_local_rev: Option<&SourceRevision>,
        bytes: &[u8],
        op_id: OperationId,
    ) -> Result<RemoteApplyResult, SyncError> {
        let outcome = self.storage.apply_remote_bytes(
            vault_id,
            source_id,
            target_path,
            expected_local_rev,
            bytes,
            op_id,
        )?;
        match outcome {
            ApplyRemoteBytesOutcome::Applied { new_revision, .. } => {
                Ok(RemoteApplyResult::Applied { new_revision })
            }
            ApplyRemoteBytesOutcome::Conflict {
                recovery_ref,
                reason,
                ..
            } => Ok(RemoteApplyResult::Conflict {
                recovery_ref,
                reason,
            }),
            ApplyRemoteBytesOutcome::AppliedWithConflict {
                conflicting_backup_ref,
                ..
            } => Ok(RemoteApplyResult::Conflict {
                recovery_ref: conflicting_backup_ref,
                reason: "external local write detected during remote apply commit window; backup preserved in recovery".to_string(),
            }),
        }
    }

    fn apply_remote_delete(
        &self,
        vault_id: VaultId,
        source_id: SourceId,
        relative_path: &str,
        expected_local_rev: Option<&SourceRevision>,
    ) -> Result<bool, SyncError> {
        let vault = self.storage.state_db().get_vault(vault_id)?;
        let abs = resolve_within_vault(&vault.root_path, relative_path, false)?;
        if !abs.exists() {
            self.storage
                .state_db()
                .mark_source_deleted_by_id(vault_id, source_id)?;
            return Ok(true);
        }

        let current_bytes = std::fs::read(&abs)?;
        let current_rev = SourceRevision::from_bytes(&current_bytes);
        if let Some(expected) = expected_local_rev
            && &current_rev != expected
        {
            return Ok(false);
        }

        std::fs::remove_file(&abs)?;
        let _ = sync_parent_dir(&abs);
        self.storage
            .state_db()
            .mark_source_deleted_by_id(vault_id, source_id)?;
        Ok(true)
    }

    fn record_conflict_copy(&self, input: ConflictCopyInput<'_>) -> Result<String, SyncError> {
        let vault = self.storage.state_db().get_vault(input.vault_id)?;
        let ext = recovery_extension_for_path(input.relative_path);
        let filename = format!("{}{ext}", input.recovery_id);
        let recovery_path =
            LocalVaultStorage::write_recovery_file(&vault.root_path, &filename, input.bytes)?;
        let recovery_ref = recovery_path.to_string_lossy().into_owned();
        let rec = RecoveryDraftSummary {
            recovery_id: input.recovery_id,
            source_id: input.source_id,
            relative_path: input.relative_path.to_string(),
            base_revision: input.base_revision,
            buffer_revision: BufferRevision::new(0),
            kind: RecoveryKind::ConflictCopy,
            recovery_path: recovery_ref.clone(),
            saved_at_unix_ms: now_unix_ms(),
        };
        self.storage
            .state_db()
            .upsert_recovery(&rec, input.vault_id)?;
        Ok(recovery_ref)
    }

    fn allocate_download_temp_path(&self, vault_id: VaultId, transfer_id: &str) -> PathBuf {
        let safe_id: String = transfer_id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        self.cache_blobs_dir
            .join(vault_id.to_string())
            .join(format!(".dl-{safe_id}.part"))
    }

    fn publish_downloaded_attachment(
        &self,
        vault_id: VaultId,
        source_id: SourceId,
        relative_path: &str,
        blob_id: &str,
        temp_file: &Path,
        pin_offline: bool,
    ) -> Result<PathBuf, SyncError> {
        if pin_offline {
            let bytes = std::fs::read(temp_file)?;
            let _ = self.storage.apply_remote_bytes(
                vault_id,
                source_id,
                relative_path,
                None,
                &bytes,
                OperationId::new(),
            )?;
            let _ = std::fs::remove_file(temp_file);
            let vault = self.storage.state_db().get_vault(vault_id)?;
            Ok(resolve_within_vault(
                &vault.root_path,
                relative_path,
                false,
            )?)
        } else {
            let dest = self.cache_blob_path(vault_id, blob_id);
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent)?;
            }
            if dest.exists() {
                let _ = std::fs::remove_file(temp_file);
            } else {
                std::fs::rename(temp_file, &dest)?;
                let _ = sync_parent_dir(&dest);
            }
            Ok(dest)
        }
    }
}

fn from_storage_object(rec: SyncObjectRecord) -> SyncObject {
    SyncObject {
        vault_id: rec.vault_id,
        source_id: rec.source_id,
        base_head_version: rec.base_head_version,
        base_path: rec.base_path,
        base_path_fold_key: rec.base_path_fold_key,
        base_blob_id: rec.base_blob_id,
        base_byte_length: rec.base_byte_length,
        base_deleted: rec.base_deleted,
        ancestor_blob_id: rec.ancestor_blob_id,
        materialized_state: MaterializedState::parse(&rec.materialized_state),
        updated_at_ms: rec.updated_at_ms,
    }
}

fn write_atomic(tmp: &Path, dest: &Path, bytes: &[u8]) -> Result<(), SyncError> {
    use std::io::Write;
    let mut f = std::fs::File::create(tmp)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(tmp, dest)?;
    let _ = sync_parent_dir(dest);
    Ok(())
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

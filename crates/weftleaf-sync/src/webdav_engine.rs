//! Bi-directional 3-way file sync engine over standard RFC 4918 WebDAV.
//!
//! Safety & architecture invariants:
//! - Only operates on `VaultKind::Notes` vaults with a valid `.weftleaf/vault.json` mount marker
//!   (prevents unmounted drives from triggering mass remote deletions).
//! - All downlink writes go through `LocalVaultStorage::apply_remote_bytes` with echo suppression
//!   and lossless raw-byte preservation (UTF-8 BOM / LF / CRLF).
//! - Concurrent Markdown edits use `three_way_merge_markdown` when a clean ancestor exists;
//!   unresolvable conflicts preserve the local copy in `recoveries` with its original extension
//!   so it appears in the desktop Conflict & Recovery Center.

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use weftleaf_core::{
    ApplyRemoteBytesOutcome, BufferRevision, OperationId, RecoveryDraftSummary, RecoveryKind,
    SourceId, SourceRevision, VaultId, VaultKind, WebDavSyncTriggerReport, compute_path_fold_key,
};
use weftleaf_storage::path_security::{resolve_within_vault, validate_relative_path};
use weftleaf_storage::safe_replace::sync_parent_dir;
use weftleaf_storage::storage::recovery_extension_for_path;
use weftleaf_storage::{
    LocalVaultStorage, VaultScanScope, WebDavSyncEntryRecord, scan_vault_files,
};

use crate::error::SyncError;
use crate::merge::{MergeOutcome, three_way_merge_markdown};
use crate::store::is_text_sync_path;
use crate::webdav_client::{WebDavClient, WebDavRemoteEntry};

#[derive(Debug, Clone)]
struct LocalScannedFile {
    relative_path: String,
    revision: SourceRevision,
}

pub struct WebDavSyncEngine {
    storage: Arc<LocalVaultStorage>,
    sync_bases_dir: PathBuf,
}

impl WebDavSyncEngine {
    pub fn new(storage: Arc<LocalVaultStorage>, sync_bases_dir: PathBuf) -> Self {
        Self {
            storage,
            sync_bases_dir,
        }
    }

    pub async fn run_sync_pass(
        &self,
        vault_id: VaultId,
        client: &WebDavClient,
        remote_root: &str,
        cancel: &AtomicBool,
    ) -> Result<WebDavSyncTriggerReport, SyncError> {
        let started = Instant::now();
        check_cancel(cancel)?;

        let vault = self.storage.state_db().get_vault(vault_id)?;
        if vault.kind != VaultKind::Notes {
            return Err(SyncError::BadRequest(
                "WebDAV 双向同步仅支持普通笔记库（Notes）".to_string(),
            ));
        }

        // 1. Scan local files and verify vault mount marker before trusting any deletions.
        let scan = scan_vault_files(
            &vault.root_path,
            Some(vault_id),
            VaultScanScope::AllSyncable,
            cancel,
        )?;
        if !scan.mount_marker_valid {
            return Err(SyncError::BadRequest(
                scan.mount_marker_error
                    .map(|e| e.message)
                    .unwrap_or_else(|| "笔记库挂载标记无效，已中止 WebDAV 同步以防止误删".to_string()),
            ));
        }
        if let Some(err) = scan.traversal_error {
            return Err(SyncError::Storage(err));
        }

        let mut local_map: HashMap<String, LocalScannedFile> = HashMap::with_capacity(scan.files.len());
        for entry in &scan.files {
            check_cancel(cancel)?;
            let abs = resolve_within_vault(&vault.root_path, &entry.relative_path, true)?;
            let bytes = std::fs::read(&abs)?;
            let revision = SourceRevision::from_bytes(&bytes);
            local_map.insert(
                entry.relative_path.clone(),
                LocalScannedFile {
                    relative_path: entry.relative_path.clone(),
                    revision,
                },
            );
        }

        // 2. Ensure remote root collection exists and enumerate remote files via BFS Depth: 1.
        client.ensure_collection(remote_root).await?;
        let remote_entries = client.list_files_recursive(remote_root, cancel).await?;
        let mut remote_map: HashMap<String, WebDavRemoteEntry> =
            HashMap::with_capacity(remote_entries.len());
        for entry in remote_entries {
            if entry.is_dir {
                continue;
            }
            if let Ok(clean) = validate_relative_path(&entry.relative_path, false) {
                remote_map.insert(clean, entry);
            }
        }

        // 3. Load baseline entries from `state.sqlite`.
        let baseline_rows = self.storage.state_db().list_webdav_sync_entries(vault_id)?;
        let mut baseline_map: HashMap<String, WebDavSyncEntryRecord> =
            HashMap::with_capacity(baseline_rows.len());
        for row in baseline_rows {
            baseline_map.insert(row.relative_path.clone(), row);
        }

        let mut all_paths: BTreeSet<String> = BTreeSet::new();
        all_paths.extend(local_map.keys().cloned());
        all_paths.extend(remote_map.keys().cloned());
        all_paths.extend(baseline_map.keys().cloned());

        let mut report = WebDavSyncTriggerReport {
            vault_id,
            ..Default::default()
        };

        for rel_path in all_paths {
            check_cancel(cancel)?;
            let local = local_map.get(&rel_path);
            let remote = remote_map.get(&rel_path);
            let base = baseline_map.get(&rel_path);

            match (local, remote, base) {
                // Case 1: New local file -> upload
                (Some(loc), None, None) => {
                    self.push_local_file(vault_id, &vault.root_path, client, remote_root, loc)
                        .await?;
                    report.uploaded += 1;
                }
                // Case 2: New remote file -> download & apply
                (None, Some(rem), None) => {
                    self.pull_remote_file(
                        vault_id,
                        client,
                        remote_root,
                        &rel_path,
                        rem,
                        None,
                    )
                    .await?;
                    report.downloaded += 1;
                }
                // Case 3: Both exist without baseline (first sync)
                (Some(loc), Some(rem), None) => {
                    let (remote_bytes, get_etag) = client.get_bytes(remote_root, &rel_path).await?;
                    let remote_rev = SourceRevision::from_bytes(&remote_bytes);
                    if remote_rev == loc.revision {
                        let ancestor = self.maybe_save_ancestor(vault_id, &rel_path, &remote_bytes)?;
                        self.save_baseline(
                            vault_id,
                            &rel_path,
                            &remote_rev,
                            remote_bytes.len() as u64,
                            get_etag.or_else(|| rem.etag.clone()),
                            rem.last_modified.clone(),
                            rem.content_length.or(Some(remote_bytes.len() as u64)),
                            ancestor,
                        )?;
                        report.skipped += 1;
                    } else {
                        self.record_conflict_and_apply_remote(
                            vault_id,
                            &vault.root_path,
                            &rel_path,
                            loc,
                            rem,
                            get_etag,
                            &remote_bytes,
                        )?;
                        report.conflicts_recorded += 1;
                        report.downloaded += 1;
                    }
                }
                // Case 4: Remote deleted
                (Some(loc), None, Some(b)) => {
                    let local_changed = b.last_local_hash.as_deref() != Some(loc.revision.as_str());
                    if local_changed {
                        // Local modified while remote deleted -> preserve local edits by re-uploading
                        self.push_local_file(vault_id, &vault.root_path, client, remote_root, loc)
                            .await?;
                        report.uploaded += 1;
                    } else {
                        let deleted = self.delete_local_if_matches(
                            vault_id,
                            &vault.root_path,
                            &rel_path,
                            &loc.revision,
                        )?;
                        if deleted {
                            self.storage
                                .state_db()
                                .delete_webdav_sync_entry(vault_id, &rel_path)?;
                            report.deleted_local += 1;
                        } else {
                            // Changed concurrently on disk; skip delete this pass
                            report.skipped += 1;
                        }
                    }
                }
                // Case 5: Local deleted
                (None, Some(rem), Some(b)) => {
                    let remote_changed = !remote_matches_baseline(rem, b);
                    if remote_changed {
                        // Remote modified while local deleted -> restore remote so edits are not lost
                        self.pull_remote_file(
                            vault_id,
                            client,
                            remote_root,
                            &rel_path,
                            rem,
                            None,
                        )
                        .await?;
                        report.downloaded += 1;
                    } else {
                        client.delete(remote_root, &rel_path).await?;
                        self.storage
                            .state_db()
                            .delete_webdav_sync_entry(vault_id, &rel_path)?;
                        report.deleted_remote += 1;
                    }
                }
                // Case 6: Deleted on both sides -> clean up baseline
                (None, None, Some(_)) => {
                    self.storage
                        .state_db()
                        .delete_webdav_sync_entry(vault_id, &rel_path)?;
                }
                // Case 7: Present on both sides with baseline
                (Some(loc), Some(rem), Some(b)) => {
                    let local_changed = b.last_local_hash.as_deref() != Some(loc.revision.as_str());
                    let remote_changed = !remote_matches_baseline(rem, b);

                    match (local_changed, remote_changed) {
                        (false, false) => {
                            report.skipped += 1;
                        }
                        (true, false) => {
                            self.push_local_file(
                                vault_id,
                                &vault.root_path,
                                client,
                                remote_root,
                                loc,
                            )
                            .await?;
                            report.uploaded += 1;
                        }
                        (false, true) => {
                            let (remote_bytes, get_etag) =
                                client.get_bytes(remote_root, &rel_path).await?;
                            let remote_rev = SourceRevision::from_bytes(&remote_bytes);
                            if remote_rev == loc.revision {
                                let ancestor = self.maybe_save_ancestor(
                                    vault_id,
                                    &rel_path,
                                    &remote_bytes,
                                )?;
                                self.save_baseline(
                                    vault_id,
                                    &rel_path,
                                    &remote_rev,
                                    remote_bytes.len() as u64,
                                    get_etag.or_else(|| rem.etag.clone()),
                                    rem.last_modified.clone(),
                                    rem.content_length.or(Some(remote_bytes.len() as u64)),
                                    ancestor,
                                )?;
                                report.skipped += 1;
                            } else {
                                self.apply_remote_bytes_and_baseline(
                                    vault_id,
                                    &rel_path,
                                    Some(&loc.revision),
                                    rem,
                                    get_etag,
                                    &remote_bytes,
                                )?;
                                report.downloaded += 1;
                            }
                        }
                        (true, true) => {
                            let (remote_bytes, get_etag) =
                                client.get_bytes(remote_root, &rel_path).await?;
                            let remote_rev = SourceRevision::from_bytes(&remote_bytes);
                            if remote_rev == loc.revision {
                                let ancestor = self.maybe_save_ancestor(
                                    vault_id,
                                    &rel_path,
                                    &remote_bytes,
                                )?;
                                self.save_baseline(
                                    vault_id,
                                    &rel_path,
                                    &remote_rev,
                                    remote_bytes.len() as u64,
                                    get_etag.or_else(|| rem.etag.clone()),
                                    rem.last_modified.clone(),
                                    rem.content_length.or(Some(remote_bytes.len() as u64)),
                                    ancestor,
                                )?;
                                report.skipped += 1;
                            } else if is_text_sync_path(&rel_path)
                                && let Some(anc_id) = b.ancestor_blob_id.as_deref()
                                && let Some(ancestor_bytes) =
                                    self.load_ancestor(vault_id, anc_id)?
                            {
                                let abs =
                                    resolve_within_vault(&vault.root_path, &rel_path, true)?;
                                let local_bytes = std::fs::read(&abs)?;
                                match three_way_merge_markdown(
                                    &ancestor_bytes,
                                    &local_bytes,
                                    &remote_bytes,
                                ) {
                                    MergeOutcome::Merged(merged_bytes) => {
                                        let put_etag = client
                                            .put_bytes(
                                                remote_root,
                                                &rel_path,
                                                merged_bytes.clone(),
                                            )
                                            .await?;
                                        self.apply_remote_bytes_and_baseline(
                                            vault_id,
                                            &rel_path,
                                            Some(&loc.revision),
                                            rem,
                                            put_etag,
                                            &merged_bytes,
                                        )?;
                                        report.merged += 1;
                                    }
                                    MergeOutcome::Conflict { .. } => {
                                        self.record_conflict_and_apply_remote(
                                            vault_id,
                                            &vault.root_path,
                                            &rel_path,
                                            loc,
                                            rem,
                                            get_etag,
                                            &remote_bytes,
                                        )?;
                                        report.conflicts_recorded += 1;
                                        report.downloaded += 1;
                                    }
                                }
                            } else {
                                self.record_conflict_and_apply_remote(
                                    vault_id,
                                    &vault.root_path,
                                    &rel_path,
                                    loc,
                                    rem,
                                    get_etag,
                                    &remote_bytes,
                                )?;
                                report.conflicts_recorded += 1;
                                report.downloaded += 1;
                            }
                        }
                    }
                }
                (None, None, None) => {}
            }
        }

        report.elapsed_ms = started.elapsed().as_millis() as u64;
        Ok(report)
    }

    async fn push_local_file(
        &self,
        vault_id: VaultId,
        vault_root: &std::path::Path,
        client: &WebDavClient,
        remote_root: &str,
        loc: &LocalScannedFile,
    ) -> Result<(), SyncError> {
        let abs = resolve_within_vault(vault_root, &loc.relative_path, true)?;
        let bytes = std::fs::read(&abs)?;
        let rev = SourceRevision::from_bytes(&bytes);
        let size = bytes.len() as u64;
        let put_etag = client
            .put_bytes(remote_root, &loc.relative_path, bytes.clone())
            .await?;

        // If the server did not return an ETag in PUT response, fetch metadata via PROPFIND
        // on the parent directory only if needed? Actually, if put_etag is None, we store None
        // and size, or probe parent? Storing size + None works cleanly; on next pass if server
        // exposes an ETag, remote_changed triggers a single hash check and caches the ETag with
        // zero conflict (because remote_rev == loc.revision!).
        let ancestor = self.maybe_save_ancestor(vault_id, &loc.relative_path, &bytes)?;
        self.save_baseline(
            vault_id,
            &loc.relative_path,
            &rev,
            size,
            put_etag,
            None,
            Some(size),
            ancestor,
        )
    }

    async fn pull_remote_file(
        &self,
        vault_id: VaultId,
        client: &WebDavClient,
        remote_root: &str,
        rel_path: &str,
        rem: &WebDavRemoteEntry,
        expected_local_rev: Option<&SourceRevision>,
    ) -> Result<(), SyncError> {
        let (bytes, get_etag) = client.get_bytes(remote_root, rel_path).await?;
        self.apply_remote_bytes_and_baseline(
            vault_id,
            rel_path,
            expected_local_rev,
            rem,
            get_etag,
            &bytes,
        )
    }

    fn apply_remote_bytes_and_baseline(
        &self,
        vault_id: VaultId,
        rel_path: &str,
        expected_local_rev: Option<&SourceRevision>,
        rem: &WebDavRemoteEntry,
        etag_override: Option<String>,
        bytes: &[u8],
    ) -> Result<(), SyncError> {
        let rev = SourceRevision::from_bytes(bytes);
        let identity = self.storage.state_db().get_or_create_source_identity(
            vault_id,
            rel_path,
            Some(&rev),
        )?;
        let outcome = self.storage.apply_remote_bytes(
            vault_id,
            identity.source_id,
            rel_path,
            expected_local_rev,
            bytes,
            OperationId::new(),
        )?;
        match outcome {
            ApplyRemoteBytesOutcome::Applied { .. }
            | ApplyRemoteBytesOutcome::AppliedWithConflict { .. } => {
                let ancestor = self.maybe_save_ancestor(vault_id, rel_path, bytes)?;
                self.save_baseline(
                    vault_id,
                    rel_path,
                    &rev,
                    bytes.len() as u64,
                    etag_override.or_else(|| rem.etag.clone()),
                    rem.last_modified.clone(),
                    rem.content_length.or(Some(bytes.len() as u64)),
                    ancestor,
                )?;
                Ok(())
            }
            ApplyRemoteBytesOutcome::Conflict { reason, .. } => Err(SyncError::Internal(format!(
                "下行应用 `{rel_path}` 发生并发写入冲突: {reason}"
            ))),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn record_conflict_and_apply_remote(
        &self,
        vault_id: VaultId,
        vault_root: &std::path::Path,
        rel_path: &str,
        _loc: &LocalScannedFile,
        rem: &WebDavRemoteEntry,
        get_etag: Option<String>,
        remote_bytes: &[u8],
    ) -> Result<(), SyncError> {
        let abs = resolve_within_vault(vault_root, rel_path, true)?;
        let local_bytes = std::fs::read(&abs)?;
        let local_rev = SourceRevision::from_bytes(&local_bytes);
        let identity = self.storage.state_db().get_or_create_source_identity(
            vault_id,
            rel_path,
            Some(&local_rev),
        )?;

        self.write_conflict_copy(
            vault_id,
            vault_root,
            identity.source_id,
            rel_path,
            local_rev.clone(),
            &local_bytes,
        )?;

        self.apply_remote_bytes_and_baseline(
            vault_id,
            rel_path,
            Some(&local_rev),
            rem,
            get_etag,
            remote_bytes,
        )
    }

    fn write_conflict_copy(
        &self,
        vault_id: VaultId,
        vault_root: &std::path::Path,
        source_id: SourceId,
        rel_path: &str,
        base_revision: SourceRevision,
        local_bytes: &[u8],
    ) -> Result<(), SyncError> {
        let recovery_id = format!("webdav-conflict-{}", uuid::Uuid::new_v4().simple());
        let ext = recovery_extension_for_path(rel_path);
        let filename = format!("{recovery_id}{ext}");
        let recovery_path =
            LocalVaultStorage::write_recovery_file(vault_root, &filename, local_bytes)?;
        let rec = RecoveryDraftSummary {
            recovery_id,
            source_id,
            relative_path: rel_path.to_string(),
            base_revision,
            buffer_revision: BufferRevision::new(0),
            kind: RecoveryKind::ConflictCopy,
            recovery_path: recovery_path.to_string_lossy().into_owned(),
            saved_at_unix_ms: now_unix_ms(),
        };
        self.storage.state_db().upsert_recovery(&rec, vault_id)?;
        Ok(())
    }

    fn delete_local_if_matches(
        &self,
        vault_id: VaultId,
        vault_root: &std::path::Path,
        rel_path: &str,
        expected_rev: &SourceRevision,
    ) -> Result<bool, SyncError> {
        let abs = resolve_within_vault(vault_root, rel_path, false)?;
        if !abs.exists() {
            let _ = self
                .storage
                .state_db()
                .mark_source_deleted_by_path(vault_id, rel_path);
            return Ok(true);
        }
        let current_bytes = std::fs::read(&abs)?;
        let current_rev = SourceRevision::from_bytes(&current_bytes);
        if &current_rev != expected_rev {
            return Ok(false);
        }
        std::fs::remove_file(&abs)?;
        let _ = sync_parent_dir(&abs);
        let _ = self
            .storage
            .state_db()
            .mark_source_deleted_by_path(vault_id, rel_path);
        Ok(true)
    }

    #[allow(clippy::too_many_arguments)]
    fn save_baseline(
        &self,
        vault_id: VaultId,
        rel_path: &str,
        local_rev: &SourceRevision,
        local_size: u64,
        remote_etag: Option<String>,
        remote_modified: Option<String>,
        remote_size: Option<u64>,
        ancestor_blob_id: Option<String>,
    ) -> Result<(), SyncError> {
        let entry = WebDavSyncEntryRecord {
            vault_id,
            relative_path: rel_path.to_string(),
            path_fold_key: compute_path_fold_key(rel_path),
            last_local_hash: Some(local_rev.as_str().to_string()),
            last_local_size: Some(local_size),
            last_remote_etag: remote_etag,
            last_remote_modified: remote_modified,
            last_remote_size: remote_size,
            ancestor_blob_id,
            updated_at_ms: now_unix_ms(),
        };
        self.storage.state_db().upsert_webdav_sync_entry(&entry)?;
        Ok(())
    }

    fn maybe_save_ancestor(
        &self,
        vault_id: VaultId,
        rel_path: &str,
        bytes: &[u8],
    ) -> Result<Option<String>, SyncError> {
        if !is_text_sync_path(rel_path) {
            return Ok(None);
        }
        let blob_id = format!("blake3:{}", blake3::hash(bytes).to_hex());
        let dest = self.ancestor_path(vault_id, &blob_id);
        if !dest.exists() {
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let tmp = dest.with_extension(format!("tmp-{}", uuid::Uuid::new_v4()));
            std::fs::write(&tmp, bytes)?;
            std::fs::rename(&tmp, &dest)?;
        }
        Ok(Some(blob_id))
    }

    fn load_ancestor(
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

    fn ancestor_path(&self, vault_id: VaultId, blob_id: &str) -> PathBuf {
        let safe = blob_id.replace(':', "_");
        self.sync_bases_dir.join(vault_id.to_string()).join(safe)
    }
}

fn remote_matches_baseline(rem: &WebDavRemoteEntry, base: &WebDavSyncEntryRecord) -> bool {
    match (&rem.etag, &base.last_remote_etag) {
        (Some(r_etag), Some(b_etag)) => r_etag == b_etag,
        (None, None) => {
            let mod_matches = match (&rem.last_modified, &base.last_remote_modified) {
                (Some(a), Some(b)) => a == b,
                (None, None) => true,
                _ => false,
            };
            let size_matches = match (rem.content_length, base.last_remote_size) {
                (Some(a), Some(b)) => a == b,
                _ => false,
            };
            mod_matches && size_matches
        }
        _ => false,
    }
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), SyncError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(SyncError::Cancelled);
    }
    Ok(())
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::Mutex;
    use tempfile::tempdir;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use crate::webdav_client::{encode_path_segments, percent_decode_path};

    #[derive(Default)]
    struct MockDavState {
        files: BTreeMap<String, (Vec<u8>, String)>,
        dirs: BTreeSet<String>,
        expected_auth: Option<String>,
    }

    async fn spawn_mock_webdav(state: Arc<Mutex<MockDavState>>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let st = Arc::clone(&state);
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    // Read request headers
                    let header_end = loop {
                        let n = match stream.read(&mut tmp).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => n,
                        };
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break pos;
                        }
                    };
                    let header_str = String::from_utf8_lossy(&buf[..header_end]).into_owned();
                    let mut lines = header_str.lines();
                    let req_line = lines.next().unwrap_or("");
                    let mut parts = req_line.split_whitespace();
                    let method = parts.next().unwrap_or("GET").to_string();
                    let raw_target = parts.next().unwrap_or("/").to_string();

                    let mut content_len = 0usize;
                    let mut auth_header = None;
                    let mut depth_header = String::from("0");
                    for line in lines {
                        if let Some((k, v)) = line.split_once(':') {
                            if k.eq_ignore_ascii_case("content-length") {
                                content_len = v.trim().parse().unwrap_or(0);
                            } else if k.eq_ignore_ascii_case("authorization") {
                                auth_header = Some(v.trim().to_string());
                            } else if k.eq_ignore_ascii_case("depth") {
                                depth_header = v.trim().to_string();
                            }
                        }
                    }

                    let mut body = buf[header_end + 4..].to_vec();
                    while body.len() < content_len {
                        let n = match stream.read(&mut tmp).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => n,
                        };
                        body.extend_from_slice(&tmp[..n]);
                    }
                    body.truncate(content_len);

                    let (status_line, extra_headers, resp_body) =
                        handle_mock_dav(&st, &method, &raw_target, auth_header.as_deref(), &depth_header, body);

                    let response = format!(
                        "HTTP/1.1 {status_line}\r\nContent-Length: {}\r\nConnection: close\r\n{extra_headers}\r\n",
                        resp_body.len()
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                    let _ = stream.write_all(&resp_body).await;
                });
            }
        });
        format!("http://{addr}/dav")
    }

    fn handle_mock_dav(
        state: &Arc<Mutex<MockDavState>>,
        method: &str,
        raw_target: &str,
        auth: Option<&str>,
        depth: &str,
        body: Vec<u8>,
    ) -> (&'static str, String, Vec<u8>) {
        let mut st = state.lock().unwrap();
        if let Some(expected) = &st.expected_auth
            && auth != Some(expected.as_str())
        {
            return (
                "401 Unauthorized",
                "WWW-Authenticate: Basic realm=\"dav\"\r\n".to_string(),
                Vec::new(),
            );
        }

        let decoded = percent_decode_path(raw_target);
        let rel = decoded
            .trim_start_matches('/')
            .strip_prefix("dav")
            .unwrap_or("")
            .trim_matches('/')
            .to_string();

        match method {
            "OPTIONS" => ("200 OK", "DAV: 1, 2\r\nServer: MockDAV/1.0\r\n".to_string(), Vec::new()),
            "MKCOL" => {
                if !rel.is_empty() {
                    st.dirs.insert(rel);
                }
                ("201 Created", String::new(), Vec::new())
            }
            "PUT" => {
                let etag = format!("etag-{}", blake3::hash(&body).to_hex());
                if let Some((parent, _)) = rel.rsplit_once('/') {
                    let mut pref = String::new();
                    for seg in parent.split('/') {
                        if !pref.is_empty() {
                            pref.push('/');
                        }
                        pref.push_str(seg);
                        st.dirs.insert(pref.clone());
                    }
                }
                st.files.insert(rel, (body, etag.clone()));
                ("201 Created", format!("ETag: \"{etag}\"\r\n"), Vec::new())
            }
            "GET" => match st.files.get(&rel) {
                Some((data, etag)) => (
                    "200 OK",
                    format!("ETag: \"{etag}\"\r\n"),
                    data.clone(),
                ),
                None => ("404 Not Found", String::new(), Vec::new()),
            },
            "DELETE" => {
                st.files.remove(&rel);
                st.dirs.remove(&rel);
                ("204 No Content", String::new(), Vec::new())
            }
            "PROPFIND" => {
                let exists = rel.is_empty() || st.dirs.contains(&rel) || st.files.contains_key(&rel);
                if !exists {
                    return ("404 Not Found", String::new(), Vec::new());
                }
                let mut xml = String::from(
                    r#"<?xml version="1.0" encoding="utf-8"?><D:multistatus xmlns:D="DAV:">"#,
                );
                let self_href = if rel.is_empty() {
                    "/dav/".to_string()
                } else {
                    format!("/dav/{}/", encode_path_segments(&rel))
                };
                xml.push_str(&format!(
                    "<D:response><D:href>{self_href}</D:href><D:propstat><D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>"
                ));
                if depth == "1" {
                    let prefix = if rel.is_empty() {
                        String::new()
                    } else {
                        format!("{rel}/")
                    };
                    let mut direct_dirs = BTreeSet::new();
                    for d in &st.dirs {
                        if let Some(rest) = d.strip_prefix(&prefix)
                            && !rest.is_empty()
                        {
                            let first = rest.split('/').next().unwrap();
                            direct_dirs.insert(format!("{prefix}{first}"));
                        }
                    }
                    for d in direct_dirs {
                        xml.push_str(&format!(
                            "<D:response><D:href>/dav/{}/</D:href><D:propstat><D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>",
                            encode_path_segments(&d)
                        ));
                    }
                    for (f, (data, etag)) in &st.files {
                        if let Some(rest) = f.strip_prefix(&prefix)
                            && !rest.is_empty()
                            && !rest.contains('/')
                        {
                            xml.push_str(&format!(
                                "<D:response><D:href>/dav/{}</D:href><D:propstat><D:prop><D:resourcetype/><D:getetag>\"{etag}\"</D:getetag><D:getcontentlength>{}</D:getcontentlength></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>",
                                encode_path_segments(f),
                                data.len()
                            ));
                        }
                    }
                }
                xml.push_str("</D:multistatus>");
                (
                    "207 Multi-Status",
                    "Content-Type: application/xml; charset=utf-8\r\n".to_string(),
                    xml.into_bytes(),
                )
            }
            _ => ("405 Method Not Allowed", String::new(), Vec::new()),
        }
    }

    #[tokio::test]
    async fn webdav_two_vaults_sync_three_way_merge_conflict_and_delete() {
        let dav_state = Arc::new(Mutex::new(MockDavState::default()));
        let base_url = spawn_mock_webdav(Arc::clone(&dav_state)).await;
        let client = WebDavClient::new(&base_url, "", "").unwrap();

        let probe = client.test_connection("notes-sync").await.unwrap();
        assert!(probe.ok);
        assert!(probe.supports_dav);
        assert!(!probe.remote_path_exists);

        let dir_a = tempdir().unwrap();
        let storage_a = Arc::new(
            LocalVaultStorage::open(
                &dir_a.path().join("state.sqlite"),
                dir_a.path().join("config.toml"),
            )
            .unwrap(),
        );
        let root_a = dir_a.path().join("vault-a");
        std::fs::create_dir_all(&root_a).unwrap();
        let vault_a = storage_a
            .open_vault_with_kind_and_name(&root_a, VaultKind::Notes, None, Some("A"))
            .unwrap();
        let engine_a = WebDavSyncEngine::new(Arc::clone(&storage_a), dir_a.path().join("bases"));

        let dir_b = tempdir().unwrap();
        let storage_b = Arc::new(
            LocalVaultStorage::open(
                &dir_b.path().join("state.sqlite"),
                dir_b.path().join("config.toml"),
            )
            .unwrap(),
        );
        let root_b = dir_b.path().join("vault-b");
        std::fs::create_dir_all(&root_b).unwrap();
        let vault_b = storage_b
            .open_vault_with_kind_and_name(&root_b, VaultKind::Notes, None, Some("B"))
            .unwrap();
        let engine_b = WebDavSyncEngine::new(Arc::clone(&storage_b), dir_b.path().join("bases"));

        let cancel = AtomicBool::new(false);

        // 1. Vault A creates a Unicode Markdown note and syncs up.
        std::fs::create_dir_all(root_a.join("随笔")).unwrap();
        std::fs::write(
            root_a.join("随笔/日志.md"),
            "line 1\nline 2\nline 3\nline 4\nline 5\n",
        )
        .unwrap();
        let rep_a1 = engine_a
            .run_sync_pass(vault_a.vault_id, &client, "notes-sync", &cancel)
            .await
            .unwrap();
        assert_eq!(rep_a1.uploaded, 1);

        // 2. Vault B syncs down and receives the file.
        let rep_b1 = engine_b
            .run_sync_pass(vault_b.vault_id, &client, "notes-sync", &cancel)
            .await
            .unwrap();
        assert_eq!(rep_b1.downloaded, 1);
        assert_eq!(
            std::fs::read_to_string(root_b.join("随笔/日志.md")).unwrap(),
            "line 1\nline 2\nline 3\nline 4\nline 5\n"
        );

        // 3. Non-overlapping edits on both A and B -> clean 3-way merge!
        std::fs::write(
            root_a.join("随笔/日志.md"),
            "line 1 edited by A\nline 2\nline 3\nline 4\nline 5\n",
        )
        .unwrap();
        let rep_a2 = engine_a
            .run_sync_pass(vault_a.vault_id, &client, "notes-sync", &cancel)
            .await
            .unwrap();
        assert_eq!(rep_a2.uploaded, 1);

        std::fs::write(
            root_b.join("随笔/日志.md"),
            "line 1\nline 2\nline 3\nline 4\nline 5 edited by B\n",
        )
        .unwrap();
        let rep_b2 = engine_b
            .run_sync_pass(vault_b.vault_id, &client, "notes-sync", &cancel)
            .await
            .unwrap();
        assert_eq!(rep_b2.merged, 1);
        assert_eq!(rep_b2.conflicts_recorded, 0);
        assert_eq!(
            std::fs::read_to_string(root_b.join("随笔/日志.md")).unwrap(),
            "line 1 edited by A\nline 2\nline 3\nline 4\nline 5 edited by B\n"
        );

        // 4. Sync A again to receive merged version.
        let rep_a3 = engine_a
            .run_sync_pass(vault_a.vault_id, &client, "notes-sync", &cancel)
            .await
            .unwrap();
        assert_eq!(rep_a3.downloaded, 1);
        assert_eq!(
            std::fs::read_to_string(root_a.join("随笔/日志.md")).unwrap(),
            "line 1 edited by A\nline 2\nline 3\nline 4\nline 5 edited by B\n"
        );

        // 5. Overlapping conflict -> local copy preserved in recoveries, remote applied.
        std::fs::write(root_a.join("随笔/日志.md"), "A conflict line\n").unwrap();
        engine_a
            .run_sync_pass(vault_a.vault_id, &client, "notes-sync", &cancel)
            .await
            .unwrap();
        std::fs::write(root_b.join("随笔/日志.md"), "B conflict line\n").unwrap();
        let rep_b3 = engine_b
            .run_sync_pass(vault_b.vault_id, &client, "notes-sync", &cancel)
            .await
            .unwrap();
        assert_eq!(rep_b3.conflicts_recorded, 1);
        let recoveries = storage_b
            .state_db()
            .list_unresolved_recoveries(vault_b.vault_id)
            .unwrap();
        assert_eq!(recoveries.len(), 1);
        assert!(recoveries[0].recovery_path.ends_with(".md"));
        assert_eq!(
            std::fs::read_to_string(&recoveries[0].recovery_path).unwrap(),
            "B conflict line\n"
        );

        // 6. Delete propagation from A -> remote -> B.
        std::fs::remove_file(root_a.join("随笔/日志.md")).unwrap();
        let rep_a4 = engine_a
            .run_sync_pass(vault_a.vault_id, &client, "notes-sync", &cancel)
            .await
            .unwrap();
        assert_eq!(rep_a4.deleted_remote, 1);

        let rep_b4 = engine_b
            .run_sync_pass(vault_b.vault_id, &client, "notes-sync", &cancel)
            .await
            .unwrap();
        assert_eq!(rep_b4.deleted_local, 1);
        assert!(!root_b.join("随笔/日志.md").exists());
    }
}

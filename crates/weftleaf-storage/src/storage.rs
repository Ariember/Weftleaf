use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

use tracing::{info, warn};
use weftleaf_core::{
    ConfigLoadOutcome, CoreError, CreateDocumentRequest, DirectoryEntry, DirectoryEntryKind,
    DirectoryListing, DocumentExternalState, ErrorCode, IndexState, LineEnding, LocalImageAsset,
    LocalImageFormat, OpenedDocument, OperationId, RecoveryDraftRequest, RecoveryDraftSummary,
    RecoveryKind, SaveDocumentOutcome, SaveDocumentRequest, SourceId, SourceRevision,
    TextEncodingInfo, UserConfig, VaultId, VaultStoragePort, VaultSummary, decode_utf8_document,
    encode_utf8_document,
};

use crate::config_store;
use crate::path_security::{canonicalize_vault_root, resolve_within_vault, validate_relative_path};
use crate::state_db::{StateDb, now_unix_ms};
use crate::win_replace::replace_existing_file_with_backup;

const DEFAULT_LIST_LIMIT: usize = 200;
const MAX_LIST_LIMIT: usize = 500;

#[cfg(test)]
type BeforeReplaceHook = Arc<dyn Fn(&Path) + Send + Sync>;

/// Unified local storage service implementing `VaultStoragePort` behind `weftleaf-daemon`.
pub struct LocalVaultStorage {
    state_db: Arc<StateDb>,
    config_path: PathBuf,
    source_locks: Mutex<HashMap<SourceId, Arc<Mutex<()>>>>,
    #[cfg(test)]
    before_replace_hook: Mutex<Option<BeforeReplaceHook>>,
}

impl LocalVaultStorage {
    pub fn open(state_db_path: &Path, config_path: PathBuf) -> Result<Self, CoreError> {
        let state_db = Arc::new(StateDb::open(state_db_path)?);
        Ok(Self {
            state_db,
            config_path,
            source_locks: Mutex::new(HashMap::new()),
            #[cfg(test)]
            before_replace_hook: Mutex::new(None),
        })
    }

    pub fn state_db(&self) -> Arc<StateDb> {
        Arc::clone(&self.state_db)
    }

    #[cfg(test)]
    pub(crate) fn set_before_replace_hook(&self, hook: Option<BeforeReplaceHook>) {
        if let Ok(mut guard) = self.before_replace_hook.lock() {
            *guard = hook;
        }
    }

    fn source_mutex(&self, source_id: SourceId) -> Arc<Mutex<()>> {
        let mut map = self
            .source_locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Arc::clone(
            map.entry(source_id)
                .or_insert_with(|| Arc::new(Mutex::new(()))),
        )
    }

    fn ensure_recovery_dir(vault_root: &Path) -> Result<PathBuf, CoreError> {
        let dir = vault_root.join(".weftleaf").join("recovery");
        std::fs::create_dir_all(&dir).map_err(|err| {
            CoreError::new(
                ErrorCode::PermissionDenied,
                format!("failed to create recovery directory: {err}"),
            )
        })?;
        Ok(dir)
    }

    fn write_recovery_file(
        vault_root: &Path,
        filename: &str,
        bytes: &[u8],
    ) -> Result<PathBuf, CoreError> {
        let recovery_dir = Self::ensure_recovery_dir(vault_root)?;
        let dest = recovery_dir.join(filename);
        let tmp = recovery_dir.join(format!(".{filename}.{}.tmp", uuid::Uuid::new_v4()));

        write_and_sync(&tmp, bytes)?;
        if dest.exists() {
            let bak = recovery_dir.join(format!(".{filename}.{}.bak", uuid::Uuid::new_v4()));
            replace_existing_file_with_backup(&dest, &tmp, &bak, OperationId::new())?;
            let _ = std::fs::remove_file(&bak);
        } else {
            std::fs::rename(&tmp, &dest).map_err(|err| {
                let _ = std::fs::remove_file(&tmp);
                CoreError::new(
                    ErrorCode::PermissionDenied,
                    format!("failed to finalize recovery file: {err}"),
                )
            })?;
        }
        Ok(dest)
    }
}

impl VaultStoragePort for LocalVaultStorage {
    fn state_db_schema_version(&self) -> u32 {
        self.state_db.schema_version()
    }

    fn startup_warnings(&self) -> Vec<String> {
        self.state_db.startup_warnings()
    }

    fn open_vault(&self, root_path: &Path) -> Result<VaultSummary, CoreError> {
        let canonical = canonicalize_vault_root(root_path)?;
        self.state_db.upsert_vault(&canonical)
    }

    fn list_vaults(&self) -> Result<Vec<VaultSummary>, CoreError> {
        self.state_db.list_vaults()
    }

    fn list_directory(
        &self,
        vault_id: VaultId,
        relative_dir: &str,
        offset: usize,
        limit: usize,
    ) -> Result<DirectoryListing, CoreError> {
        let vault = self.state_db.get_vault(vault_id)?;
        let clean_rel = validate_relative_path(relative_dir, true)?;
        let abs_dir = resolve_within_vault(&vault.root_path, &clean_rel, true)?;

        let meta = std::fs::metadata(&abs_dir).map_err(|err| {
            CoreError::new(
                ErrorCode::SourceUnreadable,
                format!("cannot inspect directory: {err}"),
            )
        })?;
        if !meta.is_dir() {
            return Err(CoreError::new(
                ErrorCode::InvalidPath,
                "target path is not a directory",
            ));
        }

        let mut entries = Vec::new();
        let read_dir = std::fs::read_dir(&abs_dir).map_err(|err| {
            CoreError::new(
                ErrorCode::SourceUnreadable,
                format!("failed to read directory: {err}"),
            )
        })?;

        for entry_res in read_dir {
            let entry = match entry_res {
                Ok(e) => e,
                Err(_) => continue,
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            // Exclude internal Weftleaf recovery dir and VCS metadata from ordinary note browsing.
            if name.eq_ignore_ascii_case(".weftleaf")
                || name.eq_ignore_ascii_case(".git")
                || name.starts_with(".weftleaf-tmp-")
                || name.starts_with(".weftleaf-bak-")
            {
                continue;
            }

            let entry_rel = if clean_rel.is_empty() {
                name.clone()
            } else {
                format!("{clean_rel}/{name}")
            };

            // Verify entry doesn't escape vault via symlink/junction.
            if resolve_within_vault(&vault.root_path, &entry_rel, true).is_err() {
                continue;
            }

            let Ok(meta) = entry.metadata() else {
                continue;
            };
            let kind = if meta.is_dir() {
                DirectoryEntryKind::Directory
            } else if is_markdown_filename(&name) {
                DirectoryEntryKind::MarkdownFile
            } else {
                DirectoryEntryKind::OtherFile
            };
            let modified_unix_ms = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis().min(i64::MAX as u128) as i64);

            entries.push(DirectoryEntry {
                relative_path: entry_rel,
                name,
                kind,
                size_bytes: if meta.is_file() { meta.len() } else { 0 },
                modified_unix_ms,
            });
        }

        // Deterministic sort: directories first, then Markdown files, then other files, case-insensitive by name.
        entries.sort_by(|a, b| {
            let rank = |k: DirectoryEntryKind| match k {
                DirectoryEntryKind::Directory => 0u8,
                DirectoryEntryKind::MarkdownFile => 1u8,
                DirectoryEntryKind::OtherFile => 2u8,
            };
            rank(a.kind)
                .cmp(&rank(b.kind))
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                .then_with(|| a.name.cmp(&b.name))
        });

        let total_count = entries.len();
        let capped_limit = if limit == 0 {
            DEFAULT_LIST_LIMIT
        } else {
            limit.min(MAX_LIST_LIMIT)
        };
        let sliced: Vec<DirectoryEntry> = entries
            .into_iter()
            .skip(offset)
            .take(capped_limit)
            .collect();
        let next_offset = if offset + sliced.len() < total_count {
            Some(offset + sliced.len())
        } else {
            None
        };

        Ok(DirectoryListing {
            vault_id,
            relative_dir: clean_rel,
            entries: sliced,
            total_count,
            next_offset,
        })
    }

    fn open_document(
        &self,
        vault_id: VaultId,
        relative_path: &str,
    ) -> Result<OpenedDocument, CoreError> {
        let vault = self.state_db.get_vault(vault_id)?;
        let normalized = validate_relative_path(relative_path, false)?;
        let abs_path = resolve_within_vault(&vault.root_path, &normalized, true)?;

        let meta = std::fs::metadata(&abs_path).map_err(|err| {
            CoreError::new(
                ErrorCode::SourceUnreadable,
                format!("failed to read file metadata: {err}"),
            )
        })?;
        if !meta.is_file() {
            return Err(CoreError::new(
                ErrorCode::InvalidPath,
                "target path is not a regular file",
            ));
        }

        let bytes = std::fs::read(&abs_path).map_err(|err| {
            CoreError::new(
                ErrorCode::SourceUnreadable,
                format!("failed to read document bytes: {err}"),
            )
        })?;

        let revision = SourceRevision::from_bytes(&bytes);
        let decoded = decode_utf8_document(&bytes)?;
        let identity =
            self.state_db
                .get_or_create_source_identity(vault_id, &normalized, Some(&revision))?;
        let pending_recovery = self
            .state_db
            .latest_unresolved_recovery_for_source(identity.source_id)?;

        Ok(OpenedDocument {
            vault_id,
            source_id: identity.source_id,
            relative_path: normalized,
            revision,
            content: decoded.editor_text,
            encoding: decoded.encoding,
            size_bytes: bytes.len() as u64,
            read_mode: decoded.read_mode,
            degraded_notice: decoded.degraded_notice,
            pending_recovery,
        })
    }

    fn create_document(&self, req: CreateDocumentRequest) -> Result<OpenedDocument, CoreError> {
        // Idempotent retry check on operation_id (spec section 7.2).
        if let Some(existing) = self.state_db.lookup_operation(req.operation_id)?
            && existing.status == "committed"
            && let Some(json) = existing.result_json
        {
            return serde_json::from_str::<OpenedDocument>(&json).map_err(|err| {
                CoreError::new(
                    ErrorCode::Internal,
                    format!("corrupt cached create_document journal payload: {err}"),
                )
            });
        }

        let vault = self.state_db.get_vault(req.vault_id)?;
        let normalized = validate_relative_path(&req.relative_path, false)?;
        let abs_path = resolve_within_vault(&vault.root_path, &normalized, false)?;

        if let Some(parent) = abs_path.parent() {
            std::fs::create_dir_all(parent).map_err(|err| {
                CoreError::new(
                    ErrorCode::PermissionDenied,
                    format!("failed to create parent directories: {err}"),
                )
                .with_operation_id(req.operation_id)
            })?;
            // Re-verify parent stays inside vault after creation.
            let _ = resolve_within_vault(&vault.root_path, &normalized, false)?;
        }

        let encoding = TextEncodingInfo {
            has_utf8_bom: false,
            line_ending: LineEnding::Lf,
            trailing_newline: req.content.ends_with('\n'),
        };
        let bytes = encode_utf8_document(&req.content, encoding, Some(LineEnding::Lf))?;
        let candidate_revision = SourceRevision::from_bytes(&bytes);

        self.state_db.record_operation_start(
            req.operation_id,
            req.vault_id,
            None,
            "create_document",
            &normalized,
            None,
            &candidate_revision,
            None,
            None,
        )?;

        // Must never overwrite an existing file when creating a new document (spec section 8.3).
        let create_result = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&abs_path);

        let mut file = match create_result {
            Ok(f) => f,
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                let core_err = CoreError::new(
                    ErrorCode::RevisionConflict,
                    format!("document already exists at `{normalized}`"),
                )
                .with_operation_id(req.operation_id)
                .with_recoverable(true);
                let _ = self.state_db.finish_operation(
                    req.operation_id,
                    "failed",
                    None,
                    Some(core_err.code),
                );
                return Err(core_err);
            }
            Err(err) => {
                let core_err = CoreError::new(
                    ErrorCode::PermissionDenied,
                    format!("failed to create file `{normalized}`: {err}"),
                )
                .with_operation_id(req.operation_id)
                .with_recoverable(true);
                let _ = self.state_db.finish_operation(
                    req.operation_id,
                    "failed",
                    None,
                    Some(core_err.code),
                );
                return Err(core_err);
            }
        };

        if let Err(err) = file.write_all(&bytes).and_then(|()| file.sync_all()) {
            drop(file);
            let _ = std::fs::remove_file(&abs_path);
            let core_err = CoreError::new(
                ErrorCode::Internal,
                format!("failed to write new document `{normalized}`: {err}"),
            )
            .with_operation_id(req.operation_id)
            .with_recoverable(true);
            let _ = self.state_db.finish_operation(
                req.operation_id,
                "failed",
                None,
                Some(core_err.code),
            );
            return Err(core_err);
        }
        drop(file);

        let identity = self.state_db.get_or_create_source_identity(
            req.vault_id,
            &normalized,
            Some(&candidate_revision),
        )?;
        let decoded = decode_utf8_document(&bytes)?;
        let opened = OpenedDocument {
            vault_id: req.vault_id,
            source_id: identity.source_id,
            relative_path: normalized,
            revision: candidate_revision,
            content: decoded.editor_text,
            encoding: decoded.encoding,
            size_bytes: bytes.len() as u64,
            read_mode: decoded.read_mode,
            degraded_notice: decoded.degraded_notice,
            pending_recovery: None,
        };

        let result_json = serde_json::to_string(&opened).ok();
        let _ = self.state_db.finish_operation(
            req.operation_id,
            "committed",
            result_json.as_deref(),
            None,
        );

        Ok(opened)
    }

    fn save_document(&self, req: SaveDocumentRequest) -> Result<SaveDocumentOutcome, CoreError> {
        // Idempotent retry check on operation_id (spec section 7.2).
        if let Some(existing) = self.state_db.lookup_operation(req.operation_id)?
            && matches!(
                existing.status.as_str(),
                "committed" | "conflict" | "committed_with_conflict"
            )
            && let Some(json) = existing.result_json
        {
            return serde_json::from_str::<SaveDocumentOutcome>(&json).map_err(|err| {
                CoreError::new(
                    ErrorCode::Internal,
                    format!("corrupt cached save_document journal payload: {err}"),
                )
            });
        }

        // Serialize internal writes per source_id (spec section 8.1).
        let lock = self.source_mutex(req.source_id);
        let _source_guard = lock.lock().map_err(|_| {
            CoreError::new(ErrorCode::Internal, "source write lock poisoned")
                .with_operation_id(req.operation_id)
        })?;

        // Step 1: Server-side vault & path verification.
        let vault = self.state_db.get_vault(req.vault_id)?;
        let identity = self
            .state_db
            .get_source_identity(req.vault_id, req.source_id)?;
        let abs_path = resolve_within_vault(&vault.root_path, &identity.relative_path, false)?;

        // Encode candidate bytes first so encoding/mixed-EOL errors reject before mutating disk.
        let candidate_bytes =
            encode_utf8_document(&req.content, req.encoding, req.options.line_ending_override)
                .map_err(|err| err.with_operation_id(req.operation_id))?;
        let candidate_revision = SourceRevision::from_bytes(&candidate_bytes);

        // Step 2: Check current target bytes and expected_revision.
        let current_disk_bytes = match std::fs::read(&abs_path) {
            Ok(b) => Some(b),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
            Err(err) => {
                return Err(CoreError::new(
                    ErrorCode::SourceUnreadable,
                    format!("unable to read current file before saving: {err}"),
                )
                .with_operation_id(req.operation_id)
                .with_recoverable(true));
            }
        };

        let Some(disk_bytes) = current_disk_bytes else {
            let recovery_path = Self::write_recovery_file(
                &vault.root_path,
                &format!("conflict-deleted-{}.md", req.operation_id),
                &candidate_bytes,
            )?;
            let recovery_ref = recovery_path.to_string_lossy().into_owned();
            let rec = RecoveryDraftSummary {
                recovery_id: format!("conflict-{}", req.operation_id),
                source_id: req.source_id,
                relative_path: identity.relative_path.clone(),
                base_revision: req.expected_revision.clone(),
                buffer_revision: weftleaf_core::BufferRevision::new(0),
                kind: RecoveryKind::ConflictCopy,
                recovery_path: recovery_ref.clone(),
                saved_at_unix_ms: now_unix_ms(),
            };
            let _ = self.state_db.upsert_recovery(&rec, req.vault_id);
            let outcome = SaveDocumentOutcome::Conflict {
                source_id: req.source_id,
                expected_revision: req.expected_revision,
                observed_revision: None,
                recovery_ref,
                reason: "文件已在外部被删除；已保留当前编辑内容到恢复副本".to_string(),
            };
            let _ = self.state_db.record_operation_start(
                req.operation_id,
                req.vault_id,
                Some(req.source_id),
                "save_document",
                &identity.relative_path,
                None,
                &candidate_revision,
                Some(&rec.recovery_path),
                None,
            );
            let _ = self.state_db.finish_operation(
                req.operation_id,
                "conflict",
                serde_json::to_string(&outcome).ok().as_deref(),
                Some(ErrorCode::RevisionConflict),
            );
            return Ok(outcome);
        };

        let observed_revision = SourceRevision::from_bytes(&disk_bytes);
        if observed_revision != req.expected_revision {
            let recovery_path = Self::write_recovery_file(
                &vault.root_path,
                &format!("conflict-{}.md", req.operation_id),
                &candidate_bytes,
            )?;
            let recovery_ref = recovery_path.to_string_lossy().into_owned();
            let rec = RecoveryDraftSummary {
                recovery_id: format!("conflict-{}", req.operation_id),
                source_id: req.source_id,
                relative_path: identity.relative_path.clone(),
                base_revision: req.expected_revision.clone(),
                buffer_revision: weftleaf_core::BufferRevision::new(0),
                kind: RecoveryKind::ConflictCopy,
                recovery_path: recovery_ref.clone(),
                saved_at_unix_ms: now_unix_ms(),
            };
            let _ = self.state_db.upsert_recovery(&rec, req.vault_id);
            let outcome = SaveDocumentOutcome::Conflict {
                source_id: req.source_id,
                expected_revision: req.expected_revision.clone(),
                observed_revision: Some(observed_revision),
                recovery_ref,
                reason: "磁盘文件已被其他会话或外部程序修改；未覆盖原文件，已保留恢复副本"
                    .to_string(),
            };
            let _ = self.state_db.record_operation_start(
                req.operation_id,
                req.vault_id,
                Some(req.source_id),
                "save_document",
                &identity.relative_path,
                Some(&req.expected_revision),
                &candidate_revision,
                Some(&rec.recovery_path),
                None,
            );
            let _ = self.state_db.finish_operation(
                req.operation_id,
                "conflict",
                serde_json::to_string(&outcome).ok().as_deref(),
                Some(ErrorCode::RevisionConflict),
            );
            return Ok(outcome);
        }

        // Spec section 8.2: do not rewrite file bytes unnecessarily when content is identical.
        if candidate_revision == observed_revision {
            let _ = self.state_db.resolve_drafts_for_source(req.source_id);
            return Ok(SaveDocumentOutcome::Saved {
                source_id: req.source_id,
                new_revision: observed_revision,
                index_state: IndexState::Unavailable,
            });
        }

        // Step 3: Persist recovery copy & operation journal intent before touching target.
        let pending_recovery = Self::write_recovery_file(
            &vault.root_path,
            &format!("pending-{}.md", req.operation_id),
            &candidate_bytes,
        )?;
        let pending_recovery_str = pending_recovery.to_string_lossy().into_owned();

        let parent_dir = abs_path.parent().ok_or_else(|| {
            CoreError::new(ErrorCode::InvalidPath, "document has no parent directory")
                .with_operation_id(req.operation_id)
        })?;
        let tmp_path = parent_dir.join(format!(".weftleaf-tmp-{}.tmp", req.operation_id));
        let bak_path = parent_dir.join(format!(".weftleaf-bak-{}.bak", req.operation_id));
        let bak_str = bak_path.to_string_lossy().into_owned();

        self.state_db.record_operation_start(
            req.operation_id,
            req.vault_id,
            Some(req.source_id),
            "save_document",
            &identity.relative_path,
            Some(&req.expected_revision),
            &candidate_revision,
            Some(&pending_recovery_str),
            Some(&bak_str),
        )?;

        // Step 4: Write full candidate bytes to same-directory temp file and flush/sync.
        if let Err(err) = write_and_sync(&tmp_path, &candidate_bytes) {
            let _ = std::fs::remove_file(&tmp_path);
            let err = err
                .with_operation_id(req.operation_id)
                .with_recoverable(true);
            let _ =
                self.state_db
                    .finish_operation(req.operation_id, "failed", None, Some(err.code));
            return Err(err);
        }

        // Step 5: Re-check target immediately before replacement.
        let precommit_bytes = std::fs::read(&abs_path).ok();
        let precommit_rev = precommit_bytes.as_deref().map(SourceRevision::from_bytes);
        if precommit_rev.as_ref() != Some(&req.expected_revision) {
            let _ = std::fs::remove_file(&tmp_path);
            let rec = RecoveryDraftSummary {
                recovery_id: format!("conflict-{}", req.operation_id),
                source_id: req.source_id,
                relative_path: identity.relative_path.clone(),
                base_revision: req.expected_revision.clone(),
                buffer_revision: weftleaf_core::BufferRevision::new(0),
                kind: RecoveryKind::ConflictCopy,
                recovery_path: pending_recovery_str.clone(),
                saved_at_unix_ms: now_unix_ms(),
            };
            let _ = self.state_db.upsert_recovery(&rec, req.vault_id);
            let outcome = SaveDocumentOutcome::Conflict {
                source_id: req.source_id,
                expected_revision: req.expected_revision,
                observed_revision: precommit_rev,
                recovery_ref: pending_recovery_str,
                reason: "提交前复核检测到外部修改；已取消覆盖并保留恢复副本".to_string(),
            };
            let _ = self.state_db.finish_operation(
                req.operation_id,
                "conflict",
                serde_json::to_string(&outcome).ok().as_deref(),
                Some(ErrorCode::RevisionConflict),
            );
            return Ok(outcome);
        }

        // Controlled test fault-injection hook to deterministically verify the ReplaceFileW race window.
        #[cfg(test)]
        {
            let maybe_hook = self.before_replace_hook.lock().ok().and_then(|g| g.clone());
            if let Some(hook) = maybe_hook {
                hook(&abs_path);
            }
        }

        // Step 6: Replace target using Windows ReplaceFileW (retaining backup of replaced file).
        if let Err(err) =
            replace_existing_file_with_backup(&abs_path, &tmp_path, &bak_path, req.operation_id)
        {
            let _ = std::fs::remove_file(&tmp_path);
            let _ =
                self.state_db
                    .finish_operation(req.operation_id, "failed", None, Some(err.code));
            return Err(err);
        }

        // Step 7: Post-commit verification of replaced backup to detect commit-window external races!
        let replaced_backup_rev = std::fs::read(&bak_path)
            .ok()
            .map(|b| SourceRevision::from_bytes(&b));

        if let Some(ref bak_rev) = replaced_backup_rev
            && bak_rev != &req.expected_revision
        {
            // External process modified target between pre-commit check and ReplaceFileW!
            // Preserve the replaced external bytes in `.weftleaf/recovery/` and report CommittedWithConflict.
            let conflict_bak_bytes = std::fs::read(&bak_path).unwrap_or_default();
            let preserved_path = Self::write_recovery_file(
                &vault.root_path,
                &format!("window-conflict-external-{}.md", req.operation_id),
                &conflict_bak_bytes,
            )?;
            let preserved_str = preserved_path.to_string_lossy().into_owned();
            let _ = std::fs::remove_file(&bak_path);
            let _ = std::fs::remove_file(&pending_recovery);

            let rec = RecoveryDraftSummary {
                recovery_id: format!("window-conflict-{}", req.operation_id),
                source_id: req.source_id,
                relative_path: identity.relative_path.clone(),
                base_revision: bak_rev.clone(),
                buffer_revision: weftleaf_core::BufferRevision::new(0),
                kind: RecoveryKind::ConflictCopy,
                recovery_path: preserved_str.clone(),
                saved_at_unix_ms: now_unix_ms(),
            };
            let _ = self.state_db.upsert_recovery(&rec, req.vault_id);
            let _ = self
                .state_db
                .update_source_revision(req.source_id, &candidate_revision);

            warn!(
                operation_id = %req.operation_id,
                expected = %req.expected_revision,
                replaced_backup = %bak_rev,
                preserved = %preserved_str,
                "external modification occurred during commit window; preserved backup and reporting CommittedWithConflict"
            );

            let outcome = SaveDocumentOutcome::CommittedWithConflict {
                source_id: req.source_id,
                new_revision: candidate_revision,
                conflicting_backup_ref: preserved_str,
                index_state: IndexState::Unavailable,
            };
            let _ = self.state_db.finish_operation(
                req.operation_id,
                "committed_with_conflict",
                serde_json::to_string(&outcome).ok().as_deref(),
                Some(ErrorCode::RevisionConflict),
            );
            return Ok(outcome);
        }

        // Step 8: Clean commit — clean up transient backup/pending recovery and update state DB.
        let _ = std::fs::remove_file(&bak_path);
        let _ = std::fs::remove_file(&pending_recovery);
        let _ = self
            .state_db
            .update_source_revision(req.source_id, &candidate_revision);
        let _ = self.state_db.resolve_drafts_for_source(req.source_id);

        let outcome = SaveDocumentOutcome::Saved {
            source_id: req.source_id,
            new_revision: candidate_revision,
            index_state: IndexState::Unavailable,
        };
        let _ = self.state_db.finish_operation(
            req.operation_id,
            "committed",
            serde_json::to_string(&outcome).ok().as_deref(),
            None,
        );
        info!(
            source_id = %req.source_id,
            operation_id = %req.operation_id,
            "document saved cleanly"
        );
        Ok(outcome)
    }

    fn save_recovery_draft(
        &self,
        req: RecoveryDraftRequest,
    ) -> Result<RecoveryDraftSummary, CoreError> {
        let vault = self.state_db.get_vault(req.vault_id)?;
        let _ = self
            .state_db
            .get_source_identity(req.vault_id, req.source_id)?;
        let normalized = validate_relative_path(&req.relative_path, false)?;

        let filename = format!("draft-{}.md", req.source_id);
        let rec_path =
            Self::write_recovery_file(&vault.root_path, &filename, req.content.as_bytes())?;

        let summary = RecoveryDraftSummary {
            recovery_id: format!("draft-{}", req.source_id),
            source_id: req.source_id,
            relative_path: normalized,
            base_revision: req.base_revision,
            buffer_revision: req.buffer_revision,
            kind: RecoveryKind::Draft,
            recovery_path: rec_path.to_string_lossy().into_owned(),
            saved_at_unix_ms: now_unix_ms(),
        };
        self.state_db.upsert_recovery(&summary, req.vault_id)?;
        Ok(summary)
    }

    fn check_document_state(
        &self,
        vault_id: VaultId,
        source_id: SourceId,
        known_revision: &SourceRevision,
    ) -> Result<DocumentExternalState, CoreError> {
        let vault = self.state_db.get_vault(vault_id)?;
        let identity = self.state_db.get_source_identity(vault_id, source_id)?;
        let abs_path = resolve_within_vault(&vault.root_path, &identity.relative_path, false)?;

        match std::fs::read(&abs_path) {
            Ok(bytes) => {
                let observed = SourceRevision::from_bytes(&bytes);
                if &observed == known_revision {
                    Ok(DocumentExternalState::Unchanged { revision: observed })
                } else {
                    Ok(DocumentExternalState::ModifiedExternally {
                        observed_revision: observed,
                        size_bytes: bytes.len() as u64,
                    })
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                Ok(DocumentExternalState::DeletedExternally)
            }
            Err(err) => Err(CoreError::new(
                ErrorCode::SourceUnreadable,
                format!("failed to check document state: {err}"),
            )),
        }
    }

    fn list_recoveries(&self, vault_id: VaultId) -> Result<Vec<RecoveryDraftSummary>, CoreError> {
        let _ = self.state_db.get_vault(vault_id)?;
        self.state_db.list_unresolved_recoveries(vault_id)
    }

    fn read_local_image(
        &self,
        vault_id: VaultId,
        from_relative_path: &str,
        raw_target: &str,
    ) -> Result<LocalImageAsset, CoreError> {
        const MAX_IMAGE_BYTES: u64 = 4 * 1024 * 1024;
        let trimmed = raw_target.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("http://")
            || lower.starts_with("https://")
            || lower.starts_with("data:")
        {
            return Err(CoreError::new(
                ErrorCode::PermissionDenied,
                "remote image loading is disabled by default",
            ));
        }

        let vault = self.state_db.get_vault(vault_id)?;
        let candidate_rel = resolve_relative_attachment_candidate(from_relative_path, trimmed)?;
        let abs_path = match resolve_within_vault(&vault.root_path, &candidate_rel, true) {
            Ok(p) if p.is_file() => p,
            _ => {
                // Fallback: try vault-root or `assets/` lookup for bare wiki embeds like `![[diagram.png]]`.
                let direct_rel = validate_relative_path(trimmed, false)?;
                match resolve_within_vault(&vault.root_path, &direct_rel, true) {
                    Ok(p) if p.is_file() => p,
                    _ => {
                        let assets_rel =
                            validate_relative_path(&format!("assets/{trimmed}"), false)?;
                        let p = resolve_within_vault(&vault.root_path, &assets_rel, true)?;
                        if !p.is_file() {
                            return Err(CoreError::new(
                                ErrorCode::NotFound,
                                format!("local image not found: {trimmed}"),
                            ));
                        }
                        p
                    }
                }
            }
        };

        let format = detect_image_format(&abs_path).ok_or_else(|| {
            CoreError::new(
                ErrorCode::UnsupportedEncoding,
                "attachment is not a supported preview image format",
            )
        })?;

        let meta = std::fs::metadata(&abs_path).map_err(|err| {
            CoreError::new(
                ErrorCode::SourceUnreadable,
                format!("cannot inspect local image: {err}"),
            )
        })?;
        if meta.len() > MAX_IMAGE_BYTES {
            return Err(CoreError::new(
                ErrorCode::TooLarge,
                format!(
                    "image size ({} bytes) exceeds {} byte preview cap",
                    meta.len(),
                    MAX_IMAGE_BYTES
                ),
            ));
        }

        let bytes = std::fs::read(&abs_path).map_err(|err| {
            CoreError::new(
                ErrorCode::SourceUnreadable,
                format!("failed to read local image: {err}"),
            )
        })?;
        let revision = SourceRevision::from_bytes(&bytes);
        let rel_display = abs_path
            .strip_prefix(&vault.root_path)
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| candidate_rel);

        Ok(LocalImageAsset {
            relative_path: rel_display,
            revision,
            format,
            bytes,
        })
    }

    fn load_user_config(&self) -> Result<ConfigLoadOutcome, CoreError> {
        config_store::load_config(&self.config_path)
    }

    fn save_user_config(&self, config: &UserConfig) -> Result<(), CoreError> {
        config_store::save_config(&self.config_path, config)
    }
}

fn write_and_sync(path: &Path, bytes: &[u8]) -> Result<(), CoreError> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|err| {
            CoreError::new(
                ErrorCode::PermissionDenied,
                format!("failed to create temporary file: {err}"),
            )
        })?;
    file.write_all(bytes).map_err(|err| {
        CoreError::new(
            ErrorCode::Internal,
            format!("failed to write temporary file: {err}"),
        )
    })?;
    file.sync_all().map_err(|err| {
        CoreError::new(
            ErrorCode::Internal,
            format!("failed to flush temporary file to disk: {err}"),
        )
    })?;
    Ok(())
}

fn is_markdown_filename(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".md") || lower.ends_with(".markdown")
}

fn detect_image_format(path: &Path) -> Option<LocalImageFormat> {
    let ext = path.extension()?.to_string_lossy().to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some(LocalImageFormat::Png),
        "jpg" | "jpeg" => Some(LocalImageFormat::Jpeg),
        "gif" => Some(LocalImageFormat::Gif),
        "webp" => Some(LocalImageFormat::Webp),
        "bmp" => Some(LocalImageFormat::Bmp),
        "svg" => Some(LocalImageFormat::Svg),
        _ => None,
    }
}

fn resolve_relative_attachment_candidate(
    from_relative_path: &str,
    raw_target: &str,
) -> Result<String, CoreError> {
    let normalized_target = raw_target.trim().replace('\\', "/");
    if normalized_target.is_empty() {
        return Err(CoreError::new(
            ErrorCode::InvalidPath,
            "empty attachment path",
        ));
    }
    let clean_from = validate_relative_path(from_relative_path, true)?;
    let mut parts: Vec<String> = clean_from
        .split('/')
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect();
    // Drop current filename to get source directory.
    if !parts.is_empty() {
        parts.pop();
    }
    for seg in normalized_target.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    return Err(CoreError::new(
                        ErrorCode::PermissionDenied,
                        "relative attachment path escapes vault root",
                    ));
                }
            }
            other => parts.push(other.to_string()),
        }
    }
    validate_relative_path(&parts.join("/"), false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use weftleaf_core::{BufferRevision, DocumentWriteOptions};

    fn make_storage() -> (tempfile::TempDir, LocalVaultStorage, VaultSummary) {
        let tmp = tempfile::tempdir().unwrap();
        let profile = tmp.path().join("profile");
        let vault_dir = tmp.path().join("vault");
        std::fs::create_dir_all(&vault_dir).unwrap();
        let storage =
            LocalVaultStorage::open(&profile.join("state.sqlite"), profile.join("config.toml"))
                .unwrap();
        let vault = storage.open_vault(&vault_dir).unwrap();
        (tmp, storage, vault)
    }

    #[test]
    fn unmodified_save_preserves_exact_bom_crlf_and_unknown_markdown_bytes() {
        let (_tmp, storage, vault) = make_storage();
        let raw = b"\xEF\xBB\xBF---\ntags: [a, b]\ncustom: 42\n---\r\n# \xE7\xAC\xBA\xE7\xBB\x87\r\n[[wikilink#h|alias]]\r\n";
        let path = PathBuf::from(&vault.root_path).join("bom-crlf.md");
        // Strictly CRLF file with BOM and frontmatter/wikilinks:
        let strict_crlf = b"\xEF\xBB\xBF---\r\ntags: [a, b]\r\ncustom: 42\r\n---\r\n# \xE7\xAC\xBA\xE7\xBB\x87\r\n[[wikilink#h|alias]]\r\n";
        let _ = raw;
        std::fs::write(&path, strict_crlf).unwrap();

        let opened = storage
            .open_document(vault.vault_id, "bom-crlf.md")
            .unwrap();
        assert!(opened.encoding.has_utf8_bom);
        assert_eq!(opened.encoding.line_ending, LineEnding::Crlf);

        let outcome = storage
            .save_document(SaveDocumentRequest {
                vault_id: vault.vault_id,
                source_id: opened.source_id,
                expected_revision: opened.revision.clone(),
                content: opened.content.clone(),
                encoding: opened.encoding,
                operation_id: OperationId::new(),
                options: DocumentWriteOptions::default(),
            })
            .unwrap();
        assert!(matches!(outcome, SaveDocumentOutcome::Saved { .. }));
        assert_eq!(std::fs::read(&path).unwrap().as_slice(), strict_crlf);

        // Now perform a localized edit and verify BOM + CRLF + unknown syntax remain intact.
        let edited = format!("{}新增一行中文\n", opened.content);
        let outcome2 = storage
            .save_document(SaveDocumentRequest {
                vault_id: vault.vault_id,
                source_id: opened.source_id,
                expected_revision: opened.revision,
                content: edited,
                encoding: opened.encoding,
                operation_id: OperationId::new(),
                options: DocumentWriteOptions::default(),
            })
            .unwrap();
        assert!(matches!(outcome2, SaveDocumentOutcome::Saved { .. }));
        let after = std::fs::read(&path).unwrap();
        assert!(after.starts_with(&[0xEF, 0xBB, 0xBF]));
        assert!(after.windows(2).any(|w| w == b"\r\n"));
        assert!(String::from_utf8_lossy(&after).contains("[[wikilink#h|alias]]"));
        assert!(String::from_utf8_lossy(&after).contains("新增一行中文\r\n"));
    }

    #[test]
    fn detects_external_conflict_and_preserves_recovery_without_overwriting() {
        let (_tmp, storage, vault) = make_storage();
        let file = PathBuf::from(&vault.root_path).join("note.md");
        std::fs::write(&file, "# Initial\n").unwrap();

        let opened = storage.open_document(vault.vault_id, "note.md").unwrap();
        // External editor modifies file on disk.
        std::fs::write(&file, "# External edit\n").unwrap();

        let outcome = storage
            .save_document(SaveDocumentRequest {
                vault_id: vault.vault_id,
                source_id: opened.source_id,
                expected_revision: opened.revision.clone(),
                content: "# My unsaved local edit\n".to_string(),
                encoding: opened.encoding,
                operation_id: OperationId::new(),
                options: DocumentWriteOptions::default(),
            })
            .unwrap();

        match outcome {
            SaveDocumentOutcome::Conflict {
                expected_revision,
                observed_revision,
                recovery_ref,
                ..
            } => {
                assert_eq!(expected_revision, opened.revision);
                assert_eq!(
                    observed_revision,
                    Some(SourceRevision::from_bytes(b"# External edit\n"))
                );
                assert_eq!(
                    std::fs::read_to_string(&recovery_ref).unwrap(),
                    "# My unsaved local edit\n"
                );
                // Disk file was NOT overwritten!
                assert_eq!(std::fs::read_to_string(&file).unwrap(), "# External edit\n");
            }
            other => panic!("expected Conflict, got {other:?}"),
        }
    }

    #[test]
    fn commit_window_external_write_returns_committed_with_conflict_and_preserves_backup() {
        let (_tmp, storage, vault) = make_storage();
        let file = PathBuf::from(&vault.root_path).join("race.md");
        std::fs::write(&file, "version 1\n").unwrap();

        let opened = storage.open_document(vault.vault_id, "race.md").unwrap();
        // Inject an external write right after pre-commit check and right before ReplaceFileW!
        storage.set_before_replace_hook(Some(Arc::new(|target: &Path| {
            std::fs::write(target, "external write in commit window\n").unwrap();
        })));

        let outcome = storage
            .save_document(SaveDocumentRequest {
                vault_id: vault.vault_id,
                source_id: opened.source_id,
                expected_revision: opened.revision,
                content: "weftleaf local save\n".to_string(),
                encoding: opened.encoding,
                operation_id: OperationId::new(),
                options: DocumentWriteOptions::default(),
            })
            .unwrap();
        storage.set_before_replace_hook(None);

        match outcome {
            SaveDocumentOutcome::CommittedWithConflict {
                conflicting_backup_ref,
                ..
            } => {
                assert_eq!(
                    std::fs::read_to_string(&file).unwrap(),
                    "weftleaf local save\n"
                );
                assert_eq!(
                    std::fs::read_to_string(&conflicting_backup_ref).unwrap(),
                    "external write in commit window\n"
                );
            }
            other => panic!("expected CommittedWithConflict, got {other:?}"),
        }
    }

    #[test]
    fn create_document_never_overwrites_existing_and_is_idempotent_by_operation_id() {
        let (_tmp, storage, vault) = make_storage();
        let op_id = OperationId::new();
        let created = storage
            .create_document(CreateDocumentRequest {
                vault_id: vault.vault_id,
                relative_path: "中文笔记/新文档.md".to_string(),
                content: "# 你好，笺织\n".to_string(),
                operation_id: op_id,
            })
            .unwrap();

        // Retry with same operation_id returns identical result idempotently.
        let retry = storage
            .create_document(CreateDocumentRequest {
                vault_id: vault.vault_id,
                relative_path: "中文笔记/新文档.md".to_string(),
                content: "# 你好，笺织\n".to_string(),
                operation_id: op_id,
            })
            .unwrap();
        assert_eq!(retry.source_id, created.source_id);
        assert_eq!(retry.revision, created.revision);

        // Creating again with a NEW operation_id must fail without overwriting!
        let err = storage
            .create_document(CreateDocumentRequest {
                vault_id: vault.vault_id,
                relative_path: "中文笔记/新文档.md".to_string(),
                content: "# 试图覆盖\n".to_string(),
                operation_id: OperationId::new(),
            })
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::RevisionConflict);
        let disk =
            std::fs::read_to_string(PathBuf::from(&vault.root_path).join("中文笔记/新文档.md"))
                .unwrap();
        assert_eq!(disk, "# 你好，笺织\n");
    }

    #[test]
    fn readonly_file_save_fails_cleanly_while_preserving_original_and_recovery() {
        let (_tmp, storage, vault) = make_storage();
        let file = PathBuf::from(&vault.root_path).join("locked.md");
        std::fs::write(&file, "# Original\n").unwrap();
        let opened = storage.open_document(vault.vault_id, "locked.md").unwrap();

        let mut perms = std::fs::metadata(&file).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&file, perms).unwrap();

        let err = storage
            .save_document(SaveDocumentRequest {
                vault_id: vault.vault_id,
                source_id: opened.source_id,
                expected_revision: opened.revision,
                content: "# Edited while readonly\n".to_string(),
                encoding: opened.encoding,
                operation_id: OperationId::new(),
                options: DocumentWriteOptions::default(),
            })
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::PermissionDenied);
        assert!(err.recoverable);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "# Original\n");

        // Restore writable so tempdir cleans up cleanly on Windows.
        let mut perms = std::fs::metadata(&file).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        std::fs::set_permissions(&file, perms).unwrap();
    }

    #[test]
    fn recovery_draft_persists_and_resolves_after_clean_save_without_deleting_conflicts() {
        let (_tmp, storage, vault) = make_storage();
        let file = PathBuf::from(&vault.root_path).join("draft-test.md");
        std::fs::write(&file, "v1\n").unwrap();
        let opened = storage
            .open_document(vault.vault_id, "draft-test.md")
            .unwrap();

        let draft = storage
            .save_recovery_draft(RecoveryDraftRequest {
                vault_id: vault.vault_id,
                source_id: opened.source_id,
                relative_path: opened.relative_path.clone(),
                base_revision: opened.revision.clone(),
                buffer_revision: BufferRevision::new(4),
                content: "unsaved draft body\n".to_string(),
            })
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(&draft.recovery_path).unwrap(),
            "unsaved draft body\n"
        );
        assert_eq!(storage.list_recoveries(vault.vault_id).unwrap().len(), 1);

        let saved = storage
            .save_document(SaveDocumentRequest {
                vault_id: vault.vault_id,
                source_id: opened.source_id,
                expected_revision: opened.revision,
                content: "final saved body\n".to_string(),
                encoding: opened.encoding,
                operation_id: OperationId::new(),
                options: DocumentWriteOptions::default(),
            })
            .unwrap();
        assert!(matches!(saved, SaveDocumentOutcome::Saved { .. }));
        assert_eq!(storage.list_recoveries(vault.vault_id).unwrap().len(), 0);
    }

    #[test]
    fn startup_reconciles_interrupted_journal_without_rolling_back_newer_disk_file() {
        let tmp = tempfile::tempdir().unwrap();
        let profile = tmp.path().join("profile");
        let vault_dir = tmp.path().join("vault");
        std::fs::create_dir_all(&vault_dir).unwrap();
        let file = vault_dir.join("crash.md");
        std::fs::write(&file, "newer content on disk\n").unwrap();

        let storage =
            LocalVaultStorage::open(&profile.join("state.sqlite"), profile.join("config.toml"))
                .unwrap();
        let vault = storage.open_vault(&vault_dir).unwrap();
        let opened = storage.open_document(vault.vault_id, "crash.md").unwrap();
        let recovery_file = LocalVaultStorage::write_recovery_file(
            &vault_dir,
            "pending-crash.md",
            b"old crashed candidate\n",
        )
        .unwrap();
        storage
            .state_db
            .record_operation_start(
                OperationId::new(),
                vault.vault_id,
                Some(opened.source_id),
                "save_document",
                "crash.md",
                Some(&SourceRevision::from_bytes(b"v0\n")),
                &SourceRevision::from_bytes(b"old crashed candidate\n"),
                Some(&recovery_file.to_string_lossy()),
                None,
            )
            .unwrap();
        drop(storage);

        // Re-open storage simulating daemon restart after crash.
        let reopened =
            LocalVaultStorage::open(&profile.join("state.sqlite"), profile.join("config.toml"))
                .unwrap();
        assert!(!reopened.startup_warnings().is_empty());
        // Disk file MUST remain newer content, never rolled back!
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "newer content on disk\n"
        );
        let recoveries = reopened.list_recoveries(vault.vault_id).unwrap();
        assert_eq!(recoveries.len(), 1);
        assert_eq!(recoveries[0].kind, RecoveryKind::UnfinishedOperation);
    }
}

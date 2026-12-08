use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tracing::{info, warn};
use weftleaf_core::text::validate_document_size;
use weftleaf_core::{
    ApplyRemoteBytesOutcome, ConfigLoadOutcome, CoreError, CreateDocumentRequest,
    CreateDocumentSnapshotRequest, CreateVaultRequest, DOCUMENT_AUTO_SNAPSHOT_MIN_INTERVAL_MS,
    DeleteDocumentRequest, DeleteDocumentResponse, DirectoryEntry, DirectoryEntryKind,
    DirectoryListing, DocumentExternalState, DocumentHistoryResponse, DocumentReadMode,
    DocumentSnapshotDetail, DocumentSnapshotSummary, ErrorCode, FULL_INTERACTIVE_MAX_BYTES,
    FilePreviewCategory, FilePreviewContent, ImportFilesRequest, ImportFilesResponse,
    ImportedFileEntry, IndexState, LineEnding, LocalImageAsset, LocalImageFormat,
    MAX_ARCHIVE_PREVIEW_ENTRIES, MAX_DOCUMENT_SNAPSHOTS_PER_SOURCE, MAX_IMPORT_DEPTH,
    MAX_IMPORT_FILE_BYTES, MAX_IMPORT_SOURCES, MAX_IMPORT_TOTAL_BYTES, MAX_IMPORT_TOTAL_FILES,
    MAX_MEMORY_SNAPSHOTS_PER_ENTRY, MAX_PREVIEW_HASH_BYTES, MAX_PREVIEW_IMAGE_BYTES,
    MAX_PREVIEW_TEXT_BYTES, MAX_PREVIEW_TEXT_LINES, MAX_PREVIEW_TEXT_SLICE_BYTES,
    MemoryActivityAction, MemoryAuthorKind, MemoryId, MemoryScope, MergeDocumentsRequest,
    MergeDocumentsResponse, MoveDocumentRequest, MoveDocumentResponse, OpenedDocument,
    OpenedFilePreview, OperationId, READ_ONLY_HARD_MAX_BYTES, RecoveryDraftRequest,
    RecoveryDraftSummary, RecoveryKind, RenameDocumentRequest, RenameDocumentResponse,
    RestoreDocumentSnapshotRequest, RestoreDocumentSnapshotResponse, SaveDocumentOutcome,
    SaveDocumentRequest, SaveLocalImageRequest, SavedLocalImage, SkippedImportEntry, SnapshotId,
    SourceId, SourceRevision, TextEncodingInfo, UserConfig, VAULT_MANIFEST_FILE,
    VAULT_MANIFEST_SCHEMA_VERSION, VAULT_MARKER_DIR, VaultId, VaultKind, VaultManifest,
    VaultStoragePort, VaultSummary, can_open_with_system, compute_path_fold_key,
    decode_preview_text_bytes, decode_utf8_document, detect_image_format_from_bytes_and_path,
    detect_image_format_strict, effective_description, encode_utf8_document, extension_lower,
    extract_memory_header, format_file_size, inspect_image_dimensions, inspect_pdf_version,
    language_label_for_path, mime_hint_for_path, parse_delimited_table,
    parse_zip_central_directory, parse_zip_eocd, paths_fold_collide, truncate_preview_text,
    validate_image_dimensions, validate_relative_folder_path, validate_user_file_stem,
    validate_vault_kind_and_scope,
};

use crate::config_store;
use crate::indexer::is_markdown_path;
use crate::path_security::{
    canonicalize_vault_root, is_reparse_or_symlink, path_is_within_root, resolve_within_vault,
    strip_verbatim_prefix, validate_relative_path, validate_vault_name,
};
use crate::safe_replace::{
    ReplacementBackup, move_file_to_trash, rename_file_no_overwrite,
    replace_existing_file_with_backup, sync_parent_dir,
};
use crate::state_db::{StateDb, now_unix_ms};

const DEFAULT_LIST_LIMIT: usize = 200;
const MAX_LIST_LIMIT: usize = 500;
const DEFAULT_ECHO_SUPPRESS_TTL: Duration = Duration::from_secs(10);
const MAX_ECHO_SUPPRESS_ENTRIES: usize = 4096;

#[derive(Debug, Clone)]
struct EchoEntry {
    revision: SourceRevision,
    recorded_at: Instant,
}

/// Metadata snapshot of a remote-only (`MetadataOnly`) lazy attachment tracked by `weftleaf-sync`,
/// enabling cross-platform attachment governance analysis on mobile with 0 B downloaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteAttachmentSnapshot {
    pub source_id: SourceId,
    pub relative_path: String,
    pub size_bytes: u64,
    pub blake3_hash: String,
    pub modified_unix_ms: Option<i64>,
}

/// Query options for cross-platform attachment & local cache governance analysis.
#[derive(Debug, Clone, Default)]
pub struct AttachmentGovernanceQuery {
    pub evictable_cache_dirs: Vec<PathBuf>,
    pub remote_only_attachments: Vec<RemoteAttachmentSnapshot>,
    pub filter: weftleaf_core::AttachmentGovernanceFilter,
    pub sort: weftleaf_core::AttachmentGovernanceSort,
    pub limit: Option<usize>,
}

/// Bounded short-lived suppression table recording recently landed remote writes
/// `(vault_id, path_fold_key) -> (SourceRevision, Instant)` so sync watcher consumers can ignore
/// OS filesystem echoes without ever suppressing genuine subsequent local edits.
#[derive(Debug)]
pub struct RemoteEchoSuppressor {
    ttl: Duration,
    max_entries: usize,
    entries: Mutex<HashMap<(VaultId, String), EchoEntry>>,
}

impl Default for RemoteEchoSuppressor {
    fn default() -> Self {
        Self::new()
    }
}

impl RemoteEchoSuppressor {
    pub fn new() -> Self {
        Self::with_ttl(DEFAULT_ECHO_SUPPRESS_TTL, MAX_ECHO_SUPPRESS_ENTRIES)
    }

    pub fn with_ttl(ttl: Duration, max_entries: usize) -> Self {
        Self {
            ttl,
            max_entries: max_entries.max(1),
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// Records a remote write landing at `(vault_id, relative_path)` with `revision`.
    pub fn record(&self, vault_id: VaultId, relative_path: &str, revision: &SourceRevision) {
        let now = Instant::now();
        let key = (vault_id, compute_path_fold_key(relative_path));
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.len() >= self.max_entries {
            guard.retain(|_, v| now.saturating_duration_since(v.recorded_at) <= self.ttl);
            if guard.len() >= self.max_entries
                && let Some(oldest_key) = guard
                    .iter()
                    .min_by_key(|(_, v)| v.recorded_at)
                    .map(|(k, _)| k.clone())
            {
                guard.remove(&oldest_key);
            }
        }
        guard.insert(
            key,
            EchoEntry {
                revision: revision.clone(),
                recorded_at: now,
            },
        );
    }

    /// Removes a recorded suppression entry if its revision still matches (used when a disk write
    /// fails before modifying the target).
    pub fn remove_if_matches(
        &self,
        vault_id: VaultId,
        relative_path: &str,
        revision: &SourceRevision,
    ) {
        let key = (vault_id, compute_path_fold_key(relative_path));
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard
            .get(&key)
            .is_some_and(|entry| &entry.revision == revision)
        {
            guard.remove(&key);
        }
    }

    /// Returns `true` iff `(vault_id, relative_path)` has an unexpired remote-write record whose
    /// revision matches `observed_revision`.
    ///
    /// Keeps the entry alive until TTL expiry to cover multi-event OS bursts (e.g. Windows
    /// `ReadDirectoryChangesW` emitting multiple notifications for one `ReplaceFileW`), while
    /// immediately evicting the entry if a different revision is observed (genuine local edit).
    pub fn is_suppressed(
        &self,
        vault_id: VaultId,
        relative_path: &str,
        observed_revision: &SourceRevision,
    ) -> bool {
        let now = Instant::now();
        let key = (vault_id, compute_path_fold_key(relative_path));
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(entry) = guard.get(&key) else {
            return false;
        };
        if now.saturating_duration_since(entry.recorded_at) > self.ttl {
            guard.remove(&key);
            return false;
        }
        if &entry.revision == observed_revision {
            true
        } else {
            // Disk moved on to a genuinely new local revision; clear stale suppression immediately.
            guard.remove(&key);
            false
        }
    }

    /// Background helper that avoids disk I/O unless `(vault_id, relative_path)` currently has an
    /// active suppression entry, then verifies the file's actual BLAKE3 revision on disk.
    pub fn should_suppress_path_event(
        &self,
        vault_id: VaultId,
        relative_path: &str,
        vault_root: &Path,
    ) -> bool {
        let now = Instant::now();
        let key = (vault_id, compute_path_fold_key(relative_path));
        {
            let mut guard = self
                .entries
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let Some(entry) = guard.get(&key) else {
                return false;
            };
            if now.saturating_duration_since(entry.recorded_at) > self.ttl {
                guard.remove(&key);
                return false;
            }
        }
        let Ok(abs) = resolve_within_vault(vault_root, relative_path, true) else {
            return false;
        };
        let Ok(bytes) = std::fs::read(&abs) else {
            return false;
        };
        let observed = SourceRevision::from_bytes(&bytes);
        self.is_suppressed(vault_id, relative_path, &observed)
    }
}

#[cfg(test)]
type BeforeReplaceHook = Arc<dyn Fn(&Path) + Send + Sync>;

/// Unified local storage service implementing `VaultStoragePort` behind `weftleaf-daemon`.
pub struct LocalVaultStorage {
    state_db: Arc<StateDb>,
    config_path: PathBuf,
    default_memory_root_dir: PathBuf,
    source_locks: Mutex<HashMap<SourceId, Arc<Mutex<()>>>>,
    echo_suppressor: Arc<RemoteEchoSuppressor>,
    #[cfg(test)]
    before_replace_hook: Mutex<Option<BeforeReplaceHook>>,
    #[cfg(test)]
    after_replace_hook: Mutex<Option<BeforeReplaceHook>>,
}

impl LocalVaultStorage {
    pub fn open(state_db_path: &Path, config_path: PathBuf) -> Result<Self, CoreError> {
        let fallback_memory_root = config_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("memory");
        Self::open_with_default_memory_root(state_db_path, config_path, fallback_memory_root)
    }

    pub fn open_with_default_memory_root(
        state_db_path: &Path,
        config_path: PathBuf,
        default_memory_root_dir: PathBuf,
    ) -> Result<Self, CoreError> {
        let state_db = Arc::new(StateDb::open(state_db_path)?);
        Ok(Self {
            state_db,
            config_path,
            default_memory_root_dir,
            source_locks: Mutex::new(HashMap::new()),
            echo_suppressor: Arc::new(RemoteEchoSuppressor::new()),
            #[cfg(test)]
            before_replace_hook: Mutex::new(None),
            #[cfg(test)]
            after_replace_hook: Mutex::new(None),
        })
    }

    pub fn state_db(&self) -> Arc<StateDb> {
        Arc::clone(&self.state_db)
    }

    /// Returns the shared short-lived remote-write echo suppressor for watcher/sync integration.
    pub fn echo_suppressor(&self) -> Arc<RemoteEchoSuppressor> {
        Arc::clone(&self.echo_suppressor)
    }

    /// Returns `true` when `(vault_id, relative_path, observed_revision)` matches a recent remote
    /// downlink write applied via [`Self::apply_remote_bytes`].
    pub fn is_remote_write_echo(
        &self,
        vault_id: VaultId,
        relative_path: &str,
        observed_revision: &SourceRevision,
    ) -> bool {
        self.echo_suppressor
            .is_suppressed(vault_id, relative_path, observed_revision)
    }

    /// Default unified memory bank root directory (`<Documents>/Weftleaf/Memory` for the default
    /// profile, or `<profile_dir>/memory` for explicit isolated `--profile-dir` profiles).
    pub fn default_memory_root_dir(&self) -> PathBuf {
        self.default_memory_root_dir.clone()
    }

    pub fn open_vault_with_kind_and_name(
        &self,
        root_path: &Path,
        kind: VaultKind,
        memory_scope: Option<MemoryScope>,
        display_name: Option<&str>,
    ) -> Result<VaultSummary, CoreError> {
        validate_vault_kind_and_scope(kind, memory_scope)?;
        let canonical = canonicalize_vault_root(root_path)?;
        let mut summary = self.state_db.upsert_vault_with_kind_and_name(
            &canonical,
            kind,
            memory_scope,
            display_name,
        )?;
        Self::ensure_vault_marker(&canonical, &summary)?;
        summary.has_marker = true;
        Ok(summary)
    }

    #[cfg(test)]
    pub(crate) fn set_before_replace_hook(&self, hook: Option<BeforeReplaceHook>) {
        if let Ok(mut guard) = self.before_replace_hook.lock() {
            *guard = hook;
        }
    }

    pub(crate) fn source_mutex(&self, source_id: SourceId) -> Arc<Mutex<()>> {
        let mut map = self
            .source_locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Arc::clone(
            map.entry(source_id)
                .or_insert_with(|| Arc::new(Mutex::new(()))),
        )
    }

    #[allow(dead_code)]
    pub(crate) fn ensure_proposals_dir(vault_root: &Path) -> Result<PathBuf, CoreError> {
        let dir = vault_root.join(VAULT_MARKER_DIR).join("proposals");
        std::fs::create_dir_all(&dir).map_err(|err| {
            CoreError::new(
                ErrorCode::PermissionDenied,
                format!("failed to create proposals directory: {err}"),
            )
        })?;
        Ok(dir)
    }

    fn ensure_recovery_dir(vault_root: &Path) -> Result<PathBuf, CoreError> {
        let dir = vault_root.join(VAULT_MARKER_DIR).join("recovery");
        std::fs::create_dir_all(&dir).map_err(|err| {
            CoreError::new(
                ErrorCode::PermissionDenied,
                format!("failed to create recovery directory: {err}"),
            )
        })?;
        Ok(dir)
    }

    fn ensure_history_dir(vault_root: &Path) -> Result<PathBuf, CoreError> {
        let dir = vault_root.join(VAULT_MARKER_DIR).join("history");
        std::fs::create_dir_all(&dir).map_err(|err| {
            CoreError::new(
                ErrorCode::PermissionDenied,
                format!("failed to create version history directory: {err}"),
            )
        })?;
        Ok(dir)
    }

    fn write_history_file(
        vault_root: &Path,
        filename: &str,
        bytes: &[u8],
    ) -> Result<PathBuf, CoreError> {
        let history_dir = Self::ensure_history_dir(vault_root)?;
        let dest = history_dir.join(filename);
        let tmp = history_dir.join(format!(".{filename}.{}.tmp", uuid::Uuid::new_v4()));

        write_and_sync(&tmp, bytes)?;
        if dest.exists() {
            let bak = history_dir.join(format!(".{filename}.{}.bak", uuid::Uuid::new_v4()));
            replace_existing_file_with_backup(&dest, &tmp, &bak, OperationId::new())?;
            let _ = std::fs::remove_file(&bak);
        } else {
            std::fs::rename(&tmp, &dest).map_err(|err| {
                let _ = std::fs::remove_file(&tmp);
                CoreError::new(
                    ErrorCode::PermissionDenied,
                    format!("failed to finalize history snapshot file: {err}"),
                )
            })?;
        }
        Ok(dest)
    }

    #[allow(clippy::too_many_arguments)]
    fn capture_document_snapshot_internal(
        &self,
        vault_root: &Path,
        vault_id: VaultId,
        source_id: SourceId,
        relative_path: &str,
        revision: &SourceRevision,
        bytes: &[u8],
        reason: &str,
        apply_auto_throttle: bool,
    ) -> Result<Option<DocumentSnapshotSummary>, CoreError> {
        if bytes.len() as u64 > READ_ONLY_HARD_MAX_BYTES {
            return Ok(None);
        }
        if apply_auto_throttle
            && let Some(latest) = self.state_db.latest_document_snapshot(vault_id, source_id)?
        {
            if latest.revision == *revision {
                return Ok(None);
            }
            if latest.reason == "auto_save"
                && now_unix_ms().saturating_sub(latest.created_at_ms)
                    < DOCUMENT_AUTO_SNAPSHOT_MIN_INTERVAL_MS
            {
                return Ok(None);
            }
        }

        let ext = recovery_extension_for_path(relative_path);
        let snap_name = format!(
            "snap-{}-{}-{}{ext}",
            source_id,
            now_unix_ms(),
            uuid::Uuid::new_v4().simple()
        );
        let snap_path = Self::write_history_file(vault_root, &snap_name, bytes)?;
        let snap_str = snap_path.to_string_lossy().into_owned();
        let (summary, pruned) = self.state_db.insert_document_snapshot(
            vault_id,
            source_id,
            relative_path,
            revision,
            bytes.len() as u64,
            &snap_str,
            reason,
            MAX_DOCUMENT_SNAPSHOTS_PER_SOURCE,
        )?;
        for old_path in pruned {
            let _ = std::fs::remove_file(old_path);
        }
        Ok(Some(summary))
    }

    /// Ensures `<vault_root>/.weftleaf/vault.json` exists and records this folder as a Weftleaf
    /// vault without rewriting user Markdown files or placing SQLite databases inside the vault.
    fn ensure_vault_marker(vault_root: &Path, summary: &VaultSummary) -> Result<(), CoreError> {
        let marker_dir = vault_root.join(VAULT_MARKER_DIR);
        std::fs::create_dir_all(&marker_dir).map_err(|err| {
            CoreError::new(
                ErrorCode::PermissionDenied,
                format!("无法创建笔记库标记目录 `{VAULT_MARKER_DIR}`: {err}"),
            )
        })?;

        let manifest_path = marker_dir.join(VAULT_MANIFEST_FILE);
        let existing: Option<VaultManifest> = std::fs::read(&manifest_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok());

        if let Some(ref cur) = existing
            && cur.schema_version == VAULT_MANIFEST_SCHEMA_VERSION
            && cur.app == "weftleaf"
            && cur.vault_id == summary.vault_id
            && cur.display_name == summary.display_name
            && cur.kind == summary.kind
            && cur.memory_scope == summary.memory_scope
        {
            return Ok(());
        }

        let now = now_unix_ms();
        let manifest = VaultManifest {
            schema_version: VAULT_MANIFEST_SCHEMA_VERSION,
            app: "weftleaf".to_string(),
            vault_id: summary.vault_id,
            display_name: summary.display_name.clone(),
            kind: summary.kind,
            memory_scope: summary.memory_scope,
            created_at_ms: existing.map(|m| m.created_at_ms).unwrap_or(now),
            updated_at_ms: now,
        };
        let mut bytes = serde_json::to_vec_pretty(&manifest).map_err(|err| {
            CoreError::new(
                ErrorCode::Internal,
                format!("failed to serialize vault manifest: {err}"),
            )
        })?;
        bytes.push(b'\n');

        let tmp = marker_dir.join(format!(
            ".{VAULT_MANIFEST_FILE}.{}.tmp",
            uuid::Uuid::new_v4()
        ));
        write_and_sync(&tmp, &bytes)?;
        if manifest_path.exists() {
            let bak = marker_dir.join(format!(
                ".{VAULT_MANIFEST_FILE}.{}.bak",
                uuid::Uuid::new_v4()
            ));
            if let Err(err) =
                replace_existing_file_with_backup(&manifest_path, &tmp, &bak, OperationId::new())
            {
                let _ = std::fs::remove_file(&tmp);
                let _ = std::fs::remove_file(&bak);
                return Err(err);
            }
            let _ = std::fs::remove_file(&bak);
        } else if let Err(err) = std::fs::rename(&tmp, &manifest_path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(CoreError::new(
                ErrorCode::PermissionDenied,
                format!("无法写入笔记库标记文件 `{VAULT_MANIFEST_FILE}`: {err}"),
            ));
        }
        Ok(())
    }

    pub fn write_recovery_file(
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

    /// Best-effort filename synchronization with the document's primary H1 heading after a clean
    /// save. Preserves the parent directory, extension, and `SourceId`, and auto-numbers on
    /// sibling collisions without ever overwriting another file.
    #[allow(clippy::too_many_arguments)]
    fn try_sync_filename_with_heading(
        &self,
        vault_root: &Path,
        vault_id: VaultId,
        source_id: SourceId,
        current_rel_path: &str,
        current_abs_path: &Path,
        content: &str,
        new_revision: &SourceRevision,
    ) -> Option<String> {
        let heading = weftleaf_core::markdown::extract_primary_heading(content)?;
        let desired_stem = weftleaf_core::markdown::sanitize_heading_for_filename(&heading)?;
        let (dir_prefix, _current_stem, current_ext) =
            split_relative_dir_stem_ext(current_rel_path);
        let ext = if current_ext.is_empty() {
            ".md"
        } else {
            current_ext
        };

        for attempt in 0..10_000u32 {
            let candidate_stem = if attempt == 0 {
                desired_stem.clone()
            } else {
                format!("{desired_stem} {attempt}")
            };
            let candidate_rel = join_relative_dir_stem_ext(dir_prefix, &candidate_stem, ext);
            if candidate_rel == current_rel_path {
                return None;
            }
            let Ok(candidate_abs) = resolve_within_vault(vault_root, &candidate_rel, false) else {
                return None;
            };
            let is_case_only_rename = candidate_rel.eq_ignore_ascii_case(current_rel_path);
            if !is_case_only_rename && candidate_abs.exists() {
                continue;
            }
            match rename_file_no_overwrite(current_abs_path, &candidate_abs, is_case_only_rename) {
                Ok(()) => {
                    if let Err(err) = self.state_db.rename_source_path(
                        vault_id,
                        source_id,
                        &candidate_rel,
                        new_revision,
                    ) {
                        warn!(
                            source_id = %source_id,
                            from = %current_rel_path,
                            to = %candidate_rel,
                            error = %err,
                            "renamed file on disk but failed to update state_db; reverting rename"
                        );
                        let _ = rename_file_no_overwrite(
                            &candidate_abs,
                            current_abs_path,
                            is_case_only_rename,
                        );
                        return None;
                    }
                    info!(
                        source_id = %source_id,
                        from = %current_rel_path,
                        to = %candidate_rel,
                        "synchronized document filename with primary heading"
                    );
                    return Some(candidate_rel);
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                    continue;
                }
                Err(err) => {
                    warn!(
                        source_id = %source_id,
                        from = %current_rel_path,
                        to = %candidate_rel,
                        error = %err,
                        "failed to synchronize filename with primary heading; keeping existing path"
                    );
                    return None;
                }
            }
        }
        None
    }

    /// Applies raw remote bytes from sync downlink directly onto `target_path` for `source_id`.
    ///
    /// Reuses `operation_journal`, same-directory temp file `sync_all`, cross-platform safe
    /// replacement (`ReplaceFileW` / POSIX durable rename), and commit-window external race
    /// detection. Preserves exact raw bytes (UTF-8 BOM, LF/CRLF/mixed EOL, no trailing newline,
    /// binary attachments, `.canvas`) and NEVER triggers heading-based automatic file renaming.
    ///
    /// Records `(vault_id, target_path, new_revision)` in [`Self::echo_suppressor`] right before
    /// publishing to disk so watcher echoes are not re-enqueued as local modifications.
    pub fn apply_remote_bytes(
        &self,
        vault_id: VaultId,
        source_id: SourceId,
        target_path: &str,
        expected_local_rev: Option<&SourceRevision>,
        bytes: &[u8],
        op_id: OperationId,
    ) -> Result<ApplyRemoteBytesOutcome, CoreError> {
        let lock = self.source_mutex(source_id);
        let _source_guard = lock.lock().map_err(|_| {
            CoreError::new(ErrorCode::Internal, "source write lock poisoned")
                .with_operation_id(op_id)
        })?;

        let vault = self.state_db.get_vault(vault_id)?;
        let clean_target = validate_relative_path(target_path, false)?;
        let candidate_revision = SourceRevision::from_bytes(bytes);
        let recovery_ext = recovery_extension_for_path(&clean_target);

        // Idempotent retry check on `op_id`.
        if let Some(existing) = self.state_db.lookup_operation(op_id)? {
            if existing.vault_id != vault_id.to_string()
                || existing.source_id != Some(source_id.to_string())
                || existing.op_kind != "apply_remote_bytes"
                || existing.relative_path != clean_target
                || existing.expected_revision.as_deref()
                    != expected_local_rev.map(SourceRevision::as_str)
                || existing.candidate_revision != candidate_revision.as_str()
            {
                return Err(CoreError::new(
                    ErrorCode::RevisionConflict,
                    "operation ID belongs to a different remote apply request",
                )
                .with_operation_id(op_id));
            }
            if matches!(
                existing.status.as_str(),
                "committed" | "conflict" | "committed_with_conflict"
            ) {
                let json = existing.result_json.ok_or_else(|| {
                    CoreError::new(
                        ErrorCode::Internal,
                        "remote apply operation has no cached result",
                    )
                    .with_operation_id(op_id)
                })?;
                return serde_json::from_str::<ApplyRemoteBytesOutcome>(&json).map_err(|err| {
                    CoreError::new(
                        ErrorCode::Internal,
                        format!("corrupt cached apply_remote_bytes journal payload: {err}"),
                    )
                });
            }
            if !matches!(
                existing.status.as_str(),
                "failed" | "reconciled_uncommitted"
            ) {
                return Err(CoreError::new(
                    ErrorCode::Busy,
                    "remote apply outcome is still uncertain; inspect disk and recovery before retrying",
                )
                .with_operation_id(op_id));
            }
            if let Some(backup) = existing.backup_path
                && !matches!(Path::new(&backup).try_exists(), Ok(false))
            {
                return Err(CoreError::new(
                    ErrorCode::Busy,
                    format!(
                        "previous remote apply left an unverified backup `{backup}`; recovery retained"
                    ),
                )
                .with_operation_id(op_id));
            }
        }

        let record_remote_conflict = |filename: &str,
                                      observed: Option<SourceRevision>,
                                      reason: String|
         -> Result<ApplyRemoteBytesOutcome, CoreError> {
            let recovery_path = Self::write_recovery_file(&vault.root_path, filename, bytes)?;
            let recovery_ref = recovery_path.to_string_lossy().into_owned();
            let rec = RecoveryDraftSummary {
                recovery_id: format!("remote-conflict-{op_id}"),
                source_id,
                relative_path: clean_target.clone(),
                base_revision: expected_local_rev
                    .cloned()
                    .unwrap_or_else(|| candidate_revision.clone()),
                buffer_revision: weftleaf_core::BufferRevision::new(0),
                kind: RecoveryKind::ConflictCopy,
                recovery_path: recovery_ref.clone(),
                saved_at_unix_ms: now_unix_ms(),
            };
            let _ = self.state_db.upsert_recovery(&rec, vault_id);
            let outcome = ApplyRemoteBytesOutcome::Conflict {
                source_id,
                relative_path: clean_target.clone(),
                expected_revision: expected_local_rev.cloned(),
                observed_revision: observed,
                recovery_ref,
                reason,
            };
            let _ = self.state_db.record_operation_start(
                op_id,
                vault_id,
                Some(source_id),
                "apply_remote_bytes",
                &clean_target,
                expected_local_rev,
                &candidate_revision,
                Some(&rec.recovery_path),
                None,
            );
            let _ = self.state_db.finish_operation(
                op_id,
                "conflict",
                serde_json::to_string(&outcome).ok().as_deref(),
                Some(ErrorCode::RevisionConflict),
            );
            Ok(outcome)
        };

        // Guard against active path or cross-platform fold-key collision with another SourceId.
        let fold_key = compute_path_fold_key(&clean_target);
        let fold_occupants = self
            .state_db
            .find_active_source_identities_by_fold_key(vault_id, &fold_key)?;
        if let Some(other) = fold_occupants.iter().find(|r| r.source_id != source_id) {
            let observed = resolve_within_vault(&vault.root_path, &other.relative_path, true)
                .ok()
                .and_then(|p| std::fs::read(p).ok())
                .map(|b| SourceRevision::from_bytes(&b))
                .or_else(|| other.last_known_revision.clone());
            return record_remote_conflict(
                &format!("remote-conflict-{op_id}{recovery_ext}"),
                observed,
                format!(
                    "目标路径 `{clean_target}` 与另一活跃对象 `{}` ({}) 存在路径或折叠键冲突；已保留远端副本",
                    other.relative_path, other.source_id
                ),
            );
        }

        // Check whether `source_id` is currently active at a different path (remote rename).
        let previous_active_path = self
            .state_db
            .find_source_identity_by_id_with_status(vault_id, source_id)?
            .filter(|(rec, status)| status == "active" && rec.relative_path != clean_target)
            .map(|(rec, _)| rec.relative_path);

        let is_case_only_rename = previous_active_path
            .as_deref()
            .is_some_and(|old| paths_fold_collide(old, &clean_target));

        let mut abs_target = resolve_within_vault(&vault.root_path, &clean_target, false)?;
        if let Some(parent) = abs_target.parent()
            && !parent.exists()
        {
            std::fs::create_dir_all(parent).map_err(|err| {
                CoreError::new(
                    ErrorCode::PermissionDenied,
                    format!("failed to create parent directories for `{clean_target}`: {err}"),
                )
                .with_operation_id(op_id)
            })?;
            abs_target = resolve_within_vault(&vault.root_path, &clean_target, false)?;
        }

        // Handle remote rename to a distinct path (not case-only same-file rename).
        if let Some(ref old_rel) = previous_active_path
            && !is_case_only_rename
        {
            let old_abs = resolve_within_vault(&vault.root_path, old_rel, false)?;
            if abs_target.exists() {
                let observed = std::fs::read(&abs_target)
                    .ok()
                    .map(|b| SourceRevision::from_bytes(&b));
                return record_remote_conflict(
                    &format!("remote-conflict-{op_id}{recovery_ext}"),
                    observed,
                    format!("远端改名目标 `{clean_target}` 已存在本地文件；未覆盖，已保留远端副本"),
                );
            }
            if old_abs.exists() {
                let old_bytes = std::fs::read(&old_abs).map_err(|err| {
                    CoreError::new(
                        ErrorCode::SourceUnreadable,
                        format!(
                            "unable to read current file `{old_rel}` before remote rename: {err}"
                        ),
                    )
                    .with_operation_id(op_id)
                    .with_recoverable(true)
                })?;
                let old_rev = SourceRevision::from_bytes(&old_bytes);
                if let Some(expected) = expected_local_rev
                    && expected != &old_rev
                {
                    return record_remote_conflict(
                        &format!("remote-conflict-{op_id}{recovery_ext}"),
                        Some(old_rev),
                        format!(
                            "本地文件 `{old_rel}` 已被修改，无法直接应用远端改名；已保留远端副本"
                        ),
                    );
                }

                let pending_recovery = Self::write_recovery_file(
                    &vault.root_path,
                    &format!("pending-remote-{op_id}{recovery_ext}"),
                    bytes,
                )?;
                let pending_recovery_str = pending_recovery.to_string_lossy().into_owned();
                let parent_dir = abs_target.parent().ok_or_else(|| {
                    CoreError::new(ErrorCode::InvalidPath, "target has no parent directory")
                        .with_operation_id(op_id)
                })?;
                let tmp_path = parent_dir.join(format!(".weftleaf-remote-{op_id}.tmp"));

                self.state_db.record_operation_start(
                    op_id,
                    vault_id,
                    Some(source_id),
                    "apply_remote_bytes",
                    &clean_target,
                    expected_local_rev,
                    &candidate_revision,
                    Some(&pending_recovery_str),
                    None,
                )?;

                if let Err(err) = write_and_sync(&tmp_path, bytes) {
                    let _ = std::fs::remove_file(&tmp_path);
                    let err = err.with_operation_id(op_id).with_recoverable(true);
                    let _ = self
                        .state_db
                        .finish_operation(op_id, "failed", None, Some(err.code));
                    return Err(err);
                }

                self.echo_suppressor
                    .record(vault_id, &clean_target, &candidate_revision);
                if let Err(err) = rename_file_no_overwrite(&tmp_path, &abs_target, false) {
                    self.echo_suppressor.remove_if_matches(
                        vault_id,
                        &clean_target,
                        &candidate_revision,
                    );
                    let _ = std::fs::remove_file(&tmp_path);
                    if err.kind() == std::io::ErrorKind::AlreadyExists {
                        let observed = std::fs::read(&abs_target)
                            .ok()
                            .map(|b| SourceRevision::from_bytes(&b));
                        let rec = RecoveryDraftSummary {
                            recovery_id: format!("remote-conflict-{op_id}"),
                            source_id,
                            relative_path: clean_target.clone(),
                            base_revision: expected_local_rev
                                .cloned()
                                .unwrap_or_else(|| candidate_revision.clone()),
                            buffer_revision: weftleaf_core::BufferRevision::new(0),
                            kind: RecoveryKind::ConflictCopy,
                            recovery_path: pending_recovery_str.clone(),
                            saved_at_unix_ms: now_unix_ms(),
                        };
                        let _ = self.state_db.upsert_recovery(&rec, vault_id);
                        let outcome = ApplyRemoteBytesOutcome::Conflict {
                            source_id,
                            relative_path: clean_target,
                            expected_revision: expected_local_rev.cloned(),
                            observed_revision: observed,
                            recovery_ref: pending_recovery_str,
                            reason: "提交前检测到目标路径被并发创建；已取消覆盖并保留远端副本"
                                .to_string(),
                        };
                        let _ = self.state_db.finish_operation(
                            op_id,
                            "conflict",
                            serde_json::to_string(&outcome).ok().as_deref(),
                            Some(ErrorCode::RevisionConflict),
                        );
                        return Ok(outcome);
                    }
                    let core_err = CoreError::new(
                        ErrorCode::PermissionDenied,
                        format!("failed to place remote file at `{clean_target}`: {err}"),
                    )
                    .with_operation_id(op_id)
                    .with_recoverable(true);
                    let _ =
                        self.state_db
                            .finish_operation(op_id, "failed", None, Some(core_err.code));
                    return Err(core_err);
                }
                let _ = sync_parent_dir(&abs_target);

                // Check if old path changed during commit window before removing it.
                let latest_old_bytes = std::fs::read(&old_abs).ok();
                let _ = std::fs::remove_file(&old_abs);
                let _ = sync_parent_dir(&old_abs);
                self.state_db.upsert_remote_source_identity(
                    vault_id,
                    source_id,
                    &clean_target,
                    &candidate_revision,
                )?;

                if let Some(ref moved_bytes) = latest_old_bytes
                    && moved_bytes != &old_bytes
                {
                    let preserved_path = Self::write_recovery_file(
                        &vault.root_path,
                        &format!("window-conflict-remote-{op_id}{recovery_ext}"),
                        moved_bytes,
                    )?;
                    let preserved_str = preserved_path.to_string_lossy().into_owned();
                    let rec = RecoveryDraftSummary {
                        recovery_id: format!("window-conflict-{op_id}"),
                        source_id,
                        relative_path: clean_target.clone(),
                        base_revision: SourceRevision::from_bytes(moved_bytes),
                        buffer_revision: weftleaf_core::BufferRevision::new(0),
                        kind: RecoveryKind::ConflictCopy,
                        recovery_path: preserved_str.clone(),
                        saved_at_unix_ms: now_unix_ms(),
                    };
                    let _ = self.state_db.upsert_recovery(&rec, vault_id);
                    let outcome = ApplyRemoteBytesOutcome::AppliedWithConflict {
                        source_id,
                        relative_path: clean_target,
                        new_revision: candidate_revision,
                        conflicting_backup_ref: preserved_str,
                    };
                    self.state_db.finish_operation(
                        op_id,
                        "committed_with_conflict",
                        serde_json::to_string(&outcome).ok().as_deref(),
                        Some(ErrorCode::RevisionConflict),
                    )?;
                    let _ = std::fs::remove_file(&pending_recovery);
                    return Ok(outcome);
                }

                let outcome = ApplyRemoteBytesOutcome::Applied {
                    source_id,
                    relative_path: clean_target,
                    new_revision: candidate_revision,
                    unchanged: false,
                };
                self.state_db.finish_operation(
                    op_id,
                    "committed",
                    serde_json::to_string(&outcome).ok().as_deref(),
                    None,
                )?;
                let _ = std::fs::remove_file(&pending_recovery);
                return Ok(outcome);
            }
        }

        // Inspect current disk state at `abs_target` (or `old_abs` for case-only rename).
        let read_path = if is_case_only_rename {
            resolve_within_vault(
                &vault.root_path,
                previous_active_path.as_deref().unwrap_or(&clean_target),
                false,
            )?
        } else {
            abs_target.clone()
        };

        let current_disk_bytes = match std::fs::read(&read_path) {
            Ok(b) => Some(b),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
            Err(err) => {
                return Err(CoreError::new(
                    ErrorCode::SourceUnreadable,
                    format!("unable to read current file before applying remote bytes: {err}"),
                )
                .with_operation_id(op_id)
                .with_recoverable(true));
            }
        };

        let Some(disk_bytes) = current_disk_bytes else {
            // File does not exist locally yet.
            if expected_local_rev.is_some() {
                return record_remote_conflict(
                    &format!("remote-conflict-deleted-{op_id}{recovery_ext}"),
                    None,
                    "目标文件已在本地被删除；未静默重建，已保留远端版本到恢复副本".to_string(),
                );
            }

            // Fresh remote creation.
            let pending_recovery = Self::write_recovery_file(
                &vault.root_path,
                &format!("pending-remote-{op_id}{recovery_ext}"),
                bytes,
            )?;
            let pending_recovery_str = pending_recovery.to_string_lossy().into_owned();
            let parent_dir = abs_target.parent().ok_or_else(|| {
                CoreError::new(ErrorCode::InvalidPath, "document has no parent directory")
                    .with_operation_id(op_id)
            })?;
            let tmp_path = parent_dir.join(format!(".weftleaf-remote-{op_id}.tmp"));

            self.state_db.record_operation_start(
                op_id,
                vault_id,
                Some(source_id),
                "apply_remote_bytes",
                &clean_target,
                None,
                &candidate_revision,
                Some(&pending_recovery_str),
                None,
            )?;

            if let Err(err) = write_and_sync(&tmp_path, bytes) {
                let _ = std::fs::remove_file(&tmp_path);
                let err = err.with_operation_id(op_id).with_recoverable(true);
                let _ = self
                    .state_db
                    .finish_operation(op_id, "failed", None, Some(err.code));
                return Err(err);
            }

            self.echo_suppressor
                .record(vault_id, &clean_target, &candidate_revision);
            if let Err(err) = rename_file_no_overwrite(&tmp_path, &abs_target, false) {
                self.echo_suppressor.remove_if_matches(
                    vault_id,
                    &clean_target,
                    &candidate_revision,
                );
                let _ = std::fs::remove_file(&tmp_path);
                if err.kind() == std::io::ErrorKind::AlreadyExists {
                    let observed = std::fs::read(&abs_target)
                        .ok()
                        .map(|b| SourceRevision::from_bytes(&b));
                    let rec = RecoveryDraftSummary {
                        recovery_id: format!("remote-conflict-{op_id}"),
                        source_id,
                        relative_path: clean_target.clone(),
                        base_revision: candidate_revision.clone(),
                        buffer_revision: weftleaf_core::BufferRevision::new(0),
                        kind: RecoveryKind::ConflictCopy,
                        recovery_path: pending_recovery_str.clone(),
                        saved_at_unix_ms: now_unix_ms(),
                    };
                    let _ = self.state_db.upsert_recovery(&rec, vault_id);
                    let outcome = ApplyRemoteBytesOutcome::Conflict {
                        source_id,
                        relative_path: clean_target,
                        expected_revision: None,
                        observed_revision: observed,
                        recovery_ref: pending_recovery_str,
                        reason: "新建远端文件时本地路径已被并发占用；已保留远端副本".to_string(),
                    };
                    let _ = self.state_db.finish_operation(
                        op_id,
                        "conflict",
                        serde_json::to_string(&outcome).ok().as_deref(),
                        Some(ErrorCode::RevisionConflict),
                    );
                    return Ok(outcome);
                }
                let core_err = CoreError::new(
                    ErrorCode::PermissionDenied,
                    format!("failed to finalize new remote file `{clean_target}`: {err}"),
                )
                .with_operation_id(op_id)
                .with_recoverable(true);
                let _ = self
                    .state_db
                    .finish_operation(op_id, "failed", None, Some(core_err.code));
                return Err(core_err);
            }
            let _ = sync_parent_dir(&abs_target);

            self.state_db.upsert_remote_source_identity(
                vault_id,
                source_id,
                &clean_target,
                &candidate_revision,
            )?;
            let outcome = ApplyRemoteBytesOutcome::Applied {
                source_id,
                relative_path: clean_target,
                new_revision: candidate_revision,
                unchanged: false,
            };
            self.state_db.finish_operation(
                op_id,
                "committed",
                serde_json::to_string(&outcome).ok().as_deref(),
                None,
            )?;
            let _ = std::fs::remove_file(&pending_recovery);
            return Ok(outcome);
        };

        let observed_revision = SourceRevision::from_bytes(&disk_bytes);
        let precondition_ok = match expected_local_rev {
            Some(expected) => expected == &observed_revision,
            None => candidate_revision == observed_revision,
        };
        if !precondition_ok {
            return record_remote_conflict(
                &format!("remote-conflict-{op_id}{recovery_ext}"),
                Some(observed_revision),
                "本地文件版本与远端预期基线不一致；未覆盖本地文件，已保留远端副本".to_string(),
            );
        }

        // Identical bytes already on disk (still handle case-only rename if needed).
        if candidate_revision == observed_revision {
            self.state_db.record_operation_start(
                op_id,
                vault_id,
                Some(source_id),
                "apply_remote_bytes",
                &clean_target,
                expected_local_rev,
                &candidate_revision,
                None,
                None,
            )?;
            self.echo_suppressor
                .record(vault_id, &clean_target, &candidate_revision);
            if is_case_only_rename {
                rename_file_no_overwrite(&read_path, &abs_target, true).map_err(|err| {
                    CoreError::new(
                        ErrorCode::PermissionDenied,
                        format!("failed to apply remote case-only rename: {err}"),
                    )
                    .with_operation_id(op_id)
                })?;
                let _ = sync_parent_dir(&abs_target);
            }
            self.state_db.upsert_remote_source_identity(
                vault_id,
                source_id,
                &clean_target,
                &observed_revision,
            )?;
            let outcome = ApplyRemoteBytesOutcome::Applied {
                source_id,
                relative_path: clean_target,
                new_revision: observed_revision,
                unchanged: !is_case_only_rename,
            };
            self.state_db.finish_operation(
                op_id,
                "committed",
                serde_json::to_string(&outcome).ok().as_deref(),
                None,
            )?;
            return Ok(outcome);
        }

        // Existing file replacement with journal, same-directory temp sync_all, safe replace,
        // backup commit-window verification, and echo suppression.
        let pending_recovery = Self::write_recovery_file(
            &vault.root_path,
            &format!("pending-remote-{op_id}{recovery_ext}"),
            bytes,
        )?;
        let pending_recovery_str = pending_recovery.to_string_lossy().into_owned();

        let parent_dir = read_path.parent().ok_or_else(|| {
            CoreError::new(ErrorCode::InvalidPath, "document has no parent directory")
                .with_operation_id(op_id)
        })?;
        let tmp_path = parent_dir.join(format!(".weftleaf-remote-{op_id}.tmp"));
        let bak_path = parent_dir.join(format!(".weftleaf-bak-{op_id}.bak"));
        let bak_str = bak_path.to_string_lossy().into_owned();

        self.state_db.record_operation_start(
            op_id,
            vault_id,
            Some(source_id),
            "apply_remote_bytes",
            &clean_target,
            expected_local_rev,
            &candidate_revision,
            Some(&pending_recovery_str),
            Some(&bak_str),
        )?;

        if let Err(err) = write_and_sync(&tmp_path, bytes) {
            let _ = std::fs::remove_file(&tmp_path);
            let err = err.with_operation_id(op_id).with_recoverable(true);
            let _ = self
                .state_db
                .finish_operation(op_id, "failed", None, Some(err.code));
            return Err(err);
        }

        // Pre-commit re-check immediately before replacement.
        let precommit_bytes = std::fs::read(&read_path).ok();
        let precommit_rev = precommit_bytes.as_deref().map(SourceRevision::from_bytes);
        if precommit_rev.as_ref() != Some(&observed_revision) {
            let _ = std::fs::remove_file(&tmp_path);
            let rec = RecoveryDraftSummary {
                recovery_id: format!("remote-conflict-{op_id}"),
                source_id,
                relative_path: clean_target.clone(),
                base_revision: expected_local_rev
                    .cloned()
                    .unwrap_or_else(|| observed_revision.clone()),
                buffer_revision: weftleaf_core::BufferRevision::new(0),
                kind: RecoveryKind::ConflictCopy,
                recovery_path: pending_recovery_str.clone(),
                saved_at_unix_ms: now_unix_ms(),
            };
            let _ = self.state_db.upsert_recovery(&rec, vault_id);
            let outcome = ApplyRemoteBytesOutcome::Conflict {
                source_id,
                relative_path: clean_target,
                expected_revision: expected_local_rev.cloned(),
                observed_revision: precommit_rev,
                recovery_ref: pending_recovery_str,
                reason: "下行提交前复核检测到本地外部修改；已取消覆盖并保留远端副本".to_string(),
            };
            let _ = self.state_db.finish_operation(
                op_id,
                "conflict",
                serde_json::to_string(&outcome).ok().as_deref(),
                Some(ErrorCode::RevisionConflict),
            );
            return Ok(outcome);
        }

        #[cfg(test)]
        {
            let maybe_hook = self.before_replace_hook.lock().ok().and_then(|g| g.clone());
            if let Some(hook) = maybe_hook {
                hook(&read_path);
            }
        }

        // Register echo suppression BEFORE touching disk so fast OS watcher callbacks never race.
        self.echo_suppressor
            .record(vault_id, &clean_target, &candidate_revision);

        if let Err(err) = replace_existing_file_with_backup(&read_path, &tmp_path, &bak_path, op_id)
        {
            if matches!(bak_path.try_exists(), Ok(false))
                && std::fs::read(&read_path).ok().as_deref() == Some(disk_bytes.as_slice())
            {
                self.echo_suppressor.remove_if_matches(
                    vault_id,
                    &clean_target,
                    &candidate_revision,
                );
                let _ = std::fs::remove_file(&tmp_path);
                let _ = self
                    .state_db
                    .finish_operation(op_id, "failed", None, Some(err.code));
            }
            return Err(err);
        }

        if is_case_only_rename {
            let _ = rename_file_no_overwrite(&read_path, &abs_target, true);
            let _ = sync_parent_dir(&abs_target);
        }

        #[cfg(test)]
        if let Some(hook) = self.after_replace_hook.lock().ok().and_then(|g| g.clone()) {
            hook(&bak_path);
        }

        // Post-commit backup verification to detect commit-window external races.
        let (backup, replaced_backup_bytes) = ReplacementBackup::read(&bak_path).map_err(|err| {
            CoreError::new(
                ErrorCode::SourceUnreadable,
                format!("remote apply replaced target but could not verify backup `{bak_str}` ({err}); backup and recovery retained"),
            )
            .with_operation_id(op_id)
            .with_recoverable(true)
        })?;

        if replaced_backup_bytes != disk_bytes {
            let bak_rev = SourceRevision::from_bytes(&replaced_backup_bytes);
            let preserved_path = Self::write_recovery_file(
                &vault.root_path,
                &format!("window-conflict-remote-{op_id}{recovery_ext}"),
                &replaced_backup_bytes,
            )?;
            let preserved_str = preserved_path.to_string_lossy().into_owned();
            let rec = RecoveryDraftSummary {
                recovery_id: format!("window-conflict-{op_id}"),
                source_id,
                relative_path: clean_target.clone(),
                base_revision: bak_rev,
                buffer_revision: weftleaf_core::BufferRevision::new(0),
                kind: RecoveryKind::ConflictCopy,
                recovery_path: preserved_str.clone(),
                saved_at_unix_ms: now_unix_ms(),
            };
            let _ = self.state_db.upsert_recovery(&rec, vault_id);
            let _ = self.state_db.upsert_remote_source_identity(
                vault_id,
                source_id,
                &clean_target,
                &candidate_revision,
            );
            let outcome = ApplyRemoteBytesOutcome::AppliedWithConflict {
                source_id,
                relative_path: clean_target,
                new_revision: candidate_revision,
                conflicting_backup_ref: preserved_str,
            };
            self.state_db.finish_operation(
                op_id,
                "committed_with_conflict",
                serde_json::to_string(&outcome).ok().as_deref(),
                Some(ErrorCode::RevisionConflict),
            )?;
            let _ = self
                .state_db
                .resolve_recoveries(vault_id, Some(&format!("unfinished-{op_id}")));
            let _ = std::fs::remove_file(&pending_recovery);
            return Ok(outcome);
        }

        // Clean commit — NEVER auto-rename by primary heading.
        self.state_db.upsert_remote_source_identity(
            vault_id,
            source_id,
            &clean_target,
            &candidate_revision,
        )?;
        let outcome = ApplyRemoteBytesOutcome::Applied {
            source_id,
            relative_path: clean_target,
            new_revision: candidate_revision,
            unchanged: false,
        };
        self.state_db.finish_operation(
            op_id,
            "committed",
            serde_json::to_string(&outcome).ok().as_deref(),
            None,
        )?;
        let _ = backup.remove();
        let _ = self
            .state_db
            .resolve_recoveries(vault_id, Some(&format!("unfinished-{op_id}")));
        let _ = std::fs::remove_file(&pending_recovery);
        Ok(outcome)
    }
}

/// Preserves the original safe file extension for recovery copies (never forcing `.md` onto
/// `.canvas` or binary attachments).
pub fn recovery_extension_for_path(relative_path: &str) -> String {
    let (_, _, ext) = split_relative_dir_stem_ext(relative_path);
    if !ext.is_empty()
        && ext.len() <= 16
        && ext.starts_with('.')
        && ext[1..]
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        ext.to_string()
    } else {
        ".bin".to_string()
    }
}

/// Splits a validated vault-relative path into `(dir_prefix, stem, extension_with_dot)`.
/// For Markdown files (`.md` / `.markdown`), preserves the exact casing of the extension.
fn split_relative_dir_stem_ext(relative_path: &str) -> (&str, &str, &str) {
    let (dir, filename) = match relative_path.rsplit_once('/') {
        Some((d, f)) => (d, f),
        None => ("", relative_path),
    };
    if let Some((stem, ext_dot)) = split_filename_stem_ext(filename) {
        (dir, stem, ext_dot)
    } else {
        (dir, filename, "")
    }
}

fn split_filename_stem_ext(filename: &str) -> Option<(&str, &str)> {
    let dot_idx = filename.rfind('.')?;
    if dot_idx == 0 {
        return None;
    }
    Some((&filename[..dot_idx], &filename[dot_idx..]))
}

fn join_relative_dir_stem_ext(dir_prefix: &str, stem: &str, ext: &str) -> String {
    if dir_prefix.is_empty() {
        format!("{stem}{ext}")
    } else {
        format!("{dir_prefix}/{stem}{ext}")
    }
}

/// Appends `source` Markdown content to the end of `target` without rewriting either text,
/// inserting a single blank line separator when both sides are non-empty.
fn merge_markdown_contents(target: &str, source: &str) -> String {
    if target.is_empty() {
        return source.to_string();
    }
    if source.is_empty() {
        return target.to_string();
    }
    let sep = if target.ends_with("\n\n") {
        ""
    } else if target.ends_with('\n') {
        "\n"
    } else {
        "\n\n"
    };
    format!("{target}{sep}{source}")
}

/// If `content` starts with `# <old_stem>` on its first line, rewrites that heading to
/// `# <new_stem>` while preserving the rest of the document byte-for-byte.
fn rewrite_initial_h1_heading(content: &str, old_stem: &str, new_stem: &str) -> String {
    let expected = format!("# {old_stem}");
    if let Some(rest) = content.strip_prefix(&expected)
        && (rest.is_empty() || rest.starts_with('\n') || rest.starts_with("\r\n"))
    {
        return format!("# {new_stem}{rest}");
    }
    content.to_string()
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
        // Respect existing `.weftleaf/vault.json` kind/scope when reopening by path alone.
        let manifest_path = canonical.join(VAULT_MARKER_DIR).join(VAULT_MANIFEST_FILE);
        let (kind, memory_scope) = std::fs::read(&manifest_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<VaultManifest>(&bytes).ok())
            .filter(|m| validate_vault_kind_and_scope(m.kind, m.memory_scope).is_ok())
            .map(|m| (m.kind, m.memory_scope))
            .unwrap_or((VaultKind::Notes, None));
        self.open_vault_with_kind(&canonical, kind, memory_scope)
    }

    fn open_vault_with_kind(
        &self,
        root_path: &Path,
        kind: VaultKind,
        memory_scope: Option<MemoryScope>,
    ) -> Result<VaultSummary, CoreError> {
        validate_vault_kind_and_scope(kind, memory_scope)?;
        let canonical = canonicalize_vault_root(root_path)?;
        let mut summary = self
            .state_db
            .upsert_vault_with_kind(&canonical, kind, memory_scope)?;
        Self::ensure_vault_marker(&canonical, &summary)?;
        summary.has_marker = true;
        Ok(summary)
    }

    fn create_vault(&self, req: &CreateVaultRequest) -> Result<VaultSummary, CoreError> {
        validate_vault_kind_and_scope(req.kind, req.memory_scope)?;
        let clean_name = validate_vault_name(&req.name)?;
        let canonical_parent = canonicalize_vault_root(Path::new(&req.parent_dir))?;
        let target = canonical_parent.join(&clean_name);
        if target.exists() || target.symlink_metadata().is_ok() {
            return Err(CoreError::new(
                ErrorCode::InvalidPath,
                format!(
                    "目标目录 `{}` 已存在，请更换名称或使用「打开本地仓库」",
                    target.display()
                ),
            ));
        }
        std::fs::create_dir(&target).map_err(|err| {
            CoreError::new(
                ErrorCode::PermissionDenied,
                format!("无法创建仓库目录 `{}`: {err}", target.display()),
            )
        })?;
        match self.open_vault_with_kind(&target, req.kind, req.memory_scope) {
            Ok(summary) => Ok(summary),
            Err(err) => {
                // Clean up newly created empty folder if overlap check failed.
                let _ = std::fs::remove_dir(&target);
                Err(err)
            }
        }
    }

    fn remove_vault(&self, vault_id: VaultId) -> Result<(), CoreError> {
        self.state_db.remove_vault(vault_id)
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
            } else if is_markdown_path(&name) {
                DirectoryEntryKind::MarkdownFile
            } else {
                DirectoryEntryKind::OtherFile
            };
            let modified_unix_ms = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis().min(i64::MAX as u128) as i64);
            let created_unix_ms = meta
                .created()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis().min(i64::MAX as u128) as i64);

            let display_title =
                if vault.kind == VaultKind::Memory && kind == DirectoryEntryKind::MarkdownFile {
                    self.state_db
                        .get_memory_title_by_path(vault_id, &entry_rel)
                        .ok()
                        .flatten()
                        .or_else(|| read_first_h1_bounded(&abs_dir.join(&name)))
                } else {
                    None
                };

            entries.push(DirectoryEntry {
                relative_path: entry_rel,
                name,
                kind,
                size_bytes: if meta.is_file() { meta.len() } else { 0 },
                modified_unix_ms,
                created_unix_ms,
                display_title,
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

    fn list_vault_directories(&self, vault_id: VaultId) -> Result<Vec<String>, CoreError> {
        const MAX_DIRS: usize = 5_000;
        const MAX_DEPTH: usize = 16;

        let vault = self.state_db.get_vault(vault_id)?;
        let mut result = vec![String::new()];
        let mut queue = std::collections::VecDeque::new();
        queue.push_back((String::new(), 0usize));

        while let Some((rel_dir, depth)) = queue.pop_front() {
            if depth >= MAX_DEPTH || result.len() >= MAX_DIRS {
                break;
            }
            let Ok(abs_dir) = resolve_within_vault(&vault.root_path, &rel_dir, true) else {
                continue;
            };
            let Ok(read_dir) = std::fs::read_dir(&abs_dir) else {
                continue;
            };
            let mut children = Vec::new();
            for entry_res in read_dir {
                let Ok(entry) = entry_res else {
                    continue;
                };
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.eq_ignore_ascii_case(VAULT_MARKER_DIR)
                    || name.eq_ignore_ascii_case(".git")
                    || name.starts_with(".weftleaf-")
                {
                    continue;
                }
                let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
                    continue;
                };
                if !meta.is_dir() || is_reparse_or_symlink(&meta) {
                    continue;
                }
                let child_rel = if rel_dir.is_empty() {
                    name
                } else {
                    format!("{rel_dir}/{name}")
                };
                if resolve_within_vault(&vault.root_path, &child_rel, true).is_err() {
                    continue;
                }
                children.push(child_rel);
            }
            children.sort_by_key(|p| p.to_ascii_lowercase());
            for child in children {
                if result.len() >= MAX_DIRS {
                    break;
                }
                result.push(child.clone());
                queue.push_back((child, depth + 1));
            }
        }

        if result.len() > 1 {
            result[1..].sort_by_key(|p| p.to_ascii_lowercase());
        }
        Ok(result)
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

        validate_document_size(meta.len())?;
        let file = File::open(&abs_path).map_err(|err| {
            CoreError::new(
                ErrorCode::SourceUnreadable,
                format!("failed to read document bytes: {err}"),
            )
        })?;
        let bytes = read_document_bytes(file)?;

        let decoded = decode_utf8_document(&bytes)?;
        let revision = SourceRevision::from_bytes(&bytes);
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
        let requested_normalized = validate_relative_path(&req.relative_path, false)?;
        let initial_abs_path =
            resolve_within_vault(&vault.root_path, &requested_normalized, false)?;

        if let Some(parent) = initial_abs_path.parent() {
            std::fs::create_dir_all(parent).map_err(|err| {
                CoreError::new(
                    ErrorCode::PermissionDenied,
                    format!("failed to create parent directories: {err}"),
                )
                .with_operation_id(req.operation_id)
            })?;
            // Re-verify parent stays inside vault after creation.
            let _ = resolve_within_vault(&vault.root_path, &requested_normalized, false)?;
        }

        let (dir_prefix, base_stem, base_ext) = split_relative_dir_stem_ext(&requested_normalized);
        let max_attempts: u32 = if req.auto_rename_on_conflict {
            10_000
        } else {
            1
        };

        let mut chosen_rel = requested_normalized.clone();
        let mut chosen_abs = initial_abs_path;
        let mut final_content = String::new();
        let mut bytes = Vec::new();
        let mut opened_file = None;

        for attempt in 0..max_attempts {
            let candidate_stem = if attempt == 0 {
                base_stem.to_string()
            } else {
                format!("{base_stem} {attempt}")
            };
            let candidate_rel = if attempt == 0 {
                requested_normalized.clone()
            } else {
                join_relative_dir_stem_ext(dir_prefix, &candidate_stem, base_ext)
            };
            let candidate_abs = resolve_within_vault(&vault.root_path, &candidate_rel, false)?;
            if req.auto_rename_on_conflict && attempt + 1 < max_attempts && candidate_abs.exists() {
                continue;
            }

            final_content = if candidate_stem != base_stem {
                rewrite_initial_h1_heading(&req.content, base_stem, &candidate_stem)
            } else {
                req.content.clone()
            };
            let encoding = TextEncodingInfo {
                has_utf8_bom: false,
                line_ending: LineEnding::Lf,
                trailing_newline: final_content.ends_with('\n'),
            };
            bytes = encode_utf8_document(&final_content, encoding, Some(LineEnding::Lf))?;
            let decoded = decode_utf8_document(&bytes)
                .map_err(|err| err.with_operation_id(req.operation_id))?;

            // Must never overwrite an existing file when creating a new document (spec section 8.3).
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&candidate_abs)
            {
                Ok(f) => {
                    chosen_rel = candidate_rel;
                    chosen_abs = candidate_abs;
                    opened_file = Some((f, decoded));
                    break;
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                    if !req.auto_rename_on_conflict || attempt + 1 >= max_attempts {
                        let core_err = CoreError::new(
                            ErrorCode::RevisionConflict,
                            format!("document already exists at `{candidate_rel}`"),
                        )
                        .with_operation_id(req.operation_id)
                        .with_recoverable(true);
                        let _ = self.state_db.record_operation_start(
                            req.operation_id,
                            req.vault_id,
                            None,
                            "create_document",
                            &candidate_rel,
                            None,
                            &SourceRevision::from_bytes(req.content.as_bytes()),
                            None,
                            None,
                        );
                        let _ = self.state_db.finish_operation(
                            req.operation_id,
                            "failed",
                            None,
                            Some(core_err.code),
                        );
                        return Err(core_err);
                    }
                    continue;
                }
                Err(err) => {
                    let core_err = CoreError::new(
                        ErrorCode::PermissionDenied,
                        format!("failed to create file `{candidate_rel}`: {err}"),
                    )
                    .with_operation_id(req.operation_id)
                    .with_recoverable(true);
                    let _ = self.state_db.record_operation_start(
                        req.operation_id,
                        req.vault_id,
                        None,
                        "create_document",
                        &candidate_rel,
                        None,
                        &SourceRevision::from_bytes(req.content.as_bytes()),
                        None,
                        None,
                    );
                    let _ = self.state_db.finish_operation(
                        req.operation_id,
                        "failed",
                        None,
                        Some(core_err.code),
                    );
                    return Err(core_err);
                }
            }
        }

        let (mut file, decoded) = opened_file.ok_or_else(|| {
            CoreError::new(
                ErrorCode::RevisionConflict,
                format!("unable to allocate unique filename for `{requested_normalized}`"),
            )
            .with_operation_id(req.operation_id)
            .with_recoverable(true)
        })?;

        let candidate_revision = SourceRevision::from_bytes(&bytes);

        self.state_db.record_operation_start(
            req.operation_id,
            req.vault_id,
            None,
            "create_document",
            &chosen_rel,
            None,
            &candidate_revision,
            None,
            None,
        )?;

        if let Err(err) = file.write_all(&bytes).and_then(|()| file.sync_all()) {
            drop(file);
            let _ = std::fs::remove_file(&chosen_abs);
            let core_err = CoreError::new(
                ErrorCode::Internal,
                format!("failed to write new document `{chosen_rel}`: {err}"),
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
            &chosen_rel,
            Some(&candidate_revision),
        )?;
        // Register human-created Markdown files inside a Memory vault (unlocked by default).
        if vault.kind == VaultKind::Memory && is_markdown_path(&chosen_rel) {
            let header = extract_memory_header(&final_content);
            let fallback_title = split_relative_dir_stem_ext(&chosen_rel).1.to_string();
            let title = header.h1_title.clone().unwrap_or(fallback_title);
            let description = effective_description(&header);
            let scope = vault.memory_scope.unwrap_or(MemoryScope::Project);
            let mem_id = MemoryId::new();
            if let Ok(short_id) = self.state_db.allocate_unique_short_id()
                && self
                    .state_db
                    .insert_memory_entry(
                        mem_id,
                        &short_id,
                        req.vault_id,
                        identity.source_id,
                        &chosen_rel,
                        &title,
                        &description,
                        false,
                        MemoryAuthorKind::Human,
                        None,
                        &candidate_revision,
                    )
                    .is_ok()
            {
                let scope_label = match scope {
                    MemoryScope::Global => "全局记忆".to_string(),
                    MemoryScope::Project => self
                        .state_db
                        .find_project_by_memory_vault(req.vault_id)
                        .ok()
                        .flatten()
                        .map(|p| p.name)
                        .unwrap_or_else(|| "项目记忆".to_string()),
                };
                let summary_zh = format!("你在 {scope_label} 新增了〈{title}〉");
                let _ =
                    self.state_db
                        .insert_memory_activity(crate::memory_db::InsertActivityParams {
                            memory_id: mem_id,
                            short_id: &short_id,
                            title: &title,
                            action: MemoryActivityAction::Remember,
                            actor_kind: MemoryAuthorKind::Human,
                            client_id: None,
                            client_name: None,
                            from_vault_id: None,
                            to_vault_id: Some(req.vault_id),
                            from_scope: None,
                            to_scope: Some(scope),
                            from_project_name: None,
                            to_project_name: (scope == MemoryScope::Project)
                                .then_some(scope_label.as_str()),
                            from_relative_path: None,
                            to_relative_path: Some(&chosen_rel),
                            before_snapshot_path: None,
                            after_revision: Some(&candidate_revision),
                            summary_zh: &summary_zh,
                        });
            }
        }
        let opened = OpenedDocument {
            vault_id: req.vault_id,
            source_id: identity.source_id,
            relative_path: chosen_rel,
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
        // Serialize retries together with writes so a waiting retry sees the finished journal.
        let lock = self.source_mutex(req.source_id);
        let _source_guard = lock.lock().map_err(|_| {
            CoreError::new(ErrorCode::Internal, "source write lock poisoned")
                .with_operation_id(req.operation_id)
        })?;

        let candidate_bytes =
            encode_utf8_document(&req.content, req.encoding, req.options.line_ending_override)
                .map_err(|err| err.with_operation_id(req.operation_id))?;
        let candidate_revision = SourceRevision::from_bytes(&candidate_bytes);

        // Idempotent retry check on operation_id (spec section 7.2).
        if let Some(existing) = self.state_db.lookup_operation(req.operation_id)? {
            // Older deleted-target conflict records did not store expected_revision.
            if existing.vault_id != req.vault_id.to_string()
                || existing.source_id != Some(req.source_id.to_string())
                || existing.op_kind != "save_document"
                || existing
                    .expected_revision
                    .as_deref()
                    .is_some_and(|expected| expected != req.expected_revision.as_str())
                || existing.candidate_revision != candidate_revision.as_str()
            {
                return Err(CoreError::new(
                    ErrorCode::RevisionConflict,
                    "operation ID belongs to a different save request",
                )
                .with_operation_id(req.operation_id));
            }
            if matches!(
                existing.status.as_str(),
                "committed" | "conflict" | "committed_with_conflict"
            ) {
                let json = existing.result_json.ok_or_else(|| {
                    CoreError::new(ErrorCode::Internal, "saved operation has no cached result")
                        .with_operation_id(req.operation_id)
                })?;
                return serde_json::from_str::<SaveDocumentOutcome>(&json).map_err(|err| {
                    CoreError::new(
                        ErrorCode::Internal,
                        format!("corrupt cached save_document journal payload: {err}"),
                    )
                });
            }
            if !matches!(
                existing.status.as_str(),
                "failed" | "reconciled_uncommitted"
            ) {
                return Err(CoreError::new(
                    ErrorCode::Busy,
                    "save outcome is still uncertain. Inspect the document and retained recovery before saving again",
                )
                .with_operation_id(req.operation_id));
            }
            if let Some(backup) = existing.backup_path
                && !matches!(Path::new(&backup).try_exists(), Ok(false))
            {
                return Err(CoreError::new(
                    ErrorCode::Busy,
                    format!(
                        "previous save left an unverified backup `{backup}`. Recovery retained"
                    ),
                )
                .with_operation_id(req.operation_id));
            }
        }

        // Step 1: Server-side vault & path verification.
        let vault = self.state_db.get_vault(req.vault_id)?;
        let identity = self
            .state_db
            .get_source_identity(req.vault_id, req.source_id)?;
        let abs_path = resolve_within_vault(&vault.root_path, &identity.relative_path, false)?;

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
                expected_revision: req.expected_revision.clone(),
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
            self.state_db.record_operation_start(
                req.operation_id,
                req.vault_id,
                Some(req.source_id),
                "save_document",
                &identity.relative_path,
                Some(&req.expected_revision),
                &candidate_revision,
                None,
                None,
            )?;
            let _ = self.state_db.resolve_drafts_for_source(req.source_id);
            // ADR-010: Memory vaults NEVER auto-rename files when H1 changes.
            let new_relative_path =
                if vault.kind != VaultKind::Memory && req.options.sync_filename_with_title {
                    self.try_sync_filename_with_heading(
                        &vault.root_path,
                        req.vault_id,
                        req.source_id,
                        &identity.relative_path,
                        &abs_path,
                        &req.content,
                        &observed_revision,
                    )
                } else {
                    None
                };
            let outcome = SaveDocumentOutcome::Saved {
                source_id: req.source_id,
                new_revision: observed_revision,
                index_state: IndexState::Unavailable,
                new_relative_path,
            };
            self.state_db.finish_operation(
                req.operation_id,
                "committed",
                serde_json::to_string(&outcome).ok().as_deref(),
                None,
            )?;
            return Ok(outcome);
        }

        // ADR-007 & ADR-010: Preserve bounded pre-version snapshot before modifying a Memory vault document.
        let existing_memory_entry = if vault.kind == VaultKind::Memory {
            self.state_db
                .get_memory_entry_by_source(req.source_id)
                .ok()
                .flatten()
        } else {
            None
        };
        let mut human_edit_snap_path: Option<String> = None;
        if let Some(ref mem) = existing_memory_entry {
            let snap_file = format!(
                "mem-snap-{}-{}-{}.md",
                mem.memory_id,
                now_unix_ms(),
                uuid::Uuid::new_v4().simple()
            );
            if let Ok(snap_path) =
                Self::write_recovery_file(&vault.root_path, &snap_file, &disk_bytes)
            {
                let snap_str = snap_path.to_string_lossy().into_owned();
                human_edit_snap_path = Some(snap_str.clone());
                if let Ok((_, pruned)) = self.state_db.insert_memory_snapshot(
                    mem.memory_id,
                    req.vault_id,
                    req.source_id,
                    &observed_revision,
                    &snap_str,
                    "human_edit_backup",
                    MAX_MEMORY_SNAPSHOTS_PER_ENTRY,
                ) {
                    for old in pruned {
                        let _ = std::fs::remove_file(old);
                    }
                }
            }
        }

        // Preserve bounded pre-save snapshot for local version history (throttled for rapid
        // auto-saves after the initial snapshot is captured).
        let _ = self.capture_document_snapshot_internal(
            &vault.root_path,
            req.vault_id,
            req.source_id,
            &identity.relative_path,
            &observed_revision,
            &disk_bytes,
            "auto_save",
            true,
        );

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
            // A partial replacement may have moved the original into the backup.
            if matches!(bak_path.try_exists(), Ok(false))
                && std::fs::read(&abs_path).ok().as_deref() == Some(disk_bytes.as_slice())
            {
                let _ = std::fs::remove_file(&tmp_path);
                let _ = self.state_db.finish_operation(
                    req.operation_id,
                    "failed",
                    None,
                    Some(err.code),
                );
            }
            return Err(err);
        }

        #[cfg(test)]
        if let Some(hook) = self.after_replace_hook.lock().ok().and_then(|g| g.clone()) {
            hook(&bak_path);
        }

        // Step 7: Post-commit verification of replaced backup to detect commit-window external races!
        let (backup, replaced_backup_bytes) = ReplacementBackup::read(&bak_path).map_err(|err| {
            CoreError::new(
                ErrorCode::SourceUnreadable,
                format!("save replaced the target but could not verify backup `{bak_str}` ({err}). Backup and recovery retained"),
            )
            .with_operation_id(req.operation_id)
            .with_recoverable(true)
        })?;
        if replaced_backup_bytes != disk_bytes {
            let bak_rev = SourceRevision::from_bytes(&replaced_backup_bytes);
            // External process modified target between pre-commit check and ReplaceFileW!
            // Preserve the replaced external bytes in `.weftleaf/recovery/` and report CommittedWithConflict.
            let preserved_path = Self::write_recovery_file(
                &vault.root_path,
                &format!("window-conflict-external-{}.md", req.operation_id),
                &replaced_backup_bytes,
            )?;
            let preserved_str = preserved_path.to_string_lossy().into_owned();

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
            self.state_db.finish_operation(
                req.operation_id,
                "committed_with_conflict",
                serde_json::to_string(&outcome).ok().as_deref(),
                Some(ErrorCode::RevisionConflict),
            )?;
            let _ = self.state_db.resolve_recoveries(
                req.vault_id,
                Some(&format!("unfinished-{}", req.operation_id)),
            );
            let _ = std::fs::remove_file(&pending_recovery);
            return Ok(outcome);
        }

        // Step 8: Clean commit — retain the protected backup while updating state DB.
        let _ = self
            .state_db
            .update_source_revision(req.source_id, &candidate_revision);
        let _ = self.state_db.resolve_drafts_for_source(req.source_id);

        // Step 9: Synchronize memory metadata (human edits do NOT auto-lock; optimistic rev guards overwrites).
        if vault.kind == VaultKind::Memory && is_markdown_path(&identity.relative_path) {
            let header = extract_memory_header(&req.content);
            let fallback_title = split_relative_dir_stem_ext(&identity.relative_path)
                .1
                .to_string();
            let title = header.h1_title.clone().unwrap_or(fallback_title);
            let description = effective_description(&header);
            let scope = vault.memory_scope.unwrap_or(MemoryScope::Project);
            let scope_label = match scope {
                MemoryScope::Global => "全局记忆".to_string(),
                MemoryScope::Project => self
                    .state_db
                    .find_project_by_memory_vault(req.vault_id)
                    .ok()
                    .flatten()
                    .map(|p| p.name)
                    .unwrap_or_else(|| "项目记忆".to_string()),
            };
            if let Some(mem) = existing_memory_entry {
                let _ = self.state_db.update_memory_entry_content(
                    mem.memory_id,
                    &title,
                    &description,
                    MemoryAuthorKind::Human,
                    None,
                    &candidate_revision,
                );
                let summary_zh = format!("你在 {scope_label} 编辑了〈{title}〉");
                let _ =
                    self.state_db
                        .insert_memory_activity(crate::memory_db::InsertActivityParams {
                            memory_id: mem.memory_id,
                            short_id: &mem.short_id,
                            title: &title,
                            action: MemoryActivityAction::HumanEdit,
                            actor_kind: MemoryAuthorKind::Human,
                            client_id: None,
                            client_name: None,
                            from_vault_id: Some(req.vault_id),
                            to_vault_id: Some(req.vault_id),
                            from_scope: Some(scope),
                            to_scope: Some(scope),
                            from_project_name: (scope == MemoryScope::Project)
                                .then_some(scope_label.as_str()),
                            to_project_name: (scope == MemoryScope::Project)
                                .then_some(scope_label.as_str()),
                            from_relative_path: Some(&identity.relative_path),
                            to_relative_path: Some(&identity.relative_path),
                            before_snapshot_path: human_edit_snap_path.as_deref(),
                            after_revision: Some(&candidate_revision),
                            summary_zh: &summary_zh,
                        });
            } else if let Ok(short_id) = self.state_db.allocate_unique_short_id() {
                let mem_id = MemoryId::new();
                let _ = self.state_db.insert_memory_entry(
                    mem_id,
                    &short_id,
                    req.vault_id,
                    req.source_id,
                    &identity.relative_path,
                    &title,
                    &description,
                    false,
                    MemoryAuthorKind::Human,
                    None,
                    &candidate_revision,
                );
            }
        }

        // ADR-010: Memory vaults NEVER auto-rename files when H1 changes.
        let new_relative_path =
            if vault.kind != VaultKind::Memory && req.options.sync_filename_with_title {
                self.try_sync_filename_with_heading(
                    &vault.root_path,
                    req.vault_id,
                    req.source_id,
                    &identity.relative_path,
                    &abs_path,
                    &req.content,
                    &candidate_revision,
                )
            } else {
                None
            };

        let outcome = SaveDocumentOutcome::Saved {
            source_id: req.source_id,
            new_revision: candidate_revision,
            index_state: IndexState::Unavailable,
            new_relative_path,
        };
        self.state_db.finish_operation(
            req.operation_id,
            "committed",
            serde_json::to_string(&outcome).ok().as_deref(),
            None,
        )?;
        let _ = backup.remove();
        let _ = self.state_db.resolve_recoveries(
            req.vault_id,
            Some(&format!("unfinished-{}", req.operation_id)),
        );
        let _ = std::fs::remove_file(&pending_recovery);
        info!(
            source_id = %req.source_id,
            operation_id = %req.operation_id,
            "document saved cleanly"
        );
        Ok(outcome)
    }

    fn rename_document(
        &self,
        req: RenameDocumentRequest,
    ) -> Result<RenameDocumentResponse, CoreError> {
        let vault = self.state_db.get_vault(req.vault_id)?;

        let old_rel = validate_relative_path(&req.relative_path, false)?;
        let old_abs = resolve_within_vault(&vault.root_path, &old_rel, true)?;
        let meta = std::fs::symlink_metadata(&old_abs).map_err(|err| {
            CoreError::new(
                ErrorCode::SourceUnreadable,
                format!("无法读取待重命名文件属性: {err}"),
            )
            .with_operation_id(req.operation_id)
        })?;
        if !meta.is_file() || is_reparse_or_symlink(&meta) {
            return Err(CoreError::new(
                ErrorCode::InvalidPath,
                "仅支持重命名普通文件，不支持目录或符号链接",
            )
            .with_operation_id(req.operation_id));
        }

        let (dir_prefix, _old_stem, old_ext) = split_relative_dir_stem_ext(&old_rel);
        let is_md = is_markdown_path(&old_rel);
        let raw_trimmed = req.new_name.trim();
        let stripped_name = if !old_ext.is_empty()
            && raw_trimmed
                .to_ascii_lowercase()
                .ends_with(&old_ext.to_ascii_lowercase())
        {
            &raw_trimmed[..raw_trimmed.len() - old_ext.len()]
        } else if is_md {
            if raw_trimmed.to_ascii_lowercase().ends_with(".markdown") {
                &raw_trimmed[..raw_trimmed.len() - ".markdown".len()]
            } else if raw_trimmed.to_ascii_lowercase().ends_with(".md") {
                &raw_trimmed[..raw_trimmed.len() - ".md".len()]
            } else {
                raw_trimmed
            }
        } else {
            raw_trimmed
        };

        let clean_stem = validate_user_file_stem(stripped_name).map_err(|msg| {
            CoreError::new(ErrorCode::InvalidPath, msg).with_operation_id(req.operation_id)
        })?;

        let new_rel = validate_relative_path(
            &join_relative_dir_stem_ext(dir_prefix, &clean_stem, old_ext),
            false,
        )?;
        let new_abs = resolve_within_vault(&vault.root_path, &new_rel, false)?;

        let existing_identity = self
            .state_db
            .find_source_identity_by_path(req.vault_id, &old_rel)?;
        let _source_lock_guard = existing_identity
            .as_ref()
            .map(|id| self.source_mutex(id.source_id));
        let _locked = match _source_lock_guard.as_ref() {
            Some(lock) => Some(lock.lock().map_err(|_| {
                CoreError::new(ErrorCode::Internal, "source lock poisoned")
                    .with_operation_id(req.operation_id)
            })?),
            None => None,
        };

        let path_changed = new_rel != old_rel;
        let is_case_only_rename = path_changed && new_rel.eq_ignore_ascii_case(&old_rel);
        if path_changed && !is_case_only_rename && new_abs.exists() {
            return Err(CoreError::new(
                ErrorCode::RevisionConflict,
                format!("目标位置已存在同名文件：{new_rel}"),
            )
            .with_operation_id(req.operation_id)
            .with_recoverable(true));
        }

        let need_read = (is_md && req.sync_primary_heading) || req.expected_revision.is_some();
        let mut original_bytes: Option<Vec<u8>> = None;
        let mut observed_revision: Option<SourceRevision> = None;
        let mut candidate_bytes: Option<Vec<u8>> = None;
        let mut updated_content: Option<String> = None;
        let mut final_revision: Option<SourceRevision> = None;

        if need_read {
            let disk_bytes = std::fs::read(&old_abs).map_err(|err| {
                CoreError::new(
                    ErrorCode::SourceUnreadable,
                    format!("无法读取文件内容: {err}"),
                )
                .with_operation_id(req.operation_id)
            })?;
            let rev = SourceRevision::from_bytes(&disk_bytes);
            if let Some(expected) = &req.expected_revision
                && expected != &rev
            {
                return Err(CoreError::new(
                    ErrorCode::RevisionConflict,
                    "文件已被外部修改，请先刷新后再重命名",
                )
                .with_operation_id(req.operation_id)
                .with_recoverable(true));
            }
            observed_revision = Some(rev.clone());
            final_revision = Some(rev);

            if is_md
                && req.sync_primary_heading
                && validate_document_size(disk_bytes.len() as u64).is_ok()
                && let Ok(decoded) = decode_utf8_document(&disk_bytes)
                && matches!(decoded.read_mode, DocumentReadMode::Editable)
                && let Some(replaced) = weftleaf_core::markdown::replace_primary_heading(
                    &decoded.editor_text,
                    &clean_stem,
                )
                && replaced != decoded.editor_text
            {
                let encoded = encode_utf8_document(&replaced, decoded.encoding, None)?;
                final_revision = Some(SourceRevision::from_bytes(&encoded));
                candidate_bytes = Some(encoded);
                updated_content = Some(replaced);
            }
            original_bytes = Some(disk_bytes);
        }

        let heading_updated = candidate_bytes.is_some();
        if !path_changed && !heading_updated {
            return Ok(RenameDocumentResponse {
                source_id: existing_identity.map(|id| id.source_id),
                old_relative_path: old_rel,
                new_relative_path: new_rel,
                new_revision: final_revision,
                updated_content: None,
                heading_updated: false,
            });
        }

        if path_changed {
            rename_file_no_overwrite(&old_abs, &new_abs, is_case_only_rename).map_err(|err| {
                let code = if err.kind() == std::io::ErrorKind::AlreadyExists {
                    ErrorCode::RevisionConflict
                } else {
                    ErrorCode::PermissionDenied
                };
                CoreError::new(code, format!("重命名文件失败: {err}"))
                    .with_operation_id(req.operation_id)
                    .with_recoverable(true)
            })?;
        }

        let target_abs = if path_changed { &new_abs } else { &old_abs };
        if let Some(ref bytes) = candidate_bytes {
            let parent = target_abs.parent().ok_or_else(|| {
                CoreError::new(ErrorCode::InvalidPath, "目标文件缺少父目录")
                    .with_operation_id(req.operation_id)
            })?;
            let tmp_path = parent.join(format!(".weftleaf-rename-{}.tmp", req.operation_id));
            let bak_path = parent.join(format!(".weftleaf-rename-{}.bak", req.operation_id));

            if let Err(err) = write_and_sync(&tmp_path, bytes) {
                let _ = std::fs::remove_file(&tmp_path);
                if path_changed {
                    let _ = rename_file_no_overwrite(&new_abs, &old_abs, is_case_only_rename);
                }
                return Err(err
                    .with_operation_id(req.operation_id)
                    .with_recoverable(true));
            }
            if let Err(err) = replace_existing_file_with_backup(
                target_abs,
                &tmp_path,
                &bak_path,
                req.operation_id,
            ) {
                let _ = std::fs::remove_file(&tmp_path);
                if path_changed {
                    let _ = rename_file_no_overwrite(&new_abs, &old_abs, is_case_only_rename);
                }
                return Err(err);
            }
            match ReplacementBackup::read(&bak_path) {
                Ok((backup, _)) => {
                    let _ = backup.remove();
                }
                Err(_) => {
                    let _ = std::fs::remove_file(&bak_path);
                }
            }
        }

        let rev_for_db = final_revision
            .clone()
            .or_else(|| {
                existing_identity
                    .as_ref()
                    .and_then(|i| i.last_known_revision.clone())
            })
            .unwrap_or_else(|| {
                std::fs::read(target_abs)
                    .map(|b| SourceRevision::from_bytes(&b))
                    .unwrap_or_else(|_| SourceRevision::from_bytes(b""))
            });

        if let Some(ref identity) = existing_identity {
            let db_res = if path_changed {
                self.state_db.rename_source_path(
                    req.vault_id,
                    identity.source_id,
                    &new_rel,
                    &rev_for_db,
                )
            } else {
                self.state_db
                    .update_source_revision(identity.source_id, &rev_for_db)
            };
            if let Err(err) = db_res {
                // Best-effort rollback of content and filename on state_db failure.
                if let Some(orig) = original_bytes.as_deref()
                    && heading_updated
                {
                    let _ = std::fs::write(target_abs, orig);
                }
                if path_changed {
                    let _ = rename_file_no_overwrite(&new_abs, &old_abs, is_case_only_rename);
                }
                return Err(err.with_operation_id(req.operation_id));
            }
        }

        if vault.kind == VaultKind::Memory && is_markdown_path(&new_rel) {
            let mem_entry = existing_identity
                .as_ref()
                .and_then(|id| {
                    self.state_db
                        .get_memory_entry_by_source(id.source_id)
                        .ok()
                        .flatten()
                })
                .or_else(|| {
                    self.state_db
                        .get_memory_entry_by_path(req.vault_id, &old_rel)
                        .ok()
                        .flatten()
                });
            if let Some(mem) = mem_entry {
                let (new_title, new_desc) = if let Some(ref text) = updated_content {
                    let header = extract_memory_header(text);
                    (
                        header
                            .h1_title
                            .clone()
                            .unwrap_or_else(|| clean_stem.clone()),
                        Some(effective_description(&header)),
                    )
                } else {
                    (clean_stem.clone(), None)
                };
                let _ = self.state_db.rename_memory_entry(
                    mem.memory_id,
                    &new_rel,
                    &new_title,
                    new_desc.as_deref(),
                    &rev_for_db,
                );
                let scope = vault.memory_scope.unwrap_or(MemoryScope::Project);
                let scope_label = match scope {
                    MemoryScope::Global => "全局记忆".to_string(),
                    MemoryScope::Project => self
                        .state_db
                        .find_project_by_memory_vault(req.vault_id)
                        .ok()
                        .flatten()
                        .map(|p| p.name)
                        .unwrap_or_else(|| "项目记忆".to_string()),
                };
                let summary_zh = format!(
                    "你在 {scope_label} 重命名了〈{}〉→〈{new_title}〉",
                    mem.title
                );
                let _ =
                    self.state_db
                        .insert_memory_activity(crate::memory_db::InsertActivityParams {
                            memory_id: mem.memory_id,
                            short_id: &mem.short_id,
                            title: &new_title,
                            action: MemoryActivityAction::HumanEdit,
                            actor_kind: MemoryAuthorKind::Human,
                            client_id: None,
                            client_name: None,
                            from_vault_id: Some(req.vault_id),
                            to_vault_id: Some(req.vault_id),
                            from_scope: Some(scope),
                            to_scope: Some(scope),
                            from_project_name: (scope == MemoryScope::Project)
                                .then_some(scope_label.as_str()),
                            to_project_name: (scope == MemoryScope::Project)
                                .then_some(scope_label.as_str()),
                            from_relative_path: Some(&old_rel),
                            to_relative_path: Some(&new_rel),
                            before_snapshot_path: None,
                            after_revision: Some(&rev_for_db),
                            summary_zh: &summary_zh,
                        });
            }
        }

        info!(
            vault_id = %req.vault_id,
            from = %old_rel,
            to = %new_rel,
            heading_updated,
            "renamed document"
        );
        Ok(RenameDocumentResponse {
            source_id: existing_identity.map(|id| id.source_id),
            old_relative_path: old_rel,
            new_relative_path: new_rel,
            new_revision: final_revision.or(observed_revision),
            updated_content,
            heading_updated,
        })
    }

    fn move_document(&self, req: MoveDocumentRequest) -> Result<MoveDocumentResponse, CoreError> {
        let vault = self.state_db.get_vault(req.vault_id)?;
        let old_rel = validate_relative_path(&req.relative_path, false)?;
        let old_abs = resolve_within_vault(&vault.root_path, &old_rel, true)?;
        let meta = std::fs::symlink_metadata(&old_abs).map_err(|err| {
            CoreError::new(
                ErrorCode::SourceUnreadable,
                format!("无法读取待移动文件属性: {err}"),
            )
            .with_operation_id(req.operation_id)
        })?;
        if !meta.is_file() || is_reparse_or_symlink(&meta) {
            return Err(CoreError::new(
                ErrorCode::InvalidPath,
                "仅支持移动普通文件，不支持目录或符号链接",
            )
            .with_operation_id(req.operation_id));
        }

        let target_dir = validate_relative_folder_path(&req.target_dir).map_err(|msg| {
            CoreError::new(ErrorCode::InvalidPath, msg).with_operation_id(req.operation_id)
        })?;
        let file_name = old_rel.rsplit('/').next().unwrap_or(&old_rel);
        let new_rel_raw = if target_dir.is_empty() {
            file_name.to_string()
        } else {
            format!("{target_dir}/{file_name}")
        };
        let new_rel = validate_relative_path(&new_rel_raw, false)?;

        let existing_identity = self
            .state_db
            .find_source_identity_by_path(req.vault_id, &old_rel)?;
        let _source_lock_guard = existing_identity
            .as_ref()
            .map(|id| self.source_mutex(id.source_id));
        let _locked = match _source_lock_guard.as_ref() {
            Some(lock) => Some(lock.lock().map_err(|_| {
                CoreError::new(ErrorCode::Internal, "source lock poisoned")
                    .with_operation_id(req.operation_id)
            })?),
            None => None,
        };

        let mut observed_revision: Option<SourceRevision> = None;
        if let Some(expected) = &req.expected_revision {
            let disk_bytes = std::fs::read(&old_abs).map_err(|err| {
                CoreError::new(
                    ErrorCode::SourceUnreadable,
                    format!("无法读取待移动文件内容: {err}"),
                )
                .with_operation_id(req.operation_id)
            })?;
            let rev = SourceRevision::from_bytes(&disk_bytes);
            if expected != &rev {
                return Err(CoreError::new(
                    ErrorCode::RevisionConflict,
                    "文件已被外部修改，请先刷新后再移动",
                )
                .with_operation_id(req.operation_id)
                .with_recoverable(true));
            }
            observed_revision = Some(rev);
        }

        if new_rel.eq_ignore_ascii_case(&old_rel) {
            return Ok(MoveDocumentResponse {
                source_id: existing_identity.map(|id| id.source_id),
                old_relative_path: old_rel,
                new_relative_path: new_rel,
                new_revision: observed_revision,
                created_dir: false,
            });
        }

        let mut created_dir = false;
        if !target_dir.is_empty() {
            let target_dir_abs = resolve_within_vault(&vault.root_path, &target_dir, false)?;
            match std::fs::symlink_metadata(&target_dir_abs) {
                Ok(dir_meta) => {
                    if !dir_meta.is_dir() || is_reparse_or_symlink(&dir_meta) {
                        return Err(CoreError::new(
                            ErrorCode::InvalidPath,
                            format!("目标路径 `{target_dir}` 不是有效文件夹"),
                        )
                        .with_operation_id(req.operation_id));
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    if !req.create_missing_dirs {
                        return Err(CoreError::new(
                            ErrorCode::NotFound,
                            format!("目标文件夹不存在：{target_dir}"),
                        )
                        .with_operation_id(req.operation_id)
                        .with_recoverable(true));
                    }
                    let mut cur = vault.root_path.clone();
                    for seg in target_dir.split('/') {
                        cur.push(seg);
                        match std::fs::symlink_metadata(&cur) {
                            Ok(seg_meta) => {
                                if !seg_meta.is_dir() || is_reparse_or_symlink(&seg_meta) {
                                    return Err(CoreError::new(
                                        ErrorCode::InvalidPath,
                                        format!("无法在 `{target_dir}` 创建目录：路径中存在同名文件或符号链接"),
                                    )
                                    .with_operation_id(req.operation_id));
                                }
                            }
                            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                                std::fs::create_dir(&cur).map_err(|create_err| {
                                    CoreError::new(
                                        ErrorCode::PermissionDenied,
                                        format!("创建目标目录 `{target_dir}` 失败: {create_err}"),
                                    )
                                    .with_operation_id(req.operation_id)
                                    .with_recoverable(true)
                                })?;
                                created_dir = true;
                            }
                            Err(e) => {
                                return Err(CoreError::new(
                                    ErrorCode::SourceUnreadable,
                                    format!("检查目标目录失败: {e}"),
                                )
                                .with_operation_id(req.operation_id));
                            }
                        }
                    }
                    let _ = resolve_within_vault(&vault.root_path, &target_dir, true)?;
                }
                Err(err) => {
                    return Err(CoreError::new(
                        ErrorCode::SourceUnreadable,
                        format!("无法检查目标文件夹: {err}"),
                    )
                    .with_operation_id(req.operation_id));
                }
            }
        }

        let new_abs = resolve_within_vault(&vault.root_path, &new_rel, false)?;
        if new_abs.exists() {
            return Err(CoreError::new(
                ErrorCode::RevisionConflict,
                format!("目标文件夹已存在同名文件：{new_rel}"),
            )
            .with_operation_id(req.operation_id)
            .with_recoverable(true));
        }

        rename_file_no_overwrite(&old_abs, &new_abs, false).map_err(|err| {
            let code = if err.kind() == std::io::ErrorKind::AlreadyExists {
                ErrorCode::RevisionConflict
            } else {
                ErrorCode::PermissionDenied
            };
            CoreError::new(code, format!("移动文件失败: {err}"))
                .with_operation_id(req.operation_id)
                .with_recoverable(true)
        })?;

        let rev_for_db = observed_revision
            .clone()
            .or_else(|| {
                existing_identity
                    .as_ref()
                    .and_then(|i| i.last_known_revision.clone())
            })
            .unwrap_or_else(|| {
                std::fs::read(&new_abs)
                    .map(|b| SourceRevision::from_bytes(&b))
                    .unwrap_or_else(|_| SourceRevision::from_bytes(b""))
            });

        if let Some(ref identity) = existing_identity
            && let Err(err) = self.state_db.rename_source_path(
                req.vault_id,
                identity.source_id,
                &new_rel,
                &rev_for_db,
            )
        {
            let _ = rename_file_no_overwrite(&new_abs, &old_abs, false);
            return Err(err.with_operation_id(req.operation_id));
        }

        if vault.kind == VaultKind::Memory && is_markdown_path(&new_rel) {
            let mem_entry = existing_identity
                .as_ref()
                .and_then(|id| {
                    self.state_db
                        .get_memory_entry_by_source(id.source_id)
                        .ok()
                        .flatten()
                })
                .or_else(|| {
                    self.state_db
                        .get_memory_entry_by_path(req.vault_id, &old_rel)
                        .ok()
                        .flatten()
                });
            if let Some(mem) = mem_entry {
                let _ = self.state_db.rename_memory_entry(
                    mem.memory_id,
                    &new_rel,
                    &mem.title,
                    None,
                    &rev_for_db,
                );
            }
        }

        info!(
            vault_id = %req.vault_id,
            from = %old_rel,
            to = %new_rel,
            created_dir,
            "moved document"
        );
        Ok(MoveDocumentResponse {
            source_id: existing_identity.map(|id| id.source_id),
            old_relative_path: old_rel,
            new_relative_path: new_rel,
            new_revision: observed_revision.or(Some(rev_for_db)),
            created_dir,
        })
    }

    fn merge_documents(
        &self,
        req: MergeDocumentsRequest,
    ) -> Result<MergeDocumentsResponse, CoreError> {
        let vault = self.state_db.get_vault(req.vault_id)?;
        let source_rel = validate_relative_path(&req.source_relative_path, false)?;
        let target_rel = validate_relative_path(&req.target_relative_path, false)?;

        if source_rel.eq_ignore_ascii_case(&target_rel) {
            return Err(CoreError::new(
                ErrorCode::InvalidPath,
                "不能将笔记合并到自身",
            )
            .with_operation_id(req.operation_id));
        }
        if !is_markdown_path(&source_rel) || !is_markdown_path(&target_rel) {
            return Err(CoreError::new(
                ErrorCode::InvalidPath,
                "仅支持合并 Markdown 笔记（.md / .markdown）",
            )
            .with_operation_id(req.operation_id));
        }

        let source_abs = resolve_within_vault(&vault.root_path, &source_rel, true)?;
        let target_abs = resolve_within_vault(&vault.root_path, &target_rel, true)?;

        let source_meta = std::fs::symlink_metadata(&source_abs).map_err(|err| {
            CoreError::new(
                ErrorCode::SourceUnreadable,
                format!("无法读取源笔记属性: {err}"),
            )
            .with_operation_id(req.operation_id)
        })?;
        let target_meta = std::fs::symlink_metadata(&target_abs).map_err(|err| {
            CoreError::new(
                ErrorCode::SourceUnreadable,
                format!("无法读取目标笔记属性: {err}"),
            )
            .with_operation_id(req.operation_id)
        })?;
        if !source_meta.is_file()
            || is_reparse_or_symlink(&source_meta)
            || !target_meta.is_file()
            || is_reparse_or_symlink(&target_meta)
        {
            return Err(CoreError::new(
                ErrorCode::InvalidPath,
                "源笔记和目标笔记均须为普通文件（不支持目录或符号链接）",
            )
            .with_operation_id(req.operation_id));
        }

        let source_identity = self
            .state_db
            .get_or_create_source_identity(req.vault_id, &source_rel, None)?;
        let target_identity = self
            .state_db
            .get_or_create_source_identity(req.vault_id, &target_rel, None)?;

        let (first_id, second_id) = if source_identity.source_id.to_string()
            <= target_identity.source_id.to_string()
        {
            (source_identity.source_id, target_identity.source_id)
        } else {
            (target_identity.source_id, source_identity.source_id)
        };
        let lock_first = self.source_mutex(first_id);
        let _guard_first = lock_first.lock().map_err(|_| {
            CoreError::new(ErrorCode::Internal, "source lock poisoned")
                .with_operation_id(req.operation_id)
        })?;
        let lock_second = (second_id != first_id).then(|| self.source_mutex(second_id));
        let _guard_second = match lock_second.as_ref() {
            Some(lock) => Some(lock.lock().map_err(|_| {
                CoreError::new(ErrorCode::Internal, "source lock poisoned")
                    .with_operation_id(req.operation_id)
            })?),
            None => None,
        };

        let source_bytes = std::fs::read(&source_abs).map_err(|err| {
            CoreError::new(
                ErrorCode::SourceUnreadable,
                format!("无法读取源笔记内容: {err}"),
            )
            .with_operation_id(req.operation_id)
        })?;
        let target_bytes = std::fs::read(&target_abs).map_err(|err| {
            CoreError::new(
                ErrorCode::SourceUnreadable,
                format!("无法读取目标笔记内容: {err}"),
            )
            .with_operation_id(req.operation_id)
        })?;

        let source_rev = SourceRevision::from_bytes(&source_bytes);
        let target_rev = SourceRevision::from_bytes(&target_bytes);
        if let Some(expected) = &req.expected_source_revision
            && expected != &source_rev
        {
            return Err(CoreError::new(
                ErrorCode::RevisionConflict,
                "源笔记已被外部修改，请先刷新后再合并",
            )
            .with_operation_id(req.operation_id)
            .with_recoverable(true));
        }
        if let Some(expected) = &req.expected_target_revision
            && expected != &target_rev
        {
            return Err(CoreError::new(
                ErrorCode::RevisionConflict,
                "目标笔记已被外部修改，请先刷新后再合并",
            )
            .with_operation_id(req.operation_id)
            .with_recoverable(true));
        }

        validate_document_size(source_bytes.len() as u64)
            .map_err(|err| err.with_operation_id(req.operation_id))?;
        validate_document_size(target_bytes.len() as u64)
            .map_err(|err| err.with_operation_id(req.operation_id))?;

        let source_decoded = decode_utf8_document(&source_bytes)
            .map_err(|err| err.with_operation_id(req.operation_id))?;
        let target_decoded = decode_utf8_document(&target_bytes)
            .map_err(|err| err.with_operation_id(req.operation_id))?;
        if !matches!(target_decoded.read_mode, DocumentReadMode::Editable) {
            return Err(CoreError::new(
                ErrorCode::InvalidPath,
                "目标笔记当前处于只读保护状态（过大或混合换行），请先处理后再合并",
            )
            .with_operation_id(req.operation_id)
            .with_recoverable(true));
        }

        let merged_text = merge_markdown_contents(
            &target_decoded.editor_text,
            &source_decoded.editor_text,
        );
        let merged_bytes = encode_utf8_document(&merged_text, target_decoded.encoding, None)
            .map_err(|err| err.with_operation_id(req.operation_id))?;
        validate_document_size(merged_bytes.len() as u64)
            .map_err(|err| err.with_operation_id(req.operation_id))?;
        let new_target_rev = SourceRevision::from_bytes(&merged_bytes);

        let _ = self.capture_document_snapshot_internal(
            &vault.root_path,
            req.vault_id,
            target_identity.source_id,
            &target_rel,
            &target_rev,
            &target_bytes,
            "before_merge",
            false,
        );
        let _ = self.capture_document_snapshot_internal(
            &vault.root_path,
            req.vault_id,
            source_identity.source_id,
            &source_rel,
            &source_rev,
            &source_bytes,
            "before_merge",
            false,
        );

        let target_parent = target_abs.parent().ok_or_else(|| {
            CoreError::new(ErrorCode::InvalidPath, "目标笔记缺少父目录")
                .with_operation_id(req.operation_id)
        })?;
        let tmp_path = target_parent.join(format!(".weftleaf-merge-{}.tmp", req.operation_id));
        let bak_path = target_parent.join(format!(".weftleaf-merge-{}.bak", req.operation_id));
        if let Err(err) = write_and_sync(&tmp_path, &merged_bytes) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(err
                .with_operation_id(req.operation_id)
                .with_recoverable(true));
        }
        if let Err(err) = replace_existing_file_with_backup(
            &target_abs,
            &tmp_path,
            &bak_path,
            req.operation_id,
        ) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(err);
        }
        match ReplacementBackup::read(&bak_path) {
            Ok((backup, _)) => {
                let _ = backup.remove();
            }
            Err(_) => {
                let _ = std::fs::remove_file(&bak_path);
            }
        }

        let _ = self
            .state_db
            .update_source_revision(target_identity.source_id, &new_target_rev);
        let _ = self
            .state_db
            .resolve_drafts_for_source(target_identity.source_id);

        let (mut source_deleted, mut source_moved_to_trash) = (false, false);
        if req.delete_source {
            let clean_source = strip_verbatim_prefix(source_abs);
            match move_file_to_trash(&clean_source) {
                Ok(trashed) => {
                    source_deleted = true;
                    source_moved_to_trash = trashed;
                    let _ = self
                        .state_db
                        .mark_source_deleted_by_path(req.vault_id, &source_rel);
                    let _ = self
                        .state_db
                        .resolve_drafts_for_source(source_identity.source_id);
                }
                Err(err) => {
                    warn!(
                        vault_id = %req.vault_id,
                        source = %source_rel,
                        error = %err,
                        "merged target successfully, but moving source note to trash failed"
                    );
                }
            }
        }

        info!(
            vault_id = %req.vault_id,
            source = %source_rel,
            target = %target_rel,
            source_deleted,
            "merged documents"
        );
        Ok(MergeDocumentsResponse {
            target_source_id: target_identity.source_id,
            target_relative_path: target_rel,
            target_new_revision: new_target_rev,
            target_updated_content: merged_text,
            source_source_id: Some(source_identity.source_id),
            source_relative_path: source_rel,
            source_deleted,
            source_moved_to_trash,
        })
    }

    fn delete_document(
        &self,
        req: DeleteDocumentRequest,
    ) -> Result<DeleteDocumentResponse, CoreError> {
        let vault = self.state_db.get_vault(req.vault_id)?;

        let rel = validate_relative_path(&req.relative_path, false)?;
        let abs_path = resolve_within_vault(&vault.root_path, &rel, true)?;
        let meta = std::fs::symlink_metadata(&abs_path).map_err(|err| {
            CoreError::new(
                ErrorCode::SourceUnreadable,
                format!("无法读取待删除文件属性: {err}"),
            )
            .with_operation_id(req.operation_id)
        })?;
        if !meta.is_file() || is_reparse_or_symlink(&meta) {
            return Err(CoreError::new(
                ErrorCode::InvalidPath,
                "仅支持删除普通文件，不支持目录或符号链接",
            )
            .with_operation_id(req.operation_id));
        }

        let existing_identity = self
            .state_db
            .find_source_identity_by_path(req.vault_id, &rel)?;
        let _source_lock_guard = existing_identity
            .as_ref()
            .map(|id| self.source_mutex(id.source_id));
        let _locked = match _source_lock_guard.as_ref() {
            Some(lock) => Some(lock.lock().map_err(|_| {
                CoreError::new(ErrorCode::Internal, "source lock poisoned")
                    .with_operation_id(req.operation_id)
            })?),
            None => None,
        };

        let moved_to_trash = if req.move_to_trash {
            let clean_path = strip_verbatim_prefix(abs_path);
            move_file_to_trash(&clean_path).map_err(|err| {
                CoreError::new(
                    ErrorCode::PermissionDenied,
                    format!("移至系统回收站失败: {err}"),
                )
                .with_operation_id(req.operation_id)
                .with_recoverable(true)
            })?
        } else {
            std::fs::remove_file(&abs_path).map_err(|err| {
                CoreError::new(ErrorCode::PermissionDenied, format!("删除文件失败: {err}"))
                    .with_operation_id(req.operation_id)
                    .with_recoverable(true)
            })?;
            false
        };

        let _ = self
            .state_db
            .mark_source_deleted_by_path(req.vault_id, &rel);
        if let Some(ref identity) = existing_identity {
            let _ = self.state_db.resolve_drafts_for_source(identity.source_id);
        }

        info!(
            vault_id = %req.vault_id,
            relative_path = %rel,
            moved_to_trash,
            "deleted document"
        );
        Ok(DeleteDocumentResponse {
            source_id: existing_identity.map(|id| id.source_id),
            relative_path: rel,
            moved_to_trash,
        })
    }

    fn list_document_history(
        &self,
        vault_id: VaultId,
        relative_path: &str,
    ) -> Result<DocumentHistoryResponse, CoreError> {
        let vault = self.state_db.get_vault(vault_id)?;
        let rel = validate_relative_path(relative_path, false)?;
        let abs_path = resolve_within_vault(&vault.root_path, &rel, true)?;
        let meta = std::fs::symlink_metadata(&abs_path).map_err(|err| {
            CoreError::new(
                ErrorCode::SourceUnreadable,
                format!("无法读取文档属性: {err}"),
            )
        })?;
        if !meta.is_file() || is_reparse_or_symlink(&meta) {
            return Err(CoreError::new(
                ErrorCode::InvalidPath,
                "仅支持查看普通文件的版本历史",
            ));
        }

        let size_bytes = meta.len();
        let file = File::open(&abs_path).map_err(|err| {
            CoreError::new(
                ErrorCode::SourceUnreadable,
                format!("无法打开文档读取历史: {err}"),
            )
        })?;
        let disk_bytes = read_document_bytes(file)?;
        let current_revision = SourceRevision::from_bytes(&disk_bytes);
        let identity = self.state_db.get_or_create_source_identity(
            vault_id,
            &rel,
            Some(&current_revision),
        )?;
        let (current_content, read_only) = match decode_utf8_document(&disk_bytes) {
            Ok(decoded) => (
                decoded.editor_text,
                !matches!(decoded.read_mode, DocumentReadMode::Editable),
            ),
            Err(_) => (String::new(), true),
        };
        let snapshots = self.state_db.list_document_snapshots(
            vault_id,
            identity.source_id,
            MAX_DOCUMENT_SNAPSHOTS_PER_SOURCE,
        )?;
        Ok(DocumentHistoryResponse {
            vault_id,
            source_id: identity.source_id,
            relative_path: rel,
            current_revision,
            current_content,
            current_size_bytes: size_bytes,
            read_only,
            snapshots,
        })
    }

    fn read_document_snapshot(
        &self,
        vault_id: VaultId,
        snapshot_id: SnapshotId,
    ) -> Result<DocumentSnapshotDetail, CoreError> {
        let vault = self.state_db.get_vault(vault_id)?;
        let Some((summary, snapshot_path_str)) =
            self.state_db.get_document_snapshot(vault_id, snapshot_id)?
        else {
            return Err(CoreError::new(
                ErrorCode::NotFound,
                format!("未找到版本快照：{snapshot_id}"),
            ));
        };

        let history_root = Self::ensure_history_dir(&vault.root_path)?;
        let canon_history = canonicalize_vault_root(&history_root)?;
        let snap_abs = PathBuf::from(&snapshot_path_str);
        let canon_snap = strip_verbatim_prefix(std::fs::canonicalize(&snap_abs).map_err(|err| {
            CoreError::new(
                ErrorCode::NotFound,
                format!("版本快照文件已缺失或不可读: {err}"),
            )
        })?);
        if !path_is_within_root(&canon_snap, &canon_history) {
            return Err(CoreError::new(
                ErrorCode::InvalidPath,
                "版本快照路径超出允许的历史目录边界",
            ));
        }

        let bytes = std::fs::read(&canon_snap).map_err(|err| {
            CoreError::new(
                ErrorCode::SourceUnreadable,
                format!("读取版本快照失败: {err}"),
            )
        })?;
        let decoded = decode_utf8_document(&bytes)?;
        Ok(DocumentSnapshotDetail {
            summary,
            content: decoded.editor_text,
        })
    }

    fn create_document_snapshot(
        &self,
        req: CreateDocumentSnapshotRequest,
    ) -> Result<DocumentSnapshotSummary, CoreError> {
        let vault = self.state_db.get_vault(req.vault_id)?;
        let rel = validate_relative_path(&req.relative_path, false)?;
        let abs_path = resolve_within_vault(&vault.root_path, &rel, true)?;
        let meta = std::fs::symlink_metadata(&abs_path).map_err(|err| {
            CoreError::new(
                ErrorCode::SourceUnreadable,
                format!("无法读取文档属性: {err}"),
            )
        })?;
        if !meta.is_file() || is_reparse_or_symlink(&meta) {
            return Err(CoreError::new(
                ErrorCode::InvalidPath,
                "仅支持为普通文件创建版本快照",
            ));
        }
        let file = File::open(&abs_path).map_err(|err| {
            CoreError::new(
                ErrorCode::SourceUnreadable,
                format!("无法打开文档创建快照: {err}"),
            )
        })?;
        let disk_bytes = read_document_bytes(file)?;
        let revision = SourceRevision::from_bytes(&disk_bytes);
        let identity = self
            .state_db
            .get_or_create_source_identity(req.vault_id, &rel, Some(&revision))?;
        let reason = req
            .reason
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("manual");
        let Some(summary) = self.capture_document_snapshot_internal(
            &vault.root_path,
            req.vault_id,
            identity.source_id,
            &rel,
            &revision,
            &disk_bytes,
            reason,
            false,
        )?
        else {
            return Err(CoreError::new(
                ErrorCode::TooLarge,
                "文件超过版本快照大小限制，无法创建快照",
            ));
        };
        Ok(summary)
    }

    fn restore_document_snapshot(
        &self,
        req: RestoreDocumentSnapshotRequest,
    ) -> Result<RestoreDocumentSnapshotResponse, CoreError> {
        let vault = self.state_db.get_vault(req.vault_id)?;
        let rel = validate_relative_path(&req.relative_path, false)?;
        let abs_path = resolve_within_vault(&vault.root_path, &rel, true)?;
        let meta = std::fs::symlink_metadata(&abs_path).map_err(|err| {
            CoreError::new(
                ErrorCode::SourceUnreadable,
                format!("无法读取文档属性: {err}"),
            )
            .with_operation_id(req.operation_id)
        })?;
        if !meta.is_file() || is_reparse_or_symlink(&meta) {
            return Err(CoreError::new(
                ErrorCode::InvalidPath,
                "仅支持恢复普通文件的历史版本",
            )
            .with_operation_id(req.operation_id));
        }

        let Some((snap_summary, snapshot_path_str)) =
            self.state_db
                .get_document_snapshot(req.vault_id, req.snapshot_id)?
        else {
            return Err(CoreError::new(
                ErrorCode::NotFound,
                format!("未找到版本快照：{}", req.snapshot_id),
            )
            .with_operation_id(req.operation_id));
        };

        let history_root = Self::ensure_history_dir(&vault.root_path)?;
        let canon_history = canonicalize_vault_root(&history_root)?;
        let canon_snap = strip_verbatim_prefix(
            std::fs::canonicalize(Path::new(&snapshot_path_str)).map_err(|err| {
                CoreError::new(
                    ErrorCode::NotFound,
                    format!("版本快照文件已缺失或不可读: {err}"),
                )
                .with_operation_id(req.operation_id)
            })?,
        );
        if !path_is_within_root(&canon_snap, &canon_history) {
            return Err(CoreError::new(
                ErrorCode::InvalidPath,
                "版本快照路径超出允许的历史目录边界",
            )
            .with_operation_id(req.operation_id));
        }

        let identity = self
            .state_db
            .get_or_create_source_identity(req.vault_id, &rel, None)?;
        if snap_summary.source_id != identity.source_id {
            return Err(CoreError::new(
                ErrorCode::InvalidPath,
                "所选版本快照不属于当前文档",
            )
            .with_operation_id(req.operation_id));
        }

        let lock = self.source_mutex(identity.source_id);
        let _guard = lock.lock().map_err(|_| {
            CoreError::new(ErrorCode::Internal, "source lock poisoned")
                .with_operation_id(req.operation_id)
        })?;

        let current_bytes = std::fs::read(&abs_path).map_err(|err| {
            CoreError::new(
                ErrorCode::SourceUnreadable,
                format!("读取当前文档内容失败: {err}"),
            )
            .with_operation_id(req.operation_id)
        })?;
        let current_rev = SourceRevision::from_bytes(&current_bytes);
        if let Some(expected) = &req.expected_revision
            && expected != &current_rev
        {
            return Err(CoreError::new(
                ErrorCode::RevisionConflict,
                "当前文档已被外部修改，请先刷新后再恢复历史版本",
            )
            .with_operation_id(req.operation_id)
            .with_recoverable(true));
        }

        let snapshot_bytes = std::fs::read(&canon_snap).map_err(|err| {
            CoreError::new(
                ErrorCode::SourceUnreadable,
                format!("读取版本快照失败: {err}"),
            )
            .with_operation_id(req.operation_id)
        })?;
        let decoded = decode_utf8_document(&snapshot_bytes)
            .map_err(|err| err.with_operation_id(req.operation_id))?;
        let new_rev = SourceRevision::from_bytes(&snapshot_bytes);

        let backup_snapshot_id = if current_rev != new_rev {
            self.capture_document_snapshot_internal(
                &vault.root_path,
                req.vault_id,
                identity.source_id,
                &rel,
                &current_rev,
                &current_bytes,
                "before_restore",
                false,
            )
            .ok()
            .flatten()
            .map(|s| s.snapshot_id)
        } else {
            None
        };

        if current_rev != new_rev {
            let parent = abs_path.parent().ok_or_else(|| {
                CoreError::new(ErrorCode::InvalidPath, "目标文件缺少父目录")
                    .with_operation_id(req.operation_id)
            })?;
            let tmp_path = parent.join(format!(".weftleaf-restore-{}.tmp", req.operation_id));
            let bak_path = parent.join(format!(".weftleaf-restore-{}.bak", req.operation_id));
            if let Err(err) = write_and_sync(&tmp_path, &snapshot_bytes) {
                let _ = std::fs::remove_file(&tmp_path);
                return Err(err
                    .with_operation_id(req.operation_id)
                    .with_recoverable(true));
            }
            if let Err(err) = replace_existing_file_with_backup(
                &abs_path,
                &tmp_path,
                &bak_path,
                req.operation_id,
            ) {
                let _ = std::fs::remove_file(&tmp_path);
                return Err(err);
            }
            match ReplacementBackup::read(&bak_path) {
                Ok((backup, _)) => {
                    let _ = backup.remove();
                }
                Err(_) => {
                    let _ = std::fs::remove_file(&bak_path);
                }
            }
            let _ = self
                .state_db
                .update_source_revision(identity.source_id, &new_rev);
            let _ = self.state_db.resolve_drafts_for_source(identity.source_id);
        }

        info!(
            vault_id = %req.vault_id,
            relative_path = %rel,
            snapshot_id = %req.snapshot_id,
            "restored document snapshot"
        );
        Ok(RestoreDocumentSnapshotResponse {
            source_id: identity.source_id,
            relative_path: rel,
            new_revision: new_rev,
            restored_content: decoded.editor_text,
            backup_snapshot_id,
        })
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

    fn resolve_recoveries(
        &self,
        vault_id: VaultId,
        recovery_id: Option<&str>,
    ) -> Result<usize, CoreError> {
        let _ = self.state_db.get_vault(vault_id)?;
        self.state_db.resolve_recoveries(vault_id, recovery_id)
    }

    fn read_local_image(
        &self,
        vault_id: VaultId,
        from_relative_path: &str,
        raw_target: &str,
    ) -> Result<LocalImageAsset, CoreError> {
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

        let meta = std::fs::metadata(&abs_path).map_err(|err| {
            CoreError::new(
                ErrorCode::SourceUnreadable,
                format!("cannot inspect local image: {err}"),
            )
        })?;
        if meta.len() > MAX_PREVIEW_IMAGE_BYTES {
            return Err(CoreError::new(
                ErrorCode::TooLarge,
                format!(
                    "image size ({} bytes) exceeds {} byte preview cap",
                    meta.len(),
                    MAX_PREVIEW_IMAGE_BYTES
                ),
            ));
        }

        let bytes = std::fs::read(&abs_path).map_err(|err| {
            CoreError::new(
                ErrorCode::SourceUnreadable,
                format!("failed to read local image: {err}"),
            )
        })?;
        let rel_display = abs_path
            .strip_prefix(&vault.root_path)
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| candidate_rel);
        let format =
            detect_image_format_from_bytes_and_path(&bytes, &rel_display).ok_or_else(|| {
                CoreError::new(
                    ErrorCode::UnsupportedEncoding,
                    "attachment is not a supported preview image format",
                )
            })?;
        let dims = inspect_image_dimensions(format, &bytes);
        if let Err(reason) = validate_image_dimensions(dims) {
            return Err(CoreError::new(ErrorCode::TooLarge, reason));
        }
        let revision = SourceRevision::from_bytes(&bytes);

        Ok(LocalImageAsset {
            relative_path: rel_display,
            revision,
            format,
            bytes,
        })
    }

    fn save_local_image(&self, req: SaveLocalImageRequest) -> Result<SavedLocalImage, CoreError> {
        let vault = self.state_db.get_vault(req.vault_id)?;
        if req.bytes.is_empty() {
            return Err(CoreError::new(ErrorCode::InvalidPath, "粘贴的图片内容为空"));
        }
        if req.bytes.len() as u64 > MAX_PREVIEW_IMAGE_BYTES {
            return Err(CoreError::new(
                ErrorCode::TooLarge,
                format!(
                    "粘贴的图片体积（{}）超过 {} 上限",
                    format_file_size(req.bytes.len() as u64),
                    format_file_size(MAX_PREVIEW_IMAGE_BYTES),
                ),
            ));
        }

        let allow_svg = req.format_hint == Some(LocalImageFormat::Svg)
            || req
                .suggested_name
                .as_deref()
                .and_then(extension_lower)
                .as_deref()
                == Some("svg");
        let format = detect_image_format_strict(&req.bytes, allow_svg).ok_or_else(|| {
            CoreError::new(
                ErrorCode::UnsupportedEncoding,
                "不支持的图片格式或图片数据已损坏",
            )
        })?;
        let dims = inspect_image_dimensions(format, &req.bytes);
        if let Err(reason) = validate_image_dimensions(dims) {
            return Err(CoreError::new(ErrorCode::TooLarge, reason));
        }

        let clean_from = validate_relative_path(&req.from_relative_path, false)?;
        let parent_dir = clean_from
            .rsplit_once('/')
            .map(|(dir, _)| dir)
            .unwrap_or("");
        let assets_dir_rel = if parent_dir.is_empty() {
            "assets".to_string()
        } else {
            format!("{parent_dir}/assets")
        };

        let assets_dir_abs = resolve_within_vault(&vault.root_path, &assets_dir_rel, false)?;
        if assets_dir_abs.exists() {
            if !assets_dir_abs.is_dir() {
                return Err(CoreError::new(
                    ErrorCode::InvalidPath,
                    format!("无法创建图片目录：同路径已存在非目录文件 `{assets_dir_rel}`"),
                ));
            }
        } else {
            std::fs::create_dir_all(&assets_dir_abs).map_err(|err| {
                CoreError::new(
                    ErrorCode::PermissionDenied,
                    format!("无法创建图片目录 `{assets_dir_rel}`: {err}"),
                )
            })?;
        }
        let verified_assets_dir = resolve_within_vault(&vault.root_path, &assets_dir_rel, true)?;
        if !verified_assets_dir.is_dir() {
            return Err(CoreError::new(
                ErrorCode::InvalidPath,
                format!("图片保存目标 `{assets_dir_rel}` 不是有效目录"),
            ));
        }

        let stem = sanitize_pasted_image_stem(req.suggested_name.as_deref())
            .unwrap_or_else(|| format_utc_timestamp_for_filename(SystemTime::now()));
        let ext = format.extension();
        let revision = SourceRevision::from_bytes(&req.bytes);
        let rev_hex = revision.as_str().trim_start_matches("b3:");
        let short_hash = &rev_hex[..rev_hex.len().min(8)];

        const MAX_COLLISION_ATTEMPTS: u32 = 1000;
        let mut created: Option<(String, String)> = None;
        for attempt in 0..=MAX_COLLISION_ATTEMPTS {
            let file_name = match attempt {
                0 => format!("{stem}.{ext}"),
                1..=999 => format!("{stem}-{attempt}.{ext}"),
                _ => {
                    let unique = &uuid::Uuid::new_v4().simple().to_string()[..6];
                    format!("{stem}-{short_hash}-{unique}.{ext}")
                }
            };
            let candidate_rel =
                validate_relative_path(&format!("{assets_dir_rel}/{file_name}"), false)?;
            let candidate_abs = resolve_within_vault(&vault.root_path, &candidate_rel, false)?;

            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&candidate_abs)
            {
                Ok(mut file) => {
                    if let Err(err) = file.write_all(&req.bytes).and_then(|()| file.sync_all()) {
                        drop(file);
                        let _ = std::fs::remove_file(&candidate_abs);
                        return Err(CoreError::new(
                            ErrorCode::Internal,
                            format!("写入图片文件失败: {err}"),
                        ));
                    }
                    created = Some((candidate_rel, file_name));
                    break;
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => {
                    return Err(CoreError::new(
                        ErrorCode::PermissionDenied,
                        format!("无法创建图片文件 `{candidate_rel}`: {err}"),
                    ));
                }
            }
        }

        let (vault_relative_path, file_name) = created.ok_or_else(|| {
            CoreError::new(
                ErrorCode::Internal,
                "多次尝试后仍无法为粘贴图片分配唯一文件名",
            )
        })?;
        let markdown_relative_path = format!("assets/{file_name}");
        info!(
            vault_id = %req.vault_id,
            vault_relative_path = %vault_relative_path,
            byte_len = req.bytes.len(),
            "saved pasted local image"
        );

        Ok(SavedLocalImage {
            vault_relative_path,
            markdown_relative_path,
            format,
            revision,
            byte_len: req.bytes.len() as u64,
        })
    }

    fn import_files(&self, req: ImportFilesRequest) -> Result<ImportFilesResponse, CoreError> {
        let vault = self.state_db.get_vault(req.vault_id)?;
        if req.source_paths.is_empty() {
            return Err(CoreError::new(
                ErrorCode::InvalidPath,
                "没有可导入的文件或文件夹",
            ));
        }
        if req.source_paths.len() > MAX_IMPORT_SOURCES {
            return Err(CoreError::new(
                ErrorCode::TooLarge,
                format!("单次最多拖入 {MAX_IMPORT_SOURCES} 个顶层项目"),
            ));
        }

        let target_dir_rel = validate_relative_path(&req.target_relative_dir, true)?;
        let target_dir_abs = resolve_within_vault(&vault.root_path, &target_dir_rel, true)?;
        if !target_dir_abs.is_dir() {
            return Err(CoreError::new(
                ErrorCode::InvalidPath,
                format!(
                    "导入目标不是有效目录：{}",
                    if target_dir_rel.is_empty() {
                        "/"
                    } else {
                        &target_dir_rel
                    }
                ),
            ));
        }

        let mut ctx = ImportExecution {
            vault_root: &vault.root_path,
            imported: Vec::new(),
            created_dirs: Vec::new(),
            skipped: Vec::new(),
            total_bytes: 0,
            seen_sources: HashSet::new(),
        };

        for raw_src in &req.source_paths {
            let trimmed = raw_src.trim();
            if trimmed.is_empty() {
                continue;
            }
            let src_path = PathBuf::from(trimmed);
            let display_name = import_display_name(&src_path);
            let meta = match std::fs::symlink_metadata(&src_path) {
                Ok(meta) => meta,
                Err(err) => {
                    ctx.skipped.push(SkippedImportEntry {
                        source_name: display_name,
                        reason: format!("无法访问源文件：{err}"),
                    });
                    continue;
                }
            };
            if is_reparse_or_symlink(&meta) {
                ctx.skipped.push(SkippedImportEntry {
                    source_name: display_name,
                    reason: "安全起见已跳过符号链接或联接点".to_string(),
                });
                continue;
            }
            let canon = match std::fs::canonicalize(&src_path) {
                Ok(p) => strip_verbatim_prefix(p),
                Err(err) => {
                    ctx.skipped.push(SkippedImportEntry {
                        source_name: display_name,
                        reason: format!("无法解析源路径：{err}"),
                    });
                    continue;
                }
            };
            let dedup_key = canonical_dedup_key(&canon);
            if !ctx.seen_sources.insert(dedup_key) {
                continue;
            }

            if meta.is_dir() {
                ctx.import_dir_recursive(&canon, &target_dir_rel, &target_dir_abs, 0);
            } else if meta.is_file() {
                ctx.import_single_file(&canon, meta.len(), &target_dir_rel, &target_dir_abs);
            } else {
                ctx.skipped.push(SkippedImportEntry {
                    source_name: display_name,
                    reason: "仅支持导入普通文件或文件夹".to_string(),
                });
            }
        }

        info!(
            vault_id = %req.vault_id,
            target_dir = %target_dir_rel,
            imported_count = ctx.imported.len(),
            created_dirs = ctx.created_dirs.len(),
            skipped_count = ctx.skipped.len(),
            total_bytes = ctx.total_bytes,
            "completed external drag-and-drop import"
        );

        Ok(ImportFilesResponse {
            vault_id: req.vault_id,
            target_relative_dir: target_dir_rel,
            imported: ctx.imported,
            created_dirs: ctx.created_dirs,
            skipped: ctx.skipped,
        })
    }

    fn open_file_preview(
        &self,
        vault_id: VaultId,
        relative_path: &str,
    ) -> Result<OpenedFilePreview, CoreError> {
        let vault = self.state_db.get_vault(vault_id)?;
        let normalized = validate_relative_path(relative_path, false)?;
        let abs_path = resolve_within_vault(&vault.root_path, &normalized, true)?;
        Self::preview_abs_file(vault_id, normalized, &abs_path, true)
    }

    fn load_user_config(&self) -> Result<ConfigLoadOutcome, CoreError> {
        config_store::load_config(&self.config_path)
    }

    fn save_user_config(&self, config: &UserConfig) -> Result<(), CoreError> {
        config_store::save_config(&self.config_path, config)
    }
}

impl LocalVaultStorage {
    /// Safely opens a read-only preview for a conflict copy or recovery draft stored under
    /// `<vault>/.weftleaf/recovery/`, validating both `recovery_id` membership and path containment.
    pub fn open_recovery_preview(
        &self,
        vault_id: VaultId,
        recovery_id: &str,
    ) -> Result<OpenedFilePreview, CoreError> {
        let vault = self.state_db.get_vault(vault_id)?;
        let recoveries = self.state_db.list_unresolved_recoveries(vault_id)?;
        let rec = recoveries
            .into_iter()
            .find(|r| r.recovery_id == recovery_id)
            .ok_or_else(|| {
                CoreError::new(
                    ErrorCode::NotFound,
                    format!("recovery record `{recovery_id}` not found"),
                )
            })?;

        let recovery_root = vault.root_path.join(VAULT_MARKER_DIR).join("recovery");
        let canonical_root = std::fs::canonicalize(&recovery_root).map_err(|err| {
            CoreError::new(
                ErrorCode::NotFound,
                format!("recovery directory unavailable: {err}"),
            )
        })?;
        let candidate = PathBuf::from(&rec.recovery_path);
        let canonical_file = std::fs::canonicalize(&candidate).map_err(|err| {
            CoreError::new(
                ErrorCode::NotFound,
                format!("recovery file unavailable: {err}"),
            )
        })?;
        if !canonical_file.starts_with(&canonical_root) {
            return Err(CoreError::new(
                ErrorCode::PermissionDenied,
                "recovery file path escapes vault recovery directory",
            ));
        }
        let file_name = canonical_file
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| format!("{recovery_id}.md"));
        let display_rel = format!(".weftleaf/recovery/{file_name}");
        Self::preview_abs_file(vault_id, display_rel, &canonical_file, false)
    }

    /// Inspects evictable local sync cache size versus first-class Vault attachment originals,
    /// identifying duplicate content groups and Markdown/Canvas-unreferenced attachments without ever
    /// modifying or auto-deleting user files.
    pub fn inspect_attachment_governance(
        &self,
        vault_id: VaultId,
        evictable_cache_dirs: &[PathBuf],
    ) -> Result<weftleaf_core::AttachmentGovernanceReport, CoreError> {
        self.inspect_attachment_governance_with_query(
            vault_id,
            &AttachmentGovernanceQuery {
                evictable_cache_dirs: evictable_cache_dirs.to_vec(),
                ..AttachmentGovernanceQuery::default()
            },
        )
    }

    /// Cross-platform shared attachment space governance analyzer (`CLOUD_SYNC_SPEC` §01.4, §07.3).
    ///
    /// Shared by Desktop (`weftleafd`), CLI, and Mobile (`weftleaf-mobile-core`):
    /// - Strictly separates `evictable_cache_dirs` from first-class Vault originals.
    /// - Detects attachment references in BOTH Markdown (`.md`) and JSON Canvas (`.canvas`) files.
    /// - Optionally merges `remote_only_attachments` (mobile 0 B lazy `MetadataOnly` sync objects)
    ///   using their synced BLAKE3 hashes and byte lengths without downloading a single byte.
    /// - Computes vault-wide summary totals BEFORE applying `query.filter`, `query.sort`, and `query.limit`.
    pub fn inspect_attachment_governance_with_query(
        &self,
        vault_id: VaultId,
        query: &AttachmentGovernanceQuery,
    ) -> Result<weftleaf_core::AttachmentGovernanceReport, CoreError> {
        use std::collections::{HashMap, HashSet};
        use std::sync::atomic::AtomicBool;
        use weftleaf_core::{
            AttachmentGovernanceEntry, AttachmentGovernanceReport, CanvasDocument, CanvasNodeKind,
            MAX_ATTACHMENT_GOVERNANCE_ENTRIES, attachment_entry_matches_filter,
            compute_path_fold_key, sort_attachment_governance_entries,
        };

        let vault = self.state_db.get_vault(vault_id)?;
        let cancel = AtomicBool::new(false);
        let scan = crate::vault_scanner::scan_vault_files(
            &vault.root_path,
            Some(vault_id),
            crate::vault_scanner::VaultScanScope::AllSyncable,
            &cancel,
        )?;

        let mut evictable_cache_bytes = 0u64;
        let mut evictable_cache_files = 0usize;
        for dir in &query.evictable_cache_dirs {
            let (bytes, files) = measure_dir_files(dir);
            evictable_cache_bytes = evictable_cache_bytes.saturating_add(bytes);
            evictable_cache_files = evictable_cache_files.saturating_add(files);
        }

        // Collect normalized target paths and basenames referenced by all Markdown and Canvas files.
        let mut exact_ref_counts: HashMap<String, usize> = HashMap::new();
        let mut basename_ref_counts: HashMap<String, usize> = HashMap::new();
        for entry in &scan.files {
            if !matches!(
                entry.kind,
                crate::vault_scanner::VaultFileKind::Markdown
                    | crate::vault_scanner::VaultFileKind::Canvas
            ) {
                continue;
            }
            let Ok(abs) = resolve_within_vault(&vault.root_path, &entry.relative_path, true) else {
                continue;
            };
            let Ok(text) = std::fs::read_to_string(&abs) else {
                continue;
            };
            let note_dir = entry
                .relative_path
                .rsplit_once('/')
                .map(|(d, _)| d)
                .unwrap_or("");
            let mut doc_exact: HashSet<String> = HashSet::new();
            let mut doc_base: HashSet<String> = HashSet::new();

            let raw_targets: Vec<String> = match entry.kind {
                crate::vault_scanner::VaultFileKind::Markdown => {
                    extract_attachment_reference_targets(&text)
                }
                crate::vault_scanner::VaultFileKind::Canvas => {
                    let mut targets = Vec::new();
                    if let Ok(canvas) = CanvasDocument::parse(&text) {
                        for node in &canvas.nodes {
                            match &node.kind {
                                CanvasNodeKind::File { file, .. } => {
                                    if !file.trim().is_empty() {
                                        targets.push(file.clone());
                                    }
                                }
                                CanvasNodeKind::Text { text } => {
                                    targets.extend(extract_attachment_reference_targets(text));
                                }
                                _ => {}
                            }
                        }
                    }
                    targets
                }
                crate::vault_scanner::VaultFileKind::Attachment => Vec::new(),
            };

            for raw_target in raw_targets {
                let decoded = decode_percent_basic(raw_target.trim());
                let trimmed = decoded
                    .split('#')
                    .next()
                    .unwrap_or("")
                    .split('?')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .replace('\\', "/");
                if trimmed.is_empty()
                    || trimmed.starts_with("http://")
                    || trimmed.starts_with("https://")
                    || trimmed.starts_with("data:")
                    || trimmed.starts_with("mailto:")
                {
                    continue;
                }
                let resolved = resolve_markdown_relative_ref(note_dir, &trimmed);
                if !resolved.is_empty() {
                    doc_exact.insert(resolved.to_ascii_lowercase());
                }
                if let Some(base) = trimmed.rsplit('/').next()
                    && !base.is_empty()
                {
                    doc_base.insert(base.to_ascii_lowercase());
                }
            }
            for exact in doc_exact {
                *exact_ref_counts.entry(exact).or_insert(0) += 1;
            }
            for base in doc_base {
                *basename_ref_counts.entry(base).or_insert(0) += 1;
            }
        }

        struct RawAtt {
            source_id: Option<SourceId>,
            relative_path: String,
            size_bytes: u64,
            blake3_hash: String,
            modified_unix_ms: Option<i64>,
            referenced_by_count: usize,
            materialized_locally: bool,
        }

        let mut attachments = Vec::new();
        let mut seen_fold_paths: HashSet<String> = HashSet::new();
        let mut hash_groups: HashMap<String, (usize, u64)> = HashMap::new();
        let mut vault_attachment_bytes = 0u64;
        let mut vault_attachment_count = 0usize;

        for entry in &scan.files {
            if entry.kind != crate::vault_scanner::VaultFileKind::Attachment {
                continue;
            }
            let Ok(abs) = resolve_within_vault(&vault.root_path, &entry.relative_path, true) else {
                continue;
            };
            let Ok(meta) = std::fs::metadata(&abs) else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let size_bytes = meta.len();
            let modified_unix_ms = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis().min(i64::MAX as u128) as i64);
            let Ok(hash) = stream_blake3_file(&abs) else {
                continue;
            };
            let source_id = self
                .state_db
                .find_source_identity_by_path(vault_id, &entry.relative_path)
                .ok()
                .flatten()
                .map(|id| id.source_id);
            let lower_rel = entry.relative_path.to_ascii_lowercase();
            let lower_base = entry
                .relative_path
                .rsplit('/')
                .next()
                .unwrap_or(&entry.relative_path)
                .to_ascii_lowercase();
            let exact_refs = exact_ref_counts.get(&lower_rel).copied().unwrap_or(0);
            let base_refs = basename_ref_counts.get(&lower_base).copied().unwrap_or(0);
            let referenced_by_count = exact_refs.max(base_refs);

            seen_fold_paths.insert(compute_path_fold_key(&entry.relative_path));
            vault_attachment_bytes = vault_attachment_bytes.saturating_add(size_bytes);
            vault_attachment_count += 1;
            let group = hash_groups.entry(hash.clone()).or_insert((0, size_bytes));
            group.0 += 1;
            attachments.push(RawAtt {
                source_id,
                relative_path: entry.relative_path.clone(),
                size_bytes,
                blake3_hash: hash,
                modified_unix_ms,
                referenced_by_count,
                materialized_locally: true,
            });
        }

        // Merge remote-only lazy attachment metadata (0 B downloaded) when supplied (e.g. mobile).
        let mut remote_only_attachment_count = 0usize;
        let mut remote_only_attachment_bytes = 0u64;
        for remote in &query.remote_only_attachments {
            let fold = compute_path_fold_key(&remote.relative_path);
            if !seen_fold_paths.insert(fold) {
                continue;
            }
            let lower_rel = remote.relative_path.to_ascii_lowercase();
            let lower_base = remote
                .relative_path
                .rsplit('/')
                .next()
                .unwrap_or(&remote.relative_path)
                .to_ascii_lowercase();
            let exact_refs = exact_ref_counts.get(&lower_rel).copied().unwrap_or(0);
            let base_refs = basename_ref_counts.get(&lower_base).copied().unwrap_or(0);
            let referenced_by_count = exact_refs.max(base_refs);

            remote_only_attachment_count += 1;
            remote_only_attachment_bytes =
                remote_only_attachment_bytes.saturating_add(remote.size_bytes);
            let group = hash_groups
                .entry(remote.blake3_hash.clone())
                .or_insert((0, remote.size_bytes));
            group.0 += 1;
            attachments.push(RawAtt {
                source_id: Some(remote.source_id),
                relative_path: remote.relative_path.clone(),
                size_bytes: remote.size_bytes,
                blake3_hash: remote.blake3_hash.clone(),
                modified_unix_ms: remote.modified_unix_ms,
                referenced_by_count,
                materialized_locally: false,
            });
        }

        let mut duplicate_reclaimable_bytes = 0u64;
        let mut duplicate_attachment_count = 0usize;
        for (count, size) in hash_groups.values() {
            if *count > 1 {
                duplicate_attachment_count += *count;
                duplicate_reclaimable_bytes = duplicate_reclaimable_bytes
                    .saturating_add((*count as u64 - 1).saturating_mul(*size));
            }
        }

        let mut unreferenced_attachment_count = 0usize;
        let mut unreferenced_attachment_bytes = 0u64;
        let total_analyzed_attachments = attachments.len();
        let mut entries: Vec<AttachmentGovernanceEntry> = attachments
            .into_iter()
            .filter_map(|a| {
                if a.referenced_by_count == 0 {
                    unreferenced_attachment_count += 1;
                    unreferenced_attachment_bytes =
                        unreferenced_attachment_bytes.saturating_add(a.size_bytes);
                }
                let group_size = hash_groups.get(&a.blake3_hash).map_or(1, |(c, _)| *c);
                let entry = AttachmentGovernanceEntry {
                    source_id: a.source_id,
                    relative_path: a.relative_path,
                    size_bytes: a.size_bytes,
                    blake3_hash: a.blake3_hash,
                    modified_unix_ms: a.modified_unix_ms,
                    referenced_by_count: a.referenced_by_count,
                    duplicate_group_size: group_size,
                    materialized_locally: a.materialized_locally,
                };
                attachment_entry_matches_filter(&entry, query.filter).then_some(entry)
            })
            .collect();

        sort_attachment_governance_entries(&mut entries, query.sort);
        let cap = query
            .limit
            .unwrap_or(MAX_ATTACHMENT_GOVERNANCE_ENTRIES)
            .clamp(1, MAX_ATTACHMENT_GOVERNANCE_ENTRIES);
        let truncated = entries.len() > cap;
        if truncated {
            entries.truncate(cap);
        }

        Ok(AttachmentGovernanceReport {
            vault_id,
            evictable_cache_bytes,
            evictable_cache_files,
            vault_attachment_bytes,
            vault_attachment_count,
            remote_only_attachment_count,
            remote_only_attachment_bytes,
            total_analyzed_attachments,
            duplicate_reclaimable_bytes,
            duplicate_attachment_count,
            unreferenced_attachment_count,
            unreferenced_attachment_bytes,
            filter_applied: query.filter,
            entries,
            truncated,
        })
    }

    /// Removes only evictable local sync cache files under the supplied profile cache directories.
    /// NEVER touches Vault originals, `sync-bases`, or active outbox staging snapshots.
    pub fn clear_evictable_cache_dirs(
        vault_id: VaultId,
        evictable_cache_dirs: &[PathBuf],
    ) -> Result<weftleaf_core::ClearSyncCacheResponse, CoreError> {
        let mut freed_bytes = 0u64;
        let mut removed_files = 0usize;
        for dir in evictable_cache_dirs {
            let (bytes, files) = clear_dir_files_only(dir);
            freed_bytes = freed_bytes.saturating_add(bytes);
            removed_files = removed_files.saturating_add(files);
        }
        Ok(weftleaf_core::ClearSyncCacheResponse {
            vault_id,
            freed_bytes,
            removed_files,
        })
    }

    fn preview_abs_file(
        vault_id: VaultId,
        normalized: String,
        abs_path: &Path,
        allow_editor_open: bool,
    ) -> Result<OpenedFilePreview, CoreError> {
        let meta = std::fs::metadata(abs_path).map_err(|err| {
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

        let size_bytes = meta.len();
        let modified_unix_ms = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis().min(i64::MAX as u128) as i64);
        let canonical_path = abs_path.to_string_lossy().into_owned();
        let allow_system_open = can_open_with_system(&normalized);
        let mut category = FilePreviewCategory::from_path(&normalized);
        let mut mime_hint = mime_hint_for_path(&normalized);

        let header = read_file_prefix(abs_path, 64 * 1024)?;
        let sniffed_image = detect_image_format_from_bytes_and_path(&header, &normalized);

        // 1. Images (including SVG and magic-byte detected raster images)
        if let Some(img_fmt) = sniffed_image
            && matches!(
                category,
                FilePreviewCategory::Image | FilePreviewCategory::Svg | FilePreviewCategory::Binary
            )
        {
            if img_fmt == LocalImageFormat::Svg {
                category = FilePreviewCategory::Svg;
                mime_hint = "image/svg+xml".to_string();
            } else {
                category = FilePreviewCategory::Image;
                mime_hint = image_format_mime(img_fmt).to_string();
            }

            if size_bytes > MAX_PREVIEW_IMAGE_BYTES {
                let dims = inspect_image_dimensions(img_fmt, &header);
                let revision = compute_optional_revision(abs_path, size_bytes)?;
                return Ok(OpenedFilePreview {
                    vault_id,
                    relative_path: normalized,
                    canonical_path,
                    revision,
                    size_bytes,
                    modified_unix_ms,
                    category,
                    mime_hint,
                    allow_system_open,
                    content: FilePreviewContent::Unsupported {
                        format_label: format!("{} 图片", img_fmt.label()),
                        reason: format!(
                            "图片体积 {} 超过内置预览上限（{}），可使用系统默认应用打开查看",
                            format_file_size(size_bytes),
                            format_file_size(MAX_PREVIEW_IMAGE_BYTES)
                        ),
                        detail: None,
                        dimensions: dims,
                    },
                });
            }

            let bytes = std::fs::read(abs_path).map_err(|err| {
                CoreError::new(
                    ErrorCode::SourceUnreadable,
                    format!("failed to read image bytes: {err}"),
                )
            })?;
            let revision = Some(SourceRevision::from_bytes(&bytes));
            let actual_fmt =
                detect_image_format_from_bytes_and_path(&bytes, &normalized).unwrap_or(img_fmt);
            let dims = inspect_image_dimensions(actual_fmt, &bytes);
            if let Err(reason) = validate_image_dimensions(dims) {
                return Ok(OpenedFilePreview {
                    vault_id,
                    relative_path: normalized,
                    canonical_path,
                    revision,
                    size_bytes,
                    modified_unix_ms,
                    category,
                    mime_hint,
                    allow_system_open,
                    content: FilePreviewContent::Unsupported {
                        format_label: format!("{} 图片", actual_fmt.label()),
                        reason,
                        detail: None,
                        dimensions: dims,
                    },
                });
            }

            let (svg_source, svg_truncated) = if actual_fmt == LocalImageFormat::Svg {
                let slice_len = bytes.len().min(MAX_PREVIEW_TEXT_SLICE_BYTES);
                let tail_cut = slice_len < bytes.len();
                match decode_preview_text_bytes(&bytes[..slice_len], tail_cut) {
                    Some((text, _, _)) => {
                        let (shown, _, _, lines_cut) =
                            truncate_preview_text(&text, MAX_PREVIEW_TEXT_LINES);
                        (Some(shown), tail_cut || lines_cut)
                    }
                    None => (None, false),
                }
            } else {
                (None, false)
            };

            return Ok(OpenedFilePreview {
                vault_id,
                relative_path: normalized,
                canonical_path,
                revision,
                size_bytes,
                modified_unix_ms,
                category,
                mime_hint,
                allow_system_open,
                content: FilePreviewContent::Image {
                    format: actual_fmt,
                    bytes,
                    dimensions: dims,
                    svg_source,
                    svg_truncated,
                },
            });
        }

        // 2. ZIP archive entry listing via bounded central directory seek (no decompression)
        if category == FilePreviewCategory::Archive
            && extension_lower(&normalized).as_deref() == Some("zip")
        {
            let revision = compute_optional_revision(abs_path, size_bytes)?;
            let content = match read_zip_preview_content(abs_path, size_bytes) {
                Ok(Some(archive)) => archive,
                Ok(None) | Err(_) => FilePreviewContent::Unsupported {
                    format_label: "ZIP 压缩归档".to_string(),
                    reason: "暂无法解析该压缩包目录（可能是分卷、加密目录或 ZIP64 格式），可使用系统默认应用打开"
                        .to_string(),
                    detail: None,
                    dimensions: None,
                },
            };
            return Ok(OpenedFilePreview {
                vault_id,
                relative_path: normalized,
                canonical_path,
                revision,
                size_bytes,
                modified_unix_ms,
                category,
                mime_hint,
                allow_system_open,
                content,
            });
        }

        // 3. Known binary / document / media / executable files: return clean metadata overview
        if matches!(
            category,
            FilePreviewCategory::Pdf
                | FilePreviewCategory::Office
                | FilePreviewCategory::Archive
                | FilePreviewCategory::Audio
                | FilePreviewCategory::Video
                | FilePreviewCategory::Database
                | FilePreviewCategory::Executable
        ) {
            let revision = compute_optional_revision(abs_path, size_bytes)?;
            let (format_label, reason, detail) = match category {
                FilePreviewCategory::Pdf => (
                    "PDF 文档".to_string(),
                    "当前版本暂不内置渲染 PDF 页面，可使用系统默认应用查看".to_string(),
                    inspect_pdf_version(&header),
                ),
                FilePreviewCategory::Office => (
                    office_format_label(&normalized).to_string(),
                    "当前版本暂不内置渲染办公文档，可使用系统默认应用打开".to_string(),
                    None,
                ),
                FilePreviewCategory::Archive => (
                    "压缩归档".to_string(),
                    "当前内置归档目录预览仅支持标准 ZIP 格式，其余格式可使用系统默认应用打开"
                        .to_string(),
                    None,
                ),
                FilePreviewCategory::Audio => (
                    "音频文件".to_string(),
                    "当前版本暂不内置音频播放，可使用系统默认播放器打开".to_string(),
                    None,
                ),
                FilePreviewCategory::Video => (
                    "视频文件".to_string(),
                    "当前版本暂不内置视频播放，可使用系统默认播放器打开".to_string(),
                    None,
                ),
                FilePreviewCategory::Database => (
                    "SQLite 数据库".to_string(),
                    "二进制数据库文件不支持文本预览，可在文件资源管理器中定位查看".to_string(),
                    header
                        .starts_with(b"SQLite format 3\0")
                        .then(|| "SQLite 3 数据库头校验通过".to_string()),
                ),
                FilePreviewCategory::Executable => (
                    "程序 / 脚本 / 库文件".to_string(),
                    "出于安全考虑，Weftleaf 不直接运行库内可执行程序或脚本；可在文件资源管理器中查看"
                        .to_string(),
                    None,
                ),
                _ => (
                    category.label().to_string(),
                    "该文件暂不支持内置预览".to_string(),
                    None,
                ),
            };
            return Ok(OpenedFilePreview {
                vault_id,
                relative_path: normalized,
                canonical_path,
                revision,
                size_bytes,
                modified_unix_ms,
                category,
                mime_hint,
                allow_system_open,
                content: FilePreviewContent::Unsupported {
                    format_label,
                    reason,
                    detail,
                    dimensions: None,
                },
            });
        }

        // 4. Text / CSV / JSON / TOML / YAML / Markup / Code / unknown-extension text sniffing
        let truncated_by_size = size_bytes > MAX_PREVIEW_TEXT_BYTES;
        let bytes = if truncated_by_size {
            read_file_prefix(abs_path, MAX_PREVIEW_TEXT_SLICE_BYTES)?
        } else {
            std::fs::read(abs_path).map_err(|err| {
                CoreError::new(
                    ErrorCode::SourceUnreadable,
                    format!("failed to read preview file bytes: {err}"),
                )
            })?
        };
        let revision = if truncated_by_size {
            compute_optional_revision(abs_path, size_bytes)?
        } else {
            Some(SourceRevision::from_bytes(&bytes))
        };

        if let Some((full_text, encoding_label, is_utf8)) =
            decode_preview_text_bytes(&bytes, truncated_by_size)
        {
            if category == FilePreviewCategory::Binary {
                category = FilePreviewCategory::PlainText;
                mime_hint = "text/plain".to_string();
            }

            let ext = extension_lower(&normalized);
            let mut formatted_text = None;
            let mut structured_summary = None;
            let mut parse_warning = None;
            let mut table = None;

            if category == FilePreviewCategory::Table {
                let delim = if ext.as_deref() == Some("tsv") {
                    '\t'
                } else {
                    ','
                };
                let parsed_table = parse_delimited_table(&full_text, delim);
                structured_summary = Some(format!(
                    "{} 表格 · {} 列 × {} 行{}",
                    if delim == '\t' { "TSV" } else { "CSV" },
                    parsed_table.column_count,
                    parsed_table.total_rows,
                    if parsed_table.truncated || truncated_by_size {
                        "（已截断展示）"
                    } else {
                        ""
                    }
                ));
                table = Some(parsed_table);
            } else if !truncated_by_size && size_bytes <= 512 * 1024 {
                if matches!(ext.as_deref(), Some("json" | "geojson")) {
                    match serde_json::from_str::<serde_json::Value>(&full_text) {
                        Ok(val) => {
                            structured_summary = Some(summarize_json_value(&val));
                            if let Ok(pretty) = serde_json::to_string_pretty(&val) {
                                let (shown_pretty, _, _, _) =
                                    truncate_preview_text(&pretty, MAX_PREVIEW_TEXT_LINES);
                                formatted_text = Some(shown_pretty);
                            }
                        }
                        Err(err) => {
                            parse_warning = Some(format!("JSON 格式校验未通过：{err}"));
                        }
                    }
                } else if ext.as_deref() == Some("toml") {
                    match toml::from_str::<toml::Value>(&full_text) {
                        Ok(val) => {
                            structured_summary = Some(summarize_toml_value(&val));
                        }
                        Err(err) => {
                            parse_warning = Some(format!("TOML 格式校验未通过：{}", err.message()));
                        }
                    }
                }
            }

            let (shown_text, line_count, total_lines, lines_truncated) =
                truncate_preview_text(&full_text, MAX_PREVIEW_TEXT_LINES);
            let truncated = truncated_by_size || lines_truncated;
            let can_open_in_editor = allow_editor_open
                && is_utf8
                && !truncated_by_size
                && size_bytes <= FULL_INTERACTIVE_MAX_BYTES;

            return Ok(OpenedFilePreview {
                vault_id,
                relative_path: normalized.clone(),
                canonical_path,
                revision,
                size_bytes,
                modified_unix_ms,
                category,
                mime_hint,
                allow_system_open,
                content: FilePreviewContent::Text {
                    language_label: language_label_for_path(&normalized),
                    text: shown_text,
                    encoding_label: encoding_label.to_string(),
                    line_count,
                    total_lines,
                    truncated,
                    can_open_in_editor,
                    formatted_text,
                    structured_summary,
                    parse_warning,
                    table,
                },
            });
        }

        // Fallback: binary / non-UTF-8 file (never errors with scary red banner!)
        Ok(OpenedFilePreview {
            vault_id,
            relative_path: normalized,
            canonical_path,
            revision,
            size_bytes,
            modified_unix_ms,
            category: if category == FilePreviewCategory::Image {
                FilePreviewCategory::Binary
            } else {
                category
            },
            mime_hint,
            allow_system_open,
            content: FilePreviewContent::Unsupported {
                format_label: category.label().to_string(),
                reason: "该文件为非 UTF-8 编码或二进制内容，当前仅提供只读元信息展示，绝不有损改写原文件"
                    .to_string(),
                detail: None,
                dimensions: None,
            },
        })
    }
}

fn stream_blake3_file(path: &Path) -> Result<String, std::io::Error> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("b3:{}", hasher.finalize().to_hex()))
}

fn measure_dir_files(dir: &Path) -> (u64, usize) {
    let mut bytes = 0u64;
    let mut files = 0usize;
    let Ok(rd) = std::fs::read_dir(dir) else {
        return (0, 0);
    };
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let p = entry.path();
        if ft.is_dir() {
            let (b, f) = measure_dir_files(&p);
            bytes = bytes.saturating_add(b);
            files = files.saturating_add(f);
        } else if ft.is_file()
            && let Ok(meta) = entry.metadata()
        {
            bytes = bytes.saturating_add(meta.len());
            files += 1;
        }
    }
    (bytes, files)
}

fn clear_dir_files_only(dir: &Path) -> (u64, usize) {
    let mut bytes = 0u64;
    let mut files = 0usize;
    let Ok(rd) = std::fs::read_dir(dir) else {
        return (0, 0);
    };
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let p = entry.path();
        if ft.is_dir() {
            let (b, f) = clear_dir_files_only(&p);
            bytes = bytes.saturating_add(b);
            files = files.saturating_add(f);
            let _ = std::fs::remove_dir(&p);
        } else if ft.is_file() {
            let len = entry.metadata().map(|m| m.len()).unwrap_or(0);
            if std::fs::remove_file(&p).is_ok() {
                bytes = bytes.saturating_add(len);
                files += 1;
            }
        }
    }
    (bytes, files)
}

fn extract_attachment_reference_targets(markdown: &str) -> Vec<String> {
    let mut targets = Vec::new();
    let bytes = markdown.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        // Wikilinks & embeds: [[target]] or [[target|alias]]
        if i + 1 < bytes.len()
            && bytes[i] == b'['
            && bytes[i + 1] == b'['
            && let Some(end_rel) = markdown[i + 2..].find("]]")
        {
            let inner = &markdown[i + 2..i + 2 + end_rel];
            let target = inner.split('|').next().unwrap_or("").trim();
            if !target.is_empty() {
                targets.push(target.to_string());
            }
            i += 4 + end_rel;
            continue;
        }
        // Markdown links/images: ](target) or ](<target>)
        if i + 1 < bytes.len() && bytes[i] == b']' && bytes[i + 1] == b'(' {
            let rest = &markdown[i + 2..];
            if let Some(stripped) = rest.strip_prefix('<')
                && let Some(end_angle) = stripped.find('>')
            {
                let target = stripped[..end_angle].trim();
                if !target.is_empty() {
                    targets.push(target.to_string());
                }
                i += 3 + end_angle;
                continue;
            }
            if let Some(end_paren) = rest.find(')') {
                let raw = rest[..end_paren].trim();
                let target = raw
                    .split_once(char::is_whitespace)
                    .map(|(t, _)| t)
                    .unwrap_or(raw);
                if !target.is_empty() {
                    targets.push(target.to_string());
                }
                i += 3 + end_paren;
                continue;
            }
        }
        i += 1;
    }
    targets
}

fn decode_percent_basic(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((h << 4) | l);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| input.to_string())
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn resolve_markdown_relative_ref(note_dir: &str, raw: &str) -> String {
    let mut stack: Vec<&str> = Vec::new();
    if !raw.starts_with('/') && !note_dir.is_empty() {
        for seg in note_dir.split('/').filter(|s| !s.is_empty()) {
            stack.push(seg);
        }
    }
    for seg in raw.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop();
            }
            other => stack.push(other),
        }
    }
    stack.join("/")
}

pub(crate) fn write_and_sync(path: &Path, bytes: &[u8]) -> Result<(), CoreError> {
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

fn read_first_h1_bounded(path: &Path) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let mut buf = vec![0u8; 4096];
    let n = file.read(&mut buf).ok()?;
    buf.truncate(n);
    let text = String::from_utf8_lossy(&buf);
    extract_memory_header(&text).h1_title
}

fn read_document_bytes(reader: impl Read) -> Result<Vec<u8>, CoreError> {
    let mut bytes = Vec::new();
    reader
        .take(READ_ONLY_HARD_MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| {
            CoreError::new(
                ErrorCode::SourceUnreadable,
                format!("failed to read document bytes: {err}"),
            )
        })?;
    Ok(bytes)
}

fn paths_equal(a: &Path, b: &Path) -> bool {
    path_is_within_root(a, b) && path_is_within_root(b, a)
}

fn canonical_dedup_key(path: &Path) -> String {
    let s = path.to_string_lossy();
    if cfg!(windows) {
        s.to_ascii_lowercase()
    } else {
        s.into_owned()
    }
}

fn import_display_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

fn is_reserved_internal_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower == ".weftleaf" || lower == ".git"
}

fn join_relative(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

fn candidate_collision_filename(original: &str, attempt: u32) -> String {
    if attempt == 0 {
        return original.to_string();
    }
    match split_filename_stem_ext(original) {
        Some((stem, ext)) => format!("{stem}-{attempt}{ext}"),
        None => format!("{original}-{attempt}"),
    }
}

struct ImportExecution<'a> {
    vault_root: &'a Path,
    imported: Vec<ImportedFileEntry>,
    created_dirs: Vec<String>,
    skipped: Vec<SkippedImportEntry>,
    total_bytes: u64,
    seen_sources: HashSet<String>,
}

impl ImportExecution<'_> {
    fn import_single_file(
        &mut self,
        src_canon: &Path,
        announced_len: u64,
        dest_dir_rel: &str,
        dest_dir_abs: &Path,
    ) {
        let name = import_display_name(src_canon);
        if self.imported.len() >= MAX_IMPORT_TOTAL_FILES {
            self.skipped.push(SkippedImportEntry {
                source_name: name,
                reason: format!("已达到单次最多导入 {MAX_IMPORT_TOTAL_FILES} 个文件的上限"),
            });
            return;
        }
        if announced_len > MAX_IMPORT_FILE_BYTES {
            self.skipped.push(SkippedImportEntry {
                source_name: name,
                reason: format!(
                    "文件体积（{}）超过单文件 {} 上限",
                    format_file_size(announced_len),
                    format_file_size(MAX_IMPORT_FILE_BYTES),
                ),
            });
            return;
        }
        if self.total_bytes.saturating_add(announced_len) > MAX_IMPORT_TOTAL_BYTES {
            self.skipped.push(SkippedImportEntry {
                source_name: name,
                reason: format!(
                    "超过单次总大小 {} 上限",
                    format_file_size(MAX_IMPORT_TOTAL_BYTES)
                ),
            });
            return;
        }
        if src_canon
            .parent()
            .is_some_and(|parent| paths_equal(parent, dest_dir_abs))
        {
            self.skipped.push(SkippedImportEntry {
                source_name: name,
                reason: "文件已在目标目录中".to_string(),
            });
            return;
        }
        if is_reserved_internal_name(&name) {
            self.skipped.push(SkippedImportEntry {
                source_name: name,
                reason: "跳过内部保留名称".to_string(),
            });
            return;
        }

        let initial_rel = join_relative(dest_dir_rel, &name);
        if let Err(err) = validate_relative_path(&initial_rel, false) {
            self.skipped.push(SkippedImportEntry {
                source_name: name,
                reason: format!("文件名不符合规范：{}", err.message),
            });
            return;
        }

        let mut src_file = match File::open(src_canon) {
            Ok(file) => file,
            Err(err) => {
                self.skipped.push(SkippedImportEntry {
                    source_name: name,
                    reason: format!("无法读取源文件：{err}"),
                });
                return;
            }
        };

        const MAX_COLLISION_ATTEMPTS: u32 = 1000;
        let mut allocated: Option<(String, String, PathBuf, File, bool)> = None;
        for attempt in 0..=MAX_COLLISION_ATTEMPTS {
            let candidate_name = candidate_collision_filename(&name, attempt);
            let candidate_rel = match validate_relative_path(
                &join_relative(dest_dir_rel, &candidate_name),
                false,
            ) {
                Ok(rel) => rel,
                Err(err) => {
                    self.skipped.push(SkippedImportEntry {
                        source_name: name,
                        reason: format!("目标文件名无效：{}", err.message),
                    });
                    return;
                }
            };
            let candidate_abs = match resolve_within_vault(self.vault_root, &candidate_rel, false) {
                Ok(abs) => abs,
                Err(err) => {
                    self.skipped.push(SkippedImportEntry {
                        source_name: name,
                        reason: format!("目标路径校验失败：{}", err.message),
                    });
                    return;
                }
            };

            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&candidate_abs)
            {
                Ok(dest_file) => {
                    allocated = Some((
                        candidate_rel,
                        candidate_name,
                        candidate_abs,
                        dest_file,
                        attempt > 0,
                    ));
                    break;
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => {
                    self.skipped.push(SkippedImportEntry {
                        source_name: name,
                        reason: format!("无法创建目标文件：{err}"),
                    });
                    return;
                }
            }
        }

        let Some((dest_rel, final_name, dest_abs, mut dest_file, renamed)) = allocated else {
            self.skipped.push(SkippedImportEntry {
                source_name: name,
                reason: "多次尝试后仍无法分配唯一文件名".to_string(),
            });
            return;
        };

        let mut buf = [0u8; 64 * 1024];
        let mut written: u64 = 0;
        let copy_res: Result<(), String> = (|| {
            loop {
                let n = src_file
                    .read(&mut buf)
                    .map_err(|err| format!("读取源文件失败：{err}"))?;
                if n == 0 {
                    break;
                }
                let next_written = written.saturating_add(n as u64);
                if next_written > MAX_IMPORT_FILE_BYTES {
                    return Err(format!(
                        "文件体积超过单文件 {} 上限",
                        format_file_size(MAX_IMPORT_FILE_BYTES)
                    ));
                }
                if self.total_bytes.saturating_add(next_written) > MAX_IMPORT_TOTAL_BYTES {
                    return Err(format!(
                        "超过单次总大小 {} 上限",
                        format_file_size(MAX_IMPORT_TOTAL_BYTES)
                    ));
                }
                dest_file
                    .write_all(&buf[..n])
                    .map_err(|err| format!("写入目标文件失败：{err}"))?;
                written = next_written;
            }
            dest_file
                .sync_all()
                .map_err(|err| format!("刷新目标文件失败：{err}"))?;
            Ok(())
        })();

        if let Err(reason) = copy_res {
            drop(dest_file);
            let _ = std::fs::remove_file(&dest_abs);
            self.skipped.push(SkippedImportEntry {
                source_name: name,
                reason,
            });
            return;
        }

        self.total_bytes = self.total_bytes.saturating_add(written);
        self.imported.push(ImportedFileEntry {
            relative_path: dest_rel,
            byte_len: written,
            renamed,
            is_markdown: is_markdown_path(&final_name),
        });
    }

    fn import_dir_recursive(
        &mut self,
        src_canon: &Path,
        dest_parent_rel: &str,
        dest_parent_abs: &Path,
        depth: usize,
    ) {
        let name = import_display_name(src_canon);
        if depth > MAX_IMPORT_DEPTH {
            self.skipped.push(SkippedImportEntry {
                source_name: name,
                reason: format!("文件夹嵌套超过 {MAX_IMPORT_DEPTH} 层上限"),
            });
            return;
        }
        if is_reserved_internal_name(&name) {
            self.skipped.push(SkippedImportEntry {
                source_name: name,
                reason: "跳过内部保留目录".to_string(),
            });
            return;
        }
        if path_is_within_root(dest_parent_abs, src_canon) {
            self.skipped.push(SkippedImportEntry {
                source_name: name,
                reason: "不能将目录导入到其自身或子目录中".to_string(),
            });
            return;
        }
        if src_canon
            .parent()
            .is_some_and(|parent| paths_equal(parent, dest_parent_abs))
        {
            self.skipped.push(SkippedImportEntry {
                source_name: name,
                reason: "文件夹已在目标目录中".to_string(),
            });
            return;
        }

        let initial_rel = join_relative(dest_parent_rel, &name);
        if let Err(err) = validate_relative_path(&initial_rel, false) {
            self.skipped.push(SkippedImportEntry {
                source_name: name,
                reason: format!("文件夹名不符合规范：{}", err.message),
            });
            return;
        }

        let mut entries: Vec<PathBuf> = match std::fs::read_dir(src_canon) {
            Ok(iter) => iter
                .filter_map(|e| e.ok().map(|entry| entry.path()))
                .collect(),
            Err(err) => {
                self.skipped.push(SkippedImportEntry {
                    source_name: name,
                    reason: format!("无法读取源文件夹：{err}"),
                });
                return;
            }
        };
        entries.sort();

        const MAX_COLLISION_ATTEMPTS: u32 = 1000;
        let mut created_dir: Option<(String, PathBuf)> = None;
        for attempt in 0..=MAX_COLLISION_ATTEMPTS {
            let candidate_name = if attempt == 0 {
                name.clone()
            } else {
                format!("{name}-{attempt}")
            };
            let candidate_rel = match validate_relative_path(
                &join_relative(dest_parent_rel, &candidate_name),
                false,
            ) {
                Ok(rel) => rel,
                Err(err) => {
                    self.skipped.push(SkippedImportEntry {
                        source_name: name,
                        reason: format!("目标文件夹名无效：{}", err.message),
                    });
                    return;
                }
            };
            let candidate_abs = match resolve_within_vault(self.vault_root, &candidate_rel, false) {
                Ok(abs) => abs,
                Err(err) => {
                    self.skipped.push(SkippedImportEntry {
                        source_name: name,
                        reason: format!("目标目录校验失败：{}", err.message),
                    });
                    return;
                }
            };
            match std::fs::create_dir(&candidate_abs) {
                Ok(()) => {
                    let verified = match resolve_within_vault(self.vault_root, &candidate_rel, true)
                    {
                        Ok(abs) => abs,
                        Err(err) => {
                            let _ = std::fs::remove_dir(&candidate_abs);
                            self.skipped.push(SkippedImportEntry {
                                source_name: name,
                                reason: format!("无法验证新建目录：{}", err.message),
                            });
                            return;
                        }
                    };
                    created_dir = Some((candidate_rel, verified));
                    break;
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => {
                    self.skipped.push(SkippedImportEntry {
                        source_name: name,
                        reason: format!("无法创建目标文件夹：{err}"),
                    });
                    return;
                }
            }
        }

        let Some((dest_dir_rel, dest_dir_abs)) = created_dir else {
            self.skipped.push(SkippedImportEntry {
                source_name: name,
                reason: "多次尝试后仍无法分配唯一文件夹名".to_string(),
            });
            return;
        };
        self.created_dirs.push(dest_dir_rel.clone());

        for child in entries {
            let child_name = import_display_name(&child);
            if is_reserved_internal_name(&child_name) {
                self.skipped.push(SkippedImportEntry {
                    source_name: child_name,
                    reason: "跳过内部保留目录".to_string(),
                });
                continue;
            }
            let meta = match std::fs::symlink_metadata(&child) {
                Ok(meta) => meta,
                Err(err) => {
                    self.skipped.push(SkippedImportEntry {
                        source_name: child_name,
                        reason: format!("无法访问子项：{err}"),
                    });
                    continue;
                }
            };
            if is_reparse_or_symlink(&meta) {
                self.skipped.push(SkippedImportEntry {
                    source_name: child_name,
                    reason: "安全起见已跳过符号链接或联接点".to_string(),
                });
                continue;
            }
            let child_canon = match std::fs::canonicalize(&child) {
                Ok(p) => strip_verbatim_prefix(p),
                Err(err) => {
                    self.skipped.push(SkippedImportEntry {
                        source_name: child_name,
                        reason: format!("无法解析子项路径：{err}"),
                    });
                    continue;
                }
            };
            if meta.is_dir() {
                self.import_dir_recursive(&child_canon, &dest_dir_rel, &dest_dir_abs, depth + 1);
            } else if meta.is_file() {
                self.import_single_file(&child_canon, meta.len(), &dest_dir_rel, &dest_dir_abs);
            }
        }
    }
}

fn read_file_prefix(path: &Path, max_bytes: usize) -> Result<Vec<u8>, CoreError> {
    let mut file = File::open(path).map_err(|err| {
        CoreError::new(
            ErrorCode::SourceUnreadable,
            format!("failed to open file for preview: {err}"),
        )
    })?;
    let mut buf = Vec::with_capacity(max_bytes.min(64 * 1024));
    Read::by_ref(&mut file)
        .take(max_bytes as u64)
        .read_to_end(&mut buf)
        .map_err(|err| {
            CoreError::new(
                ErrorCode::SourceUnreadable,
                format!("failed to read file prefix: {err}"),
            )
        })?;
    Ok(buf)
}

fn compute_optional_revision(
    path: &Path,
    size_bytes: u64,
) -> Result<Option<SourceRevision>, CoreError> {
    if size_bytes > MAX_PREVIEW_HASH_BYTES {
        return Ok(None);
    }
    let bytes = std::fs::read(path).map_err(|err| {
        CoreError::new(
            ErrorCode::SourceUnreadable,
            format!("failed to hash file for preview: {err}"),
        )
    })?;
    Ok(Some(SourceRevision::from_bytes(&bytes)))
}

fn read_zip_preview_content(
    path: &Path,
    size_bytes: u64,
) -> Result<Option<FilePreviewContent>, CoreError> {
    const MAX_EOCD_SCAN: u64 = 65_557;
    const MAX_CD_BYTES: u64 = 4 * 1024 * 1024;
    if size_bytes < 22 {
        return Ok(None);
    }
    let mut file = File::open(path).map_err(|err| {
        CoreError::new(
            ErrorCode::SourceUnreadable,
            format!("failed to open archive: {err}"),
        )
    })?;
    let scan_len = size_bytes.min(MAX_EOCD_SCAN);
    file.seek(SeekFrom::Start(size_bytes - scan_len))
        .map_err(|err| {
            CoreError::new(
                ErrorCode::SourceUnreadable,
                format!("failed to seek archive tail: {err}"),
            )
        })?;
    let mut tail = vec![0u8; scan_len as usize];
    file.read_exact(&mut tail).map_err(|err| {
        CoreError::new(
            ErrorCode::SourceUnreadable,
            format!("failed to read archive tail: {err}"),
        )
    })?;
    let Some(eocd) = parse_zip_eocd(&tail) else {
        return Ok(None);
    };
    if eocd.cd_size > MAX_CD_BYTES || eocd.cd_offset.saturating_add(eocd.cd_size) > size_bytes {
        return Ok(None);
    }
    file.seek(SeekFrom::Start(eocd.cd_offset)).map_err(|err| {
        CoreError::new(
            ErrorCode::SourceUnreadable,
            format!("failed to seek archive central directory: {err}"),
        )
    })?;
    let mut cd = vec![0u8; eocd.cd_size as usize];
    file.read_exact(&mut cd).map_err(|err| {
        CoreError::new(
            ErrorCode::SourceUnreadable,
            format!("failed to read archive central directory: {err}"),
        )
    })?;
    let (entries, parsed_total, truncated) =
        parse_zip_central_directory(&cd, MAX_ARCHIVE_PREVIEW_ENTRIES);
    let total_entries = parsed_total.max(eocd.total_entries);
    Ok(Some(FilePreviewContent::Archive {
        format_label: "ZIP 压缩归档".to_string(),
        entries,
        total_entries,
        truncated: truncated || total_entries > MAX_ARCHIVE_PREVIEW_ENTRIES,
        note: None,
    }))
}

fn image_format_mime(format: LocalImageFormat) -> &'static str {
    match format {
        LocalImageFormat::Png => "image/png",
        LocalImageFormat::Jpeg => "image/jpeg",
        LocalImageFormat::Gif => "image/gif",
        LocalImageFormat::Webp => "image/webp",
        LocalImageFormat::Bmp => "image/bmp",
        LocalImageFormat::Svg => "image/svg+xml",
        LocalImageFormat::Ico => "image/x-icon",
        LocalImageFormat::Tiff => "image/tiff",
    }
}

fn office_format_label(path: &str) -> &'static str {
    match extension_lower(path).as_deref() {
        Some("doc" | "docx" | "odt" | "rtf" | "pages") => "Word / 富文本文档",
        Some("xls" | "xlsx" | "xlsm" | "ods" | "numbers") => "Excel 电子表格",
        Some("ppt" | "pptx" | "odp" | "key") => "演示文稿",
        _ => "办公文档",
    }
}

fn summarize_json_value(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Object(map) => format!("JSON 对象 · {} 个顶层键", map.len()),
        serde_json::Value::Array(arr) => format!("JSON 数组 · {} 项", arr.len()),
        serde_json::Value::String(_) => "JSON 字符串".to_string(),
        serde_json::Value::Number(_) => "JSON 数值".to_string(),
        serde_json::Value::Bool(b) => format!("JSON 布尔值（{b}）"),
        serde_json::Value::Null => "JSON null".to_string(),
    }
}

fn summarize_toml_value(value: &toml::Value) -> String {
    match value {
        toml::Value::Table(map) => {
            let section_count = map
                .values()
                .filter(|v| matches!(v, toml::Value::Table(_) | toml::Value::Array(_)))
                .count();
            format!(
                "TOML 配置 · {} 个顶层项（{} 个区块/数组）",
                map.len(),
                section_count
            )
        }
        _ => "TOML 文档".to_string(),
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

fn format_utc_timestamp_for_filename(now: SystemTime) -> String {
    let secs = now
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;

    // Howard Hinnant's civil-from-days conversion (days since 1970-01-01).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if month <= 2 { 1 } else { 0 };

    format!("paste-{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}")
}

fn sanitize_pasted_image_stem(suggested: Option<&str>) -> Option<String> {
    const WINDOWS_RESERVED: &[&str] = &[
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    const IMAGE_EXTS: &[&str] = &[
        "png", "jpg", "jpeg", "gif", "webp", "bmp", "svg", "ico", "tif", "tiff",
    ];

    let raw = suggested?.trim();
    if raw.is_empty() {
        return None;
    }
    let base = raw.rsplit(['/', '\\']).next().unwrap_or(raw).trim();
    let stem = match base.rsplit_once('.') {
        Some((s, ext))
            if !s.is_empty() && IMAGE_EXTS.contains(&ext.to_ascii_lowercase().as_str()) =>
        {
            s
        }
        _ => base,
    };

    let mut cleaned = String::with_capacity(stem.len().min(64));
    let mut prev_dash = false;
    for ch in stem.chars() {
        let is_bad = ch.is_whitespace()
            || ch.is_control()
            || matches!(
                ch,
                '<' | '>'
                    | ':'
                    | '"'
                    | '/'
                    | '\\'
                    | '|'
                    | '?'
                    | '*'
                    | '('
                    | ')'
                    | '['
                    | ']'
                    | '#'
                    | '%'
            );
        if is_bad {
            if !cleaned.is_empty() && !prev_dash {
                cleaned.push('-');
                prev_dash = true;
            }
        } else {
            cleaned.push(ch);
            prev_dash = false;
        }
        if cleaned.chars().count() >= 64 {
            break;
        }
    }

    let trimmed = cleaned.trim_matches(|c| c == '-' || c == '.' || c == ' ');
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return None;
    }

    let first_seg = trimmed.split('.').next().unwrap_or(trimmed);
    if WINDOWS_RESERVED.contains(&first_seg.to_ascii_uppercase().as_str()) {
        return Some(format!("img-{trimmed}"));
    }

    Some(trimmed.to_string())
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
        let operation_id = OperationId::new();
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
                operation_id,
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
                assert_eq!(
                    std::fs::read_to_string(
                        file.with_file_name(format!(".weftleaf-bak-{operation_id}.bak"))
                    )
                    .unwrap(),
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
                auto_rename_on_conflict: false,
            })
            .unwrap();

        // Retry with same operation_id returns identical result idempotently.
        let retry = storage
            .create_document(CreateDocumentRequest {
                vault_id: vault.vault_id,
                relative_path: "中文笔记/新文档.md".to_string(),
                content: "# 你好，笺织\n".to_string(),
                operation_id: op_id,
                auto_rename_on_conflict: false,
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
                auto_rename_on_conflict: false,
            })
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::RevisionConflict);
        let disk =
            std::fs::read_to_string(PathBuf::from(&vault.root_path).join("中文笔记/新文档.md"))
                .unwrap();
        assert_eq!(disk, "# 你好，笺织\n");
    }

    #[test]
    fn save_replays_only_the_original_request_for_a_committed_operation() {
        let (_tmp, storage, vault) = make_storage();
        let file = Path::new(&vault.root_path).join("replay.md");
        std::fs::write(&file, "original\n").unwrap();
        let opened = storage.open_document(vault.vault_id, "replay.md").unwrap();
        let req = SaveDocumentRequest {
            vault_id: vault.vault_id,
            source_id: opened.source_id,
            expected_revision: opened.revision,
            content: "first save\n".to_string(),
            encoding: opened.encoding,
            operation_id: OperationId::new(),
            options: DocumentWriteOptions::default(),
        };
        let saved = storage.save_document(req.clone()).unwrap();
        assert_eq!(storage.save_document(req.clone()).unwrap(), saved);
        for changed_req in [
            SaveDocumentRequest {
                content: "second save\n".to_string(),
                ..req.clone()
            },
            SaveDocumentRequest {
                vault_id: VaultId::new(),
                ..req.clone()
            },
            SaveDocumentRequest {
                source_id: SourceId::new(),
                ..req.clone()
            },
            SaveDocumentRequest {
                expected_revision: SourceRevision::from_bytes(b"different base"),
                ..req.clone()
            },
        ] {
            let err = storage.save_document(changed_req).unwrap_err();
            assert_eq!(err.code, ErrorCode::RevisionConflict);
            assert_eq!(err.operation_id, Some(req.operation_id));
            assert_eq!(std::fs::read_to_string(&file).unwrap(), "first save\n");
        }

        let mut other_operation = req.clone();
        other_operation.operation_id = OperationId::new();
        storage
            .state_db
            .record_operation_start(
                other_operation.operation_id,
                vault.vault_id,
                Some(req.source_id),
                "memory_update",
                "replay.md",
                Some(&req.expected_revision),
                &SourceRevision::from_bytes(req.content.as_bytes()),
                None,
                None,
            )
            .unwrap();
        storage
            .state_db
            .finish_operation(
                other_operation.operation_id,
                "committed",
                Some(&serde_json::to_string(&saved).unwrap()),
                None,
            )
            .unwrap();
        assert_eq!(
            storage.save_document(other_operation).unwrap_err().code,
            ErrorCode::RevisionConflict
        );
        assert_eq!(storage.save_document(req).unwrap(), saved);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "first save\n");
    }

    #[test]
    fn unchanged_save_replays_its_rename_and_rejects_different_content() {
        let (_tmp, storage, vault) = make_storage();
        let root = Path::new(&vault.root_path);
        std::fs::write(root.join("old.md"), "# Renamed\n").unwrap();
        let opened = storage.open_document(vault.vault_id, "old.md").unwrap();
        let req = SaveDocumentRequest {
            vault_id: vault.vault_id,
            source_id: opened.source_id,
            expected_revision: opened.revision,
            content: opened.content,
            encoding: opened.encoding,
            operation_id: OperationId::new(),
            options: DocumentWriteOptions {
                sync_filename_with_title: true,
                ..DocumentWriteOptions::default()
            },
        };
        let saved = storage.save_document(req.clone()).unwrap();
        assert!(matches!(
            &saved,
            SaveDocumentOutcome::Saved { new_relative_path: Some(path), .. } if path == "Renamed.md"
        ));
        assert_eq!(storage.save_document(req.clone()).unwrap(), saved);
        let mut changed_req = req;
        changed_req.content = "changed content\n".to_string();
        assert_eq!(
            storage.save_document(changed_req).unwrap_err().code,
            ErrorCode::RevisionConflict
        );
        assert!(!root.join("old.md").exists());
        assert_eq!(
            std::fs::read_to_string(root.join("Renamed.md")).unwrap(),
            "# Renamed\n"
        );
    }

    #[test]
    fn deleted_target_conflict_replays_legacy_null_expected_revision() {
        let (tmp, storage, vault) = make_storage();
        let file = Path::new(&vault.root_path).join("deleted.md");
        std::fs::write(&file, "original\n").unwrap();
        let opened = storage.open_document(vault.vault_id, "deleted.md").unwrap();
        std::fs::remove_file(&file).unwrap();
        let req = SaveDocumentRequest {
            vault_id: vault.vault_id,
            source_id: opened.source_id,
            expected_revision: opened.revision,
            content: "recovery\n".to_string(),
            encoding: opened.encoding,
            operation_id: OperationId::new(),
            options: DocumentWriteOptions::default(),
        };
        let conflict = storage.save_document(req.clone()).unwrap();
        let SaveDocumentOutcome::Conflict {
            ref recovery_ref, ..
        } = conflict
        else {
            panic!("expected a deleted-target conflict");
        };
        let conn = rusqlite::Connection::open(tmp.path().join("profile/state.sqlite")).unwrap();
        conn.execute(
            "UPDATE operation_journal SET expected_revision = NULL WHERE operation_id = ?1",
            [req.operation_id.to_string()],
        )
        .unwrap();
        assert_eq!(storage.save_document(req.clone()).unwrap(), conflict);
        let mut changed_req = req;
        changed_req.content = "different recovery\n".to_string();
        assert_eq!(
            storage.save_document(changed_req).unwrap_err().code,
            ErrorCode::RevisionConflict
        );
        assert!(!file.exists());
        assert_eq!(std::fs::read_to_string(recovery_ref).unwrap(), "recovery\n");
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

        let req = SaveDocumentRequest {
            vault_id: vault.vault_id,
            source_id: opened.source_id,
            expected_revision: opened.revision,
            content: "# Edited while readonly\n".to_string(),
            encoding: opened.encoding,
            operation_id: OperationId::new(),
            options: DocumentWriteOptions::default(),
        };
        let err = storage.save_document(req.clone()).unwrap_err();
        assert_eq!(err.code, ErrorCode::PermissionDenied);
        assert!(err.recoverable);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "# Original\n");
        assert_eq!(
            storage
                .state_db
                .lookup_operation(req.operation_id)
                .unwrap()
                .unwrap()
                .status,
            "failed"
        );
        let recovery = Path::new(&vault.root_path)
            .join(VAULT_MARKER_DIR)
            .join("recovery")
            .join(format!("pending-{}.md", req.operation_id));
        let mut changed_req = req.clone();
        changed_req.content = "different request\n".to_string();
        assert_eq!(
            storage.save_document(changed_req).unwrap_err().code,
            ErrorCode::RevisionConflict
        );
        assert_eq!(std::fs::read_to_string(&recovery).unwrap(), req.content);

        // Restore writable so tempdir cleans up cleanly on Windows.
        let mut perms = std::fs::metadata(&file).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        std::fs::set_permissions(&file, perms).unwrap();

        let saved = storage.save_document(req.clone()).unwrap();
        assert!(matches!(saved, SaveDocumentOutcome::Saved { .. }));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), req.content);
        assert!(!recovery.exists());
        std::fs::write(&file, "later external edit\n").unwrap();
        assert_eq!(storage.save_document(req).unwrap(), saved);
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "later external edit\n"
        );
    }

    #[test]
    #[cfg(windows)]
    fn shared_writer_on_replaced_file_preserves_backup_and_blocks_retry() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        };

        let (_tmp, storage, vault) = make_storage();
        let file = Path::new(&vault.root_path).join("shared-writer.md");
        std::fs::write(&file, b"original").unwrap();
        let opened = storage
            .open_document(vault.vault_id, "shared-writer.md")
            .unwrap();
        let mut writer = OpenOptions::new()
            .write(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .open(&file)
            .unwrap();
        let req = SaveDocumentRequest {
            vault_id: vault.vault_id,
            source_id: opened.source_id,
            expected_revision: opened.revision,
            content: "candidate".to_string(),
            encoding: opened.encoding,
            operation_id: OperationId::new(),
            options: DocumentWriteOptions::default(),
        };
        let err = storage.save_document(req.clone()).unwrap_err();
        assert_eq!(err.code, ErrorCode::SourceUnreadable);
        assert_eq!(err.operation_id, Some(req.operation_id));
        assert!(err.recoverable);
        writer.seek(SeekFrom::End(0)).unwrap();
        writer.write_all(b" late external edit").unwrap();
        writer.sync_all().unwrap();
        let backup = file.with_file_name(format!(".weftleaf-bak-{}.bak", req.operation_id));
        assert_eq!(
            std::fs::read(&backup).unwrap(),
            b"original late external edit"
        );
        assert_eq!(std::fs::read(&file).unwrap(), b"candidate");
        drop(writer);
        assert_eq!(
            storage.save_document(req).unwrap_err().code,
            ErrorCode::Busy
        );
        assert_eq!(
            std::fs::read(&backup).unwrap(),
            b"original late external edit"
        );
    }

    #[test]
    #[cfg(windows)]
    fn unreadable_replacement_backup_retains_recovery_and_blocks_uncertain_retry() {
        use std::os::windows::fs::OpenOptionsExt;

        let (_tmp, storage, vault) = make_storage();
        let file = Path::new(&vault.root_path).join("backup-read.md");
        std::fs::write(&file, "original\n").unwrap();
        let opened = storage
            .open_document(vault.vault_id, "backup-read.md")
            .unwrap();
        let req = SaveDocumentRequest {
            vault_id: vault.vault_id,
            source_id: opened.source_id,
            expected_revision: opened.revision,
            content: "saved candidate\n".to_string(),
            encoding: opened.encoding,
            operation_id: OperationId::new(),
            options: DocumentWriteOptions::default(),
        };
        let held_backup = Arc::new(Mutex::new(None));
        let hook_backup = Arc::clone(&held_backup);
        *storage.after_replace_hook.lock().unwrap() = Some(Arc::new(move |backup| {
            *hook_backup.lock().unwrap() = Some(
                OpenOptions::new()
                    .read(true)
                    .share_mode(0)
                    .open(backup)
                    .unwrap(),
            );
        }));

        let err = storage.save_document(req.clone()).unwrap_err();
        assert_eq!(err.code, ErrorCode::SourceUnreadable);
        assert_eq!(err.operation_id, Some(req.operation_id));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), req.content);
        drop(held_backup.lock().unwrap().take());
        *storage.after_replace_hook.lock().unwrap() = None;
        let backup = file.with_file_name(format!(".weftleaf-bak-{}.bak", req.operation_id));
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), "original\n");
        let recovery = Path::new(&vault.root_path)
            .join(VAULT_MARKER_DIR)
            .join("recovery")
            .join(format!("pending-{}.md", req.operation_id));
        assert_eq!(std::fs::read_to_string(&recovery).unwrap(), req.content);
        assert_eq!(
            storage
                .state_db
                .lookup_operation(req.operation_id)
                .unwrap()
                .unwrap()
                .status,
            "in_progress"
        );

        // Even if disk returns to the expected bytes, the unresolved operation cannot replay.
        std::fs::write(&file, "original\n").unwrap();
        assert_eq!(
            storage.save_document(req.clone()).unwrap_err().code,
            ErrorCode::Busy
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "original\n");
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), "original\n");
        assert_eq!(std::fs::read_to_string(&recovery).unwrap(), req.content);
    }

    #[test]
    fn replacement_failure_with_backup_retains_uncertain_operation() {
        let (_tmp, storage, vault) = make_storage();
        let file = Path::new(&vault.root_path).join("partial.md");
        std::fs::write(&file, "original\n").unwrap();
        let opened = storage.open_document(vault.vault_id, "partial.md").unwrap();
        let operation_id = OperationId::new();
        let backup = file.with_file_name(format!(".weftleaf-bak-{operation_id}.bak"));
        let moved_backup = backup.clone();
        storage.set_before_replace_hook(Some(Arc::new(move |target| {
            std::fs::rename(target, &moved_backup).unwrap();
        })));
        let req = SaveDocumentRequest {
            vault_id: vault.vault_id,
            source_id: opened.source_id,
            expected_revision: opened.revision,
            content: "candidate\n".to_string(),
            encoding: opened.encoding,
            operation_id,
            options: DocumentWriteOptions::default(),
        };
        assert!(storage.save_document(req.clone()).is_err());
        storage.set_before_replace_hook(None);
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), "original\n");
        assert_eq!(
            storage
                .state_db
                .lookup_operation(operation_id)
                .unwrap()
                .unwrap()
                .status,
            "in_progress"
        );
        assert_eq!(
            storage.save_document(req.clone()).unwrap_err().code,
            ErrorCode::Busy
        );
        assert!(!file.exists());

        // Older builds recorded partial replacement failures as failed.
        storage
            .state_db
            .finish_operation(operation_id, "failed", None, Some(ErrorCode::Internal))
            .unwrap();
        std::fs::write(&file, "original\n").unwrap();
        assert_eq!(
            storage.save_document(req).unwrap_err().code,
            ErrorCode::Busy
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "original\n");
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), "original\n");
    }

    #[test]
    fn reconciled_uncommitted_save_retries_only_without_a_retained_backup() {
        for with_backup in [false, true] {
            let (tmp, storage, vault) = make_storage();
            let root = Path::new(&vault.root_path);
            let file = root.join("interrupted.md");
            std::fs::write(&file, "original\n").unwrap();
            let opened = storage
                .open_document(vault.vault_id, "interrupted.md")
                .unwrap();
            let req = SaveDocumentRequest {
                vault_id: vault.vault_id,
                source_id: opened.source_id,
                expected_revision: opened.revision,
                content: "candidate\n".to_string(),
                encoding: opened.encoding,
                operation_id: OperationId::new(),
                options: DocumentWriteOptions::default(),
            };
            let backup = root.join(format!(".weftleaf-bak-{}.bak", req.operation_id));
            if with_backup {
                std::fs::write(&backup, "external edit\n").unwrap();
            }
            let recovery = LocalVaultStorage::write_recovery_file(
                root,
                &format!("pending-{}.md", req.operation_id),
                req.content.as_bytes(),
            )
            .unwrap();
            storage
                .state_db
                .record_operation_start(
                    req.operation_id,
                    vault.vault_id,
                    Some(req.source_id),
                    "save_document",
                    "interrupted.md",
                    Some(&req.expected_revision),
                    &SourceRevision::from_bytes(req.content.as_bytes()),
                    Some(&recovery.to_string_lossy()),
                    Some(&backup.to_string_lossy()),
                )
                .unwrap();
            drop(storage);
            let profile = tmp.path().join("profile");
            let reopened =
                LocalVaultStorage::open(&profile.join("state.sqlite"), profile.join("config.toml"))
                    .unwrap();
            assert_eq!(
                reopened
                    .state_db
                    .lookup_operation(req.operation_id)
                    .unwrap()
                    .unwrap()
                    .status,
                "reconciled_uncommitted"
            );
            if with_backup {
                assert_eq!(
                    reopened.save_document(req).unwrap_err().code,
                    ErrorCode::Busy
                );
                assert_eq!(std::fs::read_to_string(&backup).unwrap(), "external edit\n");
                assert_eq!(std::fs::read_to_string(&recovery).unwrap(), "candidate\n");
                assert_eq!(std::fs::read_to_string(&file).unwrap(), "original\n");
            } else {
                let saved = reopened.save_document(req.clone()).unwrap();
                assert!(matches!(saved, SaveDocumentOutcome::Saved { .. }));
                assert_eq!(reopened.save_document(req).unwrap(), saved);
                assert_eq!(std::fs::read_to_string(&file).unwrap(), "candidate\n");
                assert!(reopened.list_recoveries(vault.vault_id).unwrap().is_empty());
            }
        }
    }

    #[test]
    fn create_rejects_oversized_final_bytes_before_allocating_a_file() {
        let (_tmp, storage, vault) = make_storage();
        let limit = READ_ONLY_HARD_MAX_BYTES as usize;
        let mut req = CreateDocumentRequest {
            vault_id: vault.vault_id,
            relative_path: "large.md".to_string(),
            content: "x".repeat(limit + 1),
            operation_id: OperationId::new(),
            auto_rename_on_conflict: false,
        };
        assert_eq!(
            storage.create_document(req.clone()).unwrap_err().code,
            ErrorCode::TooLarge
        );
        assert!(!Path::new(&vault.root_path).join("large.md").exists());

        // Numbering the H1 heading increases the encoded size of the selected candidate.
        req.content = format!("# large\n{}", "x".repeat(limit - "# large\n".len()));
        req.auto_rename_on_conflict = true;
        std::fs::write(Path::new(&vault.root_path).join("large.md"), "existing\n").unwrap();
        assert_eq!(
            storage.create_document(req).unwrap_err().code,
            ErrorCode::TooLarge
        );
        assert!(!Path::new(&vault.root_path).join("large 1.md").exists());
        assert_eq!(
            std::fs::read_to_string(Path::new(&vault.root_path).join("large.md")).unwrap(),
            "existing\n"
        );
    }

    #[test]
    fn create_checks_encoded_size_after_line_ending_normalization() {
        let (_tmp, storage, vault) = make_storage();
        let limit = READ_ONLY_HARD_MAX_BYTES as usize;
        let content = format!("{}\r\n", "x".repeat(limit - 1));
        assert_eq!(content.len(), limit + 1);
        let created = storage
            .create_document(CreateDocumentRequest {
                vault_id: vault.vault_id,
                relative_path: "limit.md".to_string(),
                content,
                operation_id: OperationId::new(),
                auto_rename_on_conflict: false,
            })
            .unwrap();
        assert_eq!(created.size_bytes, READ_ONLY_HARD_MAX_BYTES);
        assert_eq!(
            storage.open_document(vault.vault_id, "limit.md").unwrap(),
            created
        );
    }

    #[test]
    fn opening_oversized_documents_rejects_metadata_and_bounds_growing_reads() {
        let (_tmp, storage, vault) = make_storage();
        let file = File::create(Path::new(&vault.root_path).join("huge.md")).unwrap();
        file.set_len(READ_ONLY_HARD_MAX_BYTES + 1).unwrap();
        drop(file);
        assert_eq!(
            storage
                .open_document(vault.vault_id, "huge.md")
                .unwrap_err()
                .code,
            ErrorCode::TooLarge
        );

        let mut growing_reader = std::io::repeat(b'x').take(READ_ONLY_HARD_MAX_BYTES * 2);
        let bytes = read_document_bytes(&mut growing_reader).unwrap();
        assert_eq!(
            decode_utf8_document(&bytes).unwrap_err().code,
            ErrorCode::TooLarge
        );
        assert_eq!(bytes.len() as u64, READ_ONLY_HARD_MAX_BYTES + 1);
        assert_eq!(growing_reader.limit(), READ_ONLY_HARD_MAX_BYTES - 1);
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
    fn explicit_resolve_recoveries_clears_single_and_all_records() {
        let (_tmp, storage, vault) = make_storage();
        let vault_dir = PathBuf::from(&vault.root_path);
        std::fs::write(vault_dir.join("a.md"), "a\n").unwrap();
        std::fs::write(vault_dir.join("b.md"), "b\n").unwrap();

        let doc_a = storage.open_document(vault.vault_id, "a.md").unwrap();
        let doc_b = storage.open_document(vault.vault_id, "b.md").unwrap();

        let draft_a = storage
            .save_recovery_draft(RecoveryDraftRequest {
                vault_id: vault.vault_id,
                source_id: doc_a.source_id,
                relative_path: doc_a.relative_path.clone(),
                base_revision: doc_a.revision.clone(),
                buffer_revision: BufferRevision::new(2),
                content: "draft a\n".to_string(),
            })
            .unwrap();
        let _draft_b = storage
            .save_recovery_draft(RecoveryDraftRequest {
                vault_id: vault.vault_id,
                source_id: doc_b.source_id,
                relative_path: doc_b.relative_path.clone(),
                base_revision: doc_b.revision.clone(),
                buffer_revision: BufferRevision::new(2),
                content: "draft b\n".to_string(),
            })
            .unwrap();
        assert_eq!(storage.list_recoveries(vault.vault_id).unwrap().len(), 2);

        let single = storage
            .resolve_recoveries(vault.vault_id, Some(&draft_a.recovery_id))
            .unwrap();
        assert_eq!(single, 1);
        assert_eq!(storage.list_recoveries(vault.vault_id).unwrap().len(), 1);

        let remaining = storage.resolve_recoveries(vault.vault_id, None).unwrap();
        assert_eq!(remaining, 1);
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

    #[test]
    fn open_file_preview_supports_images_structured_text_archives_and_binary_safety() {
        let (_tmp, storage, vault) = make_storage();
        let root = PathBuf::from(&vault.root_path);
        std::fs::create_dir_all(root.join("assets")).unwrap();

        // 1. Valid PNG image (1x1)
        let tiny_png: &[u8] = &[
            0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H',
            b'D', b'R', 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, b'I', b'D', b'A', b'T', 0x78,
            0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00,
            0x00, 0x00, 0x00, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82,
        ];
        std::fs::write(root.join("assets/logo.png"), tiny_png).unwrap();
        // open_document MUST still refuse non-UTF-8 PNGs to prevent lossy overwrite
        let doc_err = storage
            .open_document(vault.vault_id, "assets/logo.png")
            .unwrap_err();
        assert_eq!(doc_err.code, ErrorCode::UnsupportedEncoding);

        let png_prev = storage
            .open_file_preview(vault.vault_id, "assets/logo.png")
            .unwrap();
        assert_eq!(png_prev.category, FilePreviewCategory::Image);
        assert!(png_prev.allow_system_open);
        match png_prev.content {
            FilePreviewContent::Image {
                format,
                bytes,
                dimensions,
                ..
            } => {
                assert_eq!(format, LocalImageFormat::Png);
                assert_eq!(bytes, tiny_png);
                assert_eq!(
                    dimensions,
                    Some(weftleaf_core::ImageDimensions {
                        width: 1,
                        height: 1
                    })
                );
            }
            other => panic!("expected Image preview, got {other:?}"),
        }

        // 2. SVG includes both image bytes and UTF-8 source
        let svg_src = r#"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="32"><rect width="64" height="32"/></svg>"#;
        std::fs::write(root.join("assets/icon.svg"), svg_src).unwrap();
        let svg_prev = storage
            .open_file_preview(vault.vault_id, "assets/icon.svg")
            .unwrap();
        assert_eq!(svg_prev.category, FilePreviewCategory::Svg);
        match svg_prev.content {
            FilePreviewContent::Image {
                format,
                dimensions,
                svg_source,
                ..
            } => {
                assert_eq!(format, LocalImageFormat::Svg);
                assert_eq!(
                    dimensions,
                    Some(weftleaf_core::ImageDimensions {
                        width: 64,
                        height: 32
                    })
                );
                assert!(svg_source.unwrap().contains("<svg"));
            }
            other => panic!("expected SVG image preview, got {other:?}"),
        }

        // 3. Decompression bomb PNG header (20000 x 20000) is safely refused without decoding
        let bomb_png: &[u8] = &[
            0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H',
            b'D', b'R', 0x00, 0x00, 0x4E, 0x20, 0x00, 0x00, 0x4E, 0x20, 0x08, 0x06,
        ];
        std::fs::write(root.join("assets/bomb.png"), bomb_png).unwrap();
        let bomb_prev = storage
            .open_file_preview(vault.vault_id, "assets/bomb.png")
            .unwrap();
        assert!(matches!(
            bomb_prev.content,
            FilePreviewContent::Unsupported { .. }
        ));

        // 4. CSV table + JSON formatted + TOML summary + UTF-16 LE read-only text
        std::fs::write(root.join("metrics.csv"), "item,score\nalpha,98\nbeta,87\n").unwrap();
        let csv_prev = storage
            .open_file_preview(vault.vault_id, "metrics.csv")
            .unwrap();
        match csv_prev.content {
            FilePreviewContent::Text {
                table: Some(tbl),
                can_open_in_editor,
                ..
            } => {
                assert!(can_open_in_editor);
                assert_eq!(tbl.headers, vec!["item", "score"]);
                assert_eq!(tbl.total_rows, 2);
            }
            other => panic!("expected CSV table preview, got {other:?}"),
        }

        std::fs::write(root.join("data.json"), r#"{"name":"weftleaf","v":1}"#).unwrap();
        let json_prev = storage
            .open_file_preview(vault.vault_id, "data.json")
            .unwrap();
        match json_prev.content {
            FilePreviewContent::Text {
                formatted_text: Some(pretty),
                structured_summary: Some(summary),
                parse_warning: None,
                ..
            } => {
                assert!(pretty.contains('\n'));
                assert!(summary.contains("2 个顶层键"));
            }
            other => panic!("expected formatted JSON preview, got {other:?}"),
        }

        std::fs::write(root.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
        let toml_prev = storage
            .open_file_preview(vault.vault_id, "Cargo.toml")
            .unwrap();
        match toml_prev.content {
            FilePreviewContent::Text {
                structured_summary: Some(summary),
                parse_warning: None,
                ..
            } => assert!(summary.contains("TOML")),
            other => panic!("expected TOML preview, got {other:?}"),
        }

        let mut utf16 = vec![0xFFu8, 0xFEu8];
        for u in "Windows UTF16 预览".encode_utf16() {
            utf16.extend_from_slice(&u.to_le_bytes());
        }
        std::fs::write(root.join("utf16.txt"), &utf16).unwrap();
        let u16_prev = storage
            .open_file_preview(vault.vault_id, "utf16.txt")
            .unwrap();
        match u16_prev.content {
            FilePreviewContent::Text {
                text,
                can_open_in_editor,
                encoding_label,
                ..
            } => {
                assert_eq!(text, "Windows UTF16 预览");
                assert!(!can_open_in_editor);
                assert!(encoding_label.contains("UTF-16 LE"));
            }
            other => panic!("expected UTF-16 preview, got {other:?}"),
        }

        // 5. PDF, PowerShell script, and path traversal safety
        std::fs::write(root.join("spec.pdf"), b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n").unwrap();
        let pdf_prev = storage
            .open_file_preview(vault.vault_id, "spec.pdf")
            .unwrap();
        assert!(pdf_prev.allow_system_open);
        match pdf_prev.content {
            FilePreviewContent::Unsupported { detail, .. } => {
                assert_eq!(detail.as_deref(), Some("PDF 1.7"));
            }
            other => panic!("expected PDF overview, got {other:?}"),
        }

        std::fs::write(root.join("run.ps1"), "Write-Host 'hi'\n").unwrap();
        let ps_prev = storage
            .open_file_preview(vault.vault_id, "run.ps1")
            .unwrap();
        assert!(!ps_prev.allow_system_open);
        assert!(matches!(ps_prev.content, FilePreviewContent::Text { .. }));

        let traversal_err = storage
            .open_file_preview(vault.vault_id, "../secret.png")
            .unwrap_err();
        assert_eq!(traversal_err.code, ErrorCode::InvalidPath);
    }

    #[test]
    fn create_untitled_auto_numbers_without_overwriting_and_syncs_initial_heading() {
        let (_tmp, storage, vault) = make_storage();
        let root = PathBuf::from(&vault.root_path);

        let d0 = storage
            .create_document(CreateDocumentRequest {
                vault_id: vault.vault_id,
                relative_path: "未命名.md".to_string(),
                content: "# 未命名\n\n".to_string(),
                operation_id: OperationId::new(),
                auto_rename_on_conflict: true,
            })
            .unwrap();
        assert_eq!(d0.relative_path, "未命名.md");
        assert_eq!(d0.content, "# 未命名\n\n");

        let d1 = storage
            .create_document(CreateDocumentRequest {
                vault_id: vault.vault_id,
                relative_path: "未命名.md".to_string(),
                content: "# 未命名\n\n".to_string(),
                operation_id: OperationId::new(),
                auto_rename_on_conflict: true,
            })
            .unwrap();
        assert_eq!(d1.relative_path, "未命名 1.md");
        assert_eq!(d1.content, "# 未命名 1\n\n");

        let d2 = storage
            .create_document(CreateDocumentRequest {
                vault_id: vault.vault_id,
                relative_path: "未命名.md".to_string(),
                content: "# 未命名\n\n".to_string(),
                operation_id: OperationId::new(),
                auto_rename_on_conflict: true,
            })
            .unwrap();
        assert_eq!(d2.relative_path, "未命名 2.md");
        assert_eq!(d2.content, "# 未命名 2\n\n");

        // Deleting `未命名 1.md` lets the next untitled note reuse slot 1 cleanly.
        std::fs::remove_file(root.join("未命名 1.md")).unwrap();
        let d_reuse = storage
            .create_document(CreateDocumentRequest {
                vault_id: vault.vault_id,
                relative_path: "未命名.md".to_string(),
                content: "# 未命名\n\n".to_string(),
                operation_id: OperationId::new(),
                auto_rename_on_conflict: true,
            })
            .unwrap();
        assert_eq!(d_reuse.relative_path, "未命名 1.md");
        assert_eq!(d_reuse.content, "# 未命名 1\n\n");
    }

    #[test]
    fn create_untitled_with_empty_content_auto_numbers_and_stays_empty() {
        let (_tmp, storage, vault) = make_storage();

        let d0 = storage
            .create_document(CreateDocumentRequest {
                vault_id: vault.vault_id,
                relative_path: "未命名.md".to_string(),
                content: String::new(),
                operation_id: OperationId::new(),
                auto_rename_on_conflict: true,
            })
            .unwrap();
        assert_eq!(d0.relative_path, "未命名.md");
        assert_eq!(d0.content, "");

        let d1 = storage
            .create_document(CreateDocumentRequest {
                vault_id: vault.vault_id,
                relative_path: "未命名.md".to_string(),
                content: String::new(),
                operation_id: OperationId::new(),
                auto_rename_on_conflict: true,
            })
            .unwrap();
        assert_eq!(d1.relative_path, "未命名 1.md");
        assert_eq!(d1.content, "");
    }

    #[test]
    fn save_document_syncs_filename_with_primary_heading_and_avoids_collisions() {
        let (_tmp, storage, vault) = make_storage();
        let root = PathBuf::from(&vault.root_path);

        let doc_a = storage
            .create_document(CreateDocumentRequest {
                vault_id: vault.vault_id,
                relative_path: "sub/未命名.md".to_string(),
                content: "# 未命名\n\n".to_string(),
                operation_id: OperationId::new(),
                auto_rename_on_conflict: true,
            })
            .unwrap();

        // Editing H1 renames `sub/未命名.md` -> `sub/自信息量.md` while preserving source_id.
        let saved_a = storage
            .save_document(SaveDocumentRequest {
                vault_id: vault.vault_id,
                source_id: doc_a.source_id,
                expected_revision: doc_a.revision.clone(),
                content: "# 自信息量\n\n$I(x) = -\\log p(x)$\n".to_string(),
                encoding: doc_a.encoding,
                operation_id: OperationId::new(),
                options: weftleaf_core::DocumentWriteOptions {
                    line_ending_override: None,
                    sync_filename_with_title: true,
                },
            })
            .unwrap();
        let rev_a2 = match saved_a {
            SaveDocumentOutcome::Saved {
                source_id,
                new_revision,
                new_relative_path,
                ..
            } => {
                assert_eq!(source_id, doc_a.source_id);
                assert_eq!(new_relative_path.as_deref(), Some("sub/自信息量.md"));
                new_revision
            }
            other => panic!("expected Saved, got {other:?}"),
        };
        assert!(!root.join("sub/未命名.md").exists());
        assert!(root.join("sub/自信息量.md").exists());

        // Subsequent save with the same heading is a no-op rename (`new_relative_path == None`).
        let saved_a_again = storage
            .save_document(SaveDocumentRequest {
                vault_id: vault.vault_id,
                source_id: doc_a.source_id,
                expected_revision: rev_a2,
                content: "# 自信息量\n\n更新正文\n".to_string(),
                encoding: doc_a.encoding,
                operation_id: OperationId::new(),
                options: weftleaf_core::DocumentWriteOptions {
                    line_ending_override: None,
                    sync_filename_with_title: true,
                },
            })
            .unwrap();
        match saved_a_again {
            SaveDocumentOutcome::Saved {
                new_relative_path, ..
            } => assert_eq!(new_relative_path, None),
            other => panic!("expected Saved, got {other:?}"),
        }

        // Second note with the same H1 heading auto-numbers to `sub/自信息量 1.md` without overwriting.
        let doc_b = storage
            .create_document(CreateDocumentRequest {
                vault_id: vault.vault_id,
                relative_path: "sub/未命名.md".to_string(),
                content: "# 未命名\n\n".to_string(),
                operation_id: OperationId::new(),
                auto_rename_on_conflict: true,
            })
            .unwrap();
        let saved_b = storage
            .save_document(SaveDocumentRequest {
                vault_id: vault.vault_id,
                source_id: doc_b.source_id,
                expected_revision: doc_b.revision.clone(),
                content: "# 自信息量\n\n另一篇笔记\n".to_string(),
                encoding: doc_b.encoding,
                operation_id: OperationId::new(),
                options: weftleaf_core::DocumentWriteOptions {
                    line_ending_override: None,
                    sync_filename_with_title: true,
                },
            })
            .unwrap();
        let rev_b2 = match saved_b {
            SaveDocumentOutcome::Saved {
                new_revision,
                new_relative_path,
                ..
            } => {
                assert_eq!(new_relative_path.as_deref(), Some("sub/自信息量 1.md"));
                new_revision
            }
            other => panic!("expected Saved, got {other:?}"),
        };
        assert!(root.join("sub/自信息量.md").exists());
        assert!(root.join("sub/自信息量 1.md").exists());

        // Saving `sub/自信息量 1.md` again with the same heading must NOT rename it to `2`.
        let saved_b_again = storage
            .save_document(SaveDocumentRequest {
                vault_id: vault.vault_id,
                source_id: doc_b.source_id,
                expected_revision: rev_b2,
                content: "# 自信息量\n\n继续编辑\n".to_string(),
                encoding: doc_b.encoding,
                operation_id: OperationId::new(),
                options: weftleaf_core::DocumentWriteOptions {
                    line_ending_override: None,
                    sync_filename_with_title: true,
                },
            })
            .unwrap();
        match saved_b_again {
            SaveDocumentOutcome::Saved {
                new_relative_path, ..
            } => assert_eq!(new_relative_path, None),
            other => panic!("expected Saved, got {other:?}"),
        }
        assert!(root.join("sub/自信息量 1.md").exists());
        assert!(!root.join("sub/自信息量 2.md").exists());
    }

    #[test]
    fn open_create_and_remove_vault_manage_weftleaf_marker_safely() {
        let tmp = tempfile::tempdir().unwrap();
        let profile = tmp.path().join("profile");
        let parent = tmp.path().join("workspace");
        let existing_dir = parent.join("已有笔记");
        std::fs::create_dir_all(&existing_dir).unwrap();
        std::fs::write(existing_dir.join("hello.md"), "# 你好\n").unwrap();

        let storage =
            LocalVaultStorage::open(&profile.join("state.sqlite"), profile.join("config.toml"))
                .unwrap();

        // 1. Opening an existing local folder creates `.weftleaf/vault.json` and excludes `.weftleaf` from browsing.
        let opened = storage.open_vault(&existing_dir).unwrap();
        assert!(opened.available);
        assert!(opened.has_marker);
        let marker_path = existing_dir
            .join(VAULT_MARKER_DIR)
            .join(VAULT_MANIFEST_FILE);
        assert!(marker_path.is_file());
        let manifest: VaultManifest =
            serde_json::from_slice(&std::fs::read(&marker_path).unwrap()).unwrap();
        assert_eq!(manifest.schema_version, VAULT_MANIFEST_SCHEMA_VERSION);
        assert_eq!(manifest.app, "weftleaf");
        assert_eq!(manifest.vault_id, opened.vault_id);
        assert_eq!(manifest.display_name, "已有笔记");

        let listing = storage.list_directory(opened.vault_id, "", 0, 50).unwrap();
        assert_eq!(listing.entries.len(), 1);
        assert_eq!(listing.entries[0].name, "hello.md");
        assert!(listing.entries[0].modified_unix_ms.is_some());
        if std::fs::metadata(existing_dir.join("hello.md"))
            .unwrap()
            .created()
            .is_ok()
        {
            assert!(listing.entries[0].created_unix_ms.is_some());
        }

        // 2. Creating a brand-new local vault initializes the folder and `.weftleaf/vault.json`.
        let created = storage
            .create_vault(&CreateVaultRequest {
                parent_dir: parent.to_string_lossy().into_owned(),
                name: "新建研究库".to_string(),
                kind: VaultKind::Notes,
                memory_scope: None,
            })
            .unwrap();
        assert_eq!(created.display_name, "新建研究库");
        assert!(created.has_marker);
        let created_dir = parent.join("新建研究库");
        assert!(
            created_dir
                .join(VAULT_MARKER_DIR)
                .join(VAULT_MANIFEST_FILE)
                .is_file()
        );

        // Creating a duplicate vault at the same path fails cleanly.
        let dup_err = storage
            .create_vault(&CreateVaultRequest {
                parent_dir: parent.to_string_lossy().into_owned(),
                name: "新建研究库".to_string(),
                kind: VaultKind::Notes,
                memory_scope: None,
            })
            .unwrap_err();
        assert_eq!(dup_err.code, ErrorCode::InvalidPath);

        // 3. Removing a vault unregisters it from `list_vaults` without deleting local files or `.weftleaf`.
        let _doc = storage.open_document(opened.vault_id, "hello.md").unwrap();
        storage.remove_vault(opened.vault_id).unwrap();
        let remaining = storage.list_vaults().unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].vault_id, created.vault_id);
        assert!(existing_dir.join("hello.md").is_file());
        assert!(marker_path.is_file());

        // Re-opening the removed folder works cleanly and preserves `created_at_ms`.
        let reopened = storage.open_vault(&existing_dir).unwrap();
        assert!(reopened.has_marker);
        let manifest_after: VaultManifest =
            serde_json::from_slice(&std::fs::read(&marker_path).unwrap()).unwrap();
        assert_eq!(manifest_after.created_at_ms, manifest.created_at_ms);
        assert_eq!(manifest_after.vault_id, reopened.vault_id);
    }

    #[test]
    fn save_local_image_creates_sibling_assets_dir_handles_collisions_and_reads_back() {
        let tmp = tempfile::tempdir().unwrap();
        let vault_dir = tmp.path().join("vault");
        let sub_dir = vault_dir.join("notes").join("design");
        std::fs::create_dir_all(&sub_dir).unwrap();
        std::fs::write(vault_dir.join("root.md"), "# Root\n").unwrap();
        std::fs::write(sub_dir.join("arch.md"), "# Arch\n").unwrap();

        let storage = LocalVaultStorage::open(
            &tmp.path().join("state.sqlite"),
            tmp.path().join("config.toml"),
        )
        .unwrap();
        let vault = storage.open_vault(&vault_dir).unwrap();

        // Minimal valid 1x1 PNG header + bytes.
        let png_bytes: Vec<u8> = vec![
            0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H',
            b'D', b'R', 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00,
            0x00, 0x90, 0x77, 0x53, 0xDE,
        ];

        // 1. Nested note: creates `notes/design/assets/` automatically and returns relative `assets/...`.
        let saved1 = storage
            .save_local_image(SaveLocalImageRequest {
                vault_id: vault.vault_id,
                from_relative_path: "notes/design/arch.md".to_string(),
                suggested_name: Some("架构 图 (1).png".to_string()),
                format_hint: None,
                bytes: png_bytes.clone(),
            })
            .unwrap();
        assert_eq!(saved1.markdown_relative_path, "assets/架构-图-1.png");
        assert_eq!(
            saved1.vault_relative_path,
            "notes/design/assets/架构-图-1.png"
        );
        assert_eq!(saved1.format, LocalImageFormat::Png);
        assert!(sub_dir.join("assets").join("架构-图-1.png").is_file());

        // 2. Same suggested name does not overwrite existing file; appends `-1`.
        let saved2 = storage
            .save_local_image(SaveLocalImageRequest {
                vault_id: vault.vault_id,
                from_relative_path: "notes/design/arch.md".to_string(),
                suggested_name: Some("架构 图 (1).png".to_string()),
                format_hint: None,
                bytes: png_bytes.clone(),
            })
            .unwrap();
        assert_eq!(saved2.markdown_relative_path, "assets/架构-图-1-1.png");
        assert!(sub_dir.join("assets").join("架构-图-1-1.png").is_file());

        // 3. Round-trip via `read_local_image` resolves cleanly relative to the note.
        let loaded = storage
            .read_local_image(
                vault.vault_id,
                "notes/design/arch.md",
                &saved1.markdown_relative_path,
            )
            .unwrap();
        assert_eq!(loaded.relative_path, saved1.vault_relative_path);
        assert_eq!(loaded.bytes, png_bytes);

        // 4. Root note without suggested_name creates `assets/paste-YYYYMMDD-HHMMSS.png`.
        let root_saved = storage
            .save_local_image(SaveLocalImageRequest {
                vault_id: vault.vault_id,
                from_relative_path: "root.md".to_string(),
                suggested_name: None,
                format_hint: None,
                bytes: png_bytes.clone(),
            })
            .unwrap();
        assert!(
            root_saved
                .markdown_relative_path
                .starts_with("assets/paste-")
        );
        assert!(root_saved.markdown_relative_path.ends_with(".png"));
        assert_eq!(
            root_saved.vault_relative_path,
            root_saved.markdown_relative_path
        );

        // 5. Security: rejects non-image payload even if suggested_name ends with `.png`.
        let fake_err = storage
            .save_local_image(SaveLocalImageRequest {
                vault_id: vault.vault_id,
                from_relative_path: "root.md".to_string(),
                suggested_name: Some("fake.png".to_string()),
                format_hint: None,
                bytes: b"not an image".to_vec(),
            })
            .unwrap_err();
        assert_eq!(fake_err.code, ErrorCode::UnsupportedEncoding);

        // 6. Security: rejects path traversal in `from_relative_path`.
        let trav_err = storage
            .save_local_image(SaveLocalImageRequest {
                vault_id: vault.vault_id,
                from_relative_path: "../outside.md".to_string(),
                suggested_name: None,
                format_hint: None,
                bytes: png_bytes.clone(),
            })
            .unwrap_err();
        assert_eq!(trav_err.code, ErrorCode::InvalidPath);

        // 7. Security: Windows reserved device names in `suggested_name` are safely prefixed.
        let reserved = storage
            .save_local_image(SaveLocalImageRequest {
                vault_id: vault.vault_id,
                from_relative_path: "root.md".to_string(),
                suggested_name: Some("CON.png".to_string()),
                format_hint: None,
                bytes: png_bytes,
            })
            .unwrap();
        assert_eq!(reserved.markdown_relative_path, "assets/img-CON.png");
    }

    #[test]
    fn import_files_handles_unicode_folders_collisions_and_security_guards() {
        let (_tmp, storage, vault) = make_storage();
        let vault_root = PathBuf::from(&vault.root_path);
        let target_notes = vault_root.join("notes");
        std::fs::create_dir_all(&target_notes).unwrap();
        std::fs::write(target_notes.join("冲突笔记.md"), "existing content").unwrap();
        std::fs::write(target_notes.join("README"), "existing readme").unwrap();

        // External staging directory outside the vault.
        let external = tempfile::tempdir().unwrap();
        let ext_note = external.path().join("冲突笔记.md");
        let ext_readme = external.path().join("README");
        let ext_folder = external.path().join("资料夹");
        std::fs::create_dir_all(ext_folder.join("子目录")).unwrap();
        std::fs::create_dir_all(ext_folder.join(".git")).unwrap();
        std::fs::write(&ext_note, "# 外部笔记\n\n测试拖拽导入内容。\n").unwrap();
        std::fs::write(&ext_readme, "new readme body").unwrap();
        std::fs::write(ext_folder.join("子目录").join("图谱说明.md"), "# 子笔记\n").unwrap();
        std::fs::write(
            ext_folder.join(".git").join("HEAD"),
            "ref: refs/heads/main\n",
        )
        .unwrap();

        // 1. Import conflicting file, extensionless file, and recursive folder with nested `.git`.
        let res = storage
            .import_files(ImportFilesRequest {
                vault_id: vault.vault_id,
                target_relative_dir: "notes".to_string(),
                source_paths: vec![
                    ext_note.to_string_lossy().into_owned(),
                    ext_readme.to_string_lossy().into_owned(),
                    ext_folder.to_string_lossy().into_owned(),
                ],
            })
            .unwrap();

        assert_eq!(res.target_relative_dir, "notes");
        assert_eq!(res.imported.len(), 3);
        assert!(res.imported.iter().any(|e| {
            e.relative_path == "notes/冲突笔记-1.md" && e.renamed && e.is_markdown
        }));
        assert!(
            res.imported
                .iter()
                .any(|e| { e.relative_path == "notes/README-1" && e.renamed && !e.is_markdown })
        );
        assert!(res.imported.iter().any(|e| {
            e.relative_path == "notes/资料夹/子目录/图谱说明.md" && !e.renamed && e.is_markdown
        }));
        assert!(res.created_dirs.contains(&"notes/资料夹".to_string()));
        assert!(
            res.created_dirs
                .contains(&"notes/资料夹/子目录".to_string())
        );
        // Nested `.git` must be skipped and never copied into the vault.
        assert!(!target_notes.join("资料夹").join(".git").exists());
        assert!(res.skipped.iter().any(|s| s.source_name == ".git"));
        // Originals must never be overwritten.
        assert_eq!(
            std::fs::read_to_string(target_notes.join("冲突笔记.md")).unwrap(),
            "existing content"
        );
        assert_eq!(
            std::fs::read_to_string(target_notes.join("README")).unwrap(),
            "existing readme"
        );

        // 2. Importing a file already directly inside target dir or importing vault/ancestor into itself is skipped safely.
        let guard_res = storage
            .import_files(ImportFilesRequest {
                vault_id: vault.vault_id,
                target_relative_dir: "notes".to_string(),
                source_paths: vec![
                    target_notes
                        .join("冲突笔记.md")
                        .to_string_lossy()
                        .into_owned(),
                    vault_root.to_string_lossy().into_owned(),
                    target_notes.to_string_lossy().into_owned(),
                ],
            })
            .unwrap();
        assert!(guard_res.imported.is_empty());
        assert!(guard_res.created_dirs.is_empty());
        assert_eq!(guard_res.skipped.len(), 3);

        // 3. Rejects traversal target directory and empty source list.
        let trav_err = storage
            .import_files(ImportFilesRequest {
                vault_id: vault.vault_id,
                target_relative_dir: "../outside".to_string(),
                source_paths: vec![ext_note.to_string_lossy().into_owned()],
            })
            .unwrap_err();
        assert_eq!(trav_err.code, ErrorCode::InvalidPath);

        let empty_err = storage
            .import_files(ImportFilesRequest {
                vault_id: vault.vault_id,
                target_relative_dir: String::new(),
                source_paths: vec![],
            })
            .unwrap_err();
        assert_eq!(empty_err.code, ErrorCode::InvalidPath);
    }

    #[cfg(windows)]
    #[test]
    fn import_files_skips_windows_junction_reparse_points() {
        let (_tmp, storage, vault) = make_storage();
        let external = tempfile::tempdir().unwrap();
        let secret_dir = external.path().join("secret_target");
        std::fs::create_dir_all(&secret_dir).unwrap();
        std::fs::write(secret_dir.join("secret.md"), "top secret").unwrap();

        let junction = external.path().join("linked_dir");
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&junction)
            .arg(&secret_dir)
            .status()
            .expect("invoke mklink /J");
        assert!(status.success(), "mklink /J should succeed");

        let res = storage
            .import_files(ImportFilesRequest {
                vault_id: vault.vault_id,
                target_relative_dir: String::new(),
                source_paths: vec![junction.to_string_lossy().into_owned()],
            })
            .unwrap();
        assert!(res.imported.is_empty());
        assert!(res.created_dirs.is_empty());
        assert_eq!(res.skipped.len(), 1);
        assert_eq!(res.skipped[0].source_name, "linked_dir");
        assert!(!PathBuf::from(&vault.root_path).join("linked_dir").exists());
    }

    #[test]
    fn rename_document_updates_filename_and_primary_h1_preserving_source_id_and_rejecting_collisions()
     {
        let (_tmp, storage, vault) = make_storage();
        let created = storage
            .create_document(CreateDocumentRequest {
                vault_id: vault.vault_id,
                relative_path: "信息论/旧标题.md".to_string(),
                content: "---\ntags:\n  - 信息论\n---\n\n# 旧标题\n\n正文内容\n".to_string(),
                operation_id: OperationId::new(),
                auto_rename_on_conflict: false,
            })
            .unwrap();
        let sibling = storage
            .create_document(CreateDocumentRequest {
                vault_id: vault.vault_id,
                relative_path: "信息论/已存在.md".to_string(),
                content: "# 已存在\n".to_string(),
                operation_id: OperationId::new(),
                auto_rename_on_conflict: false,
            })
            .unwrap();

        // Collision must fail without modifying either file.
        let collision = storage
            .rename_document(RenameDocumentRequest {
                vault_id: vault.vault_id,
                relative_path: created.relative_path.clone(),
                new_name: "已存在".to_string(),
                sync_primary_heading: true,
                expected_revision: Some(created.revision.clone()),
                operation_id: OperationId::new(),
            })
            .unwrap_err();
        assert_eq!(collision.code, ErrorCode::RevisionConflict);
        assert!(
            PathBuf::from(&vault.root_path)
                .join("信息论/旧标题.md")
                .exists()
        );
        assert_eq!(
            std::fs::read_to_string(PathBuf::from(&vault.root_path).join("信息论/已存在.md"))
                .unwrap(),
            "# 已存在\n"
        );

        // Clean rename updates filename AND primary H1 while preserving frontmatter and SourceId.
        let renamed = storage
            .rename_document(RenameDocumentRequest {
                vault_id: vault.vault_id,
                relative_path: created.relative_path.clone(),
                new_name: "香农熵与互信息".to_string(),
                sync_primary_heading: true,
                expected_revision: Some(created.revision.clone()),
                operation_id: OperationId::new(),
            })
            .unwrap();
        assert_eq!(renamed.source_id, Some(created.source_id));
        assert_eq!(renamed.old_relative_path, "信息论/旧标题.md");
        assert_eq!(renamed.new_relative_path, "信息论/香农熵与互信息.md");
        assert!(renamed.heading_updated);
        assert_eq!(
            renamed.updated_content.as_deref(),
            Some("---\ntags:\n  - 信息论\n---\n\n# 香农熵与互信息\n\n正文内容\n")
        );
        assert!(
            !PathBuf::from(&vault.root_path)
                .join("信息论/旧标题.md")
                .exists()
        );
        let on_disk = std::fs::read_to_string(
            PathBuf::from(&vault.root_path).join("信息论/香农熵与互信息.md"),
        )
        .unwrap();
        assert_eq!(
            on_disk,
            "---\ntags:\n  - 信息论\n---\n\n# 香农熵与互信息\n\n正文内容\n"
        );
        // SourceId remains stable at the new path.
        let reopened = storage
            .open_document(vault.vault_id, "信息论/香农熵与互信息.md")
            .unwrap();
        assert_eq!(reopened.source_id, created.source_id);

        // Delete removes file cleanly and marks source_identity deleted.
        let deleted = storage
            .delete_document(DeleteDocumentRequest {
                vault_id: vault.vault_id,
                relative_path: sibling.relative_path.clone(),
                move_to_trash: false,
                operation_id: OperationId::new(),
            })
            .unwrap();
        assert_eq!(deleted.source_id, Some(sibling.source_id));
        assert!(!deleted.moved_to_trash);
        assert!(
            !PathBuf::from(&vault.root_path)
                .join("信息论/已存在.md")
                .exists()
        );
        assert!(
            storage
                .open_document(vault.vault_id, "信息论/已存在.md")
                .is_err()
        );
    }

    #[test]
    fn rename_document_without_h1_renames_file_without_rewriting_body() {
        let (_tmp, storage, vault) = make_storage();
        let body = "    # 缩进代码块不是一级标题\n\n正文内容\n";
        let created = storage
            .create_document(CreateDocumentRequest {
                vault_id: vault.vault_id,
                relative_path: "实验报告 副本.md".to_string(),
                content: body.to_string(),
                operation_id: OperationId::new(),
                auto_rename_on_conflict: false,
            })
            .unwrap();

        let renamed = storage
            .rename_document(RenameDocumentRequest {
                vault_id: vault.vault_id,
                relative_path: created.relative_path,
                new_name: "实验报告终版".to_string(),
                sync_primary_heading: true,
                expected_revision: None,
                operation_id: OperationId::new(),
            })
            .unwrap();
        assert_eq!(renamed.new_relative_path, "实验报告终版.md");
        assert!(!renamed.heading_updated);
        assert_eq!(renamed.updated_content, None);
        assert_eq!(
            std::fs::read_to_string(PathBuf::from(&vault.root_path).join("实验报告终版.md"))
                .unwrap(),
            body
        );
    }

    #[test]
    fn apply_remote_bytes_preserves_exact_bytes_skips_heading_rename_and_suppresses_echo() {
        let (_tmp, storage, vault) = make_storage();
        let vault_root = PathBuf::from(&vault.root_path);

        // Even when auto-renaming by heading is enabled in user config, remote downlink MUST
        // strictly keep the remote-specified path.
        let mut cfg = storage.load_user_config().unwrap().config;
        cfg.sync_filename_with_title = true;
        storage.save_user_config(&cfg).unwrap();

        let source_id = SourceId::new();
        // UTF-8 BOM + mixed CRLF/LF + no trailing newline + H1 title differing from filename.
        let raw_v1 = b"\xEF\xBB\xBF# Totally Different Heading\r\nLine 1\nLine 2 without newline";
        let op1 = OperationId::new();
        let out1 = storage
            .apply_remote_bytes(
                vault.vault_id,
                source_id,
                "notes/original-name.md",
                None,
                raw_v1,
                op1,
            )
            .unwrap();
        let rev_v1 = SourceRevision::from_bytes(raw_v1);
        assert_eq!(
            out1,
            ApplyRemoteBytesOutcome::Applied {
                source_id,
                relative_path: "notes/original-name.md".to_string(),
                new_revision: rev_v1.clone(),
                unchanged: false,
            }
        );
        assert_eq!(
            std::fs::read(vault_root.join("notes/original-name.md")).unwrap(),
            raw_v1
        );
        assert!(
            !vault_root
                .join("notes/Totally Different Heading.md")
                .exists(),
            "remote downlink must never trigger heading-based auto-rename"
        );
        assert!(storage.is_remote_write_echo(vault.vault_id, "notes/original-name.md", &rev_v1));
        assert!(storage.is_remote_write_echo(vault.vault_id, "NOTES/ORIGINAL-NAME.MD", &rev_v1));

        // Idempotent retry returns the exact cached outcome.
        let retry = storage
            .apply_remote_bytes(
                vault.vault_id,
                source_id,
                "notes/original-name.md",
                None,
                raw_v1,
                op1,
            )
            .unwrap();
        assert_eq!(retry, out1);

        // Different payload reusing the same op_id must be rejected.
        let bad_retry = storage
            .apply_remote_bytes(
                vault.vault_id,
                source_id,
                "notes/original-name.md",
                None,
                b"tampered",
                op1,
            )
            .unwrap_err();
        assert_eq!(bad_retry.code, ErrorCode::RevisionConflict);

        // Genuine local edit produces a different revision and immediately clears echo suppression.
        let local_rev = SourceRevision::from_bytes(b"local user edit");
        assert!(!storage.is_remote_write_echo(
            vault.vault_id,
            "notes/original-name.md",
            &local_rev
        ));
        assert!(
            !storage.is_remote_write_echo(vault.vault_id, "notes/original-name.md", &rev_v1),
            "observing a newer local revision must evict the stale suppression entry"
        );

        // Update existing remote file + remote rename preserves SourceId and exact bytes.
        let raw_v2 = b"\xEF\xBB\xBF# Another Heading\r\nUpdated body";
        let out2 = storage
            .apply_remote_bytes(
                vault.vault_id,
                source_id,
                "notes/renamed-remotely.md",
                Some(&rev_v1),
                raw_v2,
                OperationId::new(),
            )
            .unwrap();
        let rev_v2 = SourceRevision::from_bytes(raw_v2);
        assert_eq!(
            out2,
            ApplyRemoteBytesOutcome::Applied {
                source_id,
                relative_path: "notes/renamed-remotely.md".to_string(),
                new_revision: rev_v2.clone(),
                unchanged: false,
            }
        );
        assert!(!vault_root.join("notes/original-name.md").exists());
        assert_eq!(
            std::fs::read(vault_root.join("notes/renamed-remotely.md")).unwrap(),
            raw_v2
        );
        assert!(storage.is_remote_write_echo(vault.vault_id, "notes/renamed-remotely.md", &rev_v2));
    }

    #[test]
    fn apply_remote_bytes_detects_conflicts_and_commit_window_races_preserving_original_extension()
    {
        let (_tmp, storage, vault) = make_storage();
        let vault_root = PathBuf::from(&vault.root_path);

        // Binary PNG attachment created remotely, then modified locally -> conflict retains `.png`.
        let png_id = SourceId::new();
        let png_v1 = b"\x89PNG\r\n\x1a\noriginal-image-bytes";
        let rev1 = SourceRevision::from_bytes(png_v1);
        storage
            .apply_remote_bytes(
                vault.vault_id,
                png_id,
                "assets.v2/photo.png",
                None,
                png_v1,
                OperationId::new(),
            )
            .unwrap();

        let local_png = b"\x89PNG\r\n\x1a\nlocal-modified-image";
        std::fs::write(vault_root.join("assets.v2/photo.png"), local_png).unwrap();
        let remote_png_v2 = b"\x89PNG\r\n\x1a\nremote-modified-image";
        let conflict = storage
            .apply_remote_bytes(
                vault.vault_id,
                png_id,
                "assets.v2/photo.png",
                Some(&rev1),
                remote_png_v2,
                OperationId::new(),
            )
            .unwrap();
        match conflict {
            ApplyRemoteBytesOutcome::Conflict {
                recovery_ref,
                observed_revision,
                ..
            } => {
                assert!(
                    recovery_ref.ends_with(".png"),
                    "conflict recovery must preserve original `.png` extension: {recovery_ref}"
                );
                assert_eq!(
                    observed_revision,
                    Some(SourceRevision::from_bytes(local_png))
                );
                assert_eq!(std::fs::read(&recovery_ref).unwrap(), remote_png_v2);
                // Local disk file remains untouched.
                assert_eq!(
                    std::fs::read(vault_root.join("assets.v2/photo.png")).unwrap(),
                    local_png
                );
            }
            other => panic!("expected Conflict, got {other:?}"),
        }

        // Commit-window race on a `.canvas` file -> AppliedWithConflict preserving `.canvas`.
        let canvas_id = SourceId::new();
        let canvas_v1 = br#"{"nodes":[{"id":"1"}],"edges":[]}"#;
        let canvas_rev1 = SourceRevision::from_bytes(canvas_v1);
        storage
            .apply_remote_bytes(
                vault.vault_id,
                canvas_id,
                "boards/arch.canvas",
                None,
                canvas_v1,
                OperationId::new(),
            )
            .unwrap();

        let raced_local = br#"{"nodes":[{"id":"local-race"}],"edges":[]}"#;
        storage.set_before_replace_hook(Some(Arc::new(move |target| {
            std::fs::write(target, raced_local).unwrap();
        })));
        let canvas_v2 = br#"{"nodes":[{"id":"remote-v2"}],"edges":[]}"#;
        let raced_out = storage
            .apply_remote_bytes(
                vault.vault_id,
                canvas_id,
                "boards/arch.canvas",
                Some(&canvas_rev1),
                canvas_v2,
                OperationId::new(),
            )
            .unwrap();
        storage.set_before_replace_hook(None);

        match raced_out {
            ApplyRemoteBytesOutcome::AppliedWithConflict {
                conflicting_backup_ref,
                ..
            } => {
                assert!(
                    conflicting_backup_ref.ends_with(".canvas"),
                    "window conflict backup must preserve `.canvas` extension: {conflicting_backup_ref}"
                );
                assert_eq!(std::fs::read(&conflicting_backup_ref).unwrap(), raced_local);
                assert_eq!(
                    std::fs::read(vault_root.join("boards/arch.canvas")).unwrap(),
                    canvas_v2
                );
            }
            other => panic!("expected AppliedWithConflict, got {other:?}"),
        }

        // Cross-platform fold-key collision with a different SourceId must NOT overwrite.
        let other_id = SourceId::new();
        let fold_conflict = storage
            .apply_remote_bytes(
                vault.vault_id,
                other_id,
                "BOARDS/ARCH.CANVAS",
                None,
                b"other-source-payload",
                OperationId::new(),
            )
            .unwrap();
        assert!(matches!(
            fold_conflict,
            ApplyRemoteBytesOutcome::Conflict { .. }
        ));
        assert_eq!(
            std::fs::read(vault_root.join("boards/arch.canvas")).unwrap(),
            canvas_v2
        );
    }

    #[test]
    fn remote_echo_suppressor_expires_after_ttl() {
        let suppressor = RemoteEchoSuppressor::with_ttl(Duration::from_millis(20), 4);
        let vault_id = VaultId::new();
        let rev = SourceRevision::from_bytes(b"remote bytes");
        suppressor.record(vault_id, "a/b.md", &rev);
        assert!(suppressor.is_suppressed(vault_id, "a/b.md", &rev));
        std::thread::sleep(Duration::from_millis(35));
        assert!(!suppressor.is_suppressed(vault_id, "a/b.md", &rev));
    }

    #[test]
    fn attachment_governance_detects_canvas_refs_and_remote_only_duplicates() {
        let tmp = tempfile::tempdir().unwrap();
        let profile = tmp.path().join("profile");
        let vault_root = tmp.path().join("vault");
        let cache_dir = tmp.path().join("cache");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::create_dir_all(vault_root.join("assets")).unwrap();
        std::fs::create_dir_all(&cache_dir).unwrap();

        let storage =
            LocalVaultStorage::open(&profile.join("state.sqlite"), profile.join("config.toml"))
                .unwrap();
        let vault = storage.open_vault(&vault_root).unwrap();

        // Local attachment referenced ONLY from a `.canvas` whiteboard.
        let shared_payload = b"identical-attachment-bytes-1234567890";
        std::fs::write(vault_root.join("assets/diagram.png"), shared_payload).unwrap();
        // Local unreferenced attachment.
        std::fs::write(vault_root.join("assets/orphan.bin"), b"orphan-data").unwrap();
        // Evictable cache file.
        std::fs::write(cache_dir.join("cached.blob"), b"0123456789").unwrap();
        // Canvas referencing `assets/diagram.png` via a file node.
        std::fs::write(
            vault_root.join("board.canvas"),
            r#"{"nodes":[{"id":"n1","type":"file","file":"assets/diagram.png","x":0,"y":0,"width":200,"height":120}],"edges":[]}"#,
        )
        .unwrap();

        let shared_hash = format!("b3:{}", blake3::hash(shared_payload).to_hex());
        let remote_id = SourceId::new();
        let report = storage
            .inspect_attachment_governance_with_query(
                vault.vault_id,
                &AttachmentGovernanceQuery {
                    evictable_cache_dirs: vec![cache_dir],
                    remote_only_attachments: vec![RemoteAttachmentSnapshot {
                        source_id: remote_id,
                        relative_path: "assets/diagram-copy.png".to_string(),
                        size_bytes: shared_payload.len() as u64,
                        blake3_hash: shared_hash,
                        modified_unix_ms: Some(1_700_000_000_000),
                    }],
                    filter: weftleaf_core::AttachmentGovernanceFilter::All,
                    sort: weftleaf_core::AttachmentGovernanceSort::SizeDesc,
                    limit: None,
                },
            )
            .unwrap();

        assert_eq!(report.evictable_cache_bytes, 10);
        assert_eq!(report.evictable_cache_files, 1);
        assert_eq!(report.vault_attachment_count, 2);
        assert_eq!(
            report.vault_attachment_bytes,
            (shared_payload.len() + "orphan-data".len()) as u64
        );
        assert_eq!(report.remote_only_attachment_count, 1);
        assert_eq!(
            report.remote_only_attachment_bytes,
            shared_payload.len() as u64
        );
        assert_eq!(report.total_analyzed_attachments, 3);
        assert_eq!(report.duplicate_attachment_count, 2);
        assert_eq!(
            report.duplicate_reclaimable_bytes,
            shared_payload.len() as u64
        );
        // `assets/diagram.png` is referenced by `board.canvas`; `orphan.bin` and `diagram-copy.png` are unreferenced.
        assert_eq!(report.unreferenced_attachment_count, 2);

        let diagram = report
            .entries
            .iter()
            .find(|e| e.relative_path == "assets/diagram.png")
            .unwrap();
        assert_eq!(diagram.referenced_by_count, 1);
        assert_eq!(diagram.duplicate_group_size, 2);
        assert!(diagram.materialized_locally);

        let remote_copy = report
            .entries
            .iter()
            .find(|e| e.relative_path == "assets/diagram-copy.png")
            .unwrap();
        assert_eq!(remote_copy.source_id, Some(remote_id));
        assert!(!remote_copy.materialized_locally);
        assert_eq!(remote_copy.duplicate_group_size, 2);

        // Filtered query keeps vault-wide summary totals while filtering `entries`.
        let dup_only = storage
            .inspect_attachment_governance_with_query(
                vault.vault_id,
                &AttachmentGovernanceQuery {
                    remote_only_attachments: vec![RemoteAttachmentSnapshot {
                        source_id: remote_id,
                        relative_path: "assets/diagram-copy.png".to_string(),
                        size_bytes: shared_payload.len() as u64,
                        blake3_hash: format!("b3:{}", blake3::hash(shared_payload).to_hex()),
                        modified_unix_ms: None,
                    }],
                    filter: weftleaf_core::AttachmentGovernanceFilter::Duplicates,
                    ..AttachmentGovernanceQuery::default()
                },
            )
            .unwrap();
        assert_eq!(dup_only.total_analyzed_attachments, 3);
        assert_eq!(dup_only.entries.len(), 2);
        assert!(dup_only.entries.iter().all(|e| e.duplicate_group_size > 1));
    }

    #[test]
    fn move_document_supports_subfolders_dir_creation_conflict_and_preserves_source_id() {
        let (_dir, storage, vault) = make_storage();
        let created = storage
            .create_document(CreateDocumentRequest {
                vault_id: vault.vault_id,
                relative_path: "inbox/draft.md".to_string(),
                content: "# Draft\n\nBody".to_string(),
                operation_id: OperationId::new(),
                auto_rename_on_conflict: false,
            })
            .unwrap();

        let dirs = storage.list_vault_directories(vault.vault_id).unwrap();
        assert_eq!(dirs, vec!["".to_string(), "inbox".to_string()]);

        let missing_err = storage
            .move_document(MoveDocumentRequest {
                vault_id: vault.vault_id,
                relative_path: "inbox/draft.md".to_string(),
                target_dir: "Archive/2026".to_string(),
                expected_revision: Some(created.revision.clone()),
                create_missing_dirs: false,
                operation_id: OperationId::new(),
            })
            .unwrap_err();
        assert_eq!(missing_err.code, ErrorCode::NotFound);

        let moved = storage
            .move_document(MoveDocumentRequest {
                vault_id: vault.vault_id,
                relative_path: "inbox/draft.md".to_string(),
                target_dir: "Archive/2026".to_string(),
                expected_revision: Some(created.revision.clone()),
                create_missing_dirs: true,
                operation_id: OperationId::new(),
            })
            .unwrap();
        assert_eq!(moved.source_id, Some(created.source_id));
        assert_eq!(moved.new_relative_path, "Archive/2026/draft.md");
        assert!(moved.created_dir);

        storage
            .create_document(CreateDocumentRequest {
                vault_id: vault.vault_id,
                relative_path: "draft.md".to_string(),
                content: "# Root Draft".to_string(),
                operation_id: OperationId::new(),
                auto_rename_on_conflict: false,
            })
            .unwrap();
        let conflict = storage
            .move_document(MoveDocumentRequest {
                vault_id: vault.vault_id,
                relative_path: "Archive/2026/draft.md".to_string(),
                target_dir: String::new(),
                expected_revision: None,
                create_missing_dirs: false,
                operation_id: OperationId::new(),
            })
            .unwrap_err();
        assert_eq!(conflict.code, ErrorCode::RevisionConflict);

        let illegal = storage
            .move_document(MoveDocumentRequest {
                vault_id: vault.vault_id,
                relative_path: "Archive/2026/draft.md".to_string(),
                target_dir: ".weftleaf/history".to_string(),
                expected_revision: None,
                create_missing_dirs: true,
                operation_id: OperationId::new(),
            })
            .unwrap_err();
        assert_eq!(illegal.code, ErrorCode::InvalidPath);
    }

    #[test]
    fn merge_documents_preserves_target_encoding_creates_snapshot_and_handles_self_merge() {
        let (_dir, storage, vault) = make_storage();
        let target_path = PathBuf::from(&vault.root_path).join("target.md");
        let mut target_raw = vec![0xEF, 0xBB, 0xBF];
        target_raw.extend_from_slice(b"# Target\r\n\r\nLine 1\r\n");
        std::fs::write(&target_path, &target_raw).unwrap();

        let source_doc = storage
            .create_document(CreateDocumentRequest {
                vault_id: vault.vault_id,
                relative_path: "source.md".to_string(),
                content: "# Source\n\nMerged body".to_string(),
                operation_id: OperationId::new(),
                auto_rename_on_conflict: false,
            })
            .unwrap();

        let self_err = storage
            .merge_documents(MergeDocumentsRequest {
                vault_id: vault.vault_id,
                source_relative_path: "target.md".to_string(),
                target_relative_path: "target.md".to_string(),
                expected_source_revision: None,
                expected_target_revision: None,
                delete_source: false,
                operation_id: OperationId::new(),
            })
            .unwrap_err();
        assert_eq!(self_err.code, ErrorCode::InvalidPath);

        let merged = storage
            .merge_documents(MergeDocumentsRequest {
                vault_id: vault.vault_id,
                source_relative_path: "source.md".to_string(),
                target_relative_path: "target.md".to_string(),
                expected_source_revision: Some(source_doc.revision.clone()),
                expected_target_revision: None,
                delete_source: false,
                operation_id: OperationId::new(),
            })
            .unwrap();
        assert!(!merged.source_deleted);
        assert_eq!(
            merged.target_updated_content,
            "# Target\n\nLine 1\n\n# Source\n\nMerged body"
        );
        let disk_after = std::fs::read(&target_path).unwrap();
        assert!(disk_after.starts_with(&[0xEF, 0xBB, 0xBF]));
        assert!(disk_after.windows(2).any(|w| w == b"\r\n"));

        let history = storage
            .list_document_history(vault.vault_id, "target.md")
            .unwrap();
        assert_eq!(history.snapshots.len(), 1);
        assert_eq!(history.snapshots[0].reason, "before_merge");
    }

    #[test]
    fn version_history_captures_auto_save_follows_move_and_restores_with_backup() {
        let (_dir, storage, vault) = make_storage();
        let created = storage
            .create_document(CreateDocumentRequest {
                vault_id: vault.vault_id,
                relative_path: "note.md".to_string(),
                content: "# V1\n\nInitial".to_string(),
                operation_id: OperationId::new(),
                auto_rename_on_conflict: false,
            })
            .unwrap();

        let SaveDocumentOutcome::Saved {
            new_revision: v2_rev,
            ..
        } = storage
            .save_document(SaveDocumentRequest {
                vault_id: vault.vault_id,
                source_id: created.source_id,
                expected_revision: created.revision.clone(),
                content: "# V2\n\nEdited".to_string(),
                encoding: created.encoding,
                operation_id: OperationId::new(),
                options: Default::default(),
            })
            .unwrap()
        else {
            panic!("expected Saved outcome");
        };

        storage
            .move_document(MoveDocumentRequest {
                vault_id: vault.vault_id,
                relative_path: "note.md".to_string(),
                target_dir: "Moved".to_string(),
                expected_revision: Some(v2_rev.clone()),
                create_missing_dirs: true,
                operation_id: OperationId::new(),
            })
            .unwrap();

        let history = storage
            .list_document_history(vault.vault_id, "Moved/note.md")
            .unwrap();
        assert_eq!(history.snapshots.len(), 1);
        assert_eq!(history.snapshots[0].reason, "auto_save");
        assert_eq!(history.current_content, "# V2\n\nEdited");

        let detail = storage
            .read_document_snapshot(vault.vault_id, history.snapshots[0].snapshot_id)
            .unwrap();
        assert_eq!(detail.content, "# V1\n\nInitial");

        let restored = storage
            .restore_document_snapshot(RestoreDocumentSnapshotRequest {
                vault_id: vault.vault_id,
                relative_path: "Moved/note.md".to_string(),
                snapshot_id: history.snapshots[0].snapshot_id,
                expected_revision: Some(v2_rev),
                operation_id: OperationId::new(),
            })
            .unwrap();
        assert_eq!(restored.restored_content, "# V1\n\nInitial");
        assert!(restored.backup_snapshot_id.is_some());

        let after_history = storage
            .list_document_history(vault.vault_id, "Moved/note.md")
            .unwrap();
        assert_eq!(after_history.snapshots.len(), 2);
        assert_eq!(after_history.snapshots[0].reason, "before_restore");
        let backup_detail = storage
            .read_document_snapshot(vault.vault_id, after_history.snapshots[0].snapshot_id)
            .unwrap();
        assert_eq!(backup_detail.content, "# V2\n\nEdited");
    }
}

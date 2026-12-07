use std::path::PathBuf;

use weftleaf_core::{OperationId, SourceId, SourceRevision, VaultId};

use crate::error::SyncError;
use crate::protocol::ChangeKind;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaterializedState {
    Materialized,
    MetadataOnly,
    Pinned,
}

impl MaterializedState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Materialized => "materialized",
            Self::MetadataOnly => "metadata_only",
            Self::Pinned => "pinned",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw {
            "metadata_only" => Self::MetadataOnly,
            "pinned" => Self::Pinned,
            _ => Self::Materialized,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutboxStatus {
    Pending,
    Uploading,
    Committing,
    Conflict,
    Error,
}

impl OutboxStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Uploading => "uploading",
            Self::Committing => "committing",
            Self::Conflict => "conflict",
            Self::Error => "error",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw {
            "uploading" => Self::Uploading,
            "committing" => Self::Committing,
            "conflict" => Self::Conflict,
            "error" => Self::Error,
            _ => Self::Pending,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferStatus {
    Queued,
    Running,
    Paused,
    Completed,
    Failed,
}

impl TransferStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Paused => "paused",
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw {
            "running" => Self::Running,
            "paused" => Self::Paused,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            _ => Self::Queued,
        }
    }
}

/// Controls whether non-Markdown/non-Canvas binary attachments are downloaded eagerly or lazily.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachmentSyncPolicy {
    /// Desktop default: materialize all files locally.
    Eager,
    /// Mobile default: materialize `.md`/`.canvas`, leave attachments `metadata_only` (0 B downloaded
    /// until explicitly opened or pinned offline).
    Lazy,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncBinding {
    pub vault_id: VaultId,
    pub server_url: String,
    pub server_id: String,
    pub remote_vault_id: VaultId,
    pub device_id: String,
    pub vault_epoch: Option<String>,
    pub enc_mode: String,
    pub applied_cursor: u64,
    pub bootstrap_watermark: Option<u64>,
    pub bootstrap_page_token: Option<String>,
    pub sync_enabled: bool,
    pub last_synced_at_ms: Option<i64>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncObject {
    pub vault_id: VaultId,
    pub source_id: SourceId,
    pub base_head_version: u64,
    pub base_path: Option<String>,
    pub base_path_fold_key: Option<String>,
    pub base_blob_id: Option<String>,
    pub base_byte_length: Option<u64>,
    pub base_deleted: bool,
    pub ancestor_blob_id: Option<String>,
    pub materialized_state: MaterializedState,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncOutboxItem {
    pub op_id: OperationId,
    pub vault_id: VaultId,
    pub source_id: SourceId,
    pub expected_head_version: u64,
    pub kind: ChangeKind,
    pub target_path: Option<String>,
    pub target_path_fold_key: Option<String>,
    pub blob_id: Option<String>,
    pub byte_length: Option<u64>,
    pub staged_blob_path: Option<String>,
    pub status: OutboxStatus,
    pub attempt_count: u32,
    pub next_attempt_at_ms: Option<i64>,
    pub last_error_code: Option<String>,
    pub last_error: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncTransfer {
    pub transfer_id: String,
    pub vault_id: VaultId,
    pub direction: String,
    pub op_id: Option<OperationId>,
    pub blob_id: String,
    pub upload_id: Option<String>,
    pub total_bytes: u64,
    pub completed_bytes: u64,
    pub part_size: Option<u64>,
    pub completed_parts: Vec<u32>,
    pub temp_file_path: String,
    pub os_task_id: Option<String>,
    pub status: TransferStatus,
    pub expires_at_ms: Option<i64>,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalVaultFile {
    pub source_id: SourceId,
    pub relative_path: String,
    pub revision: SourceRevision,
    pub byte_length: u64,
    pub mime_hint: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalScanResult {
    pub mount_marker_ok: bool,
    pub files: Vec<LocalVaultFile>,
    pub scan_errors: Vec<String>,
}

impl LocalScanResult {
    /// Only when the vault mount marker is valid AND the full scan had zero I/O or permission
    /// errors may the sync engine infer that missing local files were intentionally deleted.
    pub fn may_infer_deletes(&self) -> bool {
        self.mount_marker_ok && self.scan_errors.is_empty()
    }
}

#[derive(Debug, Clone)]
pub struct ConflictCopyInput<'a> {
    pub vault_id: VaultId,
    pub source_id: SourceId,
    pub relative_path: &'a str,
    pub base_revision: SourceRevision,
    pub recovery_id: String,
    pub bytes: &'a [u8],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteApplyResult {
    Applied {
        new_revision: SourceRevision,
    },
    Conflict {
        recovery_ref: String,
        reason: String,
    },
}

/// Narrow storage interface decoupling `weftleaf-sync` from SQLite and platform filesystems.
pub trait SyncStore: Send + Sync {
    fn get_binding(&self, vault_id: VaultId) -> Result<Option<SyncBinding>, SyncError>;
    fn upsert_binding(&self, binding: &SyncBinding) -> Result<(), SyncError>;

    fn get_object(
        &self,
        vault_id: VaultId,
        source_id: SourceId,
    ) -> Result<Option<SyncObject>, SyncError>;
    fn list_objects(&self, vault_id: VaultId) -> Result<Vec<SyncObject>, SyncError>;
    fn upsert_object(&self, object: &SyncObject) -> Result<(), SyncError>;
    fn clear_objects(&self, vault_id: VaultId) -> Result<(), SyncError>;

    fn list_outbox(&self, vault_id: VaultId) -> Result<Vec<SyncOutboxItem>, SyncError>;
    fn upsert_outbox(&self, item: &SyncOutboxItem) -> Result<(), SyncError>;
    fn delete_outbox(&self, op_id: OperationId) -> Result<(), SyncError>;
    fn delete_outbox_for_source(
        &self,
        vault_id: VaultId,
        source_id: SourceId,
    ) -> Result<(), SyncError>;

    fn get_transfer(&self, transfer_id: &str) -> Result<Option<SyncTransfer>, SyncError>;
    fn upsert_transfer(&self, transfer: &SyncTransfer) -> Result<(), SyncError>;
    fn delete_transfer(&self, transfer_id: &str) -> Result<(), SyncError>;

    /// Full vault file scan independent of FTS5 (covers `.md`, `.canvas`, and attachments).
    fn scan_vault(&self, vault_id: VaultId) -> Result<LocalScanResult, SyncError>;

    /// Reads the raw bytes of a local file inside the vault by relative path, if present.
    fn read_local_file(
        &self,
        vault_id: VaultId,
        relative_path: &str,
    ) -> Result<Option<Vec<u8>>, SyncError>;

    /// Copies or writes exact bytes to a staged outbox file so concurrent user edits do not mutate
    /// in-flight upload payloads. Returns the staged path string.
    fn stage_outbox_bytes(
        &self,
        vault_id: VaultId,
        op_id: OperationId,
        bytes: &[u8],
    ) -> Result<String, SyncError>;

    /// Reads previously staged outbox bytes from disk.
    fn read_staged_bytes(&self, staged_path: &str) -> Result<Vec<u8>, SyncError>;

    /// Removes a staged outbox snapshot file (best-effort if already removed).
    fn remove_staged_bytes(&self, staged_path: &str) -> Result<(), SyncError>;

    /// Saves a text ancestor snapshot under `sync-bases/<vault_id>/<blob_id>` for future 3-way merges.
    fn save_ancestor_bytes(
        &self,
        vault_id: VaultId,
        blob_id: &str,
        bytes: &[u8],
    ) -> Result<(), SyncError>;

    /// Loads a previously saved text ancestor snapshot for 3-way merge.
    fn load_ancestor_bytes(
        &self,
        vault_id: VaultId,
        blob_id: &str,
    ) -> Result<Option<Vec<u8>>, SyncError>;

    /// Applies remote bytes directly onto `target_path` for `source_id` without heading auto-rename,
    /// registering watcher echo suppression and preserving exact raw bytes.
    fn apply_remote_bytes(
        &self,
        vault_id: VaultId,
        source_id: SourceId,
        target_path: &str,
        expected_local_rev: Option<&SourceRevision>,
        bytes: &[u8],
        op_id: OperationId,
    ) -> Result<RemoteApplyResult, SyncError>;

    /// Deletes a local file on remote delete when its disk content matches `expected_local_rev`.
    /// Returns `Ok(true)` if removed or already absent, `Ok(false)` if local file diverged.
    fn apply_remote_delete(
        &self,
        vault_id: VaultId,
        source_id: SourceId,
        relative_path: &str,
        expected_local_rev: Option<&SourceRevision>,
    ) -> Result<bool, SyncError>;

    /// Writes a conflict copy preserving the original file extension into `.weftleaf/recovery/`
    /// and records it in persistent `recovery_records`.
    fn record_conflict_copy(&self, input: ConflictCopyInput<'_>) -> Result<String, SyncError>;

    /// Allocates a temporary file path for resumable attachment downloads.
    fn allocate_download_temp_path(&self, vault_id: VaultId, transfer_id: &str) -> PathBuf;

    /// Publishes a verified downloaded attachment temp file either into the evictable blob cache
    /// (`pin_offline = false`) or directly into the vault (`pin_offline = true`).
    fn publish_downloaded_attachment(
        &self,
        vault_id: VaultId,
        source_id: SourceId,
        relative_path: &str,
        blob_id: &str,
        temp_file: &std::path::Path,
        pin_offline: bool,
    ) -> Result<PathBuf, SyncError>;
}

pub fn is_text_sync_path(relative_path: &str) -> bool {
    let lower = relative_path.to_ascii_lowercase();
    lower.ends_with(".md") || lower.ends_with(".markdown")
}

pub fn is_eager_mobile_path(relative_path: &str) -> bool {
    let lower = relative_path.to_ascii_lowercase();
    lower.ends_with(".md") || lower.ends_with(".markdown") || lower.ends_with(".canvas")
}

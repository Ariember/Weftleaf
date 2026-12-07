use serde::{Deserialize, Serialize};

use crate::model::{SourceId, VaultId};

/// High-level sync runtime state reported by `weftleafd` for a local vault.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncStateKind {
    #[default]
    Unbound,
    Idle,
    Syncing,
    Paused,
    AuthRequired,
    Error,
}

impl SyncStateKind {
    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::Unbound => "未绑定",
            Self::Idle => "已同步",
            Self::Syncing => "同步中…",
            Self::Paused => "已暂停",
            Self::AuthRequired => "凭据已失效",
            Self::Error => "同步异常",
        }
    }
}

/// Request sent by desktop/CLI to pair a local `VaultKind::Notes` vault with a sync server.
///
/// Either `server_url` + `pairing_code` may be supplied separately, OR `pairing_code` may contain
/// the full JSON QR payload emitted by `weftleaf-server pair --qr` (in which case `server_url` can
/// be left blank and will be populated from the payload).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncPairingRequest {
    pub vault_id: VaultId,
    #[serde(default)]
    pub server_url: String,
    pub pairing_code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_vault_id: Option<VaultId>,
}

/// Toggle cloud sync pause/resume for a bound vault without discarding binding or outbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncSetEnabledRequest {
    pub vault_id: VaultId,
    pub enabled: bool,
}

/// Unbind a local vault from its sync server (never deletes local notes or attachments).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncUnbindRequest {
    pub vault_id: VaultId,
    #[serde(default)]
    pub revoke_remote_device: bool,
}

/// Live cloud sync status snapshot for a local vault.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncBindingStatus {
    pub vault_id: VaultId,
    pub bound: bool,
    pub state: SyncStateKind,
    pub sync_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_vault_id: Option<VaultId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault_epoch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enc_mode: Option<String>,
    pub applied_cursor: u64,
    pub pending_outbox_count: usize,
    pub conflict_outbox_count: usize,
    pub unresolved_recovery_count: usize,
    pub sse_connected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_synced_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

impl SyncBindingStatus {
    pub fn unbound(vault_id: VaultId, unresolved_recovery_count: usize) -> Self {
        Self {
            vault_id,
            bound: false,
            state: SyncStateKind::Unbound,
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
            sse_connected: false,
            last_synced_at_ms: None,
            last_error: None,
        }
    }
}

/// Result summary returned after an explicit `TriggerSyncNow` pass.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncTriggerReport {
    pub vault_id: VaultId,
    pub bootstrapped: bool,
    pub enqueued_puts: usize,
    pub enqueued_deletes: usize,
    pub pushed_commits: usize,
    pub pulled_changes: usize,
    pub auto_merged: usize,
    pub auto_composed_rename_edits: usize,
    pub conflicts_recorded: usize,
    pub applied_cursor: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault_epoch: Option<String>,
}

/// Maximum attachment entries returned in a single governance inspection frame.
pub const MAX_ATTACHMENT_GOVERNANCE_ENTRIES: usize = 200;

/// Filter applied to attachment governance inspection results across desktop, CLI, and mobile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentGovernanceFilter {
    #[default]
    All,
    Duplicates,
    Unreferenced,
}

impl AttachmentGovernanceFilter {
    pub const ALL: &'static [Self] = &[Self::All, Self::Duplicates, Self::Unreferenced];

    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::All => "全部附件",
            Self::Duplicates => "重复文件",
            Self::Unreferenced => "未被正文引用",
        }
    }
}

/// Sort order for attachment governance entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentGovernanceSort {
    #[default]
    SizeDesc,
    PathAsc,
    ModifiedDesc,
}

fn default_materialized_locally() -> bool {
    true
}

/// Single non-Markdown, non-Canvas attachment entry inside a Vault (an original user file).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentGovernanceEntry {
    /// Stable `SourceId` when tracked in `state.sqlite` or `sync_objects`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<SourceId>,
    pub relative_path: String,
    pub size_bytes: u64,
    pub blake3_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified_unix_ms: Option<i64>,
    /// Number of Markdown/Canvas documents referencing this attachment.
    /// Zero references NEVER implies auto-deletion; the file remains a first-class user original.
    pub referenced_by_count: usize,
    /// Number of files in the vault sharing identical content bytes (>1 indicates duplicate).
    pub duplicate_group_size: usize,
    /// `true` when the attachment original bytes currently exist on local vault storage;
    /// `false` for mobile lazy `MetadataOnly` entries whose analysis used synced metadata (0 B downloaded).
    #[serde(default = "default_materialized_locally")]
    pub materialized_locally: bool,
}

/// Attachment & local cache space governance summary (CLOUD_SYNC_SPEC §01.4, §07.3).
///
/// Strictly separates evictable local profile cache from first-class Vault originals.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentGovernanceReport {
    pub vault_id: VaultId,
    /// Evictable local cache bytes under `<profile>/cache/` or mobile `cacheDir/{blobs,thumbnails}`
    /// (safe to clear without losing Vault originals).
    pub evictable_cache_bytes: u64,
    pub evictable_cache_files: usize,
    /// Total bytes of first-class attachment originals currently materialized inside the Vault folder.
    pub vault_attachment_bytes: u64,
    pub vault_attachment_count: usize,
    /// Lazy remote-only attachments tracked via sync metadata without local vault bytes (0 B on disk).
    #[serde(default)]
    pub remote_only_attachment_count: usize,
    #[serde(default)]
    pub remote_only_attachment_bytes: u64,
    /// Total attachments analyzed across materialized local originals and remote-only metadata.
    #[serde(default)]
    pub total_analyzed_attachments: usize,
    /// Bytes potentially reclaimable if duplicate attachment copies are manually consolidated.
    pub duplicate_reclaimable_bytes: u64,
    pub duplicate_attachment_count: usize,
    /// Attachments currently unreferenced by Markdown/Canvas notes (informational only; never auto-deleted).
    pub unreferenced_attachment_count: usize,
    pub unreferenced_attachment_bytes: u64,
    /// Filter applied to `entries` (`All` returns all entries up to the configured cap).
    #[serde(default)]
    pub filter_applied: AttachmentGovernanceFilter,
    /// Top attachment entries ordered by the requested sort (default size descending, capped).
    pub entries: Vec<AttachmentGovernanceEntry>,
    pub truncated: bool,
}

/// Returns whether a governance entry matches `filter`.
pub fn attachment_entry_matches_filter(
    entry: &AttachmentGovernanceEntry,
    filter: AttachmentGovernanceFilter,
) -> bool {
    match filter {
        AttachmentGovernanceFilter::All => true,
        AttachmentGovernanceFilter::Duplicates => entry.duplicate_group_size > 1,
        AttachmentGovernanceFilter::Unreferenced => entry.referenced_by_count == 0,
    }
}

/// Filters attachment governance entries using the shared cross-platform classification rules.
pub fn filter_attachment_governance_entries(
    entries: &[AttachmentGovernanceEntry],
    filter: AttachmentGovernanceFilter,
) -> Vec<&AttachmentGovernanceEntry> {
    entries
        .iter()
        .filter(|entry| attachment_entry_matches_filter(entry, filter))
        .collect()
}

/// Sorts attachment governance entries deterministically across desktop, CLI, and mobile.
pub fn sort_attachment_governance_entries(
    entries: &mut [AttachmentGovernanceEntry],
    sort: AttachmentGovernanceSort,
) {
    entries.sort_by(|a, b| match sort {
        AttachmentGovernanceSort::SizeDesc => b
            .size_bytes
            .cmp(&a.size_bytes)
            .then_with(|| a.relative_path.cmp(&b.relative_path)),
        AttachmentGovernanceSort::PathAsc => a.relative_path.cmp(&b.relative_path),
        AttachmentGovernanceSort::ModifiedDesc => b
            .modified_unix_ms
            .cmp(&a.modified_unix_ms)
            .then_with(|| b.size_bytes.cmp(&a.size_bytes))
            .then_with(|| a.relative_path.cmp(&b.relative_path)),
    });
}

/// Result of clearing evictable local sync cache for a vault (never touches Vault originals).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClearSyncCacheResponse {
    pub vault_id: VaultId,
    pub freed_bytes: u64,
    pub removed_files: usize,
}

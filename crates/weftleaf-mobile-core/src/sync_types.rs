//! UniFFI DTOs for cloud sync, pairing, conflict resolution, and lazy attachments (Stage 3).

use crate::types::{RecoveryKindDto, SyncBadgeDto};

/// Parsed payload of a `weftleaf-server pair --qr` JSON QR code.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PairingQrInfo {
    pub version: u32,
    pub server_url: String,
    pub server_id: String,
    pub code: String,
}

/// Request to exchange a one-time pairing code for a revocable device token.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PairDeviceInput {
    pub server_url: String,
    pub pairing_code: String,
    #[uniffi(default = None)]
    pub expected_server_id: Option<String>,
    pub device_name: String,
    /// Must remain `false` in production (ANDROID_SPEC §05.3); set `true` only for explicit
    /// local/LAN development testing over plain HTTP.
    #[uniffi(default = false)]
    pub allow_insecure_http: bool,
}

/// Remote vault authorized by a pairing response.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct RemoteVaultInfo {
    pub vault_id: String,
    pub display_name: String,
    pub vault_epoch: String,
    pub enc_mode: String,
}

/// Pairing response returned to Kotlin so `device_token` can be sealed in Android Keystore.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PairDeviceOutcome {
    pub device_id: String,
    pub device_token: String,
    pub server_id: String,
    pub server_url: String,
    pub vaults: Vec<RemoteVaultInfo>,
}

/// Binds a local `Notes` vault to a remote vault and injects the Keystore-managed token into memory.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct BindVaultSyncInput {
    pub vault_id: String,
    pub server_url: String,
    pub server_id: String,
    pub remote_vault_id: String,
    pub device_id: String,
    #[uniffi(default = "plain_v1")]
    pub enc_mode: String,
    pub device_token: String,
    #[uniffi(default = false)]
    pub allow_insecure_http: bool,
}

/// Unbinds a vault from cloud sync without ever deleting local notes or recovery files.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct UnbindVaultSyncInput {
    pub vault_id: String,
    #[uniffi(default = false)]
    pub revoke_remote_device: bool,
    #[uniffi(default = false)]
    pub allow_insecure_http: bool,
}

/// High-level sync state surfaced to Android UI and WorkManager.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum SyncStateDto {
    Unbound,
    Idle,
    Syncing,
    Paused,
    AuthRequired,
    Error,
}

/// Reason a sync pass was triggered (telemetry & scheduling context).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, uniffi::Enum)]
pub enum SyncTriggerDto {
    Foreground,
    #[default]
    Manual,
    AfterSave,
    BackgroundWork,
    NetworkRestored,
}

/// Controls whether non-Markdown/non-Canvas binary attachments download lazily or eagerly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, uniffi::Enum)]
pub enum AttachmentSyncPolicyDto {
    /// Mobile default: download 0 B of binary attachments until explicitly opened or pinned offline.
    #[default]
    Lazy,
    /// Download all binary attachments during sync passes.
    Eager,
}

/// Live cloud sync status for a local vault.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct VaultSyncStatusDto {
    pub vault_id: String,
    pub bound: bool,
    pub state: SyncStateDto,
    pub sync_enabled: bool,
    pub server_url: Option<String>,
    pub server_id: Option<String>,
    pub remote_vault_id: Option<String>,
    pub device_id: Option<String>,
    pub vault_epoch: Option<String>,
    pub enc_mode: Option<String>,
    pub applied_cursor: u64,
    pub pending_outbox_count: u64,
    pub conflict_outbox_count: u64,
    pub unresolved_recovery_count: u64,
    pub has_auth_token: bool,
    pub last_synced_at_ms: Option<i64>,
    pub last_error: Option<String>,
}

/// Input to execute a serialized bidirectional sync pass (foreground or WorkManager).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct RunSyncPassInput {
    pub vault_id: String,
    #[uniffi(default = None)]
    pub trigger: Option<SyncTriggerDto>,
    /// Optional time budget in milliseconds; when exceeded, cancels cleanly with `MobileError::Cancelled`.
    #[uniffi(default = None)]
    pub deadline_ms: Option<u64>,
    #[uniffi(default = None)]
    pub attachment_policy: Option<AttachmentSyncPolicyDto>,
    #[uniffi(default = false)]
    pub allow_insecure_http: bool,
}

/// Result summary of a completed sync pass.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct SyncPassSummaryDto {
    pub vault_id: String,
    pub bootstrapped: bool,
    pub enqueued_puts: u64,
    pub enqueued_deletes: u64,
    pub pushed_commits: u64,
    pub pulled_changes: u64,
    pub auto_merged: u64,
    pub auto_composed_rename_edits: u64,
    pub conflicts_recorded: u64,
    pub lazy_metadata_only: u64,
    pub applied_cursor: u64,
    pub vault_epoch: Option<String>,
    pub indexed_after_pull: bool,
    pub status: VaultSyncStatusDto,
}

/// Result of an offline local scan into `sync_outbox`.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct OutboxScanSummaryDto {
    pub vault_id: String,
    pub enqueued_puts: u64,
    pub enqueued_deletes: u64,
    pub total_pending: u64,
}

/// Diagnostic view of a persisted `sync_outbox` entry.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct SyncOutboxEntryDto {
    pub op_id: String,
    pub vault_id: String,
    pub source_id: String,
    pub kind: String,
    pub target_path: Option<String>,
    pub blob_id: Option<String>,
    pub byte_length: Option<u64>,
    pub status: String,
    pub attempt_count: u32,
    pub last_error_code: Option<String>,
    pub last_error: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// Safe preview metadata for a `.weftleaf/recovery/` conflict copy or draft.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct RecoveryPreviewDto {
    pub recovery_id: String,
    pub source_id: String,
    pub relative_path: String,
    pub recovery_path: String,
    pub kind: RecoveryKindDto,
    pub size_bytes: u64,
    pub is_text: bool,
    pub text_preview: Option<String>,
    pub truncated: bool,
}

/// Explicit user decision in the Conflict Recovery Center (ANDROID_SPEC §03.2).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum ConflictResolutionDto {
    /// Keep the current vault file as-is and mark this recovery record resolved.
    KeepCurrent,
    /// Overwrite the target vault file with the exact bytes from the recovery copy and enqueue sync.
    RestoreRecoveryCopy,
    /// Copy the recovery file to a new vault-relative path and mark this recovery record resolved.
    SaveAsCopy { target_relative_path: String },
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ResolveConflictInput {
    pub vault_id: String,
    pub recovery_id: String,
    pub resolution: ConflictResolutionDto,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ResolveConflictOutcome {
    pub recovery_id: String,
    pub resolved: bool,
    pub updated_path: Option<String>,
    pub new_revision: Option<String>,
    pub sync_badge: SyncBadgeDto,
}

/// Four mobile attachment materialization states (ANDROID_SPEC §03.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum AttachmentStateDto {
    RemoteOnly,
    Cached,
    Pinned,
    LocalPending,
}

/// Metadata and local file handle for a vault attachment (zero bytes downloaded during listing).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct AttachmentMetaDto {
    pub vault_id: String,
    pub source_id: String,
    pub relative_path: String,
    pub state: AttachmentStateDto,
    pub byte_length: u64,
    pub blob_id: Option<String>,
    pub local_path: Option<String>,
    pub has_partial_download: bool,
    pub downloaded_bytes: u64,
}

/// Request to download (or resume downloading) a remote attachment via HTTP Range requests.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct DownloadAttachmentInput {
    pub vault_id: String,
    pub source_id: String,
    /// `false` stores in evictable `cacheDir/blobs`; `true` pins into persistent `filesDir/vaults`.
    #[uniffi(default = false)]
    pub pin_offline: bool,
    /// Optional byte cap per invocation for chunked/resumable WorkManager jobs.
    #[uniffi(default = None)]
    pub max_bytes_this_call: Option<u64>,
    #[uniffi(default = false)]
    pub allow_insecure_http: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct DownloadAttachmentResultDto {
    pub vault_id: String,
    pub source_id: String,
    pub completed: bool,
    pub state: AttachmentStateDto,
    pub local_path: Option<String>,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
}

/// Imports a local file by temp path handle into the vault (streaming, no large FFI ByteArray).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ImportLocalFileInput {
    pub vault_id: String,
    pub source_temp_path: String,
    pub target_relative_path: String,
    #[uniffi(default = false)]
    pub auto_rename_on_conflict: bool,
}

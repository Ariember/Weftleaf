use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use serde::{Deserialize, Serialize};
use weftleaf_core::{OperationId, SourceId, SourceRevision, VaultId};

pub const SYNC_PROTOCOL_VERSION: u32 = 1;
pub const PAIRING_QR_VERSION: u32 = 1;
pub const ENC_MODE_PLAIN_V1: &str = "plain_v1";
pub const DEFAULT_INLINE_MAX_BYTES: u64 = 65_536;
pub const DEFAULT_PART_SIZE: u64 = 5 * 1024 * 1024;
pub const MAX_MISSING_BLOBS: usize = 100;
pub const MAX_PAGE_LIMIT: usize = 200;
pub const DEFAULT_PAGE_LIMIT: usize = 100;
pub const MAX_CHANGES_INLINE_BUDGET_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthResponse {
    pub status: String,
    pub sqlite_ok: bool,
    pub blob_store_ok: bool,
    pub server_id: String,
    pub protocol_version: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingQrPayload {
    pub v: u32,
    pub server_url: String,
    pub server_id: String,
    pub code: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairDeviceRequest {
    pub code: String,
    pub device_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultSummaryDto {
    pub vault_id: VaultId,
    pub display_name: String,
    pub vault_epoch: String,
    pub enc_mode: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairDeviceResponse {
    pub device_id: String,
    pub device_token: String,
    pub server_id: String,
    pub vaults: Vec<VaultSummaryDto>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BootstrapQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline_max_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BootstrapObject {
    pub source_id: SourceId,
    pub head_version: u64,
    pub path: String,
    pub path_fold_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_hint: Option<String>,
    pub blob_id: String,
    pub byte_length: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline_content_base64: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BootstrapResponse {
    pub vault_id: VaultId,
    pub vault_epoch: String,
    pub enc_mode: String,
    pub watermark_cursor: u64,
    pub objects: Vec<BootstrapObject>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangesQuery {
    pub after: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline_max_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_epoch: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Put,
    Delete,
}

impl ChangeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Put => "put",
            Self::Delete => "delete",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "put" => Some(Self::Put),
            "delete" => Some(Self::Delete),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncChange {
    pub cursor: u64,
    pub op_id: OperationId,
    pub source_id: SourceId,
    pub head_version: u64,
    pub kind: ChangeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_fold_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub byte_length: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline_content_base64: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangesResponse {
    pub vault_id: VaultId,
    pub vault_epoch: String,
    pub changes: Vec<SyncChange>,
    pub next_cursor: u64,
    pub has_more: bool,
    pub latest_cursor: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitRequest {
    pub vault_epoch: String,
    pub op_id: OperationId,
    pub source_id: SourceId,
    pub expected_head_version: u64,
    pub kind: ChangeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_fold_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub byte_length: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline_content_base64: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitReceipt {
    pub vault_epoch: String,
    pub op_id: OperationId,
    pub source_id: SourceId,
    pub head_version: u64,
    pub cursor: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictCode {
    HeadConflict,
    PathConflict,
    EpochChanged,
    OpIdConflict,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConflictObjectSnapshot {
    pub source_id: SourceId,
    pub head_version: u64,
    pub kind: ChangeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_fold_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub byte_length: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConflictResponse {
    pub code: ConflictCode,
    pub vault_epoch: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current: Option<ConflictObjectSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_occupant: Option<ConflictObjectSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissingBlobsRequest {
    pub blob_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissingBlobsResponse {
    pub missing: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UploadAction {
    Begin,
    Status,
    Complete,
    Abort,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadPartInfo {
    pub part_no: u32,
    pub byte_length: u64,
    pub part_hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadControlRequest {
    pub action: UploadAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upload_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_part_size: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadControlResponse {
    pub upload_id: String,
    pub vault_id: VaultId,
    pub blob_id: String,
    pub expected_size: u64,
    pub part_size: u64,
    pub status: String,
    pub expires_at_ms: i64,
    #[serde(default)]
    pub completed_parts: Vec<UploadPartInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncEventNotification {
    pub vault_id: VaultId,
    pub vault_epoch: String,
    pub latest_cursor: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiErrorBody {
    pub code: String,
    pub message: String,
}

/// Computes a deterministic hash over the semantic fields of a commit request so the server can
/// verify idempotent `op_id` retries (same params -> replay receipt; different params -> `409 op_id_conflict`).
pub fn compute_commit_request_hash(req: &CommitRequest) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(req.vault_epoch.as_bytes());
    hasher.update(b"\0");
    hasher.update(req.op_id.to_string().as_bytes());
    hasher.update(b"\0");
    hasher.update(req.source_id.to_string().as_bytes());
    hasher.update(b"\0");
    hasher.update(&req.expected_head_version.to_le_bytes());
    hasher.update(b"\0");
    hasher.update(req.kind.as_str().as_bytes());
    hasher.update(b"\0");
    if let Some(path) = &req.path {
        hasher.update(path.as_bytes());
    }
    hasher.update(b"\0");
    if let Some(fold) = &req.path_fold_key {
        hasher.update(fold.as_bytes());
    }
    hasher.update(b"\0");
    if let Some(blob_id) = &req.blob_id {
        hasher.update(blob_id.as_bytes());
    }
    hasher.update(b"\0");
    if let Some(len) = req.byte_length {
        hasher.update(&len.to_le_bytes());
    }
    format!("b3:{}", hasher.finalize().to_hex())
}

pub fn encode_inline_base64(bytes: &[u8]) -> String {
    BASE64_STANDARD.encode(bytes)
}

pub fn decode_inline_base64(encoded: &str) -> Result<Vec<u8>, String> {
    BASE64_STANDARD
        .decode(encoded)
        .map_err(|err| format!("invalid base64 inline payload: {err}"))
}

/// Validates an opaque protocol `blob_id` string.
///
/// In `plain_v1`, `blob_id` must be a valid `SourceRevision` (`b3:<64 lowercase/hex chars>`).
/// In future E2EE modes, opaque ASCII tokens (`1..=128` safe chars without path separators) are permitted.
pub fn validate_blob_id(blob_id: &str, enc_mode: &str) -> Result<(), String> {
    if enc_mode == ENC_MODE_PLAIN_V1 {
        SourceRevision::parse(blob_id.to_string())
            .map(|_| ())
            .map_err(|err| format!("invalid plain_v1 blob_id: {err}"))
    } else {
        if blob_id.is_empty() || blob_id.len() > 128 {
            return Err("blob_id length out of bounds".to_string());
        }
        if !blob_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'-' | b'_' | b'.'))
            || blob_id.contains("..")
        {
            return Err("blob_id contains unsafe characters".to_string());
        }
        Ok(())
    }
}

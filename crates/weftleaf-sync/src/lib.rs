pub mod error;
pub mod merge;
pub mod protocol;
pub mod store;

#[cfg(feature = "client")]
pub mod client;
#[cfg(feature = "client")]
pub mod engine;
#[cfg(feature = "local-storage")]
pub mod local_adapter;
#[cfg(feature = "client")]
pub mod webdav_client;
#[cfg(feature = "local-storage")]
pub mod webdav_engine;

pub use error::SyncError;
pub use merge::{
    MergeOutcome, RenameEditComposition, three_way_merge_markdown, try_compose_rename_and_edit,
};
pub use protocol::{
    ApiErrorBody, BootstrapObject, BootstrapQuery, BootstrapResponse, ChangeKind, ChangesQuery,
    ChangesResponse, CommitReceipt, CommitRequest, ConflictCode, ConflictObjectSnapshot,
    ConflictResponse, DEFAULT_INLINE_MAX_BYTES, DEFAULT_PAGE_LIMIT, DEFAULT_PART_SIZE,
    ENC_MODE_PLAIN_V1, HealthResponse, MAX_CHANGES_INLINE_BUDGET_BYTES, MAX_MISSING_BLOBS,
    MAX_PAGE_LIMIT, MissingBlobsRequest, MissingBlobsResponse, PAIRING_QR_VERSION,
    PairDeviceRequest, PairDeviceResponse, PairingQrPayload, SYNC_PROTOCOL_VERSION, SyncChange,
    SyncEventNotification, UploadAction, UploadControlRequest, UploadControlResponse,
    UploadPartInfo, VaultSummaryDto, compute_commit_request_hash, decode_inline_base64,
    encode_inline_base64, validate_blob_id,
};
pub use store::{
    AttachmentSyncPolicy, ConflictCopyInput, LocalScanResult, LocalVaultFile, MaterializedState,
    OutboxStatus, SyncBinding, SyncObject, SyncOutboxItem, SyncStore, SyncTransfer, TransferStatus,
    is_eager_document_path, is_text_sync_path,
};

#[cfg(feature = "client")]
pub use client::SyncHttpClient;
#[cfg(feature = "client")]
pub use engine::{FaultPoint, NoopFaultInjector, SyncEngine, SyncFaultInjector, SyncPassReport};
#[cfg(feature = "local-storage")]
pub use local_adapter::LocalVaultSyncAdapter;
#[cfg(feature = "client")]
pub use webdav_client::{WebDavClient, WebDavRemoteEntry};
#[cfg(feature = "local-storage")]
pub use webdav_engine::WebDavSyncEngine;

pub mod config;
pub mod document;
pub mod error;
pub mod model;
pub mod ports;
pub mod status;
pub mod text;
pub mod vault;

pub use config::{ConfigLoadOutcome, UserConfig};
pub use document::{
    CreateDocumentRequest, DocumentExternalState, DocumentReadMode, DocumentWriteOptions,
    OpenedDocument, RecoveryDraftRequest, RecoveryDraftSummary, RecoveryKind, SaveDocumentOutcome,
    SaveDocumentRequest,
};
pub use error::{CoreError, ErrorCode};
pub use model::{
    BufferRevision, DaemonInstanceId, IndexState, LineEnding, OperationId, RequestId, SourceId,
    SourceRevision, TextEncodingInfo, VaultId,
};
pub use ports::VaultStoragePort;
pub use status::{DaemonStatus, DiagnosticsReport, HealthInfo};
pub use text::{
    DecodedText, FULL_INTERACTIVE_MAX_BYTES, FULL_INTERACTIVE_MAX_LINE_CHARS,
    READ_ONLY_HARD_MAX_BYTES, decode_utf8_document, encode_utf8_document,
};
pub use vault::{DirectoryEntry, DirectoryEntryKind, DirectoryListing, VaultSummary};

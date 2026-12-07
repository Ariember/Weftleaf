use thiserror::Error;
use weftleaf_core::CoreError;

use crate::protocol::ConflictResponse;

#[derive(Debug, Error)]
pub enum SyncError {
    #[error("unauthorized: {0}")]
    Unauthorized(String),

    #[error("forbidden: {0}")]
    Forbidden(String),

    #[error("not found: {0}")]
    NotFound(String),

    #[error("vault epoch changed (server epoch: {vault_epoch:?})")]
    EpochChanged { vault_epoch: Option<String> },

    #[error("cursor expired; full resync required: {0}")]
    ResyncRequired(String),

    #[error("conflict: {1}")]
    Conflict(Box<ConflictResponse>, String),

    #[error("idempotency op_id conflict: {0}")]
    OpIdConflict(String),

    #[error("bad request: {0}")]
    BadRequest(String),

    #[error("rate limited: {0}")]
    RateLimited(String),

    #[error("integrity mismatch: {0}")]
    IntegrityMismatch(String),

    #[error("transport error: {0}")]
    Transport(String),

    #[error("sync operation cancelled")]
    Cancelled,

    #[error("fault injected at {0}")]
    FaultInjected(String),

    #[error("storage error: {0}")]
    Storage(#[from] CoreError),

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("internal sync error: {0}")]
    Internal(String),
}

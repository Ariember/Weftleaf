use thiserror::Error;
use weftleaf_core::{CoreError, ErrorCode};
use weftleaf_sync::SyncError;

/// Stable FFI error surfaced to Kotlin/Swift callers via UniFFI.
///
/// Field is named `detail` (not `message`) so UniFFI's generated Kotlin `Exception` subclasses
/// do not collide with `kotlin.Throwable.message`.
#[derive(Debug, Clone, PartialEq, Eq, Error, uniffi::Error)]
pub enum MobileError {
    #[error("not found: {detail}")]
    NotFound { detail: String },
    #[error("permission denied: {detail}")]
    PermissionDenied { detail: String },
    #[error("unauthorized: {detail}")]
    Unauthorized { detail: String },
    #[error("invalid path or input: {detail}")]
    InvalidPath { detail: String },
    #[error("unsupported encoding: {detail}")]
    UnsupportedEncoding { detail: String },
    #[error("content too large: {detail}")]
    TooLarge { detail: String },
    #[error("revision conflict: {detail}")]
    RevisionConflict { detail: String },
    #[error("stale revision: {detail}")]
    StaleRevision { detail: String },
    #[error("engine busy or closed: {detail}")]
    Busy { detail: String },
    #[error("operation cancelled: {detail}")]
    Cancelled { detail: String },
    #[error("source unreadable: {detail}")]
    SourceUnreadable { detail: String },
    #[error("index unavailable: {detail}")]
    IndexUnavailable { detail: String },
    #[error("network error: {detail}")]
    Network { detail: String },
    #[error("rate limited: {detail}")]
    RateLimited { detail: String },
    #[error("unsupported operation: {detail}")]
    UnsupportedOperation { detail: String },
    #[error("internal error: {detail}")]
    Internal { detail: String },
}

impl MobileError {
    pub fn invalid_input(detail: impl Into<String>) -> Self {
        Self::InvalidPath {
            detail: detail.into(),
        }
    }

    pub fn permission_denied(detail: impl Into<String>) -> Self {
        Self::PermissionDenied {
            detail: detail.into(),
        }
    }

    pub fn unauthorized(detail: impl Into<String>) -> Self {
        Self::Unauthorized {
            detail: detail.into(),
        }
    }

    pub fn not_found(detail: impl Into<String>) -> Self {
        Self::NotFound {
            detail: detail.into(),
        }
    }

    pub fn busy(detail: impl Into<String>) -> Self {
        Self::Busy {
            detail: detail.into(),
        }
    }

    pub fn cancelled(detail: impl Into<String>) -> Self {
        Self::Cancelled {
            detail: detail.into(),
        }
    }

    pub fn network(detail: impl Into<String>) -> Self {
        Self::Network {
            detail: detail.into(),
        }
    }

    pub fn internal(detail: impl Into<String>) -> Self {
        Self::Internal {
            detail: detail.into(),
        }
    }
}

impl From<CoreError> for MobileError {
    fn from(err: CoreError) -> Self {
        let detail = err.message;
        match err.code {
            ErrorCode::NotFound => Self::NotFound { detail },
            ErrorCode::PermissionDenied => Self::PermissionDenied { detail },
            ErrorCode::InvalidPath => Self::InvalidPath { detail },
            ErrorCode::UnsupportedEncoding => Self::UnsupportedEncoding { detail },
            ErrorCode::TooLarge => Self::TooLarge { detail },
            ErrorCode::RevisionConflict => Self::RevisionConflict { detail },
            ErrorCode::StaleRevision => Self::StaleRevision { detail },
            ErrorCode::Busy => Self::Busy { detail },
            ErrorCode::Cancelled => Self::Cancelled { detail },
            ErrorCode::SourceUnreadable => Self::SourceUnreadable { detail },
            ErrorCode::IndexUnavailable => Self::IndexUnavailable { detail },
            ErrorCode::VersionUnavailable
            | ErrorCode::ProtocolMismatch
            | ErrorCode::TransportDisconnected
            | ErrorCode::UnsupportedPlatform => Self::UnsupportedOperation { detail },
            ErrorCode::Internal => Self::Internal { detail },
        }
    }
}

impl From<SyncError> for MobileError {
    fn from(err: SyncError) -> Self {
        match err {
            SyncError::Unauthorized(detail) => Self::Unauthorized { detail },
            SyncError::Forbidden(detail) => Self::PermissionDenied { detail },
            SyncError::NotFound(detail) => Self::NotFound { detail },
            SyncError::BadRequest(detail) => Self::InvalidPath { detail },
            SyncError::RateLimited(detail) => Self::RateLimited { detail },
            SyncError::Transport(detail) => Self::Network { detail },
            SyncError::Cancelled => Self::Cancelled {
                detail: "sync operation cancelled".to_string(),
            },
            SyncError::Conflict(_, detail) | SyncError::OpIdConflict(detail) => {
                Self::RevisionConflict { detail }
            }
            SyncError::EpochChanged { vault_epoch } => Self::StaleRevision {
                detail: format!("vault epoch changed on server: {vault_epoch:?}"),
            },
            SyncError::ResyncRequired(detail) => Self::StaleRevision { detail },
            SyncError::IntegrityMismatch(detail) => Self::SourceUnreadable { detail },
            SyncError::Storage(core_err) => Self::from(core_err),
            SyncError::Io(io_err) => Self::Internal {
                detail: io_err.to_string(),
            },
            SyncError::FaultInjected(detail) | SyncError::Internal(detail) => {
                Self::Internal { detail }
            }
        }
    }
}

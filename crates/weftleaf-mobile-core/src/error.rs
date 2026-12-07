use thiserror::Error;
use weftleaf_core::{CoreError, ErrorCode};

/// Stable FFI error surfaced to Kotlin/Swift callers via UniFFI.
#[derive(Debug, Clone, PartialEq, Eq, Error, uniffi::Error)]
pub enum MobileError {
    #[error("not found: {message}")]
    NotFound { message: String },
    #[error("permission denied: {message}")]
    PermissionDenied { message: String },
    #[error("invalid path or input: {message}")]
    InvalidPath { message: String },
    #[error("unsupported encoding: {message}")]
    UnsupportedEncoding { message: String },
    #[error("content too large: {message}")]
    TooLarge { message: String },
    #[error("revision conflict: {message}")]
    RevisionConflict { message: String },
    #[error("stale revision: {message}")]
    StaleRevision { message: String },
    #[error("engine busy or closed: {message}")]
    Busy { message: String },
    #[error("operation cancelled: {message}")]
    Cancelled { message: String },
    #[error("source unreadable: {message}")]
    SourceUnreadable { message: String },
    #[error("index unavailable: {message}")]
    IndexUnavailable { message: String },
    #[error("unsupported operation: {message}")]
    UnsupportedOperation { message: String },
    #[error("internal error: {message}")]
    Internal { message: String },
}

impl MobileError {
    pub fn invalid_input(message: impl Into<String>) -> Self {
        Self::InvalidPath {
            message: message.into(),
        }
    }

    pub fn permission_denied(message: impl Into<String>) -> Self {
        Self::PermissionDenied {
            message: message.into(),
        }
    }

    pub fn busy(message: impl Into<String>) -> Self {
        Self::Busy {
            message: message.into(),
        }
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::Internal {
            message: message.into(),
        }
    }
}

impl From<CoreError> for MobileError {
    fn from(err: CoreError) -> Self {
        let message = err.message;
        match err.code {
            ErrorCode::NotFound => Self::NotFound { message },
            ErrorCode::PermissionDenied => Self::PermissionDenied { message },
            ErrorCode::InvalidPath => Self::InvalidPath { message },
            ErrorCode::UnsupportedEncoding => Self::UnsupportedEncoding { message },
            ErrorCode::TooLarge => Self::TooLarge { message },
            ErrorCode::RevisionConflict => Self::RevisionConflict { message },
            ErrorCode::StaleRevision => Self::StaleRevision { message },
            ErrorCode::Busy => Self::Busy { message },
            ErrorCode::Cancelled => Self::Cancelled { message },
            ErrorCode::SourceUnreadable => Self::SourceUnreadable { message },
            ErrorCode::IndexUnavailable => Self::IndexUnavailable { message },
            ErrorCode::VersionUnavailable
            | ErrorCode::ProtocolMismatch
            | ErrorCode::TransportDisconnected
            | ErrorCode::UnsupportedPlatform => Self::UnsupportedOperation { message },
            ErrorCode::Internal => Self::Internal { message },
        }
    }
}

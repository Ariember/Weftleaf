use std::fmt;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::model::{OperationId, RequestId};

/// Stable error codes shared across core, storage, daemon, protocol, GUI, and CLI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum ErrorCode {
    NotFound,
    PermissionDenied,
    InvalidPath,
    UnsupportedEncoding,
    TooLarge,
    RevisionConflict,
    StaleRevision,
    Busy,
    Cancelled,
    VersionUnavailable,
    SourceUnreadable,
    IndexUnavailable,
    ProtocolMismatch,
    TransportDisconnected,
    UnsupportedPlatform,
    Internal,
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Error)]
#[error("[{code}] {message}")]
pub struct CoreError {
    pub code: ErrorCode,
    pub message: String,
    pub recoverable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<RequestId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<OperationId>,
}

impl CoreError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        let recoverable = matches!(
            code,
            ErrorCode::RevisionConflict
                | ErrorCode::StaleRevision
                | ErrorCode::Busy
                | ErrorCode::Cancelled
                | ErrorCode::TransportDisconnected
                | ErrorCode::IndexUnavailable
                | ErrorCode::UnsupportedEncoding
        );
        Self {
            code,
            message: message.into(),
            recoverable,
            request_id: None,
            operation_id: None,
        }
    }

    pub fn with_recoverable(mut self, recoverable: bool) -> Self {
        self.recoverable = recoverable;
        self
    }

    pub fn with_request_id(mut self, request_id: RequestId) -> Self {
        self.request_id = Some(request_id);
        self
    }

    pub fn with_operation_id(mut self, operation_id: OperationId) -> Self {
        self.operation_id = Some(operation_id);
        self
    }
}

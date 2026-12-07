use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use thiserror::Error;
use weftleaf_sync::{ApiErrorBody, ConflictResponse};

#[derive(Debug, Error)]
pub enum ServerError {
    #[error("unauthorized: {0}")]
    Unauthorized(String),

    #[error("forbidden: {0}")]
    Forbidden(String),

    #[error("not found: {0}")]
    NotFound(String),

    #[error("bad request: {0}")]
    BadRequest(String),

    #[error("conflict")]
    Conflict(Box<ConflictResponse>),

    #[error("part conflict: {0}")]
    PartConflict(String),

    #[error("resync required: {0}")]
    ResyncRequired(String),

    #[error("range not satisfiable: {0}")]
    RangeNotSatisfiable(String),

    #[error("internal error: {0}")]
    Internal(String),
}

impl From<std::io::Error> for ServerError {
    fn from(err: std::io::Error) -> Self {
        Self::Internal(format!("io error: {err}"))
    }
}

impl From<rusqlite::Error> for ServerError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Internal(format!("sqlite error: {err}"))
    }
}

impl IntoResponse for ServerError {
    fn into_response(self) -> Response {
        match self {
            Self::Conflict(conflict) => (StatusCode::CONFLICT, Json(*conflict)).into_response(),
            Self::Unauthorized(msg) => (
                StatusCode::UNAUTHORIZED,
                Json(ApiErrorBody {
                    code: "unauthorized".to_string(),
                    message: msg,
                }),
            )
                .into_response(),
            Self::Forbidden(msg) => (
                StatusCode::FORBIDDEN,
                Json(ApiErrorBody {
                    code: "forbidden".to_string(),
                    message: msg,
                }),
            )
                .into_response(),
            Self::NotFound(msg) => (
                StatusCode::NOT_FOUND,
                Json(ApiErrorBody {
                    code: "not_found".to_string(),
                    message: msg,
                }),
            )
                .into_response(),
            Self::BadRequest(msg) => (
                StatusCode::BAD_REQUEST,
                Json(ApiErrorBody {
                    code: "bad_request".to_string(),
                    message: msg,
                }),
            )
                .into_response(),
            Self::PartConflict(msg) => (
                StatusCode::CONFLICT,
                Json(ApiErrorBody {
                    code: "part_conflict".to_string(),
                    message: msg,
                }),
            )
                .into_response(),
            Self::ResyncRequired(msg) => (
                StatusCode::GONE,
                Json(ApiErrorBody {
                    code: "resync_required".to_string(),
                    message: msg,
                }),
            )
                .into_response(),
            Self::RangeNotSatisfiable(msg) => (
                StatusCode::RANGE_NOT_SATISFIABLE,
                Json(ApiErrorBody {
                    code: "range_not_satisfiable".to_string(),
                    message: msg,
                }),
            )
                .into_response(),
            Self::Internal(msg) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ApiErrorBody {
                    code: "internal_error".to_string(),
                    message: msg,
                }),
            )
                .into_response(),
        }
    }
}

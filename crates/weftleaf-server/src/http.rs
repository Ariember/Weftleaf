use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path as AxumPath, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use futures_util::stream::Stream;
use serde::Deserialize;
use tokio::sync::broadcast;
use weftleaf_core::VaultId;
use weftleaf_sync::{
    BootstrapQuery, ChangeKind, ChangesQuery, CommitRequest, DEFAULT_INLINE_MAX_BYTES,
    HealthResponse, MAX_CHANGES_INLINE_BUDGET_BYTES, MAX_MISSING_BLOBS, MissingBlobsRequest,
    MissingBlobsResponse, PairDeviceRequest, SYNC_PROTOCOL_VERSION, SyncEventNotification,
    UploadAction, UploadControlRequest, decode_inline_base64, encode_inline_base64,
};

use crate::blob_store::BlobStore;
use crate::db::{DeviceInfo, ServerDb};
use crate::error::ServerError;

#[derive(Clone)]
pub struct AppState {
    pub db: Arc<ServerDb>,
    pub blobs: Arc<dyn BlobStore>,
    event_channels: Arc<Mutex<HashMap<VaultId, broadcast::Sender<SyncEventNotification>>>>,
}

impl AppState {
    pub fn new(db: Arc<ServerDb>, blobs: Arc<dyn BlobStore>) -> Self {
        Self {
            db,
            blobs,
            event_channels: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn channel_for(&self, vault_id: VaultId) -> broadcast::Sender<SyncEventNotification> {
        let mut guard = self
            .event_channels
            .lock()
            .expect("event channels mutex poisoned");
        guard
            .entry(vault_id)
            .or_insert_with(|| broadcast::channel(128).0)
            .clone()
    }

    fn publish_event(&self, event: SyncEventNotification) {
        let tx = self.channel_for(event.vault_id);
        let _ = tx.send(event);
    }

    /// Drops all SSE broadcast senders so connected `/events` streams terminate cleanly on shutdown.
    pub fn close_event_channels(&self) {
        if let Ok(mut guard) = self.event_channels.lock() {
            guard.clear();
        }
    }
}

pub fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/healthz", get(handle_healthz))
        .route("/v1/devices/pair", post(handle_pair_device))
        .route("/v1/devices/{device_id}", delete(handle_revoke_device))
        .route("/v1/vaults/{vault_id}/bootstrap", get(handle_bootstrap))
        .route("/v1/vaults/{vault_id}/changes", get(handle_changes))
        .route("/v1/vaults/{vault_id}/commits", post(handle_commit))
        .route(
            "/v1/vaults/{vault_id}/blobs/missing",
            post(handle_missing_blobs),
        )
        .route(
            "/v1/vaults/{vault_id}/blobs/{blob_id}",
            put(handle_put_blob).get(handle_get_blob),
        )
        .route("/v1/vaults/{vault_id}/uploads", post(handle_upload_control))
        .route("/v1/vaults/{vault_id}/events", get(handle_events_sse))
        // Allow up to 64 MiB per single HTTP body (for single-shot blobs & multipart chunks).
        .layer(DefaultBodyLimit::max(64 * 1024 * 1024))
        .with_state(state)
}

fn extract_bearer(headers: &HeaderMap) -> Result<&str, ServerError> {
    let val = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| ServerError::Unauthorized("missing Authorization header".to_string()))?;
    val.strip_prefix("Bearer ")
        .filter(|t| !t.is_empty())
        .ok_or_else(|| ServerError::Unauthorized("Authorization must be Bearer token".to_string()))
}

fn require_device(state: &AppState, headers: &HeaderMap) -> Result<DeviceInfo, ServerError> {
    let token = extract_bearer(headers)?;
    state.db.authenticate_device(token)
}

fn require_vault_access(
    state: &AppState,
    headers: &HeaderMap,
    vault_id: VaultId,
) -> Result<DeviceInfo, ServerError> {
    let device = require_device(state, headers)?;
    if !device.is_admin && !device.vault_ids.contains(&vault_id) {
        return Err(ServerError::Forbidden(format!(
            "device `{}` does not have access to vault {vault_id}",
            device.device_id
        )));
    }
    Ok(device)
}

async fn handle_healthz(State(state): State<AppState>) -> Response {
    let sqlite_ok = state.db.check_ready();
    let blob_store_ok = state.blobs.check_ready();
    let ok = sqlite_ok && blob_store_ok;
    let body = HealthResponse {
        status: if ok { "ok" } else { "degraded" }.to_string(),
        sqlite_ok,
        blob_store_ok,
        server_id: state.db.server_id().to_string(),
        protocol_version: SYNC_PROTOCOL_VERSION,
    };
    let status = if ok {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (status, Json(body)).into_response()
}

async fn handle_pair_device(
    State(state): State<AppState>,
    Json(req): Json<PairDeviceRequest>,
) -> Result<Json<weftleaf_sync::PairDeviceResponse>, ServerError> {
    if req.code.trim().is_empty() || req.device_name.trim().is_empty() {
        return Err(ServerError::BadRequest(
            "code and device_name must be non-empty".to_string(),
        ));
    }
    let resp = state
        .db
        .redeem_pairing_code(&req.code, req.device_name.trim())?;
    Ok(Json(resp))
}

async fn handle_revoke_device(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(device_id): AxumPath<String>,
) -> Result<StatusCode, ServerError> {
    let caller = require_device(&state, &headers)?;
    if !caller.is_admin && caller.device_id != device_id {
        return Err(ServerError::Forbidden(
            "device can only revoke itself without admin scope".to_string(),
        ));
    }
    state.db.revoke_device(&device_id)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn handle_bootstrap(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(vault_id): AxumPath<VaultId>,
    Query(query): Query<BootstrapQuery>,
) -> Result<Json<weftleaf_sync::BootstrapResponse>, ServerError> {
    let _device = require_vault_access(&state, &headers, vault_id)?;
    let mut resp = state
        .db
        .bootstrap_page(vault_id, query.page_token.as_deref(), query.limit)?;

    let inline_limit = query
        .inline_max_bytes
        .unwrap_or(0)
        .min(DEFAULT_INLINE_MAX_BYTES);
    if inline_limit > 0 {
        let mut budget = MAX_CHANGES_INLINE_BUDGET_BYTES;
        for obj in &mut resp.objects {
            if obj.byte_length <= inline_limit
                && (obj.byte_length as usize) <= budget
                && obj.path.to_ascii_lowercase().ends_with(".md")
                && let Ok(bytes) = state.blobs.read_blob(vault_id, &obj.blob_id)
            {
                budget = budget.saturating_sub(bytes.len());
                obj.inline_content_base64 = Some(encode_inline_base64(&bytes));
            }
        }
    }
    Ok(Json(resp))
}

async fn handle_changes(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(vault_id): AxumPath<VaultId>,
    Query(query): Query<ChangesQuery>,
) -> Result<Json<weftleaf_sync::ChangesResponse>, ServerError> {
    let _device = require_vault_access(&state, &headers, vault_id)?;
    let mut resp = state.db.list_changes(vault_id, &query)?;

    let inline_limit = query
        .inline_max_bytes
        .unwrap_or(0)
        .min(DEFAULT_INLINE_MAX_BYTES);
    if inline_limit > 0 {
        let mut budget = MAX_CHANGES_INLINE_BUDGET_BYTES;
        for ch in &mut resp.changes {
            if ch.kind == ChangeKind::Put
                && let (Some(blob_id), Some(len)) = (ch.blob_id.as_deref(), ch.byte_length)
                && len <= inline_limit
                && (len as usize) <= budget
                && let Ok(bytes) = state.blobs.read_blob(vault_id, blob_id)
            {
                budget = budget.saturating_sub(bytes.len());
                ch.inline_content_base64 = Some(encode_inline_base64(&bytes));
            }
        }
    }
    Ok(Json(resp))
}

async fn handle_commit(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(vault_id): AxumPath<VaultId>,
    Json(req): Json<CommitRequest>,
) -> Result<Json<weftleaf_sync::CommitReceipt>, ServerError> {
    let _device = require_vault_access(&state, &headers, vault_id)?;
    let vault = state.db.get_vault(vault_id)?;

    // Optional small-text inline upload: validate & store immutable CAS blob before atomic commit.
    if req.kind == ChangeKind::Put
        && let Some(ref b64) = req.inline_content_base64
    {
        let blob_id = req.blob_id.as_deref().ok_or_else(|| {
            ServerError::BadRequest("inline_content_base64 requires blob_id".to_string())
        })?;
        let bytes = decode_inline_base64(b64).map_err(ServerError::BadRequest)?;
        if (bytes.len() as u64) > DEFAULT_INLINE_MAX_BYTES {
            return Err(ServerError::BadRequest(format!(
                "inline payload exceeds {} bytes limit",
                DEFAULT_INLINE_MAX_BYTES
            )));
        }
        if let Some(expected_len) = req.byte_length
            && expected_len != bytes.len() as u64
        {
            return Err(ServerError::BadRequest(
                "inline payload length mismatches byte_length".to_string(),
            ));
        }
        let stored_len = state
            .blobs
            .put_blob(vault_id, blob_id, &vault.enc_mode, &bytes)?;
        state
            .db
            .register_active_blob(vault_id, blob_id, stored_len)?;
    }

    let (receipt, newly_committed) = state.db.commit_object(vault_id, &req)?;
    if newly_committed {
        state.publish_event(SyncEventNotification {
            vault_id,
            vault_epoch: receipt.vault_epoch.clone(),
            latest_cursor: receipt.cursor,
        });
    }
    Ok(Json(receipt))
}

async fn handle_missing_blobs(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(vault_id): AxumPath<VaultId>,
    Json(req): Json<MissingBlobsRequest>,
) -> Result<Json<MissingBlobsResponse>, ServerError> {
    let _device = require_vault_access(&state, &headers, vault_id)?;
    if req.blob_ids.len() > MAX_MISSING_BLOBS {
        return Err(ServerError::BadRequest(format!(
            "at most {MAX_MISSING_BLOBS} blob_ids per missing query"
        )));
    }
    let missing = state.db.find_missing_blobs(vault_id, &req.blob_ids)?;
    Ok(Json(MissingBlobsResponse { missing }))
}

#[derive(Debug, Deserialize)]
struct PutBlobQuery {
    upload_id: Option<String>,
    part_no: Option<u32>,
}

async fn handle_put_blob(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath((vault_id, blob_id)): AxumPath<(VaultId, String)>,
    Query(query): Query<PutBlobQuery>,
    body: Bytes,
) -> Result<StatusCode, ServerError> {
    let _device = require_vault_access(&state, &headers, vault_id)?;
    let vault = state.db.get_vault(vault_id)?;

    match (query.upload_id, query.part_no) {
        (Some(upload_id), Some(part_no)) => {
            if part_no == 0 {
                return Err(ServerError::BadRequest("part_no must be >= 1".to_string()));
            }
            // Validate session belongs to this vault & blob before writing part.
            let sess = state.db.get_upload_session(vault_id, &upload_id)?;
            if sess.blob_id != blob_id {
                return Err(ServerError::BadRequest(
                    "blob_id does not match upload session".to_string(),
                ));
            }
            let part_hash = state.blobs.write_upload_part(&upload_id, part_no, &body)?;
            state.db.record_upload_part(
                vault_id,
                &upload_id,
                &blob_id,
                part_no,
                body.len() as u64,
                &part_hash,
            )?;
            Ok(StatusCode::OK)
        }
        (None, None) => {
            let stored_len = state
                .blobs
                .put_blob(vault_id, &blob_id, &vault.enc_mode, &body)?;
            state
                .db
                .register_active_blob(vault_id, &blob_id, stored_len)?;
            Ok(StatusCode::OK)
        }
        _ => Err(ServerError::BadRequest(
            "upload_id and part_no must be provided together".to_string(),
        )),
    }
}

async fn handle_upload_control(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(vault_id): AxumPath<VaultId>,
    Json(req): Json<UploadControlRequest>,
) -> Result<Json<weftleaf_sync::UploadControlResponse>, ServerError> {
    let _device = require_vault_access(&state, &headers, vault_id)?;
    let vault = state.db.get_vault(vault_id)?;

    match req.action {
        UploadAction::Begin => {
            let blob_id = req
                .blob_id
                .as_deref()
                .ok_or_else(|| ServerError::BadRequest("begin requires blob_id".to_string()))?;
            let expected_size = req.expected_size.ok_or_else(|| {
                ServerError::BadRequest("begin requires expected_size".to_string())
            })?;
            weftleaf_sync::validate_blob_id(blob_id, &vault.enc_mode)
                .map_err(ServerError::BadRequest)?;
            let sess = state.db.begin_upload_session(
                vault_id,
                blob_id,
                expected_size,
                req.preferred_part_size,
            )?;
            Ok(Json(sess))
        }
        UploadAction::Status => {
            let upload_id = req
                .upload_id
                .as_deref()
                .ok_or_else(|| ServerError::BadRequest("status requires upload_id".to_string()))?;
            let sess = state.db.get_upload_session(vault_id, upload_id)?;
            Ok(Json(sess))
        }
        UploadAction::Complete => {
            let upload_id = req.upload_id.as_deref().ok_or_else(|| {
                ServerError::BadRequest("complete requires upload_id".to_string())
            })?;
            let mut sess = state.db.get_upload_session(vault_id, upload_id)?;
            if sess.status == "completed" {
                return Ok(Json(sess));
            }
            if sess.status != "open" {
                return Err(ServerError::BadRequest(format!(
                    "cannot complete upload in state `{}`",
                    sess.status
                )));
            }
            let part_numbers: Vec<u32> = sess.completed_parts.iter().map(|p| p.part_no).collect();
            let total = state.blobs.assemble_upload_parts(
                vault_id,
                &sess.blob_id,
                &vault.enc_mode,
                upload_id,
                &part_numbers,
                sess.expected_size,
            )?;
            state
                .db
                .register_active_blob(vault_id, &sess.blob_id, total)?;
            state
                .db
                .set_upload_status(vault_id, upload_id, "completed")?;
            sess.status = "completed".to_string();
            Ok(Json(sess))
        }
        UploadAction::Abort => {
            let upload_id = req
                .upload_id
                .as_deref()
                .ok_or_else(|| ServerError::BadRequest("abort requires upload_id".to_string()))?;
            let mut sess = state.db.get_upload_session(vault_id, upload_id)?;
            state.db.set_upload_status(vault_id, upload_id, "aborted")?;
            state.blobs.cleanup_upload(upload_id)?;
            sess.status = "aborted".to_string();
            Ok(Json(sess))
        }
    }
}

async fn handle_get_blob(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath((vault_id, blob_id)): AxumPath<(VaultId, String)>,
) -> Result<Response, ServerError> {
    let _device = require_vault_access(&state, &headers, vault_id)?;
    if !state.db.is_blob_active(vault_id, &blob_id)? {
        return Err(ServerError::NotFound(format!("blob `{blob_id}` not found")));
    }

    let etag = format!("\"{blob_id}\"");
    if let Some(range_hdr) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
        let total = state
            .blobs
            .blob_size(vault_id, &blob_id)?
            .ok_or_else(|| ServerError::NotFound(format!("blob `{blob_id}` not found")))?;
        let (start, end) = parse_byte_range(range_hdr, total)?;
        let (chunk, total_size) = state
            .blobs
            .read_blob_range(vault_id, &blob_id, start, end)?;
        let actual_end = if chunk.is_empty() {
            start
        } else {
            start + chunk.len() as u64 - 1
        };
        let mut resp = (StatusCode::PARTIAL_CONTENT, chunk).into_response();
        let hdrs = resp.headers_mut();
        hdrs.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/octet-stream"),
        );
        hdrs.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        hdrs.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, immutable"),
        );
        if let Ok(v) = HeaderValue::from_str(&etag) {
            hdrs.insert(header::ETAG, v);
        }
        if let Ok(v) = HeaderValue::from_str(&format!("bytes {start}-{actual_end}/{total_size}")) {
            hdrs.insert(header::CONTENT_RANGE, v);
        }
        return Ok(resp);
    }

    let bytes = state.blobs.read_blob(vault_id, &blob_id)?;
    let mut resp = (StatusCode::OK, bytes).into_response();
    let hdrs = resp.headers_mut();
    hdrs.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    hdrs.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    hdrs.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, immutable"),
    );
    if let Ok(v) = HeaderValue::from_str(&etag) {
        hdrs.insert(header::ETAG, v);
    }
    Ok(resp)
}

async fn handle_events_sse(
    State(state): State<AppState>,
    headers: HeaderMap,
    AxumPath(vault_id): AxumPath<VaultId>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, ServerError> {
    let _device = require_vault_access(&state, &headers, vault_id)?;
    let rx = state.channel_for(vault_id).subscribe();
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        loop {
            match rx.recv().await {
                Ok(event) => {
                    if let Ok(json) = serde_json::to_string(&event) {
                        return Some((Ok(Event::default().event("sync").data(json)), rx));
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    });
    Ok(Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(20))))
}

fn parse_byte_range(header_val: &str, total: u64) -> Result<(u64, u64), ServerError> {
    let spec = header_val.trim().strip_prefix("bytes=").ok_or_else(|| {
        ServerError::RangeNotSatisfiable("only bytes= range supported".to_string())
    })?;
    let first_range = spec.split(',').next().unwrap_or("").trim();
    let (start_str, end_str) = first_range
        .split_once('-')
        .ok_or_else(|| ServerError::RangeNotSatisfiable("invalid Range syntax".to_string()))?;
    if total == 0 {
        return Err(ServerError::RangeNotSatisfiable(
            "empty blob has no byte ranges".to_string(),
        ));
    }
    if start_str.is_empty() {
        let suffix: u64 = end_str
            .parse()
            .map_err(|_| ServerError::RangeNotSatisfiable("invalid suffix range".to_string()))?;
        let start = total.saturating_sub(suffix);
        return Ok((start, total - 1));
    }
    let start: u64 = start_str
        .parse()
        .map_err(|_| ServerError::RangeNotSatisfiable("invalid range start".to_string()))?;
    let end: u64 = if end_str.is_empty() {
        total - 1
    } else {
        end_str
            .parse::<u64>()
            .map_err(|_| ServerError::RangeNotSatisfiable("invalid range end".to_string()))?
            .min(total - 1)
    };
    if start >= total || end < start {
        return Err(ServerError::RangeNotSatisfiable(format!(
            "range {start}-{end} invalid for size {total}"
        )));
    }
    Ok((start, end))
}

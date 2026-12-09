use std::path::Path;
use std::time::Duration;

use futures_util::StreamExt;
use reqwest::header::{AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE, HeaderMap, HeaderValue, RANGE};
use reqwest::{Client, StatusCode};
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;
use weftleaf_core::{SourceRevision, VaultId};

use crate::error::SyncError;
use crate::protocol::{
    ApiErrorBody, BootstrapQuery, BootstrapResponse, ChangesQuery, ChangesResponse, CommitReceipt,
    CommitRequest, ConflictCode, ConflictResponse, HealthResponse, MAX_MISSING_BLOBS,
    MissingBlobsRequest, MissingBlobsResponse, PairDeviceRequest, PairDeviceResponse,
    SyncEventNotification, UploadControlRequest, UploadControlResponse,
};

#[derive(Clone)]
pub struct SyncHttpClient {
    base_url: String,
    device_token: Option<String>,
    http: Client,
}

impl SyncHttpClient {
    pub fn new(
        base_url: impl Into<String>,
        device_token: Option<String>,
    ) -> Result<Self, SyncError> {
        Self::pooled(base_url, device_token, &std::sync::OnceLock::new())
    }

    pub(crate) fn pooled(
        base_url: impl Into<String>,
        device_token: Option<String>,
        pool: &std::sync::OnceLock<Client>,
    ) -> Result<Self, SyncError> {
        let base_url = base_url.into().trim_end_matches('/').to_string();
        let http = if let Some(client) = pool.get() {
            client
        } else {
            let client = Client::builder()
                .connect_timeout(Duration::from_secs(15))
                .timeout(Duration::from_secs(120))
                .user_agent("weftleaf-sync/0.2")
                .build()
                .map_err(|err| {
                    SyncError::Transport(format!("failed to build HTTP client: {err}"))
                })?;
            pool.get_or_init(|| client)
        };
        Ok(Self {
            base_url,
            device_token,
            http: http.clone(),
        })
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn with_token(&self, token: impl Into<String>) -> Self {
        Self {
            base_url: self.base_url.clone(),
            device_token: Some(token.into()),
            http: self.http.clone(),
        }
    }

    fn auth_headers(&self) -> Result<HeaderMap, SyncError> {
        let mut headers = HeaderMap::new();
        if let Some(token) = &self.device_token {
            let val = HeaderValue::from_str(&format!("Bearer {token}")).map_err(|err| {
                SyncError::BadRequest(format!("invalid device token header: {err}"))
            })?;
            headers.insert(AUTHORIZATION, val);
        }
        Ok(headers)
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }

    pub async fn healthz(&self) -> Result<HealthResponse, SyncError> {
        let resp = self
            .http
            .get(self.url("/healthz"))
            .send()
            .await
            .map_err(|err| SyncError::Transport(err.to_string()))?;
        parse_json_response(resp).await
    }

    /// 1. `POST /v1/devices/pair`
    pub async fn pair_device(
        &self,
        req: &PairDeviceRequest,
    ) -> Result<PairDeviceResponse, SyncError> {
        let resp = self
            .http
            .post(self.url("/v1/devices/pair"))
            .json(req)
            .send()
            .await
            .map_err(|err| SyncError::Transport(err.to_string()))?;
        parse_json_response(resp).await
    }

    /// 2. `DELETE /v1/devices/{device_id}`
    pub async fn revoke_device(&self, device_id: &str) -> Result<(), SyncError> {
        let resp = self
            .http
            .delete(self.url(&format!("/v1/devices/{device_id}")))
            .headers(self.auth_headers()?)
            .send()
            .await
            .map_err(|err| SyncError::Transport(err.to_string()))?;
        if resp.status().is_success() {
            Ok(())
        } else {
            Err(parse_error_response(resp).await)
        }
    }

    /// 3. `GET /v1/vaults/{vault_id}/bootstrap`
    pub async fn bootstrap(
        &self,
        vault_id: VaultId,
        query: &BootstrapQuery,
    ) -> Result<BootstrapResponse, SyncError> {
        let mut params: Vec<(&str, String)> = Vec::new();
        if let Some(token) = &query.page_token {
            params.push(("page_token", token.clone()));
        }
        if let Some(limit) = query.limit {
            params.push(("limit", limit.to_string()));
        }
        if let Some(inline_max) = query.inline_max_bytes {
            params.push(("inline_max_bytes", inline_max.to_string()));
        }
        let resp = self
            .http
            .get(self.url(&format!("/v1/vaults/{vault_id}/bootstrap")))
            .headers(self.auth_headers()?)
            .query(&params)
            .send()
            .await
            .map_err(|err| SyncError::Transport(err.to_string()))?;
        parse_json_response(resp).await
    }

    /// 4. `GET /v1/vaults/{vault_id}/changes`
    pub async fn changes(
        &self,
        vault_id: VaultId,
        query: &ChangesQuery,
    ) -> Result<ChangesResponse, SyncError> {
        let mut params: Vec<(&str, String)> = vec![("after", query.after.to_string())];
        if let Some(until) = query.until {
            params.push(("until", until.to_string()));
        }
        if let Some(limit) = query.limit {
            params.push(("limit", limit.to_string()));
        }
        if let Some(inline_max) = query.inline_max_bytes {
            params.push(("inline_max_bytes", inline_max.to_string()));
        }
        if let Some(epoch) = &query.expected_epoch {
            params.push(("expected_epoch", epoch.clone()));
        }
        let resp = self
            .http
            .get(self.url(&format!("/v1/vaults/{vault_id}/changes")))
            .headers(self.auth_headers()?)
            .query(&params)
            .send()
            .await
            .map_err(|err| SyncError::Transport(err.to_string()))?;
        parse_json_response(resp).await
    }

    /// 5. `POST /v1/vaults/{vault_id}/commits`
    pub async fn commit(
        &self,
        vault_id: VaultId,
        req: &CommitRequest,
    ) -> Result<CommitReceipt, SyncError> {
        let resp = self
            .http
            .post(self.url(&format!("/v1/vaults/{vault_id}/commits")))
            .headers(self.auth_headers()?)
            .json(req)
            .send()
            .await
            .map_err(|err| SyncError::Transport(err.to_string()))?;
        parse_json_response(resp).await
    }

    /// 6. `POST /v1/vaults/{vault_id}/blobs/missing`
    pub async fn missing_blobs(
        &self,
        vault_id: VaultId,
        blob_ids: &[String],
    ) -> Result<Vec<String>, SyncError> {
        if blob_ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut missing = Vec::new();
        for chunk in blob_ids.chunks(MAX_MISSING_BLOBS) {
            let req = MissingBlobsRequest {
                blob_ids: chunk.to_vec(),
            };
            let resp = self
                .http
                .post(self.url(&format!("/v1/vaults/{vault_id}/blobs/missing")))
                .headers(self.auth_headers()?)
                .json(&req)
                .send()
                .await
                .map_err(|err| SyncError::Transport(err.to_string()))?;
            let parsed: MissingBlobsResponse = parse_json_response(resp).await?;
            missing.extend(parsed.missing);
        }
        Ok(missing)
    }

    /// 7a. `PUT /v1/vaults/{vault_id}/blobs/{blob_id}` (direct single-shot upload)
    pub async fn put_blob(
        &self,
        vault_id: VaultId,
        blob_id: &str,
        bytes: Vec<u8>,
    ) -> Result<(), SyncError> {
        let len = bytes.len();
        let resp = self
            .http
            .put(self.url(&format!("/v1/vaults/{vault_id}/blobs/{blob_id}")))
            .headers(self.auth_headers()?)
            .header(CONTENT_TYPE, "application/octet-stream")
            .header(CONTENT_LENGTH, len.to_string())
            .body(bytes)
            .send()
            .await
            .map_err(|err| SyncError::Transport(err.to_string()))?;
        if resp.status().is_success() {
            Ok(())
        } else {
            Err(parse_error_response(resp).await)
        }
    }

    /// 7b. `PUT /v1/vaults/{vault_id}/blobs/{blob_id}?upload_id=...&part_no=...` (chunk upload)
    pub async fn put_upload_part(
        &self,
        vault_id: VaultId,
        blob_id: &str,
        upload_id: &str,
        part_no: u32,
        bytes: Vec<u8>,
    ) -> Result<(), SyncError> {
        let len = bytes.len();
        let resp = self
            .http
            .put(self.url(&format!("/v1/vaults/{vault_id}/blobs/{blob_id}")))
            .headers(self.auth_headers()?)
            .query(&[("upload_id", upload_id), ("part_no", &part_no.to_string())])
            .header(CONTENT_TYPE, "application/octet-stream")
            .header(CONTENT_LENGTH, len.to_string())
            .body(bytes)
            .send()
            .await
            .map_err(|err| SyncError::Transport(err.to_string()))?;
        if resp.status().is_success() {
            Ok(())
        } else {
            Err(parse_error_response(resp).await)
        }
    }

    /// 8. `POST /v1/vaults/{vault_id}/uploads`
    pub async fn upload_control(
        &self,
        vault_id: VaultId,
        req: &UploadControlRequest,
    ) -> Result<UploadControlResponse, SyncError> {
        let resp = self
            .http
            .post(self.url(&format!("/v1/vaults/{vault_id}/uploads")))
            .headers(self.auth_headers()?)
            .json(req)
            .send()
            .await
            .map_err(|err| SyncError::Transport(err.to_string()))?;
        parse_json_response(resp).await
    }

    /// 9a. `GET /v1/vaults/{vault_id}/blobs/{blob_id}` (full download with BLAKE3 verification)
    pub async fn download_blob(
        &self,
        vault_id: VaultId,
        blob_id: &str,
    ) -> Result<Vec<u8>, SyncError> {
        let resp = self
            .http
            .get(self.url(&format!("/v1/vaults/{vault_id}/blobs/{blob_id}")))
            .headers(self.auth_headers()?)
            .send()
            .await
            .map_err(|err| SyncError::Transport(err.to_string()))?;
        if !resp.status().is_success() {
            return Err(parse_error_response(resp).await);
        }
        let bytes = resp
            .bytes()
            .await
            .map_err(|err| SyncError::Transport(err.to_string()))?
            .to_vec();
        let actual = SourceRevision::from_bytes(&bytes);
        if actual.as_str() != blob_id {
            return Err(SyncError::IntegrityMismatch(format!(
                "downloaded blob hash mismatch: expected {blob_id}, got {actual}"
            )));
        }
        Ok(bytes)
    }

    /// 9b. `GET /v1/vaults/{vault_id}/blobs/{blob_id}` with `Range` resumption into `temp_path`.
    ///
    /// Resumes from existing `temp_path` file length if non-zero, optionally stops early after
    /// `max_bytes_this_call` (useful for testing/budgeting), and verifies full BLAKE3 on completion.
    /// Returns `(completed_bytes, is_complete)`.
    pub async fn download_blob_resumable_to_file(
        &self,
        vault_id: VaultId,
        blob_id: &str,
        temp_path: &Path,
        expected_total_bytes: Option<u64>,
        max_bytes_this_call: Option<u64>,
    ) -> Result<(u64, bool), SyncError> {
        if let Some(parent) = temp_path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let existing_len = match tokio::fs::metadata(temp_path).await {
            Ok(meta) => meta.len(),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => 0,
            Err(err) => return Err(SyncError::Io(err)),
        };

        if let Some(total) = expected_total_bytes
            && existing_len == total
        {
            verify_file_blake3(temp_path, blob_id).await?;
            return Ok((existing_len, true));
        }

        let mut req = self
            .http
            .get(self.url(&format!("/v1/vaults/{vault_id}/blobs/{blob_id}")))
            .headers(self.auth_headers()?);

        let requested_end =
            max_bytes_this_call.map(|chunk| existing_len.saturating_add(chunk).saturating_sub(1));
        if existing_len > 0 || requested_end.is_some() {
            let range_val = match requested_end {
                Some(end) => format!("bytes={existing_len}-{end}"),
                None => format!("bytes={existing_len}-"),
            };
            req = req.header(RANGE, range_val);
        }

        let resp = req
            .send()
            .await
            .map_err(|err| SyncError::Transport(err.to_string()))?;

        let status = resp.status();
        if status != StatusCode::OK && status != StatusCode::PARTIAL_CONTENT {
            return Err(parse_error_response(resp).await);
        }

        let total_size = if status == StatusCode::PARTIAL_CONTENT {
            resp.headers()
                .get("content-range")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.rsplit('/').next())
                .and_then(|n| n.parse::<u64>().ok())
                .or(expected_total_bytes)
        } else {
            resp.content_length().or(expected_total_bytes)
        };

        let mut file = if status == StatusCode::PARTIAL_CONTENT && existing_len > 0 {
            tokio::fs::OpenOptions::new()
                .append(true)
                .open(temp_path)
                .await?
        } else {
            tokio::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(temp_path)
                .await?
        };

        let mut written = if status == StatusCode::PARTIAL_CONTENT {
            existing_len
        } else {
            0
        };
        let mut stream = resp.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|err| SyncError::Transport(err.to_string()))?;
            file.write_all(&chunk).await?;
            written = written.saturating_add(chunk.len() as u64);
        }
        file.sync_all().await?;
        drop(file);

        let is_complete = match total_size {
            Some(total) => written >= total,
            None => requested_end.is_none(),
        };

        if is_complete {
            verify_file_blake3(temp_path, blob_id).await?;
        }
        Ok((written, is_complete))
    }

    /// 10. `GET /v1/vaults/{vault_id}/events` (SSE notification wake-up stream)
    pub async fn subscribe_events(
        &self,
        vault_id: VaultId,
    ) -> Result<mpsc::Receiver<SyncEventNotification>, SyncError> {
        let sse_client = Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .read_timeout(Duration::from_secs(65))
            .user_agent("weftleaf-sync/0.2")
            .build()
            .map_err(|err| SyncError::Transport(format!("failed to build SSE client: {err}")))?;

        let request = sse_client
            .get(self.url(&format!("/v1/vaults/{vault_id}/events")))
            .headers(self.auth_headers()?)
            .header("Accept", "text/event-stream")
            .send();
        let resp = tokio::time::timeout(Duration::from_secs(15), request)
            .await
            .map_err(|_| SyncError::Transport("timed out opening sync event stream".to_string()))?
            .map_err(|err| SyncError::Transport(err.to_string()))?;

        if !resp.status().is_success() {
            return Err(parse_error_response(resp).await);
        }

        let (tx, rx) = mpsc::channel(64);
        let mut stream = resp.bytes_stream();
        tokio::spawn(async move {
            let mut buffer = String::new();
            loop {
                let chunk = tokio::select! {
                    _ = tx.closed() => return,
                    chunk = stream.next() => chunk,
                };
                let Some(Ok(chunk)) = chunk else { return };
                if let Ok(text) = std::str::from_utf8(&chunk) {
                    buffer.push_str(text);
                    while let Some(pos) = buffer.find("\n\n") {
                        let frame = buffer[..pos].to_string();
                        buffer.drain(..pos + 2);
                        let mut data_lines = Vec::new();
                        for line in frame.lines() {
                            if let Some(rest) = line.strip_prefix("data:") {
                                data_lines.push(rest.trim());
                            }
                        }
                        if !data_lines.is_empty() {
                            let joined = data_lines.join("\n");
                            if let Ok(event) =
                                serde_json::from_str::<SyncEventNotification>(&joined)
                                && tx.send(event).await.is_err()
                            {
                                return;
                            }
                        }
                    }
                }
            }
        });
        Ok(rx)
    }
}

async fn verify_file_blake3(path: &Path, expected_blob_id: &str) -> Result<(), SyncError> {
    let bytes = tokio::fs::read(path).await?;
    let actual = SourceRevision::from_bytes(&bytes);
    if actual.as_str() != expected_blob_id {
        return Err(SyncError::IntegrityMismatch(format!(
            "downloaded file hash mismatch: expected {expected_blob_id}, got {actual}"
        )));
    }
    Ok(())
}

async fn parse_json_response<T: serde::de::DeserializeOwned>(
    resp: reqwest::Response,
) -> Result<T, SyncError> {
    if resp.status().is_success() {
        resp.json::<T>()
            .await
            .map_err(|err| SyncError::Transport(format!("invalid JSON response: {err}")))
    } else {
        Err(parse_error_response(resp).await)
    }
}

async fn parse_error_response(resp: reqwest::Response) -> SyncError {
    let status = resp.status();
    let body_text = resp.text().await.unwrap_or_default();

    if status == StatusCode::CONFLICT
        && let Ok(conflict) = serde_json::from_str::<ConflictResponse>(&body_text)
    {
        return match conflict.code {
            ConflictCode::EpochChanged => SyncError::EpochChanged {
                vault_epoch: Some(conflict.vault_epoch),
            },
            ConflictCode::OpIdConflict => SyncError::OpIdConflict(
                conflict
                    .message
                    .unwrap_or_else(|| "op_id reused with different commit parameters".to_string()),
            ),
            ConflictCode::HeadConflict | ConflictCode::PathConflict => {
                let msg = conflict
                    .message
                    .clone()
                    .unwrap_or_else(|| format!("{:?}", conflict.code));
                SyncError::Conflict(Box::new(conflict), msg)
            }
        };
    }

    let api_err = serde_json::from_str::<ApiErrorBody>(&body_text).ok();
    let msg = api_err
        .as_ref()
        .map(|e| format!("{}: {}", e.code, e.message))
        .unwrap_or_else(|| {
            if body_text.is_empty() {
                status.to_string()
            } else {
                body_text
            }
        });

    match status {
        StatusCode::UNAUTHORIZED => SyncError::Unauthorized(msg),
        StatusCode::FORBIDDEN => SyncError::Forbidden(msg),
        StatusCode::NOT_FOUND => SyncError::NotFound(msg),
        StatusCode::GONE => SyncError::ResyncRequired(msg),
        StatusCode::TOO_MANY_REQUESTS => SyncError::RateLimited(msg),
        StatusCode::BAD_REQUEST => SyncError::BadRequest(msg),
        StatusCode::CONFLICT => SyncError::BadRequest(msg),
        _ => SyncError::Transport(format!("HTTP {status}: {msg}")),
    }
}

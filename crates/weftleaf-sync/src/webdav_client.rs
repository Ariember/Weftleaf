//! RFC 4918 WebDAV HTTP client built on workspace `reqwest` + `roxmltree` + `base64`.
//!
//! Designed for broad compatibility with Nextcloud, OwnCloud, Nutstore (坚果云),
//! Synology WebDAV, Alist, Apache/Nginx WebDAV, and standard RFC 4918 servers:
//! - Uses iterative BFS `PROPFIND Depth: 1` (never relies on `Depth: infinity`).
//! - Percent-encodes UTF-8/Unicode/space/symbol path segments cleanly and decodes XML `<href>`.
//! - Parses `<multistatus>` by XML local-name regardless of namespace prefix (`D:`, `d:`, default).
//! - Streams large ZIP backup uploads/downloads with bounded memory.

use std::collections::{HashSet, VecDeque};
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use base64::Engine as _;
use futures_util::StreamExt;
use reqwest::header::{
    AUTHORIZATION, CONTENT_TYPE, ETAG, HeaderMap, HeaderValue, SERVER, USER_AGENT,
};
use reqwest::{Method, StatusCode};
use weftleaf_core::{
    WebDavTestConnectionResponse, normalize_webdav_remote_path, normalize_webdav_url,
};

use crate::error::SyncError;

const PROPFIND_BODY: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:">
  <d:prop>
    <d:resourcetype/>
    <d:getetag/>
    <d:getlastmodified/>
    <d:getcontentlength/>
  </d:prop>
</d:propfind>"#;

const MAX_WEBDAV_ENTRIES: usize = 50_000;
const MAX_WEBDAV_DEPTH: usize = 32;
const STREAM_CHUNK_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebDavRemoteEntry {
    /// Clean vault-relative `/`-separated path (relative to the configured remote root).
    pub relative_path: String,
    pub is_dir: bool,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub content_length: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct WebDavClient {
    base_url: String,
    base_path_prefix: String,
    username: String,
    password: String,
    http: reqwest::Client,
}

impl WebDavClient {
    pub fn new(
        server_url: &str,
        username: impl Into<String>,
        password: impl Into<String>,
    ) -> Result<Self, SyncError> {
        let base_url =
            normalize_webdav_url(server_url).map_err(|e| SyncError::BadRequest(e.message))?;
        let parsed = reqwest::Url::parse(&base_url)
            .map_err(|err| SyncError::BadRequest(format!("无效的 WebDAV 地址: {err}")))?;
        let base_path_prefix = percent_decode_path(parsed.path())
            .trim_end_matches('/')
            .to_string();

        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(20))
            .timeout(Duration::from_secs(180))
            .pool_max_idle_per_host(4)
            .redirect(reqwest::redirect::Policy::limited(5))
            .build()
            .map_err(|err| SyncError::Internal(format!("初始化 WebDAV HTTP 客户端失败: {err}")))?;

        Ok(Self {
            base_url,
            base_path_prefix,
            username: username.into(),
            password: password.into(),
            http,
        })
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    fn auth_headers(&self) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(USER_AGENT, HeaderValue::from_static("Weftleaf/0.2.0"));
        if !self.username.is_empty() || !self.password.is_empty() {
            let raw = format!("{}:{}", self.username, self.password);
            let encoded = base64::engine::general_purpose::STANDARD.encode(raw.as_bytes());
            if let Ok(val) = HeaderValue::from_str(&format!("Basic {encoded}")) {
                headers.insert(AUTHORIZATION, val);
            }
        }
        headers
    }

    fn build_url(&self, remote_rel_path: &str, trailing_slash: bool) -> String {
        let trimmed = remote_rel_path.trim_matches('/');
        if trimmed.is_empty() {
            if trailing_slash {
                format!("{}/", self.base_url)
            } else {
                self.base_url.clone()
            }
        } else {
            let encoded = encode_path_segments(trimmed);
            if trailing_slash {
                format!("{}/{encoded}/", self.base_url)
            } else {
                format!("{}/{encoded}", self.base_url)
            }
        }
    }

    /// Probes connectivity, Basic Auth credentials, DAV header support, and whether `remote_path` exists.
    pub async fn test_connection(
        &self,
        remote_path: &str,
    ) -> Result<WebDavTestConnectionResponse, SyncError> {
        let started = Instant::now();
        let norm_remote = normalize_webdav_remote_path(remote_path)
            .map_err(|e| SyncError::BadRequest(e.message))?;

        // Step 1: OPTIONS on base URL to detect DAV capability & verify credentials.
        let opt_resp = self
            .http
            .request(Method::OPTIONS, self.build_url("", true))
            .headers(self.auth_headers())
            .send()
            .await
            .map_err(map_reqwest_err)?;

        if matches!(
            opt_resp.status(),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
        ) {
            return Err(SyncError::Unauthorized(format!(
                "WebDAV 鉴权失败（HTTP {}），请检查用户名和应用密码",
                opt_resp.status().as_u16()
            )));
        }

        let dav_header = opt_resp
            .headers()
            .get("dav")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let server_header = opt_resp
            .headers()
            .get(SERVER)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let mut supports_dav = dav_header.is_some();

        // Step 2: PROPFIND Depth: 0 on target path (or base URL if remote_path is empty).
        let propfind_method = Method::from_bytes(b"PROPFIND")
            .map_err(|err| SyncError::Internal(format!("invalid PROPFIND method: {err}")))?;
        let mut headers = self.auth_headers();
        headers.insert("Depth", HeaderValue::from_static("0"));
        headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("application/xml; charset=utf-8"),
        );

        let target_url = self.build_url(&norm_remote, true);
        let pf_resp = self
            .http
            .request(propfind_method.clone(), &target_url)
            .headers(headers.clone())
            .body(PROPFIND_BODY)
            .send()
            .await
            .map_err(map_reqwest_err)?;

        let remote_path_exists = match pf_resp.status() {
            StatusCode::MULTI_STATUS | StatusCode::OK => {
                supports_dav = true;
                true
            }
            StatusCode::NOT_FOUND => {
                // Verify base URL itself responds to PROPFIND if remote_path doesn't exist yet.
                if !norm_remote.is_empty() {
                    let base_pf = self
                        .http
                        .request(propfind_method, self.build_url("", true))
                        .headers(headers)
                        .body(PROPFIND_BODY)
                        .send()
                        .await
                        .map_err(map_reqwest_err)?;
                    if matches!(
                        base_pf.status(),
                        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
                    ) {
                        return Err(SyncError::Unauthorized(format!(
                            "WebDAV 鉴权失败（HTTP {}）",
                            base_pf.status().as_u16()
                        )));
                    }
                    if matches!(base_pf.status(), StatusCode::MULTI_STATUS | StatusCode::OK) {
                        supports_dav = true;
                    } else if !supports_dav {
                        return Err(SyncError::Transport(format!(
                            "服务器不支持 WebDAV PROPFIND（HTTP {}）",
                            base_pf.status().as_u16()
                        )));
                    }
                }
                false
            }
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                return Err(SyncError::Unauthorized(format!(
                    "WebDAV 鉴权失败（HTTP {}），请检查用户名和应用密码",
                    pf_resp.status().as_u16()
                )));
            }
            status => {
                return Err(SyncError::Transport(format!(
                    "WebDAV 探测返回异常状态码 HTTP {}",
                    status.as_u16()
                )));
            }
        };

        Ok(WebDavTestConnectionResponse {
            ok: true,
            normalized_url: self.base_url.clone(),
            normalized_remote_path: norm_remote,
            supports_dav,
            dav_header,
            server_header,
            remote_path_exists,
            latency_ms: started.elapsed().as_millis() as u64,
        })
    }

    /// Recursively ensures every collection segment in `remote_dir` exists using `MKCOL`.
    pub async fn ensure_collection(&self, remote_dir: &str) -> Result<(), SyncError> {
        let norm = normalize_webdav_remote_path(remote_dir)
            .map_err(|e| SyncError::BadRequest(e.message))?;
        if norm.is_empty() {
            return Ok(());
        }
        let mkcol = Method::from_bytes(b"MKCOL")
            .map_err(|err| SyncError::Internal(format!("invalid MKCOL method: {err}")))?;
        let mut prefix = String::new();
        for seg in norm.split('/') {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(seg);
            let url = self.build_url(&prefix, true);
            let resp = self
                .http
                .request(mkcol.clone(), &url)
                .headers(self.auth_headers())
                .send()
                .await
                .map_err(map_reqwest_err)?;
            match resp.status() {
                StatusCode::CREATED
                | StatusCode::OK
                | StatusCode::NO_CONTENT
                | StatusCode::METHOD_NOT_ALLOWED
                | StatusCode::MOVED_PERMANENTLY
                | StatusCode::FOUND => {}
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                    return Err(SyncError::Unauthorized(format!(
                        "创建远端目录 `{prefix}` 鉴权失败（HTTP {}）",
                        resp.status().as_u16()
                    )));
                }
                status => {
                    return Err(SyncError::Transport(format!(
                        "创建 WebDAV 远端目录 `{prefix}` 失败（HTTP {}）",
                        status.as_u16()
                    )));
                }
            }
        }
        Ok(())
    }

    /// Lists direct children of `dir_path` (under `root_remote_path`) via `PROPFIND Depth: 1`.
    pub async fn propfind_depth_one(
        &self,
        root_remote_path: &str,
        sub_dir: &str,
    ) -> Result<Vec<WebDavRemoteEntry>, SyncError> {
        let full_dir = join_remote_paths(root_remote_path, sub_dir);
        let propfind = Method::from_bytes(b"PROPFIND")
            .map_err(|err| SyncError::Internal(format!("invalid PROPFIND method: {err}")))?;
        let mut headers = self.auth_headers();
        headers.insert("Depth", HeaderValue::from_static("1"));
        headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("application/xml; charset=utf-8"),
        );

        let url = self.build_url(&full_dir, true);
        let resp = self
            .http
            .request(propfind, &url)
            .headers(headers)
            .body(PROPFIND_BODY)
            .send()
            .await
            .map_err(map_reqwest_err)?;

        match resp.status() {
            StatusCode::MULTI_STATUS | StatusCode::OK => {
                let body = resp.text().await.map_err(map_reqwest_err)?;
                parse_multistatus_xml(&body, &self.base_path_prefix, root_remote_path, &full_dir)
            }
            StatusCode::NOT_FOUND => Ok(Vec::new()),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(SyncError::Unauthorized(
                format!("WebDAV 列表鉴权失败（HTTP {}）", resp.status().as_u16()),
            )),
            status => Err(SyncError::Transport(format!(
                "WebDAV PROPFIND `{full_dir}` 失败（HTTP {}）",
                status.as_u16()
            ))),
        }
    }

    /// Lists all files recursively under `root_remote_path` using BFS `PROPFIND Depth: 1`.
    pub async fn list_files_recursive(
        &self,
        root_remote_path: &str,
        cancel: &AtomicBool,
    ) -> Result<Vec<WebDavRemoteEntry>, SyncError> {
        let norm_root = normalize_webdav_remote_path(root_remote_path)
            .map_err(|e| SyncError::BadRequest(e.message))?;

        let mut queue: VecDeque<(String, usize)> = VecDeque::new();
        let mut visited_dirs: HashSet<String> = HashSet::new();
        queue.push_back((String::new(), 0));
        visited_dirs.insert(String::new());

        let mut files = Vec::new();

        while let Some((sub_dir, depth)) = queue.pop_front() {
            if cancel.load(Ordering::Relaxed) {
                return Err(SyncError::Cancelled);
            }
            if depth > MAX_WEBDAV_DEPTH {
                continue;
            }
            let children = self.propfind_depth_one(&norm_root, &sub_dir).await?;
            for entry in children {
                if cancel.load(Ordering::Relaxed) {
                    return Err(SyncError::Cancelled);
                }
                if is_ignored_remote_path(&entry.relative_path) {
                    continue;
                }
                if entry.is_dir {
                    if visited_dirs.insert(entry.relative_path.clone()) {
                        queue.push_back((entry.relative_path, depth + 1));
                    }
                } else {
                    if files.len() >= MAX_WEBDAV_ENTRIES {
                        return Err(SyncError::BadRequest(format!(
                            "WebDAV 远端文件数量超过安全上限 ({MAX_WEBDAV_ENTRIES})"
                        )));
                    }
                    files.push(entry);
                }
            }
        }

        files.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
        Ok(files)
    }

    /// Downloads a remote file into memory (used for note/canvas/attachment sync).
    pub async fn get_bytes(
        &self,
        root_remote_path: &str,
        relative_path: &str,
    ) -> Result<(Vec<u8>, Option<String>), SyncError> {
        let full = join_remote_paths(root_remote_path, relative_path);
        let url = self.build_url(&full, false);
        let resp = self
            .http
            .get(&url)
            .headers(self.auth_headers())
            .send()
            .await
            .map_err(map_reqwest_err)?;

        match resp.status() {
            StatusCode::OK => {
                let etag = extract_etag(resp.headers());
                let bytes = resp.bytes().await.map_err(map_reqwest_err)?;
                Ok((bytes.to_vec(), etag))
            }
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(SyncError::Unauthorized(
                format!("WebDAV 下载鉴权失败（HTTP {}）", resp.status().as_u16()),
            )),
            status => Err(SyncError::Transport(format!(
                "WebDAV 下载 `{relative_path}` 失败（HTTP {}）",
                status.as_u16()
            ))),
        }
    }

    /// Streams a remote file directly to `dest_path` (used for downloading ZIP backups).
    pub async fn download_to_file(
        &self,
        root_remote_path: &str,
        relative_path: &str,
        dest_path: &Path,
        cancel: &AtomicBool,
    ) -> Result<u64, SyncError> {
        let full = join_remote_paths(root_remote_path, relative_path);
        let url = self.build_url(&full, false);
        let resp = self
            .http
            .get(&url)
            .headers(self.auth_headers())
            .send()
            .await
            .map_err(map_reqwest_err)?;

        if matches!(
            resp.status(),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
        ) {
            return Err(SyncError::Unauthorized(format!(
                "WebDAV 下载备份鉴权失败（HTTP {}）",
                resp.status().as_u16()
            )));
        }
        if !resp.status().is_success() {
            return Err(SyncError::Transport(format!(
                "WebDAV 下载 `{relative_path}` 失败（HTTP {}）",
                resp.status().as_u16()
            )));
        }

        if let Some(parent) = dest_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp_path = dest_path.with_extension(format!("dl-{}.tmp", uuid::Uuid::new_v4()));
        let mut out = File::create(&tmp_path)?;
        let mut stream = resp.bytes_stream();
        let mut total = 0u64;

        let write_res: Result<(), SyncError> = async {
            while let Some(chunk_res) = stream.next().await {
                if cancel.load(Ordering::Relaxed) {
                    return Err(SyncError::Cancelled);
                }
                let chunk = chunk_res.map_err(map_reqwest_err)?;
                out.write_all(&chunk)?;
                total = total.saturating_add(chunk.len() as u64);
            }
            out.sync_all()?;
            Ok(())
        }
        .await;

        drop(out);
        if let Err(err) = write_res {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(err);
        }
        if dest_path.exists() {
            let _ = std::fs::remove_file(dest_path);
        }
        std::fs::rename(&tmp_path, dest_path)?;
        Ok(total)
    }

    /// Uploads bytes via `PUT`, automatically creating parent collections if needed.
    pub async fn put_bytes(
        &self,
        root_remote_path: &str,
        relative_path: &str,
        bytes: Vec<u8>,
    ) -> Result<Option<String>, SyncError> {
        let full = join_remote_paths(root_remote_path, relative_path);
        let url = self.build_url(&full, false);

        for attempt in 0..2 {
            let resp = self
                .http
                .put(&url)
                .headers(self.auth_headers())
                .body(bytes.clone())
                .send()
                .await
                .map_err(map_reqwest_err)?;

            match resp.status() {
                StatusCode::OK | StatusCode::CREATED | StatusCode::NO_CONTENT => {
                    return Ok(extract_etag(resp.headers()));
                }
                StatusCode::CONFLICT | StatusCode::NOT_FOUND if attempt == 0 => {
                    if let Some((parent, _)) = full.rsplit_once('/') {
                        self.ensure_collection(parent).await?;
                        continue;
                    }
                    return Err(SyncError::Transport(format!(
                        "WebDAV 上传 `{relative_path}` 失败（HTTP {}）",
                        resp.status().as_u16()
                    )));
                }
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                    return Err(SyncError::Unauthorized(format!(
                        "WebDAV 上传鉴权失败（HTTP {}）",
                        resp.status().as_u16()
                    )));
                }
                status => {
                    return Err(SyncError::Transport(format!(
                        "WebDAV 上传 `{relative_path}` 失败（HTTP {}）",
                        status.as_u16()
                    )));
                }
            }
        }

        Err(SyncError::Internal("WebDAV PUT 重试失败".to_string()))
    }

    /// Streams a local file to WebDAV via `PUT` (used for uploading ZIP backup archives).
    pub async fn upload_file(
        &self,
        root_remote_path: &str,
        relative_path: &str,
        src_path: &Path,
        cancel: &AtomicBool,
    ) -> Result<Option<String>, SyncError> {
        let full = join_remote_paths(root_remote_path, relative_path);
        if let Some((parent, _)) = full.rsplit_once('/') {
            self.ensure_collection(parent).await?;
        }
        let url = self.build_url(&full, false);
        let file_len = std::fs::metadata(src_path)?.len();

        let (tx, rx) = tokio::sync::mpsc::channel::<Result<bytes::Bytes, std::io::Error>>(4);
        let src_owned = src_path.to_path_buf();
        let cancel_flag = cancel.load(Ordering::Relaxed);
        if cancel_flag {
            return Err(SyncError::Cancelled);
        }
        let reader_task = tokio::task::spawn_blocking(move || {
            let mut file = match File::open(&src_owned) {
                Ok(f) => f,
                Err(err) => {
                    let _ = tx.blocking_send(Err(err));
                    return;
                }
            };
            let mut buf = vec![0u8; STREAM_CHUNK_BYTES];
            loop {
                match file.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let chunk = bytes::Bytes::copy_from_slice(&buf[..n]);
                        if tx.blocking_send(Ok(chunk)).is_err() {
                            break;
                        }
                    }
                    Err(err) => {
                        let _ = tx.blocking_send(Err(err));
                        break;
                    }
                }
            }
        });

        let body_stream = futures_util::stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|item| (item, rx))
        });

        let mut headers = self.auth_headers();
        headers.insert(reqwest::header::CONTENT_LENGTH, HeaderValue::from(file_len));

        let resp = self
            .http
            .put(&url)
            .headers(headers)
            .body(reqwest::Body::wrap_stream(body_stream))
            .send()
            .await
            .map_err(map_reqwest_err)?;

        let _ = reader_task.await;

        match resp.status() {
            StatusCode::OK | StatusCode::CREATED | StatusCode::NO_CONTENT => {
                Ok(extract_etag(resp.headers()))
            }
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(SyncError::Unauthorized(
                format!("WebDAV 上传备份鉴权失败（HTTP {}）", resp.status().as_u16()),
            )),
            status => Err(SyncError::Transport(format!(
                "WebDAV 上传备份 `{relative_path}` 失败（HTTP {}）",
                status.as_u16()
            ))),
        }
    }

    /// Deletes a remote file or collection (treats 404 as idempotent success).
    pub async fn delete(
        &self,
        root_remote_path: &str,
        relative_path: &str,
    ) -> Result<(), SyncError> {
        let full = join_remote_paths(root_remote_path, relative_path);
        let url = self.build_url(&full, false);
        let resp = self
            .http
            .delete(&url)
            .headers(self.auth_headers())
            .send()
            .await
            .map_err(map_reqwest_err)?;

        match resp.status() {
            StatusCode::OK | StatusCode::NO_CONTENT | StatusCode::NOT_FOUND => Ok(()),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(SyncError::Unauthorized(
                format!("WebDAV 删除鉴权失败（HTTP {}）", resp.status().as_u16()),
            )),
            status => Err(SyncError::Transport(format!(
                "WebDAV 删除 `{relative_path}` 失败（HTTP {}）",
                status.as_u16()
            ))),
        }
    }
}

fn parse_multistatus_xml(
    xml: &str,
    base_path_prefix: &str,
    root_remote_path: &str,
    requested_full_dir: &str,
) -> Result<Vec<WebDavRemoteEntry>, SyncError> {
    let doc = roxmltree::Document::parse(xml)
        .map_err(|err| SyncError::Internal(format!("解析 WebDAV XML 响应失败: {err}")))?;

    let expected_root_prefix = combine_path_prefix(base_path_prefix, root_remote_path);
    let expected_self_path = combine_path_prefix(base_path_prefix, requested_full_dir);

    let mut entries = Vec::new();

    for response_node in doc
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name().eq_ignore_ascii_case("response"))
    {
        let Some(href_raw) = response_node
            .children()
            .find(|n| n.is_element() && n.tag_name().name().eq_ignore_ascii_case("href"))
            .and_then(|n| n.text())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };

        let href_path = extract_decoded_href_path(href_raw);
        let trimmed_href = href_path.trim_end_matches('/');
        if paths_match_normalized(trimmed_href, &expected_self_path) {
            continue; // Skip self entry in Depth: 1 response
        }

        let Some(rel_path) = strip_path_prefix(trimmed_href, &expected_root_prefix) else {
            continue;
        };
        if rel_path.is_empty() {
            continue;
        }

        let mut is_dir = href_raw.ends_with('/');
        let mut etag: Option<String> = None;
        let mut last_modified: Option<String> = None;
        let mut content_length: Option<u64> = None;

        for propstat in response_node
            .children()
            .filter(|n| n.is_element() && n.tag_name().name().eq_ignore_ascii_case("propstat"))
        {
            let status_ok = propstat
                .children()
                .find(|n| n.is_element() && n.tag_name().name().eq_ignore_ascii_case("status"))
                .and_then(|n| n.text())
                .map(|s| s.contains(" 200 "))
                .unwrap_or(true);
            if !status_ok {
                continue;
            }
            let Some(prop) = propstat
                .children()
                .find(|n| n.is_element() && n.tag_name().name().eq_ignore_ascii_case("prop"))
            else {
                continue;
            };

            for child in prop.children().filter(|n| n.is_element()) {
                let name = child.tag_name().name();
                if name.eq_ignore_ascii_case("resourcetype") {
                    if child.descendants().any(|d| {
                        d.is_element() && d.tag_name().name().eq_ignore_ascii_case("collection")
                    }) {
                        is_dir = true;
                    }
                } else if name.eq_ignore_ascii_case("getetag") {
                    if let Some(txt) = child.text().map(str::trim).filter(|s| !s.is_empty()) {
                        etag = Some(txt.trim_matches('"').to_string());
                    }
                } else if name.eq_ignore_ascii_case("getlastmodified") {
                    if let Some(txt) = child.text().map(str::trim).filter(|s| !s.is_empty()) {
                        last_modified = Some(txt.to_string());
                    }
                } else if name.eq_ignore_ascii_case("getcontentlength")
                    && let Some(len) = child.text().and_then(|s| s.trim().parse::<u64>().ok())
                {
                    content_length = Some(len);
                }
            }
        }

        entries.push(WebDavRemoteEntry {
            relative_path: rel_path,
            is_dir,
            etag,
            last_modified,
            content_length,
        });
    }

    Ok(entries)
}

fn extract_etag(headers: &HeaderMap) -> Option<String> {
    headers
        .get(ETAG)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().trim_matches('"').to_string())
        .filter(|s| !s.is_empty())
}

fn join_remote_paths(a: &str, b: &str) -> String {
    let a = a.trim_matches('/');
    let b = b.trim_matches('/');
    match (a.is_empty(), b.is_empty()) {
        (true, true) => String::new(),
        (false, true) => a.to_string(),
        (true, false) => b.to_string(),
        (false, false) => format!("{a}/{b}"),
    }
}

fn combine_path_prefix(base_path_prefix: &str, remote_rel: &str) -> String {
    let base = base_path_prefix.trim_matches('/');
    let rel = remote_rel.trim_matches('/');
    match (base.is_empty(), rel.is_empty()) {
        (true, true) => String::new(),
        (false, true) => format!("/{base}"),
        (true, false) => format!("/{rel}"),
        (false, false) => format!("/{base}/{rel}"),
    }
}

fn extract_decoded_href_path(href: &str) -> String {
    let raw_path = if href.starts_with("http://") || href.starts_with("https://") {
        reqwest::Url::parse(href)
            .map(|u| u.path().to_string())
            .unwrap_or_else(|_| href.to_string())
    } else {
        href.to_string()
    };
    percent_decode_path(&raw_path)
}

fn paths_match_normalized(a: &str, b: &str) -> bool {
    a.trim_matches('/') == b.trim_matches('/')
}

fn strip_path_prefix(full_path: &str, prefix: &str) -> Option<String> {
    let full = full_path.trim_matches('/');
    let pref = prefix.trim_matches('/');
    if pref.is_empty() {
        return Some(full.to_string());
    }
    if full == pref {
        return Some(String::new());
    }
    full.strip_prefix(pref)
        .and_then(|rest| rest.strip_prefix('/'))
        .map(ToOwned::to_owned)
}

pub(crate) fn encode_path_segments(rel_path: &str) -> String {
    rel_path
        .split('/')
        .filter(|s| !s.is_empty())
        .map(percent_encode_segment)
        .collect::<Vec<_>>()
        .join("/")
}

fn percent_encode_segment(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for byte in segment.as_bytes() {
        let is_unreserved =
            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~');
        if is_unreserved {
            out.push(*byte as char);
        } else {
            out.push('%');
            out.push(hex_upper(byte >> 4));
            out.push(hex_upper(byte & 0x0F));
        }
    }
    out
}

fn hex_upper(nibble: u8) -> char {
    match nibble {
        0..=9 => (b'0' + nibble) as char,
        10..=15 => (b'A' + (nibble - 10)) as char,
        _ => '0',
    }
}

pub(crate) fn percent_decode_path(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn is_ignored_remote_path(rel_path: &str) -> bool {
    for seg in rel_path.split('/') {
        let lower = seg.to_ascii_lowercase();
        if seg == ".weftleaf"
            || seg == ".git"
            || seg == "__MACOSX"
            || lower == ".ds_store"
            || lower == "thumbs.db"
            || lower == "desktop.ini"
            || seg.starts_with("._")
        {
            return true;
        }
    }
    false
}

fn map_reqwest_err(err: reqwest::Error) -> SyncError {
    if err.is_timeout() {
        SyncError::Transport(format!("WebDAV 请求超时: {err}"))
    } else if err.is_connect() {
        SyncError::Transport(format!("无法连接到 WebDAV 服务器: {err}"))
    } else {
        SyncError::Transport(format!("WebDAV 网络错误: {err}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_and_decodes_unicode_and_special_path_segments() {
        let encoded = encode_path_segments("笔记/hello world#1/test%.md");
        assert_eq!(encoded, "%E7%AC%94%E8%AE%B0/hello%20world%231/test%25.md");
        assert_eq!(percent_decode_path(&encoded), "笔记/hello world#1/test%.md");
    }

    #[test]
    fn parses_multistatus_xml_across_namespaces() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
        <D:multistatus xmlns:D="DAV:">
          <D:response>
            <D:href>/dav/vault/</D:href>
            <D:propstat>
              <D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop>
              <D:status>HTTP/1.1 200 OK</D:status>
            </D:propstat>
          </D:response>
          <D:response>
            <D:href>/dav/vault/%E7%AC%94%E8%AE%B0.md</D:href>
            <D:propstat>
              <D:prop>
                <D:resourcetype/>
                <D:getetag>"abc-123"</D:getetag>
                <D:getlastmodified>Tue, 08 Dec 2026 10:00:00 GMT</D:getlastmodified>
                <D:getcontentlength>42</D:getcontentlength>
              </D:prop>
              <D:status>HTTP/1.1 200 OK</D:status>
            </D:propstat>
          </D:response>
          <D:response>
            <D:href>/dav/vault/sub/</D:href>
            <D:propstat>
              <D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop>
              <D:status>HTTP/1.1 200 OK</D:status>
            </D:propstat>
          </D:response>
        </D:multistatus>"#;

        let entries = parse_multistatus_xml(xml, "/dav", "vault", "vault").unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].relative_path, "笔记.md");
        assert!(!entries[0].is_dir);
        assert_eq!(entries[0].etag.as_deref(), Some("abc-123"));
        assert_eq!(entries[0].content_length, Some(42));
        assert_eq!(entries[1].relative_path, "sub");
        assert!(entries[1].is_dir);
    }
}

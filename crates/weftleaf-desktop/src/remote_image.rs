//! Opt-in remote image fetcher for the read-only Markdown preview.
//!
//! Remote resources are NEVER fetched unless the user enabled "自动加载远程图片" in settings or
//! explicitly loaded one image from its context menu (spec section on external resources).
//!
//! Safety bounds:
//! - only `http://` / `https://`, no embedded credentials, URL length capped;
//! - at most [`FETCH_WORKERS`] blocking worker threads (spawned lazily on first use) and a bounded
//!   queue of [`MAX_QUEUED_FETCHES`] jobs; a full queue is reported as [`FetchError::Busy`];
//! - response bodies capped at [`MAX_REMOTE_IMAGE_BYTES`] (checked against `Content-Length` and
//!   while streaming), payload sniffed by magic bytes and rejected when the pixel dimensions exceed
//!   the shared decompression-bomb guard;
//! - no cookies, no `Referer`, HTTPS→HTTP redirects refused, redirect count capped.
//!
//! The Windows transport is the system WinHTTP stack (system proxy + Schannel TLS, zero extra
//! crates). Other platforms report the feature as unavailable instead of pretending to succeed.

use std::sync::mpsc::{Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, OnceLock};

use tokio::sync::oneshot;
use weftleaf_core::{
    ImageDimensions, LocalImageFormat, MAX_PREVIEW_IMAGE_BYTES,
    detect_image_format_from_bytes_and_path, inspect_image_dimensions, validate_image_dimensions,
};

/// Maximum accepted remote image payload (shared with the local file preview cap: 10 MiB).
pub const MAX_REMOTE_IMAGE_BYTES: usize = MAX_PREVIEW_IMAGE_BYTES as usize;
/// Maximum accepted URL length (UTF-8 bytes).
const MAX_URL_BYTES: usize = 4096;
/// Bounded number of pending fetch jobs.
const MAX_QUEUED_FETCHES: usize = 24;
/// Number of blocking network worker threads.
const FETCH_WORKERS: usize = 2;

/// A fetched, sniffed and dimension-checked remote image payload.
#[derive(Debug)]
pub struct RemoteImage {
    pub bytes: Vec<u8>,
    pub format: LocalImageFormat,
    pub dimensions: Option<ImageDimensions>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchError {
    /// The bounded queue is full; the caller may retry later without recording a failure.
    Busy,
    /// A user-visible failure reason (Chinese, shown in the preview).
    Failed(String),
}

impl FetchError {
    pub fn message(&self) -> String {
        match self {
            Self::Busy => "远程图片加载队列繁忙，请稍后重试".to_string(),
            Self::Failed(reason) => reason.clone(),
        }
    }
}

type FetchReply = oneshot::Sender<Result<RemoteImage, FetchError>>;

struct Job {
    url: String,
    reply: FetchReply,
}

/// Cheap-to-clone handle; worker threads are only created when the first fetch is requested.
#[derive(Clone, Default)]
pub struct RemoteImageFetcher {
    queue: Arc<OnceLock<Option<SyncSender<Job>>>>,
}

impl RemoteImageFetcher {
    /// Validates `url` and enqueues a fetch. The returned receiver resolves on the worker thread's
    /// completion; awaiting it never blocks the UI thread.
    pub fn fetch(
        &self,
        url: &str,
    ) -> Result<oneshot::Receiver<Result<RemoteImage, FetchError>>, FetchError> {
        let url = validate_remote_url(url)?;
        let Some(sender) = self.queue.get_or_init(spawn_workers).as_ref() else {
            return Err(FetchError::Failed("无法启动远程图片加载线程".to_string()));
        };
        let (reply, rx) = oneshot::channel();
        match sender.try_send(Job { url, reply }) {
            Ok(()) => Ok(rx),
            Err(TrySendError::Full(_)) => Err(FetchError::Busy),
            Err(TrySendError::Disconnected(_)) => {
                Err(FetchError::Failed("远程图片加载线程已停止".to_string()))
            }
        }
    }
}

fn spawn_workers() -> Option<SyncSender<Job>> {
    let (tx, rx) = std::sync::mpsc::sync_channel::<Job>(MAX_QUEUED_FETCHES);
    let rx = Arc::new(Mutex::new(rx));
    let mut spawned = 0;
    for index in 0..FETCH_WORKERS {
        let rx = Arc::clone(&rx);
        let result = std::thread::Builder::new()
            .name(format!("weftleaf-remote-image-{index}"))
            .spawn(move || worker_loop(&rx));
        match result {
            Ok(_) => spawned += 1,
            Err(err) => tracing::warn!(error = %err, "failed to spawn remote image worker"),
        }
    }
    (spawned > 0).then_some(tx)
}

fn worker_loop(rx: &Mutex<Receiver<Job>>) {
    let mut transport: Option<transport::Session> = None;
    loop {
        let job = {
            let Ok(guard) = rx.lock() else {
                return;
            };
            match guard.recv() {
                Ok(job) => job,
                Err(_) => return,
            }
        };
        // The requester may have gone away (vault switched, retry superseded); skip the network.
        if job.reply.is_closed() {
            continue;
        }
        let result = fetch_blocking(&mut transport, &job.url);
        let _ = job.reply.send(result);
    }
}

fn fetch_blocking(
    transport: &mut Option<transport::Session>,
    url: &str,
) -> Result<RemoteImage, FetchError> {
    if transport.is_none() {
        *transport = Some(transport::Session::open().map_err(FetchError::Failed)?);
    }
    let Some(session) = transport.as_ref() else {
        return Err(FetchError::Failed("远程图片网络会话不可用".to_string()));
    };
    let bytes = session
        .get(url, MAX_REMOTE_IMAGE_BYTES)
        .map_err(FetchError::Failed)?;
    finalize_payload(bytes).map_err(FetchError::Failed)
}

/// Accepts only bounded `http(s)` URLs without whitespace/control characters.
pub fn validate_remote_url(raw: &str) -> Result<String, FetchError> {
    let url = raw.trim();
    if url.len() > MAX_URL_BYTES {
        return Err(FetchError::Failed("图片地址过长".to_string()));
    }
    let lower = url.to_ascii_lowercase();
    let rest = if let Some(rest) = lower.strip_prefix("https://") {
        rest
    } else if let Some(rest) = lower.strip_prefix("http://") {
        rest
    } else {
        return Err(FetchError::Failed(
            "仅支持加载 http / https 远程图片".to_string(),
        ));
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() {
        return Err(FetchError::Failed("图片地址缺少主机名".to_string()));
    }
    if authority.contains('@') {
        return Err(FetchError::Failed(
            "不支持包含用户名或密码的图片地址".to_string(),
        ));
    }
    if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(FetchError::Failed("图片地址包含非法字符".to_string()));
    }
    Ok(url.to_string())
}

/// Returns the host part (`example.com:8080`) of an `http(s)` URL for display purposes.
pub fn display_host(url: &str) -> Option<&str> {
    let rest = url
        .split_once("://")
        .map(|(_, rest)| rest)
        .filter(|rest| !rest.is_empty())?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host = authority.rsplit('@').next()?;
    (!host.is_empty()).then_some(host)
}

/// Returns the last non-empty path segment (without query/fragment) for display purposes.
pub fn display_file_name(url: &str) -> Option<&str> {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let path = rest.split(['?', '#']).next()?;
    let (_, path) = path.split_once('/')?;
    path.rsplit('/').find(|seg| !seg.is_empty())
}

/// Sniffs the payload format and applies the shared pixel-dimension guard.
pub fn finalize_payload(bytes: Vec<u8>) -> Result<RemoteImage, String> {
    if bytes.is_empty() {
        return Err("服务器返回了空内容".to_string());
    }
    if bytes.len() > MAX_REMOTE_IMAGE_BYTES {
        return Err(format!(
            "图片超过 {} MiB 大小上限",
            MAX_REMOTE_IMAGE_BYTES / (1024 * 1024)
        ));
    }
    // Remote servers frequently answer with HTML error pages under `.png` URLs, so raster formats
    // must be proven by magic bytes (empty path hint = no extension fallback); SVG is text-sniffed.
    let format = detect_image_format_from_bytes_and_path(&bytes, "")
        .or_else(|| sniff_svg(&bytes))
        .ok_or_else(|| "返回内容不是受支持的图片格式".to_string())?;
    let dimensions = inspect_image_dimensions(format, &bytes);
    validate_image_dimensions(dimensions)?;
    Ok(RemoteImage {
        bytes,
        format,
        dimensions,
    })
}

/// SVGs served from extension-less URLs (e.g. badges) are recognized by their root element.
fn sniff_svg(bytes: &[u8]) -> Option<LocalImageFormat> {
    let head = &bytes[..bytes.len().min(4096)];
    let text = std::str::from_utf8(head).ok()?;
    let lower = text
        .trim_start_matches('\u{feff}')
        .trim_start()
        .to_ascii_lowercase();
    let looks_like_svg =
        (lower.starts_with("<svg") || lower.starts_with("<?xml")) && lower.contains("<svg");
    looks_like_svg.then_some(LocalImageFormat::Svg)
}

/// Percent-encodes non-ASCII and unsafe bytes of a request path while keeping existing escapes.
#[cfg_attr(not(windows), allow(dead_code))]
fn encode_request_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for byte in path.bytes() {
        let keep = byte.is_ascii_graphic()
            && !matches!(
                byte,
                b'"' | b'<' | b'>' | b'\\' | b'^' | b'`' | b'{' | b'|' | b'}'
            );
        if keep {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(windows)]
mod transport {
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::Networking::WinHttp::{
        URL_COMPONENTS, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
        WINHTTP_DISABLE_COOKIES, WINHTTP_FLAG_SECURE, WINHTTP_INTERNET_SCHEME_HTTP,
        WINHTTP_INTERNET_SCHEME_HTTPS, WINHTTP_OPTION_DISABLE_FEATURE,
        WINHTTP_OPTION_MAX_HTTP_AUTOMATIC_REDIRECTS, WINHTTP_OPTION_REDIRECT_POLICY,
        WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP, WINHTTP_QUERY_CONTENT_LENGTH,
        WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect,
        WinHttpCrackUrl, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable,
        WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
        WinHttpSetOption, WinHttpSetTimeouts,
    };

    use super::encode_request_path;

    const READ_CHUNK: u32 = 64 * 1024;

    struct Handle(*mut c_void);

    impl Drop for Handle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: the handle was returned by WinHTTP and is closed exactly once here.
                unsafe {
                    WinHttpCloseHandle(self.0);
                }
            }
        }
    }

    /// One WinHTTP session per worker thread (keeps connections alive between images).
    pub struct Session(Handle);

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn last_error(stage: &str) -> String {
        // SAFETY: plain thread-local error code read.
        let code = unsafe { GetLastError() };
        let reason = match code {
            12002 => "连接超时",
            12007 => "无法解析服务器域名",
            12029 | 12030 => "无法连接到服务器",
            12038 | 12044 | 12045 | 12175 => "TLS 证书或安全连接校验失败",
            12156 => "重定向被拒绝（禁止 HTTPS 降级到 HTTP）",
            12006 | 12005 => "图片地址无效",
            _ => "网络请求失败",
        };
        format!("{reason}（{stage}，错误码 {code}）")
    }

    fn set_u32(handle: *mut c_void, option: u32, value: u32) {
        // SAFETY: `value` outlives the call and the buffer length matches its size.
        unsafe {
            WinHttpSetOption(
                handle,
                option,
                (&raw const value).cast::<c_void>(),
                size_of::<u32>() as u32,
            );
        }
    }

    fn query_u32(request: *mut c_void, info: u32) -> Option<u32> {
        let mut value: u32 = 0;
        let mut len = size_of::<u32>() as u32;
        // SAFETY: the out buffer is a valid u32 and `len` reports its size.
        let ok = unsafe {
            WinHttpQueryHeaders(
                request,
                info | WINHTTP_QUERY_FLAG_NUMBER,
                null(),
                (&raw mut value).cast::<c_void>(),
                &mut len,
                null_mut(),
            )
        };
        (ok != 0).then_some(value)
    }

    fn slice_from(ptr: *mut u16, len: u32) -> &'static [u16] {
        if ptr.is_null() || len == 0 {
            return &[];
        }
        // SAFETY: WinHttpCrackUrl points into the caller-owned URL buffer, which outlives every
        // use of the returned slice inside `Session::get` (the 'static here never escapes).
        unsafe { std::slice::from_raw_parts(ptr, len as usize) }
    }

    impl Session {
        pub fn open() -> Result<Self, String> {
            let agent = wide("Weftleaf/0.1 (remote image preview)");
            // SAFETY: valid NUL-terminated agent string; null proxy strings select defaults.
            let mut handle = unsafe {
                WinHttpOpen(
                    agent.as_ptr(),
                    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                    null(),
                    null(),
                    0,
                )
            };
            if handle.is_null() {
                // Pre-Windows 8.1 fallback.
                // SAFETY: same as above.
                handle = unsafe {
                    WinHttpOpen(
                        agent.as_ptr(),
                        WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                        null(),
                        null(),
                        0,
                    )
                };
            }
            if handle.is_null() {
                return Err(last_error("WinHttpOpen"));
            }
            let session = Handle(handle);
            // SAFETY: valid session handle; timeouts in milliseconds.
            unsafe {
                WinHttpSetTimeouts(handle, 8_000, 8_000, 10_000, 15_000);
            }
            set_u32(
                handle,
                WINHTTP_OPTION_REDIRECT_POLICY,
                WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP,
            );
            set_u32(handle, WINHTTP_OPTION_MAX_HTTP_AUTOMATIC_REDIRECTS, 5);
            Ok(Self(session))
        }

        pub fn get(&self, url: &str, max_bytes: usize) -> Result<Vec<u8>, String> {
            let url_w: Vec<u16> = url.encode_utf16().collect();
            let mut parts = URL_COMPONENTS {
                dwStructSize: size_of::<URL_COMPONENTS>() as u32,
                dwSchemeLength: u32::MAX,
                dwHostNameLength: u32::MAX,
                dwUserNameLength: u32::MAX,
                dwPasswordLength: u32::MAX,
                dwUrlPathLength: u32::MAX,
                dwExtraInfoLength: u32::MAX,
                ..Default::default()
            };
            // SAFETY: `url_w` stays alive for the whole function; WinHTTP only writes `parts`.
            let ok = unsafe { WinHttpCrackUrl(url_w.as_ptr(), url_w.len() as u32, 0, &mut parts) };
            if ok == 0 {
                return Err(last_error("WinHttpCrackUrl"));
            }
            let secure = match parts.nScheme {
                WINHTTP_INTERNET_SCHEME_HTTPS => true,
                WINHTTP_INTERNET_SCHEME_HTTP => false,
                _ => return Err("仅支持加载 http / https 远程图片".to_string()),
            };
            if parts.dwUserNameLength > 0 || parts.dwPasswordLength > 0 {
                return Err("不支持包含用户名或密码的图片地址".to_string());
            }
            let host = slice_from(parts.lpszHostName, parts.dwHostNameLength);
            if host.is_empty() {
                return Err("图片地址缺少主机名".to_string());
            }
            let mut host_w = host.to_vec();
            host_w.push(0);

            let mut object =
                String::from_utf16_lossy(slice_from(parts.lpszUrlPath, parts.dwUrlPathLength));
            object.push_str(&String::from_utf16_lossy(slice_from(
                parts.lpszExtraInfo,
                parts.dwExtraInfoLength,
            )));
            if let Some(hash) = object.find('#') {
                object.truncate(hash);
            }
            if object.is_empty() {
                object.push('/');
            }
            let object_w = wide(&encode_request_path(&object));

            // SAFETY: valid session handle and NUL-terminated host.
            let connect =
                Handle(unsafe { WinHttpConnect(self.0.0, host_w.as_ptr(), parts.nPort, 0) });
            if connect.0.is_null() {
                return Err(last_error("WinHttpConnect"));
            }

            let verb = wide("GET");
            let accept_image = wide("image/*");
            let accept_any = wide("*/*;q=0.5");
            let accept = [accept_image.as_ptr(), accept_any.as_ptr(), null()];
            // SAFETY: all strings are NUL-terminated and alive; accept list is null-terminated;
            // a null referrer guarantees no `Referer` header leaks the note context.
            let request = Handle(unsafe {
                WinHttpOpenRequest(
                    connect.0,
                    verb.as_ptr(),
                    object_w.as_ptr(),
                    null(),
                    null(),
                    accept.as_ptr(),
                    if secure { WINHTTP_FLAG_SECURE } else { 0 },
                )
            });
            if request.0.is_null() {
                return Err(last_error("WinHttpOpenRequest"));
            }
            set_u32(
                request.0,
                WINHTTP_OPTION_DISABLE_FEATURE,
                WINHTTP_DISABLE_COOKIES,
            );

            // SAFETY: valid request handle; no extra headers or body.
            let sent = unsafe { WinHttpSendRequest(request.0, null(), 0, null(), 0, 0, 0) };
            if sent == 0 {
                return Err(last_error("WinHttpSendRequest"));
            }
            // SAFETY: valid request handle; reserved must be null.
            if unsafe { WinHttpReceiveResponse(request.0, null_mut()) } == 0 {
                return Err(last_error("WinHttpReceiveResponse"));
            }

            let status = query_u32(request.0, WINHTTP_QUERY_STATUS_CODE).unwrap_or(0);
            if !(200..300).contains(&status) {
                return Err(format!("服务器返回 HTTP {status}"));
            }
            if let Some(len) = query_u32(request.0, WINHTTP_QUERY_CONTENT_LENGTH)
                && len as usize > max_bytes
            {
                return Err(format!(
                    "图片超过 {} MiB 大小上限",
                    max_bytes / (1024 * 1024)
                ));
            }

            let mut body: Vec<u8> = Vec::new();
            loop {
                let mut available: u32 = 0;
                // SAFETY: valid request handle and out pointer.
                if unsafe { WinHttpQueryDataAvailable(request.0, &mut available) } == 0 {
                    return Err(last_error("WinHttpQueryDataAvailable"));
                }
                if available == 0 {
                    break;
                }
                let want = available.min(READ_CHUNK) as usize;
                if body.len().saturating_add(want) > max_bytes {
                    return Err(format!(
                        "图片超过 {} MiB 大小上限",
                        max_bytes / (1024 * 1024)
                    ));
                }
                let start = body.len();
                body.resize(start + want, 0);
                let mut read: u32 = 0;
                // SAFETY: the destination range `[start, start + want)` is initialized and owned.
                let ok = unsafe {
                    WinHttpReadData(
                        request.0,
                        body[start..].as_mut_ptr().cast::<c_void>(),
                        want as u32,
                        &mut read,
                    )
                };
                if ok == 0 {
                    return Err(last_error("WinHttpReadData"));
                }
                body.truncate(start + read as usize);
                if read == 0 {
                    break;
                }
            }
            Ok(body)
        }
    }
}

#[cfg(not(windows))]
mod transport {
    pub struct Session;

    impl Session {
        pub fn open() -> Result<Self, String> {
            Err("当前平台暂未实现远程图片加载".to_string())
        }

        pub fn get(&self, _url: &str, _max_bytes: usize) -> Result<Vec<u8>, String> {
            Err("当前平台暂未实现远程图片加载".to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_non_http_and_credential_urls() {
        assert!(validate_remote_url("https://example.com/a.png").is_ok());
        assert!(validate_remote_url("  HTTP://Example.com/a.png  ").is_ok());
        for bad in [
            "ftp://example.com/a.png",
            "file:///C:/a.png",
            "javascript:alert(1)",
            "https://",
            "https:///path.png",
            "https://user:pw@example.com/a.png",
            "https://example.com/a b.png",
            "https://example.com/\u{7}.png",
        ] {
            assert!(
                matches!(validate_remote_url(bad), Err(FetchError::Failed(_))),
                "expected rejection for {bad:?}"
            );
        }
        let long = format!("https://example.com/{}", "a".repeat(MAX_URL_BYTES));
        assert!(validate_remote_url(&long).is_err());
    }

    #[test]
    fn display_helpers_handle_unicode_and_queries() {
        let url = "https://img.example.com:8443/图库/猫.png?size=large#top";
        assert_eq!(display_host(url), Some("img.example.com:8443"));
        assert_eq!(display_file_name(url), Some("猫.png"));
        assert_eq!(display_file_name("https://example.com/"), None);
        assert_eq!(display_file_name("https://example.com"), None);
        assert_eq!(display_host("not a url"), None);
    }

    #[test]
    fn finalize_sniffs_formats_and_rejects_html_or_bombs() {
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        png.extend_from_slice(&[0, 0, 0, 13]);
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&40u32.to_be_bytes());
        png.extend_from_slice(&20u32.to_be_bytes());
        let ok = finalize_payload(png).expect("png accepted");
        assert_eq!(ok.format, LocalImageFormat::Png);
        assert_eq!(
            ok.dimensions,
            Some(ImageDimensions {
                width: 40,
                height: 20
            })
        );

        let svg =
            b"<?xml version=\"1.0\"?><svg xmlns=\"http://www.w3.org/2000/svg\"></svg>".to_vec();
        assert_eq!(
            finalize_payload(svg).expect("svg accepted").format,
            LocalImageFormat::Svg
        );

        assert!(finalize_payload(b"<!doctype html><html></html>".to_vec()).is_err());
        assert!(finalize_payload(Vec::new()).is_err());

        let mut bomb = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        bomb.extend_from_slice(&[0, 0, 0, 13]);
        bomb.extend_from_slice(b"IHDR");
        bomb.extend_from_slice(&60_000u32.to_be_bytes());
        bomb.extend_from_slice(&60_000u32.to_be_bytes());
        assert!(finalize_payload(bomb).is_err());
    }

    #[test]
    fn request_path_encoding_keeps_ascii_and_escapes_unicode() {
        assert_eq!(
            encode_request_path("/a/b.png?x=1&y=%20"),
            "/a/b.png?x=1&y=%20"
        );
        assert_eq!(encode_request_path("/图 1.png"), "/%E5%9B%BE%201.png");
    }

    /// Real network smoke test; run manually with `cargo test -p weftleaf-desktop -- --ignored`.
    #[test]
    #[ignore = "requires network access"]
    fn fetches_real_remote_png() {
        let mut transport = None;
        let image = fetch_blocking(
            &mut transport,
            "https://www.rust-lang.org/static/images/rust-logo-blk.svg",
        )
        .expect("remote image fetched");
        assert_eq!(image.format, LocalImageFormat::Svg);
    }
}

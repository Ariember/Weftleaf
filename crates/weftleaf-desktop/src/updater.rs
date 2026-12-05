//! Background software update checker, streaming downloader, and Windows safe installer.
//!
//! Architecture & safety guarantees:
//! - All network and filesystem operations run on background worker threads — never on the UI thread.
//! - Uses the system Windows WinHTTP stack (`WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY` + Schannel TLS,
//!   no cookies, HTTPS→HTTP redirect downgrade blocked), requiring zero extra HTTP crates.
//! - Release metadata is fetched from the official GitHub Releases API (`Ariember/Weftleaf`) so
//!   version numbers, release notes, and official SHA-256 asset digests are authoritative.
//! - Download acceleration mirrors are only used in `Auto` mode when an official SHA-256 digest is
//!   available to verify integrity; any network/HTTP/checksum error falls back to official GitHub.
//! - Staged installer packages live strictly under `<profile_dir>/updates/` and never modify user
//!   vaults, `config.toml`, `state.sqlite`, or `index.sqlite`.

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui_kit::{Context, Window};
use serde::{Deserialize, Serialize};
use tracing::warn;
use weftleaf_core::{AppVersion, AutoUpdateMode, UpdateDownloadSource};

use crate::view_models::{ActiveOverlay, PendingNavigation, SettingsSection};
use crate::views::WeftleafApp;

pub const GITHUB_RELEASES_PAGE_URL: &str = "https://github.com/Ariember/Weftleaf/releases";
const GITHUB_LATEST_RELEASE_API_URL: &str =
    "https://api.github.com/repos/Ariember/Weftleaf/releases/latest";
const DEFAULT_WINDOWS_ASSET_NAME: &str = "Weftleaf-windows-x64-setup.exe";
const MIRROR_PREFIXES: &[(&str, &str)] = &[
    ("加速镜像 (ghfast.top)", "https://ghfast.top/"),
    ("加速镜像 (gh-proxy.org)", "https://gh-proxy.org/"),
];
/// Maximum release API JSON size (2 MiB).
const MAX_METADATA_BYTES: usize = 2 * 1024 * 1024;
/// Maximum downloadable release archive size (256 MiB).
const MAX_ARCHIVE_BYTES: u64 = 256 * 1024 * 1024;
/// Periodic background check interval (6 hours).
pub const BACKGROUND_CHECK_INTERVAL_SECS: u64 = 6 * 60 * 60;
/// Startup delay before automatic update checks run (5 seconds, keeping launch fast).
pub const STARTUP_CHECK_DELAY_SECS: u64 = 5;

/// Metadata for a published GitHub Release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseInfo {
    pub tag_name: String,
    pub version: String,
    pub name: String,
    pub notes_markdown: String,
    pub html_url: String,
    pub published_at: Option<String>,
    pub asset_name: Option<String>,
    pub asset_url: Option<String>,
    pub asset_size: Option<u64>,
    pub asset_sha256: Option<String>,
}

/// Result of checking GitHub Releases against the currently running build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckOutcome {
    UpToDate {
        current_version: String,
        latest: Option<ReleaseInfo>,
        note: Option<String>,
        checked_at_unix_secs: u64,
    },
    UpdateAvailable {
        release: ReleaseInfo,
        checked_at_unix_secs: u64,
    },
}

/// A verified Windows installer already downloaded into `<profile_dir>/updates/staged/`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StagedUpdate {
    pub release: ReleaseInfo,
    #[serde(alias = "zip_path")]
    pub installer_path: PathBuf,
    pub sha256_hex: String,
    pub downloaded_at_unix_secs: u64,
    pub used_route: String,
}

/// Keeps the verified installer read-locked until the updater takes over.
pub(crate) struct VerifiedInstaller {
    staged: StagedUpdate,
    _file: File,
}

/// Shared progress & cancellation handle for an active background download.
#[derive(Clone, Debug)]
pub struct DownloadProgress {
    downloaded: Arc<AtomicU64>,
    total: Arc<AtomicU64>,
    cancel: Arc<AtomicBool>,
    route: Arc<Mutex<String>>,
}

impl DownloadProgress {
    pub fn new(total_hint: Option<u64>) -> Self {
        Self {
            downloaded: Arc::new(AtomicU64::new(0)),
            total: Arc::new(AtomicU64::new(total_hint.unwrap_or(0))),
            cancel: Arc::new(AtomicBool::new(false)),
            route: Arc::new(Mutex::new("正在连接…".to_string())),
        }
    }

    pub fn downloaded_bytes(&self) -> u64 {
        self.downloaded.load(Ordering::Relaxed)
    }

    pub fn total_bytes(&self) -> Option<u64> {
        let total = self.total.load(Ordering::Relaxed);
        (total > 0).then_some(total)
    }

    pub fn fraction(&self) -> Option<f32> {
        let total = self.total_bytes()?;
        if total == 0 {
            return None;
        }
        Some((self.downloaded_bytes() as f64 / total as f64).clamp(0.0, 1.0) as f32)
    }

    pub fn request_cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    pub fn active_route(&self) -> String {
        self.route
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    fn set_route(&self, label: &str) {
        if let Ok(mut guard) = self.route.lock() {
            *guard = label.to_string();
        }
    }

    fn reset_progress(&self, total_hint: Option<u64>) {
        self.downloaded.store(0, Ordering::Relaxed);
        if let Some(total) = total_hint {
            self.total.store(total, Ordering::Relaxed);
        }
    }
}

/// Error returned by the background downloader.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadError {
    Cancelled,
    Failed(String),
}

/// Live software update state owned by `WeftleafApp`.
#[derive(Debug, Clone, Default)]
pub enum UpdateState {
    #[default]
    Idle,
    Checking,
    UpToDate {
        latest: Option<ReleaseInfo>,
        note: Option<String>,
    },
    Available {
        release: ReleaseInfo,
    },
    Downloading {
        release: ReleaseInfo,
        progress: DownloadProgress,
    },
    ReadyToInstall {
        staged: StagedUpdate,
    },
    Installing {
        version: String,
        relaunch: bool,
    },
    Failed {
        message: String,
        failed_release: Option<ReleaseInfo>,
    },
}

impl UpdateState {
    pub fn latest_release(&self) -> Option<&ReleaseInfo> {
        match self {
            Self::UpToDate { latest, .. } => latest.as_ref(),
            Self::Available { release } | Self::Downloading { release, .. } => Some(release),
            Self::ReadyToInstall { staged } => Some(&staged.release),
            Self::Failed { failed_release, .. } => failed_release.as_ref(),
            Self::Idle | Self::Checking | Self::Installing { .. } => None,
        }
    }

    pub fn has_actionable_update(&self) -> bool {
        matches!(self, Self::Available { .. } | Self::ReadyToInstall { .. })
    }

    pub fn staged_update(&self) -> Option<&StagedUpdate> {
        match self {
            Self::ReadyToInstall { staged } => Some(staged),
            _ => None,
        }
    }
}

pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn current_app_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Checks `<profile_dir>/updates/staged/staged.json` on startup.
///
/// If the staged release is already installed (`<= current_version`), its installer is missing,
/// or it fails PE header or SHA-256 validation (including legacy `.zip` staged artifacts), cleans up
/// stale staging files and returns `None`.
pub fn inspect_staged_update(profile_dir: &Path, current_version: &str) -> Option<StagedUpdate> {
    let meta_path = staged_meta_path(profile_dir);
    let raw = fs::read_to_string(&meta_path).ok()?;
    let staged: StagedUpdate = serde_json::from_str(&raw).ok()?;

    let current = AppVersion::parse(current_version)?;
    let staged_ver = AppVersion::parse(&staged.release.version)?;
    if !staged_ver.is_newer_than(&current) || !staged.installer_path.is_file() {
        cleanup_staged_files(profile_dir);
        return None;
    }

    if verify_staged_installer(&staged).is_err() {
        cleanup_staged_files(profile_dir);
        return None;
    }

    Some(staged)
}

pub fn cleanup_staged_files(profile_dir: &Path) {
    let staged_dir = profile_dir.join("updates").join("staged");
    let _ = fs::remove_dir_all(&staged_dir);
    let staging_dir = profile_dir.join("updates").join("staging");
    let _ = fs::remove_dir_all(&staging_dir);
}

fn staged_meta_path(profile_dir: &Path) -> PathBuf {
    profile_dir
        .join("updates")
        .join("staged")
        .join("staged.json")
}

fn file_has_pe_magic(path: &Path) -> bool {
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    reader_has_pe_magic(&mut f)
}

fn reader_has_pe_magic(f: &mut File) -> bool {
    let mut dos_header = [0u8; 64];
    if f.read_exact(&mut dos_header).is_err() || &dos_header[0..2] != b"MZ" {
        return false;
    }
    let pe_offset = u32::from_le_bytes([
        dos_header[60],
        dos_header[61],
        dos_header[62],
        dos_header[63],
    ]) as u64;
    if !(64..=16 * 1024 * 1024).contains(&pe_offset) {
        return false;
    }
    if f.seek(SeekFrom::Start(pe_offset)).is_err() {
        return false;
    }
    let mut pe_sig = [0u8; 4];
    f.read_exact(&mut pe_sig).is_ok() && pe_sig == *b"PE\0\0"
}

fn verify_staged_installer(staged: &StagedUpdate) -> Result<VerifiedInstaller, String> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Deny writes and replacement between verification and installer handoff.
        options.share_mode(windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ);
    }
    let invalid = || "已下载的安装包不存在或已损坏，请重新下载".to_string();
    let mut file = options
        .open(&staged.installer_path)
        .map_err(|_| invalid())?;
    if !reader_has_pe_magic(&mut file)
        || file.metadata().map_err(|_| invalid())?.len() > MAX_ARCHIVE_BYTES
    {
        return Err(invalid());
    }
    file.rewind().map_err(|_| invalid())?;
    let mut hasher = Sha256Hasher::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(|_| invalid())?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    if !hasher
        .finalize_hex()
        .eq_ignore_ascii_case(&staged.sha256_hex)
    {
        return Err("已下载的安装包校验失败（SHA-256 不匹配），请重新下载".to_string());
    }
    Ok(VerifiedInstaller {
        staged: staged.clone(),
        _file: file,
    })
}

/// Blocking update check against GitHub Releases API (must run off the UI thread).
pub fn check_latest_release_blocking(current_version: &str) -> Result<CheckOutcome, String> {
    let api_url = std::env::var("WEFTLEAF_UPDATE_API_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| GITHUB_LATEST_RELEASE_API_URL.to_string());

    validate_http_url(&api_url)?;
    let checked_at = now_unix_secs();

    let session = transport::Session::open()?;
    let response = session.get_bytes(
        &api_url,
        MAX_METADATA_BYTES,
        Some("Accept: application/vnd.github+json\r\nX-GitHub-Api-Version: 2022-11-28\r\n"),
    )?;

    if response.status == 404 {
        return Ok(CheckOutcome::UpToDate {
            current_version: current_version.to_string(),
            latest: None,
            note: Some("当前版本为最新（GitHub 尚未发布正式发行版）".to_string()),
            checked_at_unix_secs: checked_at,
        });
    }
    if response.status == 403 {
        return Err("GitHub API 请求频率受限（HTTP 403），请稍后再试".to_string());
    }
    if !(200..300).contains(&response.status) {
        return Err(format!("检查更新服务器返回 HTTP {}", response.status));
    }

    parse_github_release_json(&response.body, current_version, checked_at)
}

#[derive(Debug, Deserialize)]
struct GithubReleasePayload {
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    assets: Vec<GithubAssetPayload>,
}

#[derive(Debug, Deserialize)]
struct GithubAssetPayload {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: Option<u64>,
    #[serde(default)]
    digest: Option<String>,
}

/// Parses a GitHub Releases API JSON payload and compares it to `current_version`.
pub fn parse_github_release_json(
    bytes: &[u8],
    current_version: &str,
    checked_at_unix_secs: u64,
) -> Result<CheckOutcome, String> {
    let payload: GithubReleasePayload =
        serde_json::from_slice(bytes).map_err(|err| format!("解析发布信息失败：{err}"))?;

    if payload.draft {
        return Ok(CheckOutcome::UpToDate {
            current_version: current_version.to_string(),
            latest: None,
            note: Some("暂无已发布的正式版本".to_string()),
            checked_at_unix_secs,
        });
    }

    let remote_version = AppVersion::parse(&payload.tag_name)
        .ok_or_else(|| format!("无法识别发布版本号：{}", payload.tag_name))?;
    let local_version = AppVersion::parse(current_version)
        .ok_or_else(|| format!("无法识别当前应用版本号：{current_version}"))?;

    let selected_asset = select_windows_x64_asset(&payload.assets);
    let asset_sha256 = selected_asset
        .and_then(|asset| asset.digest.as_deref())
        .and_then(parse_sha256_digest);

    let release = ReleaseInfo {
        tag_name: payload.tag_name.clone(),
        version: remote_version.to_string(),
        name: payload
            .name
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| payload.tag_name.clone()),
        notes_markdown: payload.body.unwrap_or_default().trim().to_string(),
        html_url: payload
            .html_url
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| GITHUB_RELEASES_PAGE_URL.to_string()),
        published_at: payload.published_at,
        asset_name: selected_asset.map(|a| a.name.clone()),
        asset_url: selected_asset.map(|a| a.browser_download_url.clone()),
        asset_size: selected_asset.and_then(|a| a.size),
        asset_sha256,
    };

    if remote_version.is_newer_than(&local_version) {
        Ok(CheckOutcome::UpdateAvailable {
            release,
            checked_at_unix_secs,
        })
    } else {
        Ok(CheckOutcome::UpToDate {
            current_version: current_version.to_string(),
            latest: Some(release),
            note: None,
            checked_at_unix_secs,
        })
    }
}

fn select_windows_x64_asset(assets: &[GithubAssetPayload]) -> Option<&GithubAssetPayload> {
    assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case(DEFAULT_WINDOWS_ASSET_NAME))
        .or_else(|| {
            assets.iter().find(|a| {
                let lower = a.name.to_ascii_lowercase();
                lower.ends_with(".exe")
                    && lower.contains("windows")
                    && lower.contains("x64")
                    && (lower.contains("setup") || lower.contains("installer"))
            })
        })
        .or_else(|| {
            assets.iter().find(|a| {
                let lower = a.name.to_ascii_lowercase();
                lower.ends_with(".exe") && lower.contains("windows") && lower.contains("x64")
            })
        })
        .or_else(|| {
            assets.iter().find(|a| {
                let lower = a.name.to_ascii_lowercase();
                lower.ends_with(".exe") && (lower.contains("setup") || lower.contains("installer"))
            })
        })
        .or_else(|| {
            assets
                .iter()
                .find(|a| a.name.to_ascii_lowercase().ends_with(".exe"))
        })
}

fn parse_sha256_digest(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let hex = trimmed
        .strip_prefix("sha256:")
        .or_else(|| trimmed.strip_prefix("SHA256:"))
        .unwrap_or(trimmed)
        .trim();
    if hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(hex.to_ascii_lowercase())
    } else {
        None
    }
}

/// Builds the ordered list of `(route_label, url)` download candidates for a release asset.
///
/// Security rule: in `Auto` mode, third-party acceleration mirrors are only used when an official
/// SHA-256 digest is present to verify the downloaded archive; otherwise `Auto` downloads directly
/// from GitHub official URLs.
pub fn build_download_routes(
    asset_url: &str,
    source: UpdateDownloadSource,
    has_official_sha256: bool,
    custom_mirror_prefix: Option<&str>,
) -> Vec<(String, String)> {
    let is_github_release = asset_url.starts_with("https://github.com/");
    let custom_mirror = custom_mirror_prefix
        .map(str::trim)
        .filter(|p| p.starts_with("https://") || p.starts_with("http://"))
        .map(|p| {
            let mut prefix = p.to_string();
            if !prefix.ends_with('/') {
                prefix.push('/');
            }
            prefix
        });

    let mut routes: Vec<(String, String)> = Vec::new();
    match source {
        UpdateDownloadSource::Github => {
            routes.push(("GitHub 官方源".to_string(), asset_url.to_string()));
        }
        UpdateDownloadSource::Mirror => {
            if is_github_release {
                if let Some(prefix) = custom_mirror {
                    routes.push(("自定义镜像".to_string(), format!("{prefix}{asset_url}")));
                }
                for &(label, prefix) in MIRROR_PREFIXES {
                    routes.push((label.to_string(), format!("{prefix}{asset_url}")));
                }
            }
            routes.push(("GitHub 官方源".to_string(), asset_url.to_string()));
        }
        UpdateDownloadSource::Auto => {
            if is_github_release {
                if let Some(prefix) = custom_mirror {
                    routes.push(("自定义镜像".to_string(), format!("{prefix}{asset_url}")));
                } else if has_official_sha256
                    && let Some(&(label, prefix)) = MIRROR_PREFIXES.first()
                {
                    routes.push((label.to_string(), format!("{prefix}{asset_url}")));
                }
            }
            routes.push(("GitHub 官方源".to_string(), asset_url.to_string()));
        }
    }
    routes
}

/// Downloads and verifies a release package into `<profile_dir>/updates/staged/`.
pub fn download_release_blocking(
    profile_dir: &Path,
    release: &ReleaseInfo,
    source: UpdateDownloadSource,
    progress: &DownloadProgress,
) -> Result<StagedUpdate, DownloadError> {
    let asset_url = release
        .asset_url
        .as_deref()
        .ok_or_else(|| DownloadError::Failed("该版本未提供 Windows x64 更新包".to_string()))?;
    validate_http_url(asset_url).map_err(DownloadError::Failed)?;

    let staging_dir = profile_dir.join("updates").join("staging");
    let staged_dir = profile_dir.join("updates").join("staged");
    fs::create_dir_all(&staging_dir)
        .map_err(|err| DownloadError::Failed(format!("无法创建更新暂存目录：{err}")))?;
    fs::create_dir_all(&staged_dir)
        .map_err(|err| DownloadError::Failed(format!("无法创建更新就绪目录：{err}")))?;

    let safe_version = sanitize_file_token(&release.version);
    let part_path = staging_dir.join(format!("Weftleaf-{safe_version}-setup.exe.part"));
    let final_installer_path = staged_dir.join(format!("Weftleaf-{safe_version}-setup.exe"));

    let custom_mirror = std::env::var("WEFTLEAF_UPDATE_MIRROR_URL").ok();
    let routes = build_download_routes(
        asset_url,
        source,
        release.asset_sha256.is_some(),
        custom_mirror.as_deref(),
    );

    let session = transport::Session::open().map_err(DownloadError::Failed)?;
    let mut last_err = String::from("下载更新失败");

    for (route_label, url) in routes {
        if progress.is_cancelled() {
            let _ = fs::remove_file(&part_path);
            return Err(DownloadError::Cancelled);
        }
        progress.set_route(&route_label);
        progress.reset_progress(release.asset_size);
        let _ = fs::remove_file(&part_path);

        match session.download_to_file(&url, &part_path, MAX_ARCHIVE_BYTES, progress) {
            Ok(sha256_hex) => {
                if !file_has_pe_magic(&part_path) {
                    let _ = fs::remove_file(&part_path);
                    last_err = format!("{route_label}返回的文件不是有效的 Windows 安装包");
                    continue;
                }
                if let Some(expected_sha) = release.asset_sha256.as_deref()
                    && !sha256_hex.eq_ignore_ascii_case(expected_sha)
                {
                    let _ = fs::remove_file(&part_path);
                    last_err = format!("{route_label}校验失败（SHA-256 不匹配），已尝试切换源");
                    continue;
                }

                // Clear older staged installer files before promoting the newly verified package.
                if let Ok(entries) = fs::read_dir(&staged_dir) {
                    for entry in entries.flatten() {
                        let _ = fs::remove_file(entry.path());
                    }
                }

                fs::rename(&part_path, &final_installer_path).map_err(|err| {
                    let _ = fs::remove_file(&part_path);
                    DownloadError::Failed(format!("保存安装包失败：{err}"))
                })?;

                let staged = StagedUpdate {
                    release: release.clone(),
                    installer_path: final_installer_path,
                    sha256_hex,
                    downloaded_at_unix_secs: now_unix_secs(),
                    used_route: route_label,
                };
                let meta_json = serde_json::to_string_pretty(&staged)
                    .map_err(|err| DownloadError::Failed(format!("序列化更新元数据失败：{err}")))?;
                fs::write(staged_meta_path(profile_dir), meta_json)
                    .map_err(|err| DownloadError::Failed(format!("写入更新元数据失败：{err}")))?;

                return Ok(staged);
            }
            Err(DownloadError::Cancelled) => {
                let _ = fs::remove_file(&part_path);
                return Err(DownloadError::Cancelled);
            }
            Err(DownloadError::Failed(reason)) => {
                let _ = fs::remove_file(&part_path);
                last_err = format!("{route_label}：{reason}");
            }
        }
    }

    Err(DownloadError::Failed(last_err))
}

/// Launches a detached Windows PowerShell handoff script that waits for the current process
/// (and its adjacent `weftleafd.exe`) to exit, then executes the verified Inno Setup installer
/// silently against the current installation directory.
///
/// For read-only per-machine directories (such as `Program Files`), passes `/ALLUSERS` so Inno
/// Setup requests UAC elevation cleanly instead of failing.
///
/// Never touches user vaults, `config.toml`, `state.sqlite`, or `index.sqlite`.
#[cfg(windows)]
fn launch_windows_update_installer(
    profile_dir: &Path,
    verified: &VerifiedInstaller,
    relaunch: bool,
) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const DETACHED_PROCESS: u32 = 0x0000_0008;

    let staged = &verified.staged;

    let current_exe =
        std::env::current_exe().map_err(|err| format!("无法定位当前程序路径：{err}"))?;
    let install_dir = current_exe
        .parent()
        .ok_or_else(|| "无法确定当前程序安装目录".to_string())?;

    let force_all_users = !is_directory_writable(install_dir);

    let updates_dir = profile_dir.join("updates");
    fs::create_dir_all(&updates_dir).map_err(|err| format!("无法创建更新工作目录：{err}"))?;

    let script_path = updates_dir.join("apply-update.ps1");
    let log_path = updates_dir.join("last-install.log");
    let inno_log_path = updates_dir.join("inno-install.log");
    let meta_path = staged_meta_path(profile_dir);

    let script_body = build_windows_apply_script();
    let mut script_bytes = vec![0xEF, 0xBB, 0xBF]; // UTF-8 BOM for Windows PowerShell 5.1
    script_bytes.extend_from_slice(script_body.as_bytes());
    fs::write(&script_path, script_bytes).map_err(|err| format!("无法写入更新安装脚本：{err}"))?;

    let pid = std::process::id().to_string();
    let mut cmd = Command::new("powershell.exe");
    cmd.args([
        "-NoProfile",
        "-NonInteractive",
        "-ExecutionPolicy",
        "Bypass",
        "-WindowStyle",
        "Hidden",
        "-File",
    ])
    .arg(&script_path)
    .args(["-ParentPid", &pid])
    .arg("-InstallDir")
    .arg(install_dir)
    .arg("-ProfileDir")
    .arg(profile_dir)
    .arg("-InstallerPath")
    .arg(&staged.installer_path)
    .arg("-ExpectedSha256")
    .arg(&staged.sha256_hex)
    .arg("-StagedMetaPath")
    .arg(&meta_path)
    .arg("-LogPath")
    .arg(&log_path)
    .arg("-InnoLogPath")
    .arg(&inno_log_path)
    .args(["-Relaunch", if relaunch { "1" } else { "0" }])
    .args(["-ForceAllUsers", if force_all_users { "1" } else { "0" }])
    .creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS);

    cmd.spawn()
        .map_err(|err| format!("无法启动更新安装程序：{err}"))?;
    Ok(())
}

#[cfg(not(windows))]
fn launch_windows_update_installer(
    _profile_dir: &Path,
    _verified: &VerifiedInstaller,
    _relaunch: bool,
) -> Result<(), String> {
    Err("自动安装更新仅支持 Windows 平台，请手动运行安装包".to_string())
}

#[cfg_attr(not(windows), allow(dead_code))]
fn is_directory_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".weftleaf-update-probe-{}.tmp", std::process::id()));
    let Ok(mut file) = File::create(&probe) else {
        return false;
    };
    let ok = file.write_all(b"ok").is_ok();
    drop(file);
    let _ = fs::remove_file(&probe);
    ok
}

#[cfg_attr(not(windows), allow(dead_code))]
fn build_windows_apply_script() -> &'static str {
    r#"param(
    [Parameter(Mandatory=$true)][int]$ParentPid,
    [Parameter(Mandatory=$true)][string]$InstallDir,
    [Parameter(Mandatory=$true)][string]$ProfileDir,
    [Parameter(Mandatory=$true)][string]$InstallerPath,
    [Parameter(Mandatory=$true)][string]$ExpectedSha256,
    [Parameter(Mandatory=$true)][string]$StagedMetaPath,
    [Parameter(Mandatory=$true)][string]$LogPath,
    [Parameter(Mandatory=$true)][string]$InnoLogPath,
    [Parameter(Mandatory=$true)][string]$Relaunch,
    [Parameter(Mandatory=$true)][string]$ForceAllUsers
)

$ErrorActionPreference = 'Stop'
$installerFile = $null

function Write-Log([string]$Msg) {
    $ts = Get-Date -Format 'yyyy-MM-dd HH:mm:ss'
    Add-Content -LiteralPath $LogPath -Value "[$ts] $Msg" -Encoding UTF8 -ErrorAction SilentlyContinue
}

try {
    $installerFile = [System.IO.File]::Open($InstallerPath, 'Open', 'Read', 'Read')
    if ((Get-FileHash -InputStream $installerFile -Algorithm SHA256).Hash -ine $ExpectedSha256) {
        $installerFile.Dispose()
        $installerFile = $null
        Remove-Item -LiteralPath $InstallerPath -Force -ErrorAction SilentlyContinue
        Remove-Item -LiteralPath $StagedMetaPath -Force -ErrorAction SilentlyContinue
        throw 'Installer SHA-256 mismatch; download the update again'
    }

    $normalizedInstallDir = $InstallDir.TrimEnd('\')
    if ($normalizedInstallDir.EndsWith(':')) {
        $normalizedInstallDir += '\'
    }

    Write-Log "Updater started (ParentPid=$ParentPid, InstallDir=$normalizedInstallDir, Relaunch=$Relaunch, ForceAllUsers=$ForceAllUsers)"

    # Wait up to 30 seconds for the desktop app to finish flushing notes and exit.
    for ($i = 0; $i -lt 150; $i++) {
        if (-not (Get-Process -Id $ParentPid -ErrorAction SilentlyContinue)) {
            break
        }
        Start-Sleep -Milliseconds 200
    }
    if (Get-Process -Id $ParentPid -ErrorAction SilentlyContinue) {
        throw 'Desktop app is still running; installation cancelled'
    }

    # Stop any weftleafd.exe running from this exact InstallDir so Inno Setup can replace it cleanly.
    $daemonTarget = Join-Path $normalizedInstallDir 'weftleafd.exe'
    $daemons = Get-Process -Name 'weftleafd' -ErrorAction SilentlyContinue
    foreach ($proc in $daemons) {
        try {
            if ($proc.Path -and ($proc.Path -ieq $daemonTarget)) {
                Write-Log "Stopping adjacent weftleafd.exe (PID=$($proc.Id))"
                Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue
            }
        } catch {}
    }
    Start-Sleep -Milliseconds 300

    if (-not (Test-Path -LiteralPath $InstallerPath)) {
        throw "Installer executable not found: $InstallerPath"
    }

    $innoArgs = @(
        '/VERYSILENT',
        '/SUPPRESSMSGBOXES',
        '/NORESTART',
        '/SP-',
        '/CLOSEAPPLICATIONS',
        "/DIR=`"$normalizedInstallDir`"",
        "/LOG=`"$InnoLogPath`""
    )
    if ($ForceAllUsers -eq '1') {
        $innoArgs += '/ALLUSERS'
    }

    Write-Log "Launching Inno Setup installer: $InstallerPath"
    $proc = Start-Process -FilePath $InstallerPath -ArgumentList $innoArgs -WindowStyle Hidden -Wait -PassThru
    if ($proc.ExitCode -ne 0) {
        throw "Installer exited with code $($proc.ExitCode) (see $InnoLogPath)"
    }

    $installerFile.Dispose()
    $installerFile = $null
    Remove-Item -LiteralPath $InstallerPath -Force -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath $StagedMetaPath -Force -ErrorAction SilentlyContinue
    Write-Log "Installer completed cleanly"

    if ($Relaunch -eq '1') {
        $newExe = Join-Path $normalizedInstallDir 'weftleaf.exe'
        if (Test-Path -LiteralPath $newExe) {
            # Start-Process joins arguments; double trailing backslashes before the closing quote.
            $profileArgument = '"' + ($ProfileDir -replace '(\\+)$', '$1$1') + '"'
            Start-Process -FilePath $newExe -ArgumentList @('--profile-dir', $profileArgument) -WorkingDirectory $normalizedInstallDir
            Write-Log "Relaunched $newExe"
        }
    }
} catch {
    Write-Log "Updater error: $_"
    exit 1
} finally {
    if ($null -ne $installerFile) {
        $installerFile.Dispose()
    }
}
"#
}

fn sanitize_file_token(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        "latest".to_string()
    } else {
        out
    }
}

fn validate_http_url(raw: &str) -> Result<(), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 4096 {
        return Err("更新地址长度无效".to_string());
    }
    let lower = trimmed.to_ascii_lowercase();
    let rest = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))
        .ok_or_else(|| "仅支持 http / https 更新地址".to_string())?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') {
        return Err("更新地址主机名无效".to_string());
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("更新地址包含非法字符".to_string());
    }
    Ok(())
}

/// Minimal FIPS 180-4 streaming SHA-256 hasher (zero external crates).
pub struct Sha256Hasher {
    state: [u32; 8],
    buffer: [u8; 64],
    buffer_len: usize,
    total_len: u64,
}

impl Default for Sha256Hasher {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256Hasher {
    const INIT: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];

    const K: [u32; 64] = [
        0x428a_2f98,
        0x7137_4491,
        0xb5c0_fbcf,
        0xe9b5_dba5,
        0x3956_c25b,
        0x59f1_11f1,
        0x923f_82a4,
        0xab1c_5ed5,
        0xd807_aa98,
        0x1283_5b01,
        0x2431_85be,
        0x550c_7dc3,
        0x72be_5d74,
        0x80de_b1fe,
        0x9bdc_06a7,
        0xc19b_f174,
        0xe49b_69c1,
        0xefbe_4786,
        0x0fc1_9dc6,
        0x240c_a1cc,
        0x2de9_2c6f,
        0x4a74_84aa,
        0x5cb0_a9dc,
        0x76f9_88da,
        0x983e_5152,
        0xa831_c66d,
        0xb003_27c8,
        0xbf59_7fc7,
        0xc6e0_0bf3,
        0xd5a7_9147,
        0x06ca_6351,
        0x1429_2967,
        0x27b7_0a85,
        0x2e1b_2138,
        0x4d2c_6dfc,
        0x5338_0d13,
        0x650a_7354,
        0x766a_0abb,
        0x81c2_c92e,
        0x9272_2c85,
        0xa2bf_e8a1,
        0xa81a_664b,
        0xc24b_8b70,
        0xc76c_51a3,
        0xd192_e819,
        0xd699_0624,
        0xf40e_3585,
        0x106a_a070,
        0x19a4_c116,
        0x1e37_6c08,
        0x2748_774c,
        0x34b0_bcb5,
        0x391c_0cb3,
        0x4ed8_aa4a,
        0x5b9c_ca4f,
        0x682e_6ff3,
        0x748f_82ee,
        0x78a5_636f,
        0x84c8_7814,
        0x8cc7_0208,
        0x90be_fffa,
        0xa450_6ceb,
        0xbef9_a3f7,
        0xc671_78f2,
    ];

    pub fn new() -> Self {
        Self {
            state: Self::INIT,
            buffer: [0u8; 64],
            buffer_len: 0,
            total_len: 0,
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buffer_len > 0 {
            let take = (64 - self.buffer_len).min(data.len());
            self.buffer[self.buffer_len..self.buffer_len + take].copy_from_slice(&data[..take]);
            self.buffer_len += take;
            data = &data[take..];
            if self.buffer_len == 64 {
                let block = self.buffer;
                self.compress(&block);
                self.buffer_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            self.compress(&block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buffer[..data.len()].copy_from_slice(data);
            self.buffer_len = data.len();
        }
    }

    pub fn finalize_hex(mut self) -> String {
        let bit_len = self.total_len.wrapping_mul(8);
        self.buffer[self.buffer_len] = 0x80;
        self.buffer_len += 1;
        if self.buffer_len > 56 {
            self.buffer[self.buffer_len..64].fill(0);
            let block = self.buffer;
            self.compress(&block);
            self.buffer_len = 0;
        }
        self.buffer[self.buffer_len..56].fill(0);
        self.buffer[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buffer;
        self.compress(&block);

        let mut hex = String::with_capacity(64);
        for word in self.state {
            use std::fmt::Write as _;
            let _ = write!(&mut hex, "{word:08x}");
        }
        hex
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (idx, chunk) in block.as_chunks::<4>().0.iter().enumerate() {
            w[idx] = u32::from_be_bytes(*chunk);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for (&k_i, &w_i) in Self::K.iter().zip(w.iter()) {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(k_i)
                .wrapping_add(w_i);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        let deltas = [a, b, c, d, e, f, g, h];
        for (slot, delta) in self.state.iter_mut().zip(deltas) {
            *slot = slot.wrapping_add(delta);
        }
    }
}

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
    use std::fs::File;
    use std::io::Write as _;
    use std::path::Path;
    use std::ptr::{null, null_mut};
    use std::sync::atomic::Ordering;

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

    use super::{DownloadError, DownloadProgress, Sha256Hasher, encode_request_path};

    const READ_CHUNK: u32 = 64 * 1024;

    pub struct HttpResponse {
        pub status: u32,
        pub body: Vec<u8>,
    }

    struct Handle(*mut c_void);

    impl Drop for Handle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: handle returned by WinHTTP and closed once here.
                unsafe {
                    WinHttpCloseHandle(self.0);
                }
            }
        }
    }

    pub struct Session(Handle);

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn last_error(stage: &str) -> String {
        // SAFETY: thread-local error code read.
        let code = unsafe { GetLastError() };
        let reason = match code {
            12002 => "连接超时",
            12007 => "无法解析服务器域名",
            12029 | 12030 => "无法连接到更新服务器",
            12038 | 12044 | 12045 | 12175 => "TLS 证书或安全连接校验失败",
            12156 => "重定向被拒绝（禁止 HTTPS 降级到 HTTP）",
            12006 | 12005 => "更新地址无效",
            _ => "网络请求失败",
        };
        format!("{reason}（{stage}，错误码 {code}）")
    }

    fn set_u32(handle: *mut c_void, option: u32, value: u32) {
        // SAFETY: `value` outlives the call and buffer size matches `u32`.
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
        // SAFETY: output buffer is a valid u32 matching `len`.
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

    fn query_content_length(request: *mut c_void) -> Option<u64> {
        let mut len: u32 = 0;
        // First query required buffer size (in bytes).
        // SAFETY: null buffer queries required byte length.
        unsafe {
            WinHttpQueryHeaders(
                request,
                WINHTTP_QUERY_CONTENT_LENGTH,
                null(),
                null_mut(),
                &mut len,
                null_mut(),
            );
        }
        if len == 0 || len > 128 {
            return None;
        }
        let mut buf = vec![0u16; (len as usize).div_ceil(2)];
        // SAFETY: buffer has `len` bytes capacity.
        let ok = unsafe {
            WinHttpQueryHeaders(
                request,
                WINHTTP_QUERY_CONTENT_LENGTH,
                null(),
                buf.as_mut_ptr().cast::<c_void>(),
                &mut len,
                null_mut(),
            )
        };
        if ok == 0 {
            return None;
        }
        let chars = (len as usize) / 2;
        let text = String::from_utf16_lossy(&buf[..chars]);
        text.trim_matches('\0').trim().parse::<u64>().ok()
    }

    fn slice_from(ptr: *mut u16, len: u32) -> &'static [u16] {
        if ptr.is_null() || len == 0 {
            return &[];
        }
        // SAFETY: WinHttpCrackUrl points into the caller-owned URL buffer that outlives usage.
        unsafe { std::slice::from_raw_parts(ptr, len as usize) }
    }

    impl Session {
        pub fn open() -> Result<Self, String> {
            let agent = wide(&format!(
                "Weftleaf/{} (Windows Updater)",
                env!("CARGO_PKG_VERSION")
            ));
            // SAFETY: NUL-terminated agent string; null proxy uses automatic system proxy.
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
                // SAFETY: pre-Windows 8.1 fallback.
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
                WinHttpSetTimeouts(handle, 10_000, 10_000, 15_000, 30_000);
            }
            set_u32(
                handle,
                WINHTTP_OPTION_REDIRECT_POLICY,
                WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP,
            );
            set_u32(handle, WINHTTP_OPTION_MAX_HTTP_AUTOMATIC_REDIRECTS, 6);
            Ok(Self(session))
        }

        fn open_and_send(&self, url: &str, extra_headers: Option<&str>) -> Result<Handle, String> {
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
            // SAFETY: `url_w` lives through the call; WinHTTP fills `parts`.
            let ok = unsafe { WinHttpCrackUrl(url_w.as_ptr(), url_w.len() as u32, 0, &mut parts) };
            if ok == 0 {
                return Err(last_error("WinHttpCrackUrl"));
            }
            let secure = match parts.nScheme {
                WINHTTP_INTERNET_SCHEME_HTTPS => true,
                WINHTTP_INTERNET_SCHEME_HTTP => false,
                _ => return Err("仅支持 http / https 更新地址".to_string()),
            };
            let host = slice_from(parts.lpszHostName, parts.dwHostNameLength);
            if host.is_empty() {
                return Err("更新地址缺少主机名".to_string());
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
            let accept_any = wide("*/*");
            let accept = [accept_any.as_ptr(), null()];
            // SAFETY: valid connect handle and NUL-terminated strings.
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

            let headers_w = extra_headers.map(wide);
            let (hdr_ptr, hdr_len) = match &headers_w {
                Some(w) => (w.as_ptr(), (w.len().saturating_sub(1)) as u32),
                None => (null(), 0),
            };

            // SAFETY: valid request handle and optional headers buffer.
            let sent = unsafe { WinHttpSendRequest(request.0, hdr_ptr, hdr_len, null(), 0, 0, 0) };
            if sent == 0 {
                return Err(last_error("WinHttpSendRequest"));
            }
            // SAFETY: valid request handle; reserved must be null.
            if unsafe { WinHttpReceiveResponse(request.0, null_mut()) } == 0 {
                return Err(last_error("WinHttpReceiveResponse"));
            }

            // `connect` can be closed once `request` exists; WinHTTP reference-counts the parent.
            Ok(request)
        }

        pub fn get_bytes(
            &self,
            url: &str,
            max_bytes: usize,
            extra_headers: Option<&str>,
        ) -> Result<HttpResponse, String> {
            let request = self.open_and_send(url, extra_headers)?;
            let status = query_u32(request.0, WINHTTP_QUERY_STATUS_CODE).unwrap_or(0);
            if let Some(len) = query_content_length(request.0)
                && len > max_bytes as u64
            {
                return Err("更新接口响应体超过大小上限".to_string());
            }

            let mut body = Vec::new();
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
                    return Err("更新接口响应体超过大小上限".to_string());
                }
                let start = body.len();
                body.resize(start + want, 0);
                let mut read: u32 = 0;
                // SAFETY: initialized destination slice `[start..start + want]`.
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
            Ok(HttpResponse { status, body })
        }

        pub fn download_to_file(
            &self,
            url: &str,
            dest: &Path,
            max_bytes: u64,
            progress: &DownloadProgress,
        ) -> Result<String, DownloadError> {
            let request = self
                .open_and_send(url, None)
                .map_err(DownloadError::Failed)?;
            let status = query_u32(request.0, WINHTTP_QUERY_STATUS_CODE).unwrap_or(0);
            if !(200..300).contains(&status) {
                return Err(DownloadError::Failed(format!("服务器返回 HTTP {status}")));
            }
            if let Some(len) = query_content_length(request.0) {
                if len > max_bytes {
                    return Err(DownloadError::Failed("更新包体积超过安全上限".to_string()));
                }
                progress.total.store(len, Ordering::Relaxed);
            }

            let mut file = File::create(dest)
                .map_err(|err| DownloadError::Failed(format!("创建临时更新文件失败：{err}")))?;
            let mut hasher = Sha256Hasher::new();
            let mut buf = vec![0u8; READ_CHUNK as usize];
            let mut written: u64 = 0;

            loop {
                if progress.is_cancelled() {
                    return Err(DownloadError::Cancelled);
                }
                let mut available: u32 = 0;
                // SAFETY: valid request handle and out pointer.
                if unsafe { WinHttpQueryDataAvailable(request.0, &mut available) } == 0 {
                    return Err(DownloadError::Failed(last_error(
                        "WinHttpQueryDataAvailable",
                    )));
                }
                if available == 0 {
                    break;
                }
                let want = available.min(READ_CHUNK) as usize;
                let mut read: u32 = 0;
                // SAFETY: `buf` has at least `want` bytes allocated.
                let ok = unsafe {
                    WinHttpReadData(
                        request.0,
                        buf.as_mut_ptr().cast::<c_void>(),
                        want as u32,
                        &mut read,
                    )
                };
                if ok == 0 {
                    return Err(DownloadError::Failed(last_error("WinHttpReadData")));
                }
                if read == 0 {
                    break;
                }
                let slice = &buf[..read as usize];
                written = written.saturating_add(slice.len() as u64);
                if written > max_bytes {
                    return Err(DownloadError::Failed("更新包体积超过安全上限".to_string()));
                }
                file.write_all(slice)
                    .map_err(|err| DownloadError::Failed(format!("写入更新包失败：{err}")))?;
                hasher.update(slice);
                progress.downloaded.store(written, Ordering::Relaxed);
            }

            if written == 0 {
                return Err(DownloadError::Failed("服务器返回了空的更新包".to_string()));
            }
            file.sync_all()
                .map_err(|err| DownloadError::Failed(format!("落盘更新包失败：{err}")))?;
            Ok(hasher.finalize_hex())
        }
    }
}

#[cfg(not(windows))]
mod transport {
    use std::path::Path;

    use super::{DownloadError, DownloadProgress};

    pub struct HttpResponse {
        pub status: u32,
        pub body: Vec<u8>,
    }

    pub struct Session;

    impl Session {
        pub fn open() -> Result<Self, String> {
            Err("当前平台暂未实现软件更新网络传输".to_string())
        }

        pub fn get_bytes(
            &self,
            _url: &str,
            _max_bytes: usize,
            _extra_headers: Option<&str>,
        ) -> Result<HttpResponse, String> {
            Err("当前平台暂未实现软件更新网络传输".to_string())
        }

        pub fn download_to_file(
            &self,
            _url: &str,
            _dest: &Path,
            _max_bytes: u64,
            _progress: &DownloadProgress,
        ) -> Result<String, DownloadError> {
            Err(DownloadError::Failed(
                "当前平台暂未实现软件更新网络传输".to_string(),
            ))
        }
    }
}

impl WeftleafApp {
    /// Compact label for the bottom status bar when an update is available, downloading, or ready.
    pub(crate) fn status_bar_update_badge_label(&self) -> Option<String> {
        match &self.update_state {
            UpdateState::Available { release } => Some(format!("有新版本 v{}", release.version)),
            UpdateState::Downloading { release, progress } => {
                if let Some(frac) = progress.fraction() {
                    Some(format!(
                        "下载更新 v{} · {}%",
                        release.version,
                        (frac * 100.0).round() as u32
                    ))
                } else {
                    Some(format!("正在下载 v{}…", release.version))
                }
            }
            UpdateState::ReadyToInstall { staged } => {
                Some(format!("重启安装 v{}", staged.release.version))
            }
            _ => None,
        }
    }

    /// Opens Settings directly on the `关于` section where the software update controls live.
    pub(crate) fn open_settings_about_updates(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dismiss_inline_block_edit();
        self.settings_section = SettingsSection::About;
        self.settings.active_font_picker = None;
        self.settings.active_release_notes = false;
        self.settings_reset_confirm = false;
        self.active_overlay = Some(ActiveOverlay::Settings);
        self.settings
            .sync_from_config(&self.user_config, window, cx);
        window.focus(&self.focus_handle, cx);
        self.refresh_daemon_status(cx);
        self.refresh_diagnostics(cx);
        cx.notify();
    }

    /// Reconciles any previously staged update package on disk and starts the delayed/periodic
    /// background update checker respecting [`AutoUpdateMode`].
    pub(crate) fn start_update_scheduler(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let profile_dir = self.service_client.profile_dir();
        let task = cx.spawn_in(window, async move |this, cx| {
            let staged = cx
                .background_executor()
                .spawn(async move { inspect_staged_update(&profile_dir, current_app_version()) })
                .await;

            if let Some(staged) = staged {
                let keep_going = this
                    .update(cx, |view, cx| {
                        if matches!(view.update_state, UpdateState::Idle) {
                            view.update_state = UpdateState::ReadyToInstall { staged };
                            cx.notify();
                        }
                    })
                    .is_ok();
                if !keep_going {
                    return;
                }
            }

            // Delay initial check so startup latency and memory stay completely unaffected.
            cx.background_executor()
                .timer(Duration::from_secs(STARTUP_CHECK_DELAY_SECS))
                .await;

            loop {
                let keep_going = this
                    .update_in(cx, |view, window, cx| {
                        let mode =
                            AutoUpdateMode::from_config_str(&view.user_config.update_auto_mode);
                        let busy = matches!(
                            view.update_state,
                            UpdateState::Checking
                                | UpdateState::Downloading { .. }
                                | UpdateState::Installing { .. }
                        );
                        if mode.allows_background_check() && !busy {
                            view.check_for_updates(false, window, cx);
                        }
                    })
                    .is_ok();
                if !keep_going {
                    break;
                }

                cx.background_executor()
                    .timer(Duration::from_secs(BACKGROUND_CHECK_INTERVAL_SECS))
                    .await;
            }
        });
        self._update_scheduler_task = Some(task);
    }

    /// Checks GitHub Releases off the UI thread.
    ///
    /// When `manual` is `false`, transient failures stay quiet and preserve any existing staged
    /// update; when `manual` is `true`, failures are displayed clearly in the Update card.
    pub(crate) fn check_for_updates(
        &mut self,
        manual: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(
            self.update_state,
            UpdateState::Checking
                | UpdateState::Downloading { .. }
                | UpdateState::Installing { .. }
        ) {
            return;
        }

        self.verified_update_installer = None;
        let prev_staged = self.update_state.staged_update().cloned();
        self.update_request_seq = self.update_request_seq.saturating_add(1);
        let seq = self.update_request_seq;
        self.update_state = UpdateState::Checking;
        cx.notify();

        let task = cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { check_latest_release_blocking(current_app_version()) })
                .await;

            let _ = this.update_in(cx, |view, window, cx| {
                if seq != view.update_request_seq {
                    return;
                }
                match result {
                    Ok(CheckOutcome::UpToDate {
                        latest,
                        note,
                        checked_at_unix_secs,
                        ..
                    }) => {
                        view.user_config.update_last_checked_unix_secs = Some(checked_at_unix_secs);
                        view.persist_user_config(cx);
                        if let Some(staged) = prev_staged {
                            view.update_state = UpdateState::ReadyToInstall { staged };
                        } else {
                            view.update_state = UpdateState::UpToDate { latest, note };
                        }
                    }
                    Ok(CheckOutcome::UpdateAvailable {
                        release,
                        checked_at_unix_secs,
                    }) => {
                        view.user_config.update_last_checked_unix_secs = Some(checked_at_unix_secs);
                        view.persist_user_config(cx);

                        if let Some(staged) = prev_staged
                            && staged.release.version == release.version
                            && staged.installer_path.is_file()
                            && file_has_pe_magic(&staged.installer_path)
                        {
                            view.update_state = UpdateState::ReadyToInstall { staged };
                            cx.notify();
                            return;
                        }

                        let mode =
                            AutoUpdateMode::from_config_str(&view.user_config.update_auto_mode);
                        if mode.auto_downloads() && release.asset_url.is_some() {
                            view.start_update_download(release, window, cx);
                            return;
                        }
                        view.update_state = UpdateState::Available { release };
                    }
                    Err(message) => {
                        if !manual && let Some(staged) = prev_staged {
                            view.update_state = UpdateState::ReadyToInstall { staged };
                        } else if manual {
                            view.update_state = UpdateState::Failed {
                                message,
                                failed_release: None,
                            };
                        } else {
                            warn!(error = %message, "background software update check failed");
                            view.update_state = UpdateState::Idle;
                        }
                    }
                }
                cx.notify();
            });
        });
        self._update_check_task = Some(task);
    }

    /// Streams the release ZIP into `<profile_dir>/updates/staged/` with progress updates and
    /// SHA-256 verification.
    pub(crate) fn start_update_download(
        &mut self,
        release: ReleaseInfo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(
            self.update_state,
            UpdateState::Downloading { .. } | UpdateState::Installing { .. }
        ) {
            return;
        }

        self.verified_update_installer = None;
        self.update_request_seq = self.update_request_seq.saturating_add(1);
        let seq = self.update_request_seq;
        let progress = DownloadProgress::new(release.asset_size);
        let source =
            UpdateDownloadSource::from_config_str(&self.user_config.update_download_source);
        let profile_dir = self.service_client.profile_dir();

        self.update_state = UpdateState::Downloading {
            release: release.clone(),
            progress: progress.clone(),
        };
        cx.notify();

        let done = Arc::new(AtomicBool::new(false));
        let done_for_ticker = Arc::clone(&done);
        let progress_for_worker = progress.clone();
        let release_for_worker = release.clone();

        let task = cx.spawn_in(window, async move |this, cx| {
            let download_future = cx.background_executor().spawn(async move {
                let res = download_release_blocking(
                    &profile_dir,
                    &release_for_worker,
                    source,
                    &progress_for_worker,
                );
                done.store(true, Ordering::Release);
                res
            });

            // Smoothly refresh download progress on the UI thread while the worker streams bytes.
            let this_for_ticker = this.clone();
            let ticker = cx.spawn(async move |cx| {
                while !done_for_ticker.load(Ordering::Acquire) {
                    cx.background_executor()
                        .timer(Duration::from_millis(150))
                        .await;
                    if this_for_ticker.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                }
            });

            let result = download_future.await;
            drop(ticker);

            let _ = this.update(cx, |view, cx| {
                if seq != view.update_request_seq {
                    return;
                }
                match result {
                    Ok(staged) => {
                        view.update_state = UpdateState::ReadyToInstall { staged };
                    }
                    Err(DownloadError::Cancelled) => {
                        view.update_state = UpdateState::Available { release };
                    }
                    Err(DownloadError::Failed(message)) => {
                        view.update_state = UpdateState::Failed {
                            message,
                            failed_release: Some(release),
                        };
                    }
                }
                cx.notify();
            });
        });
        self._update_download_task = Some(task);
    }

    /// Requests cancellation of an in-progress update download.
    pub(crate) fn cancel_update_download(&mut self, cx: &mut Context<Self>) {
        if let UpdateState::Downloading { progress, .. } = &self.update_state {
            progress.request_cancel();
            cx.notify();
        }
    }

    /// Routes restart through the same save/confirmation flow as other navigation.
    pub(crate) fn trigger_restart_and_install_update(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.update_state.staged_update().is_none() {
            return;
        }
        self.flush_or_confirm_navigation(PendingNavigation::RestartAndInstall, window, cx);
    }

    /// Verifies off-thread before the close flow starts saving or confirming discarded edits.
    pub(crate) fn prepare_exit_update(
        &mut self,
        nav: &PendingNavigation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !matches!(
            nav,
            PendingNavigation::CloseWindow
                | PendingNavigation::FullQuit
                | PendingNavigation::RestartAndInstall
        ) || self.update_installer_launched
        {
            return true;
        }
        if matches!(self.update_state, UpdateState::Installing { .. }) {
            return false;
        }
        let relaunch = matches!(nav, PendingNavigation::RestartAndInstall);
        let mode = AutoUpdateMode::from_config_str(&self.user_config.update_auto_mode);
        if !relaunch && !mode.installs_on_exit() {
            return true;
        }
        let Some(staged) = self.update_state.staged_update().cloned() else {
            return true;
        };
        if self
            .verified_update_installer
            .as_ref()
            .is_some_and(|verified| verified.staged == staged)
        {
            return true;
        }

        self.update_request_seq = self.update_request_seq.saturating_add(1);
        let seq = self.update_request_seq;
        self.update_state = UpdateState::Installing {
            version: staged.release.version.clone(),
            relaunch,
        };
        cx.notify();
        let nav = nav.clone();
        let profile_dir = self.service_client.profile_dir();
        cx.spawn_in(window, async move |this, cx| {
            let release = staged.release.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    let result = verify_staged_installer(&staged);
                    if result.is_err() {
                        cleanup_staged_files(&profile_dir);
                    }
                    result
                })
                .await;
            let _ = this.update_in(cx, |view, window, cx| {
                if seq != view.update_request_seq {
                    return;
                }
                match result {
                    Ok(verified) => {
                        view.update_state = UpdateState::ReadyToInstall {
                            staged: verified.staged.clone(),
                        };
                        view.verified_update_installer = Some(verified);
                    }
                    Err(message) => {
                        view.update_state = UpdateState::Failed {
                            message,
                            failed_release: Some(release),
                        };
                        cx.notify();
                        if relaunch {
                            return;
                        }
                    }
                }
                view.flush_or_confirm_navigation(nav, window, cx);
            });
        })
        .detach();

        false
    }

    /// Called right before the window closes cleanly (after any pending save flush finishes).
    ///
    /// Launches the detached Windows installer if either:
    /// - the user explicitly clicked "立即重启安装" (`pending_update_relaunch == true`), or
    /// - the configured mode is `AutoUpdateMode::AutoInstallOnExit` and a staged update is ready.
    pub(crate) fn maybe_launch_exit_update_installer(&mut self, cx: &mut Context<Self>) -> bool {
        if self.update_installer_launched {
            return true;
        }
        let relaunch = std::mem::take(&mut self.pending_update_relaunch);
        let mode = AutoUpdateMode::from_config_str(&self.user_config.update_auto_mode);
        let should_install = relaunch || mode.installs_on_exit();
        if !should_install {
            return true;
        }
        let Some(staged) = self.update_state.staged_update().cloned() else {
            if relaunch {
                self.info_notice =
                    Some("更新包尚未就绪，请等待下载或重新检查更新后再重启".to_string());
                cx.notify();
            }
            return !relaunch;
        };

        match self.launch_staged_update_now(&staged, relaunch, cx) {
            Ok(()) => {
                self.service_client.shutdown_daemon_and_close_worker();
                true
            }
            Err(message) => {
                warn!(error = %message, "failed to launch staged update installer");
                if relaunch {
                    // User explicitly requested restart-to-install: stay open and surface the error.
                    self.update_state = UpdateState::Failed {
                        message,
                        failed_release: Some(staged.release),
                    };
                    cx.notify();
                    false
                } else {
                    // Never trap the user from closing the window during passive exit install.
                    true
                }
            }
        }
    }

    fn launch_staged_update_now(
        &mut self,
        staged: &StagedUpdate,
        relaunch: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let profile_dir = self.service_client.profile_dir();
        let verified = self
            .verified_update_installer
            .as_ref()
            .filter(|verified| verified.staged == *staged)
            .ok_or_else(|| "安装包尚未完成校验，请重试".to_string())?;
        launch_windows_update_installer(&profile_dir, verified, relaunch)?;
        self.update_installer_launched = true;
        self.update_state = UpdateState::Installing {
            version: staged.release.version.clone(),
            relaunch,
        };
        cx.notify();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_standard_nist_vectors() {
        assert_eq!(
            Sha256Hasher::new().finalize_hex(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );

        let mut h = Sha256Hasher::new();
        h.update(b"abc");
        assert_eq!(
            h.finalize_hex(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );

        let mut h2 = Sha256Hasher::new();
        h2.update(b"abcdbcdecdefdefgefghfghighijhijk");
        h2.update(b"ijkljklmklmnlmnomnopnopq");
        assert_eq!(
            h2.finalize_hex(),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    fn minimal_pe_bytes() -> Vec<u8> {
        let mut bytes = vec![0u8; 68];
        bytes[0..2].copy_from_slice(b"MZ");
        bytes[60..64].copy_from_slice(&64u32.to_le_bytes());
        bytes[64..68].copy_from_slice(b"PE\0\0");
        bytes
    }

    #[test]
    fn parses_github_release_json_and_detects_newer_version_and_digest() {
        let json = r###"{
            "tag_name": "v0.2.0",
            "name": "Weftleaf v0.2.0",
            "body": "## 更新内容\n- 新增软件自动更新",
            "html_url": "https://github.com/Ariember/Weftleaf/releases/tag/v0.2.0",
            "published_at": "2026-12-04T10:00:00Z",
            "draft": false,
            "assets": [
                {
                    "name": "checksums.txt",
                    "browser_download_url": "https://github.com/Ariember/Weftleaf/releases/download/v0.2.0/checksums.txt",
                    "size": 128
                },
                {
                    "name": "Weftleaf-windows-x64.zip",
                    "browser_download_url": "https://github.com/Ariember/Weftleaf/releases/download/v0.2.0/Weftleaf-windows-x64.zip",
                    "size": 24500000
                },
                {
                    "name": "Weftleaf-windows-x64-setup.exe",
                    "browser_download_url": "https://github.com/Ariember/Weftleaf/releases/download/v0.2.0/Weftleaf-windows-x64-setup.exe",
                    "size": 18200000,
                    "digest": "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
                }
            ]
        }"###;

        let outcome = parse_github_release_json(json.as_bytes(), "0.1.0", 1_796_379_369).unwrap();
        match outcome {
            CheckOutcome::UpdateAvailable {
                release,
                checked_at_unix_secs,
            } => {
                assert_eq!(checked_at_unix_secs, 1_796_379_369);
                assert_eq!(release.version, "0.2.0");
                assert_eq!(
                    release.asset_name.as_deref(),
                    Some("Weftleaf-windows-x64-setup.exe")
                );
                assert_eq!(
                    release.asset_sha256.as_deref(),
                    Some("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef")
                );
            }
            other => panic!("expected UpdateAvailable, got {other:?}"),
        }

        let same = parse_github_release_json(json.as_bytes(), "0.2.0", 1_796_379_369).unwrap();
        assert!(matches!(
            same,
            CheckOutcome::UpToDate {
                latest: Some(_),
                ..
            }
        ));
    }

    #[test]
    fn download_routes_respect_source_policy_and_digest_guard() {
        let asset = "https://github.com/Ariember/Weftleaf/releases/download/v0.2.0/Weftleaf-windows-x64-setup.exe";

        // Auto without SHA-256 uses direct GitHub for binary integrity.
        let auto_no_sha = build_download_routes(asset, UpdateDownloadSource::Auto, false, None);
        assert_eq!(auto_no_sha.len(), 1);
        assert_eq!(auto_no_sha[0].1, asset);

        // Auto with official SHA-256 tries mirror first then falls back to GitHub.
        let auto_with_sha = build_download_routes(asset, UpdateDownloadSource::Auto, true, None);
        assert_eq!(auto_with_sha.len(), 2);
        assert!(auto_with_sha[0].1.ends_with(asset));
        assert_eq!(auto_with_sha[1].1, asset);

        // Explicit GitHub never uses mirrors.
        let github_only = build_download_routes(
            asset,
            UpdateDownloadSource::Github,
            true,
            Some("https://mirror.example"),
        );
        assert_eq!(github_only.len(), 1);
        assert_eq!(github_only[0].1, asset);

        // Mirror tries mirrors first and always ends with GitHub fallback.
        let mirror = build_download_routes(asset, UpdateDownloadSource::Mirror, false, None);
        assert!(mirror.len() >= 2);
        assert_eq!(mirror.last().unwrap().1, asset);
    }

    #[test]
    fn pe_magic_validation_accepts_pe_and_rejects_zip_or_html() {
        let tmp = std::env::temp_dir().join(format!(
            "weftleaf-pe-magic-test-{}-{}",
            std::process::id(),
            now_unix_secs()
        ));
        fs::create_dir_all(&tmp).unwrap();

        let pe_path = tmp.join("setup.exe");
        fs::write(&pe_path, minimal_pe_bytes()).unwrap();
        assert!(file_has_pe_magic(&pe_path));

        let zip_path = tmp.join("archive.zip");
        fs::write(&zip_path, b"PK\x03\x04fake-zip-header").unwrap();
        assert!(!file_has_pe_magic(&zip_path));

        let html_path = tmp.join("error.html");
        fs::write(&html_path, b"<!doctype html><html>404</html>").unwrap();
        assert!(!file_has_pe_magic(&html_path));

        let _ = fs::remove_dir_all(&tmp);
    }

    fn stage_test_installer(profile_dir: &Path, bytes: &[u8]) -> StagedUpdate {
        let staged_dir = profile_dir.join("updates").join("staged");
        fs::create_dir_all(&staged_dir).unwrap();
        let installer_path = staged_dir.join("Weftleaf-0.2.0-setup.exe");
        fs::write(&installer_path, bytes).unwrap();
        let mut hasher = Sha256Hasher::new();
        hasher.update(bytes);
        let staged = StagedUpdate {
            release: ReleaseInfo {
                tag_name: "v0.2.0".to_string(),
                version: "0.2.0".to_string(),
                name: "v0.2.0".to_string(),
                notes_markdown: "notes".to_string(),
                html_url: GITHUB_RELEASES_PAGE_URL.to_string(),
                published_at: None,
                asset_name: Some("Weftleaf-windows-x64-setup.exe".to_string()),
                asset_url: Some("https://github.com/Ariember/Weftleaf/releases/download/v0.2.0/Weftleaf-windows-x64-setup.exe".to_string()),
                asset_size: Some(bytes.len() as u64),
                asset_sha256: None,
            },
            installer_path,
            sha256_hex: hasher.finalize_hex(),
            downloaded_at_unix_secs: 1000,
            used_route: "GitHub 官方源".to_string(),
        };
        fs::write(
            staged_meta_path(profile_dir),
            serde_json::to_string_pretty(&staged).unwrap(),
        )
        .unwrap();
        staged
    }

    #[test]
    fn staged_update_cleanup_drops_already_installed_and_legacy_zip_packages() {
        let tmp = std::env::temp_dir().join(format!("weftleaf-staged-{}", uuid::Uuid::new_v4()));
        let staged = stage_test_installer(&tmp, &minimal_pe_bytes());

        // Still newer than 0.1.0 -> restored.
        let found = inspect_staged_update(&tmp, "0.1.0");
        assert!(found.is_some());

        // Already running 0.2.0 -> automatically cleaned up.
        let cleaned = inspect_staged_update(&tmp, "0.2.0");
        assert!(cleaned.is_none());
        assert!(!staged.installer_path.exists());

        // Legacy staged.json pointing to a .zip via `zip_path` -> rejected & cleaned up.
        let staged_dir = tmp.join("updates").join("staged");
        fs::create_dir_all(&staged_dir).unwrap();
        let legacy_zip = staged_dir.join("Weftleaf-0.2.0.zip");
        fs::write(&legacy_zip, b"PK\x03\x04legacy-zip").unwrap();
        let legacy_json = serde_json::json!({
            "release": staged.release,
            "zip_path": legacy_zip,
            "sha256_hex": "abc",
            "downloaded_at_unix_secs": 1000,
            "used_route": "GitHub 官方源",
        });
        fs::write(
            staged_meta_path(&tmp),
            serde_json::to_string_pretty(&legacy_json).unwrap(),
        )
        .unwrap();
        assert!(inspect_staged_update(&tmp, "0.1.0").is_none());
        assert!(!legacy_zip.exists());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn staged_update_rejects_changed_body_with_valid_pe_headers() {
        let tmp = std::env::temp_dir().join(format!("weftleaf-digest-{}", uuid::Uuid::new_v4()));
        let mut bytes = minimal_pe_bytes();
        bytes.resize(64 * 1024 + 17, 42);
        let staged = stage_test_installer(&tmp, &bytes);
        assert!(inspect_staged_update(&tmp, "0.1.0").is_some());
        assert!(verify_staged_installer(&staged).is_ok());

        *bytes.last_mut().unwrap() ^= 1;
        fs::write(&staged.installer_path, &bytes).unwrap();
        assert!(file_has_pe_magic(&staged.installer_path));
        assert!(verify_staged_installer(&staged).is_err());
        assert!(inspect_staged_update(&tmp, "0.1.0").is_none());
        assert!(!staged_meta_path(&tmp).exists());
        assert!(!staged.installer_path.exists());
        fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn staged_update_requires_a_matching_saved_digest() {
        let tmp =
            std::env::temp_dir().join(format!("weftleaf-saved-digest-{}", uuid::Uuid::new_v4()));
        let mut staged = stage_test_installer(&tmp, &minimal_pe_bytes());
        staged.sha256_hex = staged.sha256_hex.to_ascii_uppercase();
        assert!(verify_staged_installer(&staged).is_ok());
        for digest in ["", "abc", &"0".repeat(64)] {
            staged.sha256_hex = digest.to_string();
            assert!(verify_staged_installer(&staged).is_err());
        }
        fs::remove_dir_all(&tmp).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn verified_installer_prevents_replacement_until_handoff() {
        let tmp = std::env::temp_dir().join(format!("weftleaf-locked-{}", uuid::Uuid::new_v4()));
        let staged = stage_test_installer(&tmp, &minimal_pe_bytes());
        let verified = verify_staged_installer(&staged).unwrap();
        assert!(
            fs::OpenOptions::new()
                .write(true)
                .open(&staged.installer_path)
                .is_err()
        );
        assert!(fs::rename(&staged.installer_path, tmp.join("replaced.exe")).is_err());
        drop(verified);
        fs::write(&staged.installer_path, b"replaced").unwrap();
        fs::remove_dir_all(&tmp).unwrap();
    }
}

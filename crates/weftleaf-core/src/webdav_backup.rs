use serde::{Deserialize, Serialize};

use crate::error::{CoreError, ErrorCode};
use crate::model::VaultId;
use crate::sync::SyncStateKind;

pub const WEBDAV_SYNC_INTERVAL_SECS_MIN: u64 = 30;
pub const WEBDAV_SYNC_INTERVAL_SECS_MAX: u64 = 86_400;
pub const WEBDAV_SYNC_INTERVAL_SECS_DEFAULT: u64 = 300;

pub const BACKUP_INTERVAL_MINUTES_MIN: u64 = 15;
pub const BACKUP_INTERVAL_MINUTES_MAX: u64 = 43_200; // 30 days
pub const BACKUP_INTERVAL_MINUTES_DEFAULT: u64 = 1_440; // 24 hours

pub const BACKUP_MAX_RETENTION_MIN: usize = 1;
pub const BACKUP_MAX_RETENTION_MAX: usize = 200;
pub const BACKUP_MAX_RETENTION_DEFAULT: usize = 10;

/// Normalize and validate a WebDAV base server URL (`http://` or `https://`).
/// Rejects control characters, query strings, fragments, and embedded `user:pass@` credentials.
pub fn normalize_webdav_url(raw: &str) -> Result<String, CoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CoreError::new(
            ErrorCode::InvalidPath,
            "WebDAV 服务器地址不能为空",
        ));
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(CoreError::new(
            ErrorCode::InvalidPath,
            "WebDAV 服务器地址包含非法空白或控制字符",
        ));
    }
    let lower = trimmed.to_ascii_lowercase();
    let rest = if let Some(r) = lower.strip_prefix("https://") {
        &trimmed[trimmed.len() - r.len()..]
    } else if let Some(r) = lower.strip_prefix("http://") {
        &trimmed[trimmed.len() - r.len()..]
    } else {
        return Err(CoreError::new(
            ErrorCode::InvalidPath,
            "WebDAV 服务器地址必须以 https:// 或 http:// 开头",
        ));
    };

    if rest.is_empty() {
        return Err(CoreError::new(
            ErrorCode::InvalidPath,
            "WebDAV 服务器地址缺少主机名",
        ));
    }
    let authority = rest.split('/').next().unwrap_or("");
    if authority.is_empty() {
        return Err(CoreError::new(
            ErrorCode::InvalidPath,
            "WebDAV 服务器地址缺少有效主机名",
        ));
    }
    if authority.contains('@') {
        return Err(CoreError::new(
            ErrorCode::InvalidPath,
            "请勿在 WebDAV URL 中内嵌用户名或密码，请使用独立的凭据字段填写",
        ));
    }
    if trimmed.contains('?') || trimmed.contains('#') {
        return Err(CoreError::new(
            ErrorCode::InvalidPath,
            "WebDAV 服务器地址不支持查询参数或片段标识符",
        ));
    }

    Ok(trimmed.trim_end_matches('/').to_string())
}

/// Normalize a relative remote path under a WebDAV base URL (e.g. `/Weftleaf/Notes/` -> `Weftleaf/Notes`).
/// Empty string means the base URL collection itself.
pub fn normalize_webdav_remote_path(raw: &str) -> Result<String, CoreError> {
    let trimmed = raw.trim().replace('\\', "/");
    if trimmed.chars().any(|c| c.is_control()) {
        return Err(CoreError::new(
            ErrorCode::InvalidPath,
            "WebDAV 远端目录包含非法控制字符",
        ));
    }
    let mut segments = Vec::new();
    for seg in trimmed.split('/') {
        let seg = seg.trim();
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err(CoreError::new(
                ErrorCode::InvalidPath,
                "WebDAV 远端目录不允许包含 `..` 路径跳转",
            ));
        }
        segments.push(seg);
    }
    Ok(segments.join("/"))
}

pub fn clamp_webdav_sync_interval_secs(secs: u64) -> u64 {
    if secs == 0 {
        WEBDAV_SYNC_INTERVAL_SECS_DEFAULT
    } else {
        secs.clamp(WEBDAV_SYNC_INTERVAL_SECS_MIN, WEBDAV_SYNC_INTERVAL_SECS_MAX)
    }
}

pub fn clamp_backup_interval_minutes(minutes: u64) -> u64 {
    if minutes == 0 {
        BACKUP_INTERVAL_MINUTES_DEFAULT
    } else {
        minutes.clamp(BACKUP_INTERVAL_MINUTES_MIN, BACKUP_INTERVAL_MINUTES_MAX)
    }
}

pub fn clamp_backup_max_retention(max_retention: usize) -> usize {
    if max_retention == 0 {
        BACKUP_MAX_RETENTION_DEFAULT
    } else {
        max_retention.clamp(BACKUP_MAX_RETENTION_MIN, BACKUP_MAX_RETENTION_MAX)
    }
}

// ── WebDAV Sync Types ────────────────────────────────────────────────────────

/// Request to probe a WebDAV endpoint and verify credentials and directory reachability.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebDavTestConnectionRequest {
    pub server_url: String,
    #[serde(default)]
    pub username: String,
    /// Optional plaintext password; if omitted while `fallback_vault_id` & `fallback_scope` are set,
    /// the daemon can reuse the stored secret without ever echoing it back to the client.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    #[serde(default)]
    pub remote_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_vault_id: Option<VaultId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_scope: Option<WebDavCredentialScope>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebDavCredentialScope {
    Sync,
    Backup,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebDavTestConnectionResponse {
    pub ok: bool,
    pub normalized_url: String,
    pub normalized_remote_path: String,
    pub supports_dav: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dav_header: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_header: Option<String>,
    pub remote_path_exists: bool,
    pub latency_ms: u64,
}

/// Bind or update WebDAV bi-directional sync configuration for a `VaultKind::Notes` vault.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebDavSyncConfigureRequest {
    pub vault_id: VaultId,
    pub server_url: String,
    #[serde(default)]
    pub username: String,
    /// When updating an existing binding, `None` preserves the saved password; `Some(pw)` replaces it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    #[serde(default)]
    pub remote_path: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_webdav_sync_interval_secs")]
    pub sync_interval_secs: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebDavSyncSetEnabledRequest {
    pub vault_id: VaultId,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebDavSyncUnbindRequest {
    pub vault_id: VaultId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebDavSyncStatus {
    pub vault_id: VaultId,
    pub bound: bool,
    pub state: SyncStateKind,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_path: Option<String>,
    pub has_password: bool,
    pub sync_interval_secs: u64,
    pub tracked_file_count: usize,
    pub unresolved_recovery_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_synced_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

impl WebDavSyncStatus {
    pub fn unbound(vault_id: VaultId, unresolved_recovery_count: usize) -> Self {
        Self {
            vault_id,
            bound: false,
            state: SyncStateKind::Unbound,
            enabled: false,
            server_url: None,
            username: None,
            remote_path: None,
            has_password: false,
            sync_interval_secs: WEBDAV_SYNC_INTERVAL_SECS_DEFAULT,
            tracked_file_count: 0,
            unresolved_recovery_count,
            last_synced_at_ms: None,
            last_error: None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebDavSyncTriggerReport {
    pub vault_id: VaultId,
    pub uploaded: usize,
    pub downloaded: usize,
    pub deleted_remote: usize,
    pub deleted_local: usize,
    pub merged: usize,
    pub conflicts_recorded: usize,
    pub skipped: usize,
    pub elapsed_ms: u64,
}

// ── Backup & Restore Types ───────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupTargetKind {
    #[default]
    Local,
    WebDav,
    LocalAndWebDav,
}

impl BackupTargetKind {
    pub const ALL: &'static [Self] = &[Self::Local, Self::WebDav, Self::LocalAndWebDav];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::WebDav => "webdav",
            Self::LocalAndWebDav => "local_and_webdav",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "local" => Some(Self::Local),
            "webdav" => Some(Self::WebDav),
            "local_and_webdav" | "both" => Some(Self::LocalAndWebDav),
            _ => None,
        }
    }

    pub const fn includes_local(self) -> bool {
        matches!(self, Self::Local | Self::LocalAndWebDav)
    }

    pub const fn includes_webdav(self) -> bool {
        matches!(self, Self::WebDav | Self::LocalAndWebDav)
    }

    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::Local => "仅本地目录",
            Self::WebDav => "仅 WebDAV",
            Self::LocalAndWebDav => "本地 + WebDAV 双备份",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupLocation {
    #[default]
    Local,
    WebDav,
}

impl BackupLocation {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::WebDav => "webdav",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "local" => Some(Self::Local),
            "webdav" => Some(Self::WebDav),
            _ => None,
        }
    }

    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::Local => "本地",
            Self::WebDav => "WebDAV",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupTriggerKind {
    #[default]
    Manual,
    Scheduled,
    PreRestore,
}

impl BackupTriggerKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Scheduled => "scheduled",
            Self::PreRestore => "pre_restore",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "manual" => Some(Self::Manual),
            "scheduled" => Some(Self::Scheduled),
            "pre_restore" => Some(Self::PreRestore),
            _ => None,
        }
    }

    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::Manual => "手动备份",
            Self::Scheduled => "定时自动",
            Self::PreRestore => "恢复前保护",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupRestoreMode {
    #[default]
    NewVault,
    OverwriteExisting,
}

impl BackupRestoreMode {
    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::NewVault => "恢复为新笔记库",
            Self::OverwriteExisting => "覆盖当前库（先自动保护备份）",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupConfig {
    pub vault_id: VaultId,
    pub enabled: bool,
    pub target_kind: BackupTargetKind,
    /// Empty string uses the daemon's default `<profile>/backups/<vault_id>` directory.
    pub local_dir: String,
    /// Resolved effective local backup directory shown to the user.
    #[serde(default)]
    pub effective_local_dir: String,
    pub include_attachments: bool,
    pub interval_minutes: u64,
    pub max_retention: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webdav_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webdav_username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webdav_remote_path: Option<String>,
    pub has_webdav_password: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_backup_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

impl BackupConfig {
    pub fn default_for_vault(vault_id: VaultId, effective_local_dir: String) -> Self {
        Self {
            vault_id,
            enabled: false,
            target_kind: BackupTargetKind::Local,
            local_dir: String::new(),
            effective_local_dir,
            include_attachments: true,
            interval_minutes: BACKUP_INTERVAL_MINUTES_DEFAULT,
            max_retention: BACKUP_MAX_RETENTION_DEFAULT,
            webdav_url: None,
            webdav_username: None,
            webdav_remote_path: None,
            has_webdav_password: false,
            last_backup_at_ms: None,
            last_error: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigureBackupRequest {
    pub vault_id: VaultId,
    pub enabled: bool,
    pub target_kind: BackupTargetKind,
    #[serde(default)]
    pub local_dir: String,
    #[serde(default = "default_true")]
    pub include_attachments: bool,
    #[serde(default = "default_backup_interval_minutes")]
    pub interval_minutes: u64,
    #[serde(default = "default_backup_max_retention")]
    pub max_retention: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webdav_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webdav_username: Option<String>,
    /// `None` preserves existing saved password unless `clear_webdav_password` is true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webdav_password: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webdav_remote_path: Option<String>,
    #[serde(default)]
    pub clear_webdav_password: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateBackupRequest {
    pub vault_id: VaultId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_kind: Option<BackupTargetKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_attachments: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Optional explicit local `.zip` output path for one-off manual exports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupRecord {
    pub backup_id: String,
    pub vault_id: VaultId,
    pub vault_name: String,
    pub trigger: BackupTriggerKind,
    pub location: BackupLocation,
    pub file_name: String,
    pub storage_path: String,
    pub archive_size_bytes: u64,
    pub file_count: u64,
    pub markdown_count: u64,
    pub canvas_count: u64,
    pub attachment_count: u64,
    pub content_hash: String,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateBackupResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_backup: Option<BackupRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webdav_backup: Option<BackupRecord>,
    pub pruned_local_count: usize,
    pub pruned_webdav_count: usize,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListBackupsRequest {
    pub vault_id: VaultId,
    #[serde(default = "default_true")]
    pub include_webdav: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListBackupsResponse {
    pub local_backups: Vec<BackupRecord>,
    pub webdav_backups: Vec<BackupRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webdav_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteBackupRequest {
    pub vault_id: VaultId,
    pub location: BackupLocation,
    /// Either `backup_id` or `file_name` (or full local path).
    pub backup_id_or_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteBackupResponse {
    pub deleted: bool,
    pub location: BackupLocation,
    pub file_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreBackupRequest {
    /// Required for `OverwriteExisting` or when restoring from WebDAV (to resolve credentials).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault_id: Option<VaultId>,
    pub location: BackupLocation,
    /// For `Local`: either a recorded `backup_id`, a managed `file_name`, or an explicit `.zip` file path.
    /// For `WebDav`: either a recorded `backup_id` or the remote `.zip` file name.
    pub backup_path_or_name: String,
    pub mode: BackupRestoreMode,
    /// Target directory when `mode == NewVault`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_root_path: Option<String>,
    /// Optional display name when `mode == NewVault`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_vault_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreBackupResponse {
    pub vault_id: VaultId,
    pub vault_name: String,
    pub root_path: String,
    pub mode: BackupRestoreMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub safety_backup: Option<BackupRecord>,
    pub restored_files: u64,
    pub archived_stale_files: u64,
    pub skipped_system_files: u64,
    pub elapsed_ms: u64,
}

fn default_true() -> bool {
    true
}

fn default_webdav_sync_interval_secs() -> u64 {
    WEBDAV_SYNC_INTERVAL_SECS_DEFAULT
}

fn default_backup_interval_minutes() -> u64 {
    BACKUP_INTERVAL_MINUTES_DEFAULT
}

fn default_backup_max_retention() -> usize {
    BACKUP_MAX_RETENTION_DEFAULT
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_valid_webdav_urls_and_rejects_embedded_credentials() {
        assert_eq!(
            normalize_webdav_url("https://dav.example.com/remote.php/dav/files/alice///").unwrap(),
            "https://dav.example.com/remote.php/dav/files/alice"
        );
        assert_eq!(
            normalize_webdav_url("http://127.0.0.1:8080/dav/").unwrap(),
            "http://127.0.0.1:8080/dav"
        );
        assert!(normalize_webdav_url("https://user:pass@dav.example.com/dav").is_err());
        assert!(normalize_webdav_url("ftp://dav.example.com/dav").is_err());
        assert!(normalize_webdav_url("https://dav.example.com/dav?a=1").is_err());
        assert!(normalize_webdav_url("").is_err());
    }

    #[test]
    fn normalizes_remote_paths_and_rejects_traversal() {
        assert_eq!(
            normalize_webdav_remote_path("/Weftleaf\\笔记库/Notes/").unwrap(),
            "Weftleaf/笔记库/Notes"
        );
        assert_eq!(normalize_webdav_remote_path("  /  ").unwrap(), "");
        assert!(normalize_webdav_remote_path("Weftleaf/../secret").is_err());
    }
}

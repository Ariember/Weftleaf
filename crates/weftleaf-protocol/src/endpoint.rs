use std::path::{Path, PathBuf};

use directories::{ProjectDirs, UserDirs};
use weftleaf_core::{CoreError, ErrorCode, VaultId, normalize_client_slug};

/// Resolved local application profile paths and deterministic OS IPC identifiers.
#[derive(Debug, Clone)]
pub struct ProfilePaths {
    pub profile_dir: PathBuf,
    pub logs_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub clients_dir: PathBuf,
    pub state_db_path: PathBuf,
    pub index_db_path: PathBuf,
    pub pid_file_path: PathBuf,
    pub config_path: PathBuf,
    /// Default unified AI memory bank root directory (`global/` + `projects/`).
    /// For the default profile this resolves to a persistent user-visible directory
    /// (e.g. `<Documents>/Weftleaf/Memory`, never under Temp); for explicit isolated
    /// `--profile-dir` overrides it stays under `<profile_dir>/memory` to protect user data.
    pub default_memory_root_dir: PathBuf,
    pub instance_key: String,
    pub pipe_name: String,
    pub daemon_mutex_name: String,
    pub startup_mutex_name: String,
}

impl ProfilePaths {
    pub fn resolve(override_dir: Option<&Path>) -> Result<Self, CoreError> {
        let (raw_dir, is_default_profile) = match override_dir {
            Some(dir) => {
                let resolved = if dir.is_absolute() {
                    dir.to_path_buf()
                } else {
                    std::env::current_dir()
                        .map_err(|err| {
                            CoreError::new(
                                ErrorCode::InvalidPath,
                                format!("failed to resolve current directory: {err}"),
                            )
                        })?
                        .join(dir)
                };
                let matches_default = default_profile_dir().ok().is_some_and(|def| {
                    normalize_path_for_identity(&resolved) == normalize_path_for_identity(&def)
                });
                (resolved, matches_default)
            }
            None => (default_profile_dir()?, true),
        };

        let default_memory_root_dir = if is_default_profile {
            default_user_memory_root_dir(&raw_dir)
        } else {
            raw_dir.join("memory")
        };

        let normalized = normalize_path_for_identity(&raw_dir);
        let user_scope = current_user_scope()?;
        let mut hasher = blake3::Hasher::new();
        hasher.update(user_scope.as_bytes());
        hasher.update(b"\0");
        hasher.update(normalized.as_bytes());
        let digest = hasher.finalize().to_hex();
        let instance_key = digest[..16].to_string();

        let pipe_name = format!(r"\\.\pipe\weftleaf-v1-{instance_key}");
        let daemon_mutex_name = format!(r"Local\weftleaf-daemon-v1-{instance_key}");
        let startup_mutex_name = format!(r"Local\weftleaf-startup-v1-{instance_key}");

        Ok(Self {
            logs_dir: raw_dir.join("logs"),
            cache_dir: raw_dir.join("cache"),
            clients_dir: raw_dir.join("clients"),
            state_db_path: raw_dir.join("state.sqlite"),
            index_db_path: raw_dir.join("index.sqlite"),
            pid_file_path: raw_dir.join("daemon.pid"),
            config_path: raw_dir.join("config.toml"),
            default_memory_root_dir,
            profile_dir: raw_dir,
            instance_key,
            pipe_name,
            daemon_mutex_name,
            startup_mutex_name,
        })
    }

    pub fn ensure_dirs(&self) -> Result<(), CoreError> {
        std::fs::create_dir_all(&self.profile_dir).map_err(|err| {
            CoreError::new(
                ErrorCode::PermissionDenied,
                format!(
                    "failed to create profile directory {}: {err}",
                    self.profile_dir.display()
                ),
            )
        })?;
        std::fs::create_dir_all(&self.logs_dir).map_err(|err| {
            CoreError::new(
                ErrorCode::PermissionDenied,
                format!(
                    "failed to create logs directory {}: {err}",
                    self.logs_dir.display()
                ),
            )
        })?;
        Ok(())
    }

    /// Saves a revocable AI client credential locally under `<profile_dir>/clients/<slug>.token`
    /// so external client config files never embed raw secret tokens.
    pub fn save_client_token(&self, client_slug: &str, token: &str) -> Result<PathBuf, CoreError> {
        let slug = normalize_client_slug(client_slug)?;
        std::fs::create_dir_all(&self.clients_dir).map_err(|err| {
            CoreError::new(
                ErrorCode::PermissionDenied,
                format!("failed to create client credential directory: {err}"),
            )
        })?;
        let path = self.clients_dir.join(format!("{slug}.token"));
        std::fs::write(&path, format!("{token}\n")).map_err(|err| {
            CoreError::new(
                ErrorCode::PermissionDenied,
                format!("failed to write client token file: {err}"),
            )
        })?;
        Ok(path)
    }

    /// Loads a locally stored AI client credential for `--client <slug>`.
    pub fn load_client_token(&self, client_slug: &str) -> Result<String, CoreError> {
        let slug = normalize_client_slug(client_slug)?;
        let path = self.clients_dir.join(format!("{slug}.token"));
        let raw = std::fs::read_to_string(&path).map_err(|err| {
            CoreError::new(
                ErrorCode::PermissionDenied,
                format!("unable to read local client credential for `{slug}`: {err}"),
            )
        })?;
        let trimmed = raw.trim().to_string();
        if trimmed.is_empty() {
            return Err(CoreError::new(
                ErrorCode::PermissionDenied,
                format!("local client credential for `{slug}` is empty"),
            ));
        }
        Ok(trimmed)
    }

    pub fn remove_client_token(&self, client_slug: &str) {
        if let Ok(slug) = normalize_client_slug(client_slug) {
            let path = self.clients_dir.join(format!("{slug}.token"));
            let _ = std::fs::remove_file(path);
        }
    }

    /// Directory holding per-vault cloud sync device bearer tokens (kept outside `state.sqlite` and Vault folders).
    pub fn sync_tokens_dir(&self) -> PathBuf {
        self.profile_dir.join("sync").join("tokens")
    }

    /// Directory holding text ancestor snapshots required for 3-way Markdown merges.
    pub fn sync_bases_dir(&self) -> PathBuf {
        self.profile_dir.join("sync-bases")
    }

    /// Directory holding immutable staged outbox upload snapshots.
    pub fn sync_staging_dir(&self) -> PathBuf {
        self.profile_dir.join("sync-staging")
    }

    /// Directory holding evictable local sync blob caches and resumable download temp files.
    pub fn sync_cache_dir(&self) -> PathBuf {
        self.cache_dir.join("sync-blobs")
    }

    /// Saves a cloud sync device bearer token under `<profile_dir>/sync/tokens/<vault_id>.token`.
    pub fn save_sync_token(&self, vault_id: VaultId, token: &str) -> Result<PathBuf, CoreError> {
        let trimmed = token.trim();
        if trimmed.is_empty() {
            return Err(CoreError::new(
                ErrorCode::InvalidPath,
                "sync device token must not be empty",
            ));
        }
        let dir = self.sync_tokens_dir();
        std::fs::create_dir_all(&dir).map_err(|err| {
            CoreError::new(
                ErrorCode::PermissionDenied,
                format!("failed to create sync token directory: {err}"),
            )
        })?;
        let path = dir.join(format!("{vault_id}.token"));
        std::fs::write(&path, format!("{trimmed}\n")).map_err(|err| {
            CoreError::new(
                ErrorCode::PermissionDenied,
                format!("failed to write sync token file: {err}"),
            )
        })?;
        Ok(path)
    }

    /// Loads a stored cloud sync device bearer token for `vault_id`, if present.
    pub fn load_sync_token(&self, vault_id: VaultId) -> Result<Option<String>, CoreError> {
        let path = self.sync_tokens_dir().join(format!("{vault_id}.token"));
        match std::fs::read_to_string(&path) {
            Ok(raw) => {
                let trimmed = raw.trim().to_string();
                if trimmed.is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(trimmed))
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(CoreError::new(
                ErrorCode::PermissionDenied,
                format!("unable to read sync token for vault {vault_id}: {err}"),
            )),
        }
    }

    /// Removes the locally persisted sync device token for `vault_id` (best-effort).
    pub fn remove_sync_token(&self, vault_id: VaultId) {
        let path = self.sync_tokens_dir().join(format!("{vault_id}.token"));
        let _ = std::fs::remove_file(path);
    }

    /// Directory holding per-vault WebDAV credentials (kept outside `state.sqlite`, `config.toml`, and Vault folders).
    pub fn webdav_credentials_dir(&self) -> PathBuf {
        self.profile_dir.join("sync").join("webdav")
    }

    /// Default root directory holding managed local vault ZIP backups (`<profile_dir>/backups`).
    pub fn default_backups_dir(&self) -> PathBuf {
        self.profile_dir.join("backups")
    }

    /// Default local backup directory for a specific vault.
    pub fn default_vault_backups_dir(&self, vault_id: VaultId) -> PathBuf {
        self.default_backups_dir().join(vault_id.to_string())
    }

    pub fn save_webdav_sync_password(
        &self,
        vault_id: VaultId,
        password: &str,
    ) -> Result<PathBuf, CoreError> {
        self.save_webdav_secret(format!("{vault_id}.sync.secret"), password)
    }

    pub fn load_webdav_sync_password(
        &self,
        vault_id: VaultId,
    ) -> Result<Option<String>, CoreError> {
        self.load_webdav_secret(&format!("{vault_id}.sync.secret"))
    }

    pub fn remove_webdav_sync_password(&self, vault_id: VaultId) {
        let path = self
            .webdav_credentials_dir()
            .join(format!("{vault_id}.sync.secret"));
        let _ = std::fs::remove_file(path);
    }

    pub fn save_webdav_backup_password(
        &self,
        vault_id: VaultId,
        password: &str,
    ) -> Result<PathBuf, CoreError> {
        self.save_webdav_secret(format!("{vault_id}.backup.secret"), password)
    }

    pub fn load_webdav_backup_password(
        &self,
        vault_id: VaultId,
    ) -> Result<Option<String>, CoreError> {
        self.load_webdav_secret(&format!("{vault_id}.backup.secret"))
    }

    pub fn remove_webdav_backup_password(&self, vault_id: VaultId) {
        let path = self
            .webdav_credentials_dir()
            .join(format!("{vault_id}.backup.secret"));
        let _ = std::fs::remove_file(path);
    }

    fn save_webdav_secret(&self, filename: String, secret: &str) -> Result<PathBuf, CoreError> {
        let dir = self.webdav_credentials_dir();
        std::fs::create_dir_all(&dir).map_err(|err| {
            CoreError::new(
                ErrorCode::PermissionDenied,
                format!("failed to create webdav credential directory: {err}"),
            )
        })?;
        let path = dir.join(filename);
        std::fs::write(&path, secret).map_err(|err| {
            CoreError::new(
                ErrorCode::PermissionDenied,
                format!("failed to write webdav credential file: {err}"),
            )
        })?;
        Ok(path)
    }

    fn load_webdav_secret(&self, filename: &str) -> Result<Option<String>, CoreError> {
        let path = self.webdav_credentials_dir().join(filename);
        match std::fs::read_to_string(&path) {
            Ok(raw) => Ok(Some(raw)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(CoreError::new(
                ErrorCode::PermissionDenied,
                format!("unable to read webdav credential `{filename}`: {err}"),
            )),
        }
    }
}

fn default_profile_dir() -> Result<PathBuf, CoreError> {
    let dirs = ProjectDirs::from("com", "weftleaf", "Weftleaf").ok_or_else(|| {
        CoreError::new(
            ErrorCode::Internal,
            "unable to determine OS local application data directory",
        )
    })?;
    Ok(dirs.data_local_dir().join("profile"))
}

fn default_user_memory_root_dir(profile_dir: &Path) -> PathBuf {
    if let Some(user_dirs) = UserDirs::new()
        && let Some(doc_dir) = user_dirs.document_dir()
    {
        return doc_dir.join("Weftleaf").join("Memory");
    }
    if let Some(project_dirs) = ProjectDirs::from("com", "weftleaf", "Weftleaf") {
        return project_dirs.data_local_dir().join("memory");
    }
    profile_dir.join("memory")
}

fn normalize_path_for_identity(path: &Path) -> String {
    let candidate = std::fs::canonicalize(path).unwrap_or_else(|_| clean_lexical_path(path));
    let mut s = candidate.to_string_lossy().replace('/', "\\");
    if let Some(stripped) = s.strip_prefix(r"\\?\") {
        s = stripped.to_string();
    }
    while s.len() > 3 && s.ends_with('\\') {
        s.pop();
    }
    if cfg!(windows) { s.to_lowercase() } else { s }
}

fn clean_lexical_path(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn current_user_scope() -> Result<String, CoreError> {
    #[cfg(windows)]
    {
        crate::win_ipc::current_user_sid_string()
    }
    #[cfg(not(windows))]
    {
        Ok(std::env::var("USER").unwrap_or_else(|_| "unknown".to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn different_profiles_produce_distinct_ipc_endpoints() {
        let a = ProfilePaths::resolve(Some(Path::new(r"C:\Temp\weftleaf-a"))).unwrap();
        let b = ProfilePaths::resolve(Some(Path::new(r"C:\Temp\weftleaf-b"))).unwrap();
        assert_ne!(a.instance_key, b.instance_key);
        assert_ne!(a.pipe_name, b.pipe_name);
        assert_ne!(a.daemon_mutex_name, b.daemon_mutex_name);
    }

    #[cfg(windows)]
    #[test]
    fn windows_case_variants_resolve_to_same_endpoint() {
        let a = ProfilePaths::resolve(Some(Path::new(r"C:\Temp\WeftleafTest\"))).unwrap();
        let b = ProfilePaths::resolve(Some(Path::new(r"c:\temp\weftleaftest"))).unwrap();
        assert_eq!(a.instance_key, b.instance_key);
        assert_eq!(a.pipe_name, b.pipe_name);
    }

    #[test]
    fn default_profile_memory_root_uses_persistent_user_directory() {
        let profile = ProfilePaths::resolve(None).unwrap();
        let mem_norm = normalize_path_for_identity(&profile.default_memory_root_dir);
        let temp_norm = normalize_path_for_identity(&std::env::temp_dir());
        assert!(
            !mem_norm.starts_with(&temp_norm),
            "default memory root must not live under OS temp dir: {}",
            profile.default_memory_root_dir.display()
        );
        assert_ne!(
            profile.default_memory_root_dir,
            profile.profile_dir.join("memory"),
            "default profile memory root should be separated from internal profile dir"
        );
        if let Some(doc_dir) = UserDirs::new().and_then(|u| u.document_dir().map(Path::to_path_buf))
        {
            assert_eq!(
                profile.default_memory_root_dir,
                doc_dir.join("Weftleaf").join("Memory")
            );
        }
    }

    #[test]
    fn isolated_profile_keeps_memory_root_inside_profile_dir() {
        let isolated = PathBuf::from(r"C:\Temp\weftleaf-isolated-test");
        let profile = ProfilePaths::resolve(Some(&isolated)).unwrap();
        assert_eq!(profile.default_memory_root_dir, isolated.join("memory"));
    }

    #[test]
    fn explicit_default_profile_dir_matches_default_memory_root() {
        let default_profile = ProfilePaths::resolve(None).unwrap();
        let explicit = ProfilePaths::resolve(Some(&default_profile.profile_dir)).unwrap();
        assert_eq!(
            explicit.default_memory_root_dir,
            default_profile.default_memory_root_dir
        );
    }
}

//! Dual-zone sandbox directory layout and safe cache eviction (ANDROID_SPEC §02).
//!
//! Hard invariant:
//! - `persistent_files_dir` (`filesDir`) holds `profile/state.sqlite`, `profile/config.toml`,
//!   `profile/sync-bases/`, `vaults/`, and `staging/outbox/`. It is NEVER auto-evicted.
//! - `evictable_cache_dir` (`cacheDir`) holds rebuildable `index/index.sqlite`, `thumbnails/`,
//!   and `blobs/`. Automatic cache eviction is strictly restricted to subdirectories of `cacheDir`.

use std::path::{Path, PathBuf};

use weftleaf_storage::path_security::path_is_within_root;

use crate::error::MobileError;
use crate::types::StorageBreakdownDto;

#[derive(Debug, Clone)]
pub struct SandboxLayout {
    pub persistent_root: PathBuf,
    pub cache_root: PathBuf,
    pub profile_dir: PathBuf,
    pub state_db_path: PathBuf,
    pub config_path: PathBuf,
    pub sync_bases_dir: PathBuf,
    pub vaults_dir: PathBuf,
    pub staging_outbox_dir: PathBuf,
    pub index_dir: PathBuf,
    pub index_db_path: PathBuf,
    pub thumbnails_dir: PathBuf,
    pub blobs_dir: PathBuf,
}

impl SandboxLayout {
    pub fn initialize(
        persistent_files_dir: &str,
        evictable_cache_dir: &str,
    ) -> Result<Self, MobileError> {
        let persistent_trimmed = persistent_files_dir.trim();
        let cache_trimmed = evictable_cache_dir.trim();
        if persistent_trimmed.is_empty() || cache_trimmed.is_empty() {
            return Err(MobileError::invalid_input(
                "persistent_files_dir and evictable_cache_dir must both be non-empty paths",
            ));
        }

        let persistent_raw = PathBuf::from(persistent_trimmed);
        let cache_raw = PathBuf::from(cache_trimmed);

        std::fs::create_dir_all(&persistent_raw).map_err(|err| {
            MobileError::permission_denied(format!(
                "failed to create persistent_files_dir `{persistent_trimmed}`: {err}"
            ))
        })?;
        std::fs::create_dir_all(&cache_raw).map_err(|err| {
            MobileError::permission_denied(format!(
                "failed to create evictable_cache_dir `{cache_trimmed}`: {err}"
            ))
        })?;

        let persistent_root = canonicalize_dir(&persistent_raw, "persistent_files_dir")?;
        let cache_root = canonicalize_dir(&cache_raw, "evictable_cache_dir")?;

        if path_is_within_root(&cache_root, &persistent_root)
            || path_is_within_root(&persistent_root, &cache_root)
        {
            return Err(MobileError::invalid_input(
                "persistent_files_dir and evictable_cache_dir must be strictly separated non-overlapping directories",
            ));
        }

        let profile_dir = persistent_root.join("profile");
        let state_db_path = profile_dir.join("state.sqlite");
        let config_path = profile_dir.join("config.toml");
        let sync_bases_dir = profile_dir.join("sync-bases");
        let vaults_dir = persistent_root.join("vaults");
        let staging_outbox_dir = persistent_root.join("staging").join("outbox");

        let index_dir = cache_root.join("index");
        let index_db_path = index_dir.join("index.sqlite");
        let thumbnails_dir = cache_root.join("thumbnails");
        let blobs_dir = cache_root.join("blobs");

        for dir in [
            &profile_dir,
            &sync_bases_dir,
            &vaults_dir,
            &staging_outbox_dir,
            &index_dir,
            &thumbnails_dir,
            &blobs_dir,
        ] {
            std::fs::create_dir_all(dir).map_err(|err| {
                MobileError::permission_denied(format!(
                    "failed to initialize sandbox directory `{}`: {err}",
                    dir.display()
                ))
            })?;
        }

        Ok(Self {
            persistent_root,
            cache_root,
            profile_dir,
            state_db_path,
            config_path,
            sync_bases_dir,
            vaults_dir,
            staging_outbox_dir,
            index_dir,
            index_db_path,
            thumbnails_dir,
            blobs_dir,
        })
    }

    /// Computes disk usage breakdown. When `vault_root` is provided, `vault_originals_bytes`
    /// measures that vault's directory; otherwise it aggregates all vaults under `vaults/`.
    pub fn storage_breakdown(&self, vault_root: Option<&Path>) -> StorageBreakdownDto {
        let profile_bytes = directory_size_bytes(&self.profile_dir);
        let vault_originals_bytes = match vault_root {
            Some(root) => directory_size_bytes(root),
            None => directory_size_bytes(&self.vaults_dir),
        };
        let pending_outbox_bytes = directory_size_bytes(&self.staging_outbox_dir);
        let index_cache_bytes = directory_size_bytes(&self.index_dir);
        let thumbnail_bytes = directory_size_bytes(&self.thumbnails_dir);
        let evictable_blob_bytes = directory_size_bytes(&self.blobs_dir);

        StorageBreakdownDto {
            persistent_root: self.persistent_root.to_string_lossy().into_owned(),
            cache_root: self.cache_root.to_string_lossy().into_owned(),
            profile_bytes,
            vault_originals_bytes,
            pending_outbox_bytes,
            index_cache_bytes,
            thumbnail_bytes,
            evictable_blob_bytes,
            total_persistent_bytes: profile_bytes
                .saturating_add(vault_originals_bytes)
                .saturating_add(pending_outbox_bytes),
            total_evictable_cache_bytes: index_cache_bytes
                .saturating_add(thumbnail_bytes)
                .saturating_add(evictable_blob_bytes),
        }
    }

    /// Evicts cached files strictly inside `cacheDir/blobs` and `cacheDir/thumbnails`.
    /// Never touches `persistent_files_dir` (vault originals, `state.sqlite`, outbox, or recovery).
    pub fn evict_evictable_media_cache(
        &self,
        vault_id_subdir: Option<&str>,
        target_free_bytes: Option<u64>,
    ) -> Result<u64, MobileError> {
        let mut candidates: Vec<(std::time::SystemTime, u64, PathBuf)> = Vec::new();
        let roots = match vault_id_subdir {
            Some(sub) => {
                validate_single_segment(sub)?;
                vec![self.blobs_dir.join(sub), self.thumbnails_dir.join(sub)]
            }
            None => vec![self.blobs_dir.clone(), self.thumbnails_dir.clone()],
        };

        for root in roots {
            if !root.exists() {
                continue;
            }
            let canon = canonicalize_dir(&root, "cache subdirectory")?;
            if !path_is_within_root(&canon, &self.cache_root)
                || path_is_within_root(&canon, &self.persistent_root)
            {
                return Err(MobileError::permission_denied(
                    "refusing to evict path outside evictable_cache_dir",
                ));
            }
            collect_evictable_files(&canon, &self.cache_root, &mut candidates);
        }

        // Oldest-modified first (LRU approximation).
        candidates.sort_by_key(|(mtime, _, _)| *mtime);

        let mut freed = 0u64;
        for (_, size, path) in candidates {
            if let Some(target) = target_free_bytes
                && freed >= target
            {
                break;
            }
            if std::fs::remove_file(&path).is_ok() {
                freed = freed.saturating_add(size);
            }
        }
        Ok(freed)
    }
}

fn validate_single_segment(segment: &str) -> Result<(), MobileError> {
    if segment.is_empty()
        || segment == "."
        || segment == ".."
        || segment.contains('/')
        || segment.contains('\\')
        || segment.contains('\0')
    {
        return Err(MobileError::invalid_input(format!(
            "invalid vault cache segment `{segment}`"
        )));
    }
    Ok(())
}

fn canonicalize_dir(path: &Path, label: &str) -> Result<PathBuf, MobileError> {
    let meta = std::fs::metadata(path).map_err(|err| {
        MobileError::permission_denied(format!("{label} is not accessible: {err}"))
    })?;
    if !meta.is_dir() {
        return Err(MobileError::invalid_input(format!(
            "{label} must be a directory"
        )));
    }
    let canon = std::fs::canonicalize(path).map_err(|err| {
        MobileError::permission_denied(format!("failed to canonicalize {label}: {err}"))
    })?;
    Ok(strip_verbatim_prefix(canon))
}

fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let s = path.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    path
}

fn collect_evictable_files(
    dir: &Path,
    cache_root: &Path,
    out: &mut Vec<(std::time::SystemTime, u64, PathBuf)>,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            collect_evictable_files(&path, cache_root, out);
        } else if meta.is_file() {
            if let Ok(canon) = std::fs::canonicalize(&path) {
                let clean = strip_verbatim_prefix(canon);
                if !path_is_within_root(&clean, cache_root) {
                    continue;
                }
            }
            let mtime = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
            out.push((mtime, meta.len(), path));
        }
    }
}

pub(crate) fn directory_size_bytes(root: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(root) else {
        return 0;
    };
    if meta.file_type().is_symlink() {
        return 0;
    }
    if meta.is_file() {
        return meta.len();
    }
    if !meta.is_dir() {
        return 0;
    }
    let mut total = 0u64;
    let Ok(entries) = std::fs::read_dir(root) else {
        return 0;
    };
    for entry in entries.flatten() {
        total = total.saturating_add(directory_size_bytes(&entry.path()));
    }
    total
}

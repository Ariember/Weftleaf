//! Independent full-vault file discovery and scan completeness gating (Stage 0).
//!
//! Decouples syncable file discovery (`.md`, `.canvas`, and local attachments) from the derived
//! FTS5 Markdown indexer while enforcing a strict mount-marker and zero-error gate before any
//! caller may infer missing files or emit deletion tombstones.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::UNIX_EPOCH;

use weftleaf_core::{
    CoreError, ErrorCode, VAULT_MANIFEST_FILE, VAULT_MANIFEST_SCHEMA_VERSION, VAULT_MARKER_DIR,
    VaultId, VaultManifest, compute_path_fold_key, is_canvas_path,
};

use crate::path_security::{
    is_reparse_or_symlink, path_is_within_root, strip_verbatim_prefix, validate_relative_path,
};

pub(crate) const EXCLUDED_DIRS: &[&str] = &[
    ".git",
    ".weftleaf",
    ".obsidian",
    "node_modules",
    "target",
    ".venv",
    "__pycache__",
];

/// High-level sync/discovery classification for a regular file inside a vault.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VaultFileKind {
    Markdown,
    Canvas,
    Attachment,
}

/// Controls which file kinds a vault scan collects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VaultScanScope {
    /// Only Markdown files (`.md` / `.markdown`), used by the FTS5 derived indexer.
    MarkdownOnly,
    /// All syncable user files: Markdown, JSON Canvas (`.canvas`), and local attachments.
    AllSyncable,
}

/// A single discovered file inside a vault.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScannedVaultFile {
    pub relative_path: String,
    pub path_fold_key: String,
    pub kind: VaultFileKind,
    pub file_size: u64,
    pub modified_at_ms: Option<i64>,
}

/// Result of a bounded vault traversal, carrying explicit completeness & mount-marker gates.
#[derive(Debug)]
pub struct VaultScanReport {
    pub files: Vec<ScannedVaultFile>,
    pub mount_marker_valid: bool,
    pub mount_marker_error: Option<CoreError>,
    pub traversal_error: Option<CoreError>,
    pub cancelled: bool,
}

impl VaultScanReport {
    /// Returns `true` ONLY when the scan ran to completion without cancellation, encountered zero
    /// I/O or permission errors, AND verified the vault root's `.weftleaf/vault.json` mount marker.
    ///
    /// Callers MUST check this gate before pruning derived index rows or emitting deletion
    /// tombstones for paths absent from `files`.
    pub fn allows_missing_inference(&self) -> bool {
        !self.cancelled && self.traversal_error.is_none() && self.mount_marker_valid
    }

    /// Returns the primary error explaining why missing-file inference is blocked, if any.
    pub fn missing_inference_error(&self) -> Option<CoreError> {
        if self.cancelled {
            return Some(CoreError::new(
                ErrorCode::Cancelled,
                "vault scan cancelled before completion",
            ));
        }
        if let Some(err) = &self.traversal_error {
            return Some(err.clone());
        }
        if !self.mount_marker_valid {
            return Some(self.mount_marker_error.clone().unwrap_or_else(|| {
                CoreError::new(
                    ErrorCode::SourceUnreadable,
                    "vault mount marker `.weftleaf/vault.json` is missing or invalid; refusing to infer deletions",
                )
            }));
        }
        None
    }
}

pub(crate) fn should_ignore_entry_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    EXCLUDED_DIRS.contains(&lower.as_str())
        || lower.starts_with(".weftleaf-tmp-")
        || lower.starts_with(".weftleaf-bak-")
        || lower.starts_with(".weftleaf-rename-")
        || lower.starts_with(".weftleaf-remote-")
}

pub(crate) fn is_markdown_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".md") || lower.ends_with(".markdown")
}

/// Classifies a vault-relative file path into Markdown, Canvas, or Attachment.
pub fn classify_vault_file_kind(path: &str) -> VaultFileKind {
    if is_markdown_path(path) {
        VaultFileKind::Markdown
    } else if is_canvas_path(path) {
        VaultFileKind::Canvas
    } else {
        VaultFileKind::Attachment
    }
}

/// Verifies that `<vault_root>/.weftleaf/vault.json` exists, stays within `vault_root`, parses
/// as a valid `VaultManifest`, and (when `expected_vault_id` is supplied) matches the vault ID.
///
/// Prevents unmounted external drives or empty mountpoint directories from being mistaken for an
/// empty vault that would trigger mass deletions.
pub fn verify_vault_mount_marker(
    vault_root: &Path,
    expected_vault_id: Option<VaultId>,
) -> Result<VaultManifest, CoreError> {
    let root_canon = strip_verbatim_prefix(std::fs::canonicalize(vault_root).map_err(|err| {
        CoreError::new(
            ErrorCode::SourceUnreadable,
            format!("cannot access vault root mount marker: {err}"),
        )
    })?);
    let marker_path = root_canon.join(VAULT_MARKER_DIR).join(VAULT_MANIFEST_FILE);
    let link_meta = std::fs::symlink_metadata(&marker_path).map_err(|err| {
        CoreError::new(
            ErrorCode::SourceUnreadable,
            format!(
                "vault mount marker `{VAULT_MARKER_DIR}/{VAULT_MANIFEST_FILE}` is missing or unreadable: {err}"
            ),
        )
    })?;
    if is_reparse_or_symlink(&link_meta) {
        let resolved =
            strip_verbatim_prefix(std::fs::canonicalize(&marker_path).map_err(|err| {
                CoreError::new(
                    ErrorCode::PermissionDenied,
                    format!("cannot verify symlinked vault mount marker: {err}"),
                )
            })?);
        if !path_is_within_root(&resolved, &root_canon) {
            return Err(CoreError::new(
                ErrorCode::PermissionDenied,
                "vault mount marker symlink escapes vault root",
            ));
        }
    }
    if !link_meta.is_file() {
        return Err(CoreError::new(
            ErrorCode::SourceUnreadable,
            format!(
                "vault mount marker `{VAULT_MARKER_DIR}/{VAULT_MANIFEST_FILE}` is not a regular file"
            ),
        ));
    }

    let bytes = std::fs::read(&marker_path).map_err(|err| {
        CoreError::new(
            ErrorCode::SourceUnreadable,
            format!("failed to read vault mount marker: {err}"),
        )
    })?;
    let manifest: VaultManifest = serde_json::from_slice(&bytes).map_err(|err| {
        CoreError::new(
            ErrorCode::SourceUnreadable,
            format!("vault mount marker JSON is invalid: {err}"),
        )
    })?;
    if manifest.app != "weftleaf" || manifest.schema_version != VAULT_MANIFEST_SCHEMA_VERSION {
        return Err(CoreError::new(
            ErrorCode::SourceUnreadable,
            format!(
                "unsupported vault mount marker (app=`{}`, schema_version={})",
                manifest.app, manifest.schema_version
            ),
        ));
    }
    if let Some(expected) = expected_vault_id
        && manifest.vault_id != expected
    {
        return Err(CoreError::new(
            ErrorCode::SourceUnreadable,
            format!(
                "vault mount marker belongs to vault {}, expected {expected}",
                manifest.vault_id
            ),
        ));
    }
    Ok(manifest)
}

/// Traverses `vault_root` collecting files matching `scope`, while recording any traversal error
/// and verifying the `.weftleaf/vault.json` mount marker so callers know whether missing-file
/// inference is safe.
pub fn scan_vault_files(
    vault_root: &Path,
    expected_vault_id: Option<VaultId>,
    scope: VaultScanScope,
    cancel: &AtomicBool,
) -> Result<VaultScanReport, CoreError> {
    let vault_root_canon =
        strip_verbatim_prefix(std::fs::canonicalize(vault_root).map_err(|err| {
            CoreError::new(
                ErrorCode::PermissionDenied,
                format!("cannot access vault root for scan: {err}"),
            )
        })?);

    let (mount_marker_valid, mount_marker_error) =
        match verify_vault_mount_marker(&vault_root_canon, expected_vault_id) {
            Ok(_) => (true, None),
            Err(err) => (false, Some(err)),
        };

    let mut stack: Vec<(PathBuf, String)> = vec![(vault_root_canon.clone(), String::new())];
    let mut discovered = Vec::new();
    let mut first_error = None;
    let mut cancelled = false;

    while let Some((dir_path, rel_prefix)) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            cancelled = true;
            break;
        }
        let scan_error = |err| {
            CoreError::new(
                ErrorCode::SourceUnreadable,
                format!(
                    "incomplete index traversal in `{}`: {err}",
                    dir_path.display()
                ),
            )
        };
        let read_dir = match std::fs::read_dir(&dir_path) {
            Ok(read_dir) => read_dir,
            Err(err) => {
                first_error.get_or_insert_with(|| scan_error(err));
                continue;
            }
        };

        for entry_res in read_dir {
            if cancel.load(Ordering::Relaxed) {
                cancelled = true;
                break;
            }
            let entry = match entry_res {
                Ok(entry) => entry,
                Err(err) => {
                    first_error.get_or_insert_with(|| scan_error(err));
                    continue;
                }
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            if should_ignore_entry_name(&name) {
                continue;
            }

            let entry_path = entry.path();
            // Directory enumeration already carries metadata on Windows; avoid reopening every
            // file here so we do not race a concurrent ReplaceFileW of the same entry.
            let link_meta = match entry.metadata() {
                Ok(meta) => meta,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(err) => {
                    first_error.get_or_insert_with(|| scan_error(err));
                    continue;
                }
            };

            let meta = if is_reparse_or_symlink(&link_meta) {
                let canon = match std::fs::canonicalize(&entry_path) {
                    Ok(canon) => canon,
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(err) => {
                        first_error.get_or_insert_with(|| scan_error(err));
                        continue;
                    }
                };
                if !path_is_within_root(&strip_verbatim_prefix(canon), &vault_root_canon) {
                    continue;
                }
                match std::fs::metadata(&entry_path) {
                    Ok(meta) => meta,
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(err) => {
                        first_error.get_or_insert_with(|| scan_error(err));
                        continue;
                    }
                }
            } else {
                link_meta
            };

            let rel_path = if rel_prefix.is_empty() {
                name.clone()
            } else {
                format!("{rel_prefix}/{name}")
            };

            if meta.is_dir() {
                stack.push((entry_path, rel_path));
            } else if meta.is_file() {
                let kind = classify_vault_file_kind(&name);
                if scope == VaultScanScope::MarkdownOnly && kind != VaultFileKind::Markdown {
                    continue;
                }
                if let Ok(clean_rel) = validate_relative_path(&rel_path, false) {
                    let path_fold_key = compute_path_fold_key(&clean_rel);
                    discovered.push(ScannedVaultFile {
                        relative_path: clean_rel,
                        path_fold_key,
                        kind,
                        file_size: meta.len(),
                        modified_at_ms: meta_modified_ms(&meta),
                    });
                }
            }
        }
    }

    discovered.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
    Ok(VaultScanReport {
        files: discovered,
        mount_marker_valid,
        mount_marker_error,
        traversal_error: first_error,
        cancelled,
    })
}

pub(crate) fn meta_modified_ms(meta: &std::fs::Metadata) -> Option<i64> {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::LocalVaultStorage;
    use weftleaf_core::VaultStoragePort;

    #[test]
    fn all_syncable_scan_discovers_markdown_canvas_and_attachments_while_ignoring_internal_files() {
        let tmp = tempfile::tempdir().unwrap();
        let vault_dir = tmp.path().join("vault");
        std::fs::create_dir_all(vault_dir.join("assets.v2")).unwrap();
        std::fs::create_dir_all(vault_dir.join(".git")).unwrap();
        std::fs::write(vault_dir.join("note.md"), "# Hello").unwrap();
        std::fs::write(vault_dir.join("board.canvas"), r#"{"nodes":[],"edges":[]}"#).unwrap();
        std::fs::write(vault_dir.join("assets.v2/photo.png"), b"\x89PNG\r\n\x1a\n").unwrap();
        std::fs::write(vault_dir.join("assets.v2/manual.pdf"), b"%PDF-1.7\n").unwrap();
        std::fs::write(vault_dir.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(vault_dir.join(".weftleaf-tmp-123.tmp"), "temp").unwrap();
        std::fs::write(vault_dir.join(".weftleaf-remote-123.tmp"), "remote temp").unwrap();

        let storage = LocalVaultStorage::open(
            &tmp.path().join("profile/state.sqlite"),
            tmp.path().join("profile/config.toml"),
        )
        .unwrap();
        let vault = storage.open_vault(&vault_dir).unwrap();
        let cancel = AtomicBool::new(false);

        let all = scan_vault_files(
            &vault_dir,
            Some(vault.vault_id),
            VaultScanScope::AllSyncable,
            &cancel,
        )
        .unwrap();
        assert!(all.allows_missing_inference());
        let found: Vec<(&str, VaultFileKind)> = all
            .files
            .iter()
            .map(|f| (f.relative_path.as_str(), f.kind))
            .collect();
        assert_eq!(
            found,
            vec![
                ("assets.v2/manual.pdf", VaultFileKind::Attachment),
                ("assets.v2/photo.png", VaultFileKind::Attachment),
                ("board.canvas", VaultFileKind::Canvas),
                ("note.md", VaultFileKind::Markdown),
            ]
        );

        let md_only = scan_vault_files(
            &vault_dir,
            Some(vault.vault_id),
            VaultScanScope::MarkdownOnly,
            &cancel,
        )
        .unwrap();
        assert!(md_only.allows_missing_inference());
        assert_eq!(md_only.files.len(), 1);
        assert_eq!(md_only.files[0].relative_path, "note.md");
    }

    #[test]
    fn missing_or_mismatched_mount_marker_blocks_missing_file_inference() {
        let tmp = tempfile::tempdir().unwrap();
        let vault_dir = tmp.path().join("vault");
        std::fs::create_dir_all(&vault_dir).unwrap();
        std::fs::write(vault_dir.join("note.md"), "# Note").unwrap();

        let storage = LocalVaultStorage::open(
            &tmp.path().join("profile/state.sqlite"),
            tmp.path().join("profile/config.toml"),
        )
        .unwrap();
        let vault = storage.open_vault(&vault_dir).unwrap();
        let cancel = AtomicBool::new(false);

        // Wrong vault_id -> marker invalid, blocks deletion inference.
        let wrong_id = scan_vault_files(
            &vault_dir,
            Some(VaultId::new()),
            VaultScanScope::AllSyncable,
            &cancel,
        )
        .unwrap();
        assert!(!wrong_id.mount_marker_valid);
        assert!(!wrong_id.allows_missing_inference());
        assert!(wrong_id.missing_inference_error().is_some());

        // Removing `.weftleaf/vault.json` (simulating unmounted empty mountpoint) blocks deletion inference.
        std::fs::remove_file(vault_dir.join(VAULT_MARKER_DIR).join(VAULT_MANIFEST_FILE)).unwrap();
        let missing_marker = scan_vault_files(
            &vault_dir,
            Some(vault.vault_id),
            VaultScanScope::AllSyncable,
            &cancel,
        )
        .unwrap();
        assert!(!missing_marker.mount_marker_valid);
        assert!(!missing_marker.allows_missing_inference());
        assert_eq!(missing_marker.files.len(), 1);
    }
}

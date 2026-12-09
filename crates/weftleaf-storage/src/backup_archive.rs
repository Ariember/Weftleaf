//! Streaming UTF-8 / ZIP64 vault backup export and safe restore engine.
//!
//! Design invariants:
//! - Pure Rust (`flate2` + `blake3`), zero new external crates.
//! - Preserves exact raw bytes (UTF-8 BOM, LF/CRLF, binary attachments) without re-encoding.
//! - Embeds `.weftleaf-backup-manifest.json` for rich metadata while keeping all user files
//!   at their normal relative paths so standard unzip tools work directly.
//! - Protects against Zip Slip, Zip Bomb, symlinks, and OS junk (`__MACOSX`, `.DS_Store`).
//! - Overwrite restore NEVER hard-deletes stale files: files absent from the archive are moved
//!   into `.weftleaf/trash/restore-<timestamp>/` for safety.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use flate2::{Compression, Crc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use weftleaf_core::{
    BackupLocation, BackupRecord, BackupRestoreMode, BackupTriggerKind, CoreError, ErrorCode,
    OperationId, VaultId, VaultKind,
};

use crate::path_security::{path_is_within_root, resolve_within_vault, validate_relative_path};
use crate::safe_replace::sync_parent_dir;
use crate::storage::LocalVaultStorage;
use crate::vault_scanner::{VaultFileKind, VaultScanScope, scan_vault_files};

pub const BACKUP_MANIFEST_ENTRY: &str = ".weftleaf-backup-manifest.json";
const STREAM_BUF_BYTES: usize = 64 * 1024;
const MAX_ZIP_ENTRIES: usize = 100_000;
const MAX_SINGLE_ENTRY_BYTES: u64 = 512 * 1024 * 1024; // 512 MiB
const MAX_TOTAL_RESTORE_BYTES: u64 = 4 * 1024 * 1024 * 1024; // 4 GiB

const ZIP_SIG_LOCAL_HEADER: u32 = 0x0403_4b50;
const ZIP_SIG_CENTRAL_HEADER: u32 = 0x0201_4b50;
const ZIP_SIG_EOCD: u32 = 0x0605_4b50;
const ZIP_SIG_ZIP64_EOCD: u32 = 0x0606_4b50;
const ZIP_SIG_ZIP64_LOCATOR: u32 = 0x0706_4b50;
const ZIP_FLAG_UTF8: u16 = 0x0800;
const ZIP_METHOD_STORE: u16 = 0;
const ZIP_METHOD_DEFLATE: u16 = 8;
const ZIP_EXTRA_ZIP64: u16 = 0x0001;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupArchiveManifest {
    pub schema_version: u32,
    pub backup_id: String,
    pub vault_id: String,
    pub vault_name: String,
    pub trigger: String,
    pub include_attachments: bool,
    pub created_at_ms: i64,
    pub markdown_count: u64,
    pub canvas_count: u64,
    pub attachment_count: u64,
    pub total_uncompressed_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct ExportBackupParams<'a> {
    pub vault_id: VaultId,
    pub output_zip_path: &'a Path,
    pub include_attachments: bool,
    pub trigger: BackupTriggerKind,
    pub location: BackupLocation,
}

#[derive(Debug, Clone)]
pub struct RestoreArchiveOutcome {
    pub vault_id: VaultId,
    pub vault_name: String,
    pub root_path: PathBuf,
    pub mode: BackupRestoreMode,
    pub restored_files: u64,
    pub archived_stale_files: u64,
    pub skipped_system_files: u64,
    pub elapsed_ms: u64,
}

/// Build a safe, deterministic backup ZIP filename like:
/// `weftleaf-backup-MyVault-20261209-101530-manual.zip`
pub fn build_backup_filename(
    vault_name: &str,
    trigger: BackupTriggerKind,
    label: Option<&str>,
    now_ms: i64,
) -> String {
    let safe_vault = sanitize_filename_token(vault_name, "vault", 36);
    let ts = format_utc_timestamp_compact(now_ms);
    let suffix = match label.map(str::trim).filter(|s| !s.is_empty()) {
        Some(custom) => format!(
            "{}-{}",
            trigger.as_str(),
            sanitize_filename_token(custom, "custom", 24)
        ),
        None => trigger.as_str().to_string(),
    };
    format!("weftleaf-backup-{safe_vault}-{ts}-{suffix}.zip")
}

/// Export a vault into a standard UTF-8 ZIP64 archive atomically.
pub fn export_vault_backup_zip(
    storage: &LocalVaultStorage,
    params: &ExportBackupParams<'_>,
    cancel: &AtomicBool,
) -> Result<BackupRecord, CoreError> {
    check_cancel(cancel)?;
    let vault = storage.state_db().get_vault(params.vault_id)?;
    let out_path = params.output_zip_path;

    // Prevent writing a backup ZIP inside the vault directory itself (check before creating dirs).
    if let Ok(vault_canon) = fs::canonicalize(&vault.root_path)
        && let Some(parent) = out_path.parent()
    {
        let mut ancestor = Some(parent);
        while let Some(cand) = ancestor {
            if cand.exists() {
                if let Ok(anc_canon) = fs::canonicalize(cand)
                    && path_is_within_root(&anc_canon, &vault_canon)
                {
                    return Err(CoreError::new(
                        ErrorCode::InvalidPath,
                        "备份输出目录不能位于被备份笔记库目录内部，请选择外部目录",
                    ));
                }
                break;
            }
            ancestor = cand.parent();
        }
        fs::create_dir_all(parent).map_err(|err| {
            CoreError::new(
                ErrorCode::PermissionDenied,
                format!("无法创建备份目录 `{}`: {err}", parent.display()),
            )
        })?;
        if let Ok(parent_canon) = fs::canonicalize(parent)
            && path_is_within_root(&parent_canon, &vault_canon)
        {
            return Err(CoreError::new(
                ErrorCode::InvalidPath,
                "备份输出目录不能位于被备份笔记库目录内部，请选择外部目录",
            ));
        }
    } else if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent).map_err(|err| {
            CoreError::new(
                ErrorCode::PermissionDenied,
                format!("无法创建备份目录 `{}`: {err}", parent.display()),
            )
        })?;
    }

    let scan = scan_vault_files(
        &vault.root_path,
        Some(params.vault_id),
        VaultScanScope::AllSyncable,
        cancel,
    )?;
    if let Some(err) = scan.traversal_error {
        return Err(err);
    }

    let backup_id = format!("bk_{}", Uuid::new_v4().simple());
    let created_at_ms = now_unix_ms();

    let mut markdown_count = 0u64;
    let mut canvas_count = 0u64;
    let mut attachment_count = 0u64;
    let mut total_uncompressed_bytes = 0u64;
    let mut files_to_pack: Vec<(String, PathBuf, bool)> = Vec::new();

    for entry in &scan.files {
        check_cancel(cancel)?;
        let should_include = match entry.kind {
            VaultFileKind::Markdown => {
                markdown_count += 1;
                true
            }
            VaultFileKind::Canvas => {
                canvas_count += 1;
                true
            }
            VaultFileKind::Attachment => {
                if params.include_attachments {
                    attachment_count += 1;
                    true
                } else {
                    false
                }
            }
        };
        if !should_include {
            continue;
        }
        let abs = resolve_within_vault(&vault.root_path, &entry.relative_path, true)?;
        let meta = fs::symlink_metadata(&abs).map_err(|err| {
            CoreError::new(
                ErrorCode::SourceUnreadable,
                format!("读取文件元数据失败 `{}`: {err}", entry.relative_path),
            )
        })?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            continue;
        }
        total_uncompressed_bytes = total_uncompressed_bytes.saturating_add(meta.len());
        let compress = should_deflate(&entry.relative_path);
        files_to_pack.push((entry.relative_path.clone(), abs, compress));
    }

    let manifest = BackupArchiveManifest {
        schema_version: 1,
        backup_id: backup_id.clone(),
        vault_id: vault.vault_id.to_string(),
        vault_name: vault.display_name.clone(),
        trigger: params.trigger.as_str().to_string(),
        include_attachments: params.include_attachments,
        created_at_ms,
        markdown_count,
        canvas_count,
        attachment_count,
        total_uncompressed_bytes,
    };
    let manifest_bytes = serde_json::to_vec_pretty(&manifest)
        .map_err(|err| CoreError::new(ErrorCode::Internal, format!("序列化备份清单失败: {err}")))?;

    let parent = out_path.parent().unwrap_or_else(|| Path::new("."));
    let tmp_path = parent.join(format!(".weftleaf-backup-{}.tmp", Uuid::new_v4()));

    let write_res = (|| -> Result<(), CoreError> {
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
            .map_err(|err| {
                CoreError::new(
                    ErrorCode::PermissionDenied,
                    format!("创建临时备份文件失败: {err}"),
                )
            })?;
        let mut zip = ZipStreamWriter::new(file);
        zip.write_bytes_entry(BACKUP_MANIFEST_ENTRY, &manifest_bytes, true)?;
        for (rel_path, abs_path, compress) in &files_to_pack {
            check_cancel(cancel)?;
            zip.write_file_entry(rel_path, abs_path, *compress, cancel)?;
        }
        zip.finish()?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    let (archive_size_bytes, content_hash) = hash_file_blake3(&tmp_path).inspect_err(|_| {
        let _ = fs::remove_file(&tmp_path);
    })?;

    if out_path.exists() {
        let _ = fs::remove_file(out_path);
    }
    fs::rename(&tmp_path, out_path).map_err(|err| {
        let _ = fs::remove_file(&tmp_path);
        CoreError::new(
            ErrorCode::PermissionDenied,
            format!("提交备份压缩包 `{}` 失败: {err}", out_path.display()),
        )
    })?;
    let _ = sync_parent_dir(out_path);

    let file_name = out_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("backup.zip")
        .to_string();

    Ok(BackupRecord {
        backup_id,
        vault_id: vault.vault_id,
        vault_name: vault.display_name,
        trigger: params.trigger,
        location: params.location,
        file_name,
        storage_path: out_path.to_string_lossy().into_owned(),
        archive_size_bytes,
        file_count: markdown_count + canvas_count + attachment_count,
        markdown_count,
        canvas_count,
        attachment_count,
        content_hash,
        created_at_ms,
    })
}

/// Restore a standard ZIP backup as a brand new `VaultKind::Notes` vault at `target_root_path`.
pub fn restore_backup_as_new_vault(
    storage: &LocalVaultStorage,
    zip_path: &Path,
    target_root_path: &Path,
    requested_name: Option<&str>,
    cancel: &AtomicBool,
) -> Result<RestoreArchiveOutcome, CoreError> {
    let started = Instant::now();
    check_cancel(cancel)?;

    if target_root_path.exists() {
        let mut entries = fs::read_dir(target_root_path).map_err(|err| {
            CoreError::new(
                ErrorCode::PermissionDenied,
                format!(
                    "无法读取目标恢复目录 `{}`: {err}",
                    target_root_path.display()
                ),
            )
        })?;
        if entries.next().is_some() {
            return Err(CoreError::new(
                ErrorCode::InvalidPath,
                format!(
                    "恢复为新笔记库的目标目录 `{}` 非空，请指定一个空目录或新目录路径",
                    target_root_path.display()
                ),
            ));
        }
    }

    let entries = read_zip_central_directory(zip_path)?;
    let manifest = read_optional_manifest(zip_path, &entries);
    let strip_prefix = if manifest.is_some() {
        None
    } else {
        detect_common_root_dir(&entries)
    };

    let vault_name = requested_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| manifest.as_ref().map(|m| m.vault_name.clone()))
        .or_else(|| {
            target_root_path
                .file_name()
                .and_then(|n| n.to_str())
                .map(ToOwned::to_owned)
        })
        .unwrap_or_else(|| "恢复的笔记库".to_string());

    fs::create_dir_all(target_root_path).map_err(|err| {
        CoreError::new(
            ErrorCode::PermissionDenied,
            format!(
                "无法创建目标恢复目录 `{}`: {err}",
                target_root_path.display()
            ),
        )
    })?;
    let created = storage.open_vault_with_kind_and_name(
        target_root_path,
        VaultKind::Notes,
        None,
        Some(&vault_name),
    )?;
    let vault_root = PathBuf::from(&created.root_path);

    let (restored_files, skipped_system_files) = extract_entries_into_vault(
        storage,
        created.vault_id,
        &vault_root,
        zip_path,
        &entries,
        strip_prefix.as_deref(),
        cancel,
    )?;

    Ok(RestoreArchiveOutcome {
        vault_id: created.vault_id,
        vault_name: created.display_name,
        root_path: vault_root,
        mode: BackupRestoreMode::NewVault,
        restored_files,
        archived_stale_files: 0,
        skipped_system_files,
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

/// Restore a standard ZIP backup into an existing vault.
/// Callers MUST create a `PreRestore` safety backup before invoking this function.
/// Any existing files not present in the archive are safely moved into `.weftleaf/trash/restore-<ts>/`.
pub fn restore_backup_into_existing_vault(
    storage: &LocalVaultStorage,
    vault_id: VaultId,
    zip_path: &Path,
    cancel: &AtomicBool,
) -> Result<RestoreArchiveOutcome, CoreError> {
    let started = Instant::now();
    check_cancel(cancel)?;

    let vault = storage.state_db().get_vault(vault_id)?;
    let entries = read_zip_central_directory(zip_path)?;
    let manifest = read_optional_manifest(zip_path, &entries);
    let strip_prefix = if manifest.is_some() {
        None
    } else {
        detect_common_root_dir(&entries)
    };

    // Collect the exact set of normalized relative paths that will be restored.
    let mut restored_rel_paths: HashSet<String> = HashSet::new();
    for entry in &entries {
        if entry.is_dir || entry.is_symlink {
            continue;
        }
        if let Some(rel) = normalize_zip_entry_rel_path(&entry.name, strip_prefix.as_deref())? {
            restored_rel_paths.insert(rel);
        }
    }

    // Move stale files (currently in vault, absent from backup) into `.weftleaf/trash/restore-<ts>/`.
    let scan = scan_vault_files(
        &vault.root_path,
        Some(vault_id),
        VaultScanScope::AllSyncable,
        cancel,
    )?;
    let trash_batch_dir = vault
        .root_path
        .join(".weftleaf")
        .join("trash")
        .join(format!(
            "restore-{}",
            format_utc_timestamp_compact(now_unix_ms())
        ));
    let mut archived_stale_files = 0u64;

    for existing in &scan.files {
        check_cancel(cancel)?;
        if restored_rel_paths.contains(&existing.relative_path) {
            continue;
        }
        let src_abs = resolve_within_vault(&vault.root_path, &existing.relative_path, false)?;
        if !src_abs.exists() {
            continue;
        }
        let dst_abs = trash_batch_dir.join(&existing.relative_path);
        if let Some(parent) = dst_abs.parent() {
            fs::create_dir_all(parent).map_err(|err| {
                CoreError::new(
                    ErrorCode::PermissionDenied,
                    format!("创建恢复归档目录失败: {err}"),
                )
            })?;
        }
        if fs::rename(&src_abs, &dst_abs).is_err() {
            fs::copy(&src_abs, &dst_abs).map_err(|err| {
                CoreError::new(
                    ErrorCode::PermissionDenied,
                    format!("归档旧文件 `{}` 失败: {err}", existing.relative_path),
                )
            })?;
            let _ = fs::remove_file(&src_abs);
        }
        let _ = storage
            .state_db()
            .mark_source_deleted_by_path(vault_id, &existing.relative_path);
        archived_stale_files += 1;
    }

    let (restored_files, skipped_system_files) = extract_entries_into_vault(
        storage,
        vault_id,
        &vault.root_path,
        zip_path,
        &entries,
        strip_prefix.as_deref(),
        cancel,
    )?;

    Ok(RestoreArchiveOutcome {
        vault_id,
        vault_name: vault.display_name,
        root_path: vault.root_path,
        mode: BackupRestoreMode::OverwriteExisting,
        restored_files,
        archived_stale_files,
        skipped_system_files,
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

fn extract_entries_into_vault(
    storage: &LocalVaultStorage,
    vault_id: VaultId,
    vault_root: &Path,
    zip_path: &Path,
    entries: &[ZipCentralEntry],
    strip_prefix: Option<&str>,
    cancel: &AtomicBool,
) -> Result<(u64, u64), CoreError> {
    let mut zip_file = File::open(zip_path).map_err(|err| {
        CoreError::new(
            ErrorCode::SourceUnreadable,
            format!("无法打开备份压缩包 `{}`: {err}", zip_path.display()),
        )
    })?;
    let mut restored_files = 0u64;
    let mut skipped_system_files = 0u64;
    let mut total_extracted_bytes = 0u64;

    for entry in entries {
        check_cancel(cancel)?;
        if entry.is_dir {
            continue;
        }
        if entry.is_symlink {
            skipped_system_files += 1;
            continue;
        }
        let Some(rel_path) = normalize_zip_entry_rel_path(&entry.name, strip_prefix)? else {
            skipped_system_files += 1;
            continue;
        };
        if entry.uncompressed_size > MAX_SINGLE_ENTRY_BYTES {
            return Err(CoreError::new(
                ErrorCode::TooLarge,
                format!("备份条目 `{rel_path}` 超过单文件 512 MiB 安全上限"),
            ));
        }

        let bytes = read_zip_entry_bytes(&mut zip_file, entry, MAX_SINGLE_ENTRY_BYTES, cancel)?;
        total_extracted_bytes = total_extracted_bytes.saturating_add(bytes.len() as u64);
        if total_extracted_bytes > MAX_TOTAL_RESTORE_BYTES {
            return Err(CoreError::new(
                ErrorCode::TooLarge,
                "备份解压总大小超过 4 GiB 安全上限（疑似 Zip Bomb）",
            ));
        }

        // Validate destination stays inside vault_root and allocate/update source_identity cleanly.
        let target_abs = resolve_within_vault(vault_root, &rel_path, false)?;
        let expected_local_rev = if target_abs.exists() {
            let current_bytes = fs::read(&target_abs).map_err(|err| {
                CoreError::new(
                    ErrorCode::SourceUnreadable,
                    format!("读取已有目标文件 `{rel_path}` 失败: {err}"),
                )
            })?;
            Some(weftleaf_core::SourceRevision::from_bytes(&current_bytes))
        } else {
            None
        };
        let rev = weftleaf_core::SourceRevision::from_bytes(&bytes);
        let identity =
            storage
                .state_db()
                .get_or_create_source_identity(vault_id, &rel_path, Some(&rev))?;
        storage.apply_remote_bytes(
            vault_id,
            identity.source_id,
            &rel_path,
            expected_local_rev.as_ref(),
            &bytes,
            OperationId::new(),
        )?;
        restored_files += 1;
    }

    Ok((restored_files, skipped_system_files))
}

fn read_optional_manifest(
    zip_path: &Path,
    entries: &[ZipCentralEntry],
) -> Option<BackupArchiveManifest> {
    let manifest_entry = entries
        .iter()
        .find(|e| e.name.trim_start_matches('/') == BACKUP_MANIFEST_ENTRY)?;
    let mut file = File::open(zip_path).ok()?;
    let cancel = AtomicBool::new(false);
    let bytes = read_zip_entry_bytes(&mut file, manifest_entry, 4 * 1024 * 1024, &cancel).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn normalize_zip_entry_rel_path(
    raw_name: &str,
    strip_prefix: Option<&str>,
) -> Result<Option<String>, CoreError> {
    let normalized = raw_name.replace('\\', "/");
    let stripped = match strip_prefix {
        Some(prefix) => normalized
            .strip_prefix(prefix)
            .unwrap_or(normalized.as_str()),
        None => normalized.as_str(),
    };
    let trimmed = stripped.trim_start_matches('/');
    if trimmed.is_empty() || trimmed.ends_with('/') {
        return Ok(None);
    }
    if is_ignored_archive_path(trimmed) {
        return Ok(None);
    }
    let validated = validate_relative_path(trimmed, false)?;
    Ok(Some(validated))
}

fn is_ignored_archive_path(rel_path: &str) -> bool {
    if rel_path == BACKUP_MANIFEST_ENTRY {
        return true;
    }
    for segment in rel_path.split('/') {
        let lower = segment.to_ascii_lowercase();
        if segment == "__MACOSX"
            || segment == ".weftleaf"
            || lower == ".ds_store"
            || lower == "thumbs.db"
            || lower == "desktop.ini"
            || segment.starts_with("._")
        {
            return true;
        }
    }
    false
}

fn detect_common_root_dir(entries: &[ZipCentralEntry]) -> Option<String> {
    let mut common: Option<String> = None;
    let mut seen_file = false;
    for entry in entries {
        if entry.is_dir {
            continue;
        }
        let norm = entry.name.replace('\\', "/");
        let trimmed = norm.trim_start_matches('/');
        if trimmed.is_empty() || is_ignored_archive_path(trimmed) {
            continue;
        }
        let (first, _rest) = trimmed.split_once('/')?;
        seen_file = true;
        match &common {
            None => common = Some(format!("{first}/")),
            Some(existing) => {
                if existing.trim_end_matches('/') != first {
                    return None;
                }
            }
        }
    }
    if seen_file { common } else { None }
}

fn should_deflate(rel_path: &str) -> bool {
    let ext = rel_path
        .rsplit('.')
        .next()
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    !matches!(
        ext.as_str(),
        "png"
            | "jpg"
            | "jpeg"
            | "webp"
            | "gif"
            | "zip"
            | "gz"
            | "7z"
            | "rar"
            | "xz"
            | "zst"
            | "mp3"
            | "mp4"
            | "m4a"
            | "mov"
            | "mkv"
            | "webm"
            | "pdf"
            | "woff2"
    )
}

fn sanitize_filename_token(raw: &str, fallback: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for ch in raw.trim().chars() {
        if out.chars().count() >= max_chars {
            break;
        }
        if ch.is_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch);
        } else if ch.is_whitespace() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let cleaned = out.trim_matches('-').to_string();
    if cleaned.is_empty() {
        fallback.to_string()
    } else {
        cleaned
    }
}

fn format_utc_timestamp_compact(unix_ms: i64) -> String {
    let secs = (unix_ms / 1000).max(0) as u64;
    let days = secs / 86_400;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;
    let (year, month, day) = civil_from_days(days as i64);
    format!("{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}")
}

fn civil_from_days(days_since_unix_epoch: i64) -> (i64, u32, u32) {
    // Howard Hinnant's civil-from-days algorithm (UTC, proleptic Gregorian).
    let z = days_since_unix_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    (year, m as u32, d as u32)
}

fn hash_file_blake3(path: &Path) -> Result<(u64, String), CoreError> {
    let mut file = File::open(path).map_err(|err| {
        CoreError::new(
            ErrorCode::SourceUnreadable,
            format!("读取备份文件校验和失败: {err}"),
        )
    })?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; STREAM_BUF_BYTES];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf).map_err(|err| {
            CoreError::new(
                ErrorCode::SourceUnreadable,
                format!("读取备份文件失败: {err}"),
            )
        })?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        hasher.update(&buf[..n]);
    }
    Ok((total, format!("blake3:{}", hasher.finalize().to_hex())))
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), CoreError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(CoreError::new(ErrorCode::Busy, "备份或恢复任务已取消"));
    }
    Ok(())
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

// ── Streaming ZIP64 Writer ───────────────────────────────────────────────────

struct WrittenZipEntry {
    name: Vec<u8>,
    method: u16,
    crc32: u32,
    compressed_size: u64,
    uncompressed_size: u64,
    local_header_offset: u64,
}

struct ZipStreamWriter {
    writer: BufWriter<File>,
    entries: Vec<WrittenZipEntry>,
}

impl ZipStreamWriter {
    fn new(file: File) -> Self {
        Self {
            writer: BufWriter::with_capacity(STREAM_BUF_BYTES, file),
            entries: Vec::new(),
        }
    }

    fn write_bytes_entry(
        &mut self,
        name: &str,
        data: &[u8],
        compress: bool,
    ) -> Result<(), CoreError> {
        let name_bytes = name.as_bytes().to_vec();
        let offset = self.current_offset()?;
        let method = if compress {
            ZIP_METHOD_DEFLATE
        } else {
            ZIP_METHOD_STORE
        };

        let mut crc = Crc::new();
        crc.update(data);
        let crc32 = crc.sum();

        let payload = if compress {
            let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
            enc.write_all(data).map_err(map_zip_io)?;
            enc.finish().map_err(map_zip_io)?
        } else {
            data.to_vec()
        };

        let uncompressed_size = data.len() as u64;
        let compressed_size = payload.len() as u64;
        self.write_local_header(
            &name_bytes,
            method,
            crc32,
            compressed_size,
            uncompressed_size,
        )?;
        self.writer.write_all(&payload).map_err(map_zip_io)?;

        self.entries.push(WrittenZipEntry {
            name: name_bytes,
            method,
            crc32,
            compressed_size,
            uncompressed_size,
            local_header_offset: offset,
        });
        Ok(())
    }

    fn write_file_entry(
        &mut self,
        name: &str,
        abs_path: &Path,
        compress: bool,
        cancel: &AtomicBool,
    ) -> Result<(), CoreError> {
        let name_bytes = name.as_bytes().to_vec();
        let offset = self.current_offset()?;
        let method = if compress {
            ZIP_METHOD_DEFLATE
        } else {
            ZIP_METHOD_STORE
        };

        // Write placeholder local header (with ZIP64 extra field reserved) then patch after streaming.
        let use_zip64 = true;
        self.write_local_header_raw(&name_bytes, method, 0, 0, 0, use_zip64)?;
        let data_start = self.current_offset()?;

        let mut src = BufReader::with_capacity(
            STREAM_BUF_BYTES,
            File::open(abs_path).map_err(|err| {
                CoreError::new(
                    ErrorCode::SourceUnreadable,
                    format!("读取文件 `{}` 失败: {err}", abs_path.display()),
                )
            })?,
        );
        let mut crc = Crc::new();
        let mut uncompressed_size = 0u64;
        let mut buf = vec![0u8; STREAM_BUF_BYTES];

        if compress {
            let mut enc = DeflateEncoder::new(&mut self.writer, Compression::default());
            loop {
                check_cancel(cancel)?;
                let n = src.read(&mut buf).map_err(map_zip_io)?;
                if n == 0 {
                    break;
                }
                crc.update(&buf[..n]);
                uncompressed_size = uncompressed_size.saturating_add(n as u64);
                enc.write_all(&buf[..n]).map_err(map_zip_io)?;
            }
            enc.finish().map_err(map_zip_io)?;
        } else {
            loop {
                check_cancel(cancel)?;
                let n = src.read(&mut buf).map_err(map_zip_io)?;
                if n == 0 {
                    break;
                }
                crc.update(&buf[..n]);
                uncompressed_size = uncompressed_size.saturating_add(n as u64);
                self.writer.write_all(&buf[..n]).map_err(map_zip_io)?;
            }
        }

        let data_end = self.current_offset()?;
        let compressed_size = data_end.saturating_sub(data_start);
        let crc32 = crc.sum();

        // Seek back and patch local header with exact CRC and sizes.
        self.writer.flush().map_err(map_zip_io)?;
        self.writer
            .seek(SeekFrom::Start(offset))
            .map_err(map_zip_io)?;
        self.write_local_header_raw(
            &name_bytes,
            method,
            crc32,
            compressed_size,
            uncompressed_size,
            use_zip64,
        )?;
        self.writer.flush().map_err(map_zip_io)?;
        self.writer
            .seek(SeekFrom::Start(data_end))
            .map_err(map_zip_io)?;

        self.entries.push(WrittenZipEntry {
            name: name_bytes,
            method,
            crc32,
            compressed_size,
            uncompressed_size,
            local_header_offset: offset,
        });
        Ok(())
    }

    fn write_local_header(
        &mut self,
        name: &[u8],
        method: u16,
        crc32: u32,
        compressed_size: u64,
        uncompressed_size: u64,
    ) -> Result<(), CoreError> {
        let use_zip64 = compressed_size >= u32::MAX as u64 || uncompressed_size >= u32::MAX as u64;
        self.write_local_header_raw(
            name,
            method,
            crc32,
            compressed_size,
            uncompressed_size,
            use_zip64,
        )
    }

    fn write_local_header_raw(
        &mut self,
        name: &[u8],
        method: u16,
        crc32: u32,
        compressed_size: u64,
        uncompressed_size: u64,
        use_zip64: bool,
    ) -> Result<(), CoreError> {
        let version_needed: u16 = if use_zip64 { 45 } else { 20 };
        let comp32 = if use_zip64 {
            u32::MAX
        } else {
            compressed_size as u32
        };
        let uncomp32 = if use_zip64 {
            u32::MAX
        } else {
            uncompressed_size as u32
        };
        let extra_len: u16 = if use_zip64 { 20 } else { 0 };

        let mut hdr = Vec::with_capacity(30 + name.len() + extra_len as usize);
        hdr.extend_from_slice(&ZIP_SIG_LOCAL_HEADER.to_le_bytes());
        hdr.extend_from_slice(&version_needed.to_le_bytes());
        hdr.extend_from_slice(&ZIP_FLAG_UTF8.to_le_bytes());
        hdr.extend_from_slice(&method.to_le_bytes());
        hdr.extend_from_slice(&0u16.to_le_bytes()); // mod time
        hdr.extend_from_slice(&0x0021u16.to_le_bytes()); // mod date (1980-01-01)
        hdr.extend_from_slice(&crc32.to_le_bytes());
        hdr.extend_from_slice(&comp32.to_le_bytes());
        hdr.extend_from_slice(&uncomp32.to_le_bytes());
        hdr.extend_from_slice(&(name.len() as u16).to_le_bytes());
        hdr.extend_from_slice(&extra_len.to_le_bytes());
        hdr.extend_from_slice(name);
        if use_zip64 {
            hdr.extend_from_slice(&ZIP_EXTRA_ZIP64.to_le_bytes());
            hdr.extend_from_slice(&16u16.to_le_bytes());
            hdr.extend_from_slice(&uncompressed_size.to_le_bytes());
            hdr.extend_from_slice(&compressed_size.to_le_bytes());
        }
        self.writer.write_all(&hdr).map_err(map_zip_io)?;
        Ok(())
    }

    fn finish(mut self) -> Result<(), CoreError> {
        let cd_offset = self.current_offset()?;
        for entry in &self.entries {
            let need_zip64 = entry.compressed_size >= u32::MAX as u64
                || entry.uncompressed_size >= u32::MAX as u64
                || entry.local_header_offset >= u32::MAX as u64;
            let version_needed: u16 = if need_zip64 { 45 } else { 20 };
            let comp32 = if entry.compressed_size >= u32::MAX as u64 {
                u32::MAX
            } else {
                entry.compressed_size as u32
            };
            let uncomp32 = if entry.uncompressed_size >= u32::MAX as u64 {
                u32::MAX
            } else {
                entry.uncompressed_size as u32
            };
            let offset32 = if entry.local_header_offset >= u32::MAX as u64 {
                u32::MAX
            } else {
                entry.local_header_offset as u32
            };

            let mut extra = Vec::new();
            if need_zip64 {
                let mut z64 = Vec::new();
                if entry.uncompressed_size >= u32::MAX as u64 {
                    z64.extend_from_slice(&entry.uncompressed_size.to_le_bytes());
                }
                if entry.compressed_size >= u32::MAX as u64 {
                    z64.extend_from_slice(&entry.compressed_size.to_le_bytes());
                }
                if entry.local_header_offset >= u32::MAX as u64 {
                    z64.extend_from_slice(&entry.local_header_offset.to_le_bytes());
                }
                extra.extend_from_slice(&ZIP_EXTRA_ZIP64.to_le_bytes());
                extra.extend_from_slice(&(z64.len() as u16).to_le_bytes());
                extra.extend_from_slice(&z64);
            }

            let mut rec = Vec::with_capacity(46 + entry.name.len() + extra.len());
            rec.extend_from_slice(&ZIP_SIG_CENTRAL_HEADER.to_le_bytes());
            rec.extend_from_slice(&45u16.to_le_bytes()); // version made by
            rec.extend_from_slice(&version_needed.to_le_bytes());
            rec.extend_from_slice(&ZIP_FLAG_UTF8.to_le_bytes());
            rec.extend_from_slice(&entry.method.to_le_bytes());
            rec.extend_from_slice(&0u16.to_le_bytes());
            rec.extend_from_slice(&0x0021u16.to_le_bytes());
            rec.extend_from_slice(&entry.crc32.to_le_bytes());
            rec.extend_from_slice(&comp32.to_le_bytes());
            rec.extend_from_slice(&uncomp32.to_le_bytes());
            rec.extend_from_slice(&(entry.name.len() as u16).to_le_bytes());
            rec.extend_from_slice(&(extra.len() as u16).to_le_bytes());
            rec.extend_from_slice(&0u16.to_le_bytes()); // comment len
            rec.extend_from_slice(&0u16.to_le_bytes()); // disk number start
            rec.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
            rec.extend_from_slice(&0u32.to_le_bytes()); // external attrs
            rec.extend_from_slice(&offset32.to_le_bytes());
            rec.extend_from_slice(&entry.name);
            rec.extend_from_slice(&extra);
            self.writer.write_all(&rec).map_err(map_zip_io)?;
        }

        let cd_end = self.current_offset()?;
        let cd_size = cd_end.saturating_sub(cd_offset);
        let entry_count = self.entries.len() as u64;
        let need_zip64_eocd = entry_count >= u16::MAX as u64
            || cd_size >= u32::MAX as u64
            || cd_offset >= u32::MAX as u64;

        if need_zip64_eocd {
            let zip64_eocd_offset = self.current_offset()?;
            let mut z64_eocd = Vec::with_capacity(56);
            z64_eocd.extend_from_slice(&ZIP_SIG_ZIP64_EOCD.to_le_bytes());
            z64_eocd.extend_from_slice(&44u64.to_le_bytes());
            z64_eocd.extend_from_slice(&45u16.to_le_bytes());
            z64_eocd.extend_from_slice(&45u16.to_le_bytes());
            z64_eocd.extend_from_slice(&0u32.to_le_bytes());
            z64_eocd.extend_from_slice(&0u32.to_le_bytes());
            z64_eocd.extend_from_slice(&entry_count.to_le_bytes());
            z64_eocd.extend_from_slice(&entry_count.to_le_bytes());
            z64_eocd.extend_from_slice(&cd_size.to_le_bytes());
            z64_eocd.extend_from_slice(&cd_offset.to_le_bytes());
            self.writer.write_all(&z64_eocd).map_err(map_zip_io)?;

            let mut locator = Vec::with_capacity(20);
            locator.extend_from_slice(&ZIP_SIG_ZIP64_LOCATOR.to_le_bytes());
            locator.extend_from_slice(&0u32.to_le_bytes());
            locator.extend_from_slice(&zip64_eocd_offset.to_le_bytes());
            locator.extend_from_slice(&1u32.to_le_bytes());
            self.writer.write_all(&locator).map_err(map_zip_io)?;
        }

        let count16 = if entry_count >= u16::MAX as u64 {
            u16::MAX
        } else {
            entry_count as u16
        };
        let cd_size32 = if cd_size >= u32::MAX as u64 {
            u32::MAX
        } else {
            cd_size as u32
        };
        let cd_offset32 = if cd_offset >= u32::MAX as u64 {
            u32::MAX
        } else {
            cd_offset as u32
        };

        let mut eocd = Vec::with_capacity(22);
        eocd.extend_from_slice(&ZIP_SIG_EOCD.to_le_bytes());
        eocd.extend_from_slice(&0u16.to_le_bytes());
        eocd.extend_from_slice(&0u16.to_le_bytes());
        eocd.extend_from_slice(&count16.to_le_bytes());
        eocd.extend_from_slice(&count16.to_le_bytes());
        eocd.extend_from_slice(&cd_size32.to_le_bytes());
        eocd.extend_from_slice(&cd_offset32.to_le_bytes());
        eocd.extend_from_slice(&0u16.to_le_bytes());
        self.writer.write_all(&eocd).map_err(map_zip_io)?;
        self.writer.flush().map_err(map_zip_io)?;
        self.writer.get_ref().sync_all().map_err(map_zip_io)?;
        Ok(())
    }

    fn current_offset(&mut self) -> Result<u64, CoreError> {
        self.writer.flush().map_err(map_zip_io)?;
        self.writer.stream_position().map_err(map_zip_io)
    }
}

// ── Streaming ZIP64 Reader ───────────────────────────────────────────────────

#[derive(Debug, Clone)]
struct ZipCentralEntry {
    name: String,
    method: u16,
    crc32: u32,
    compressed_size: u64,
    uncompressed_size: u64,
    local_header_offset: u64,
    is_dir: bool,
    is_symlink: bool,
}

fn read_zip_central_directory(zip_path: &Path) -> Result<Vec<ZipCentralEntry>, CoreError> {
    let mut file = File::open(zip_path).map_err(|err| {
        CoreError::new(
            ErrorCode::SourceUnreadable,
            format!("无法打开 ZIP 文件 `{}`: {err}", zip_path.display()),
        )
    })?;
    let file_len = file.metadata().map_err(map_zip_io)?.len();
    if file_len < 22 {
        return Err(CoreError::new(
            ErrorCode::InvalidPath,
            "文件不是有效的 ZIP 归档（长度不足）",
        ));
    }

    let tail_len = file_len.min(65_557) as usize;
    let tail_start = file_len - tail_len as u64;
    file.seek(SeekFrom::Start(tail_start)).map_err(map_zip_io)?;
    let mut tail = vec![0u8; tail_len];
    file.read_exact(&mut tail).map_err(map_zip_io)?;

    let eocd_rel = (0..=tail_len.saturating_sub(22))
        .rev()
        .find(|&pos| read_u32_le(&tail, pos) == Some(ZIP_SIG_EOCD))
        .ok_or_else(|| CoreError::new(ErrorCode::InvalidPath, "无效的 ZIP 归档（未找到 EOCD）"))?;
    let eocd_abs = tail_start + eocd_rel as u64;

    let mut entry_count = read_u16_le(&tail, eocd_rel + 10).unwrap_or(0) as u64;
    let mut cd_size = read_u32_le(&tail, eocd_rel + 12).unwrap_or(0) as u64;
    let mut cd_offset = read_u32_le(&tail, eocd_rel + 16).unwrap_or(0) as u64;

    // Check ZIP64 EOCD locator immediately preceding EOCD.
    if eocd_abs >= 20 {
        let mut loc = [0u8; 20];
        file.seek(SeekFrom::Start(eocd_abs - 20))
            .map_err(map_zip_io)?;
        file.read_exact(&mut loc).map_err(map_zip_io)?;
        if read_u32_le(&loc, 0) == Some(ZIP_SIG_ZIP64_LOCATOR) {
            let z64_offset = read_u64_le(&loc, 8).unwrap_or(0);
            if z64_offset + 56 <= file_len {
                let mut z64 = [0u8; 56];
                file.seek(SeekFrom::Start(z64_offset)).map_err(map_zip_io)?;
                file.read_exact(&mut z64).map_err(map_zip_io)?;
                if read_u32_le(&z64, 0) == Some(ZIP_SIG_ZIP64_EOCD) {
                    entry_count = read_u64_le(&z64, 32).unwrap_or(entry_count);
                    cd_size = read_u64_le(&z64, 40).unwrap_or(cd_size);
                    cd_offset = read_u64_le(&z64, 48).unwrap_or(cd_offset);
                }
            }
        }
    }

    if entry_count as usize > MAX_ZIP_ENTRIES {
        return Err(CoreError::new(
            ErrorCode::TooLarge,
            format!("ZIP 归档包含超过 {MAX_ZIP_ENTRIES} 个条目，已拒绝解压"),
        ));
    }
    if cd_offset.saturating_add(cd_size) > file_len {
        return Err(CoreError::new(
            ErrorCode::InvalidPath,
            "ZIP 中央目录偏移越界，归档可能已损坏",
        ));
    }

    file.seek(SeekFrom::Start(cd_offset)).map_err(map_zip_io)?;
    let mut cd_buf = vec![0u8; cd_size as usize];
    file.read_exact(&mut cd_buf).map_err(map_zip_io)?;

    let mut pos = 0usize;
    let mut entries = Vec::with_capacity(entry_count as usize);
    while pos + 46 <= cd_buf.len() && entries.len() < entry_count as usize {
        if read_u32_le(&cd_buf, pos) != Some(ZIP_SIG_CENTRAL_HEADER) {
            return Err(CoreError::new(
                ErrorCode::InvalidPath,
                "ZIP 中央目录签名损坏",
            ));
        }
        let version_made_by = read_u16_le(&cd_buf, pos + 4).unwrap_or(0);
        let flags = read_u16_le(&cd_buf, pos + 8).unwrap_or(0);
        if (flags & 0x0001) != 0 {
            return Err(CoreError::new(
                ErrorCode::UnsupportedEncoding,
                "暂不支持恢复加密的 ZIP 归档",
            ));
        }
        let method = read_u16_le(&cd_buf, pos + 10).unwrap_or(0);
        let crc32 = read_u32_le(&cd_buf, pos + 16).unwrap_or(0);
        let mut compressed_size = read_u32_le(&cd_buf, pos + 20).unwrap_or(0) as u64;
        let mut uncompressed_size = read_u32_le(&cd_buf, pos + 24).unwrap_or(0) as u64;
        let name_len = read_u16_le(&cd_buf, pos + 28).unwrap_or(0) as usize;
        let extra_len = read_u16_le(&cd_buf, pos + 30).unwrap_or(0) as usize;
        let comment_len = read_u16_le(&cd_buf, pos + 32).unwrap_or(0) as usize;
        let ext_attrs = read_u32_le(&cd_buf, pos + 38).unwrap_or(0);
        let mut local_header_offset = read_u32_le(&cd_buf, pos + 42).unwrap_or(0) as u64;

        let next_pos = pos + 46 + name_len + extra_len + comment_len;
        if next_pos > cd_buf.len() {
            return Err(CoreError::new(
                ErrorCode::InvalidPath,
                "ZIP 中央目录记录截断",
            ));
        }

        let name_slice = &cd_buf[pos + 46..pos + 46 + name_len];
        let name = String::from_utf8_lossy(name_slice).into_owned();
        let extra_slice = &cd_buf[pos + 46 + name_len..pos + 46 + name_len + extra_len];
        parse_zip64_extra(
            extra_slice,
            &mut uncompressed_size,
            &mut compressed_size,
            &mut local_header_offset,
        );

        let is_unix = (version_made_by >> 8) == 3;
        let unix_mode = (ext_attrs >> 16) as u16;
        let is_symlink = is_unix && (unix_mode & 0o170000) == 0o120000;
        let is_dir = name.ends_with('/') || (is_unix && (unix_mode & 0o170000) == 0o040000);

        entries.push(ZipCentralEntry {
            name,
            method,
            crc32,
            compressed_size,
            uncompressed_size,
            local_header_offset,
            is_dir,
            is_symlink,
        });
        pos = next_pos;
    }

    Ok(entries)
}

fn read_zip_entry_bytes(
    file: &mut File,
    entry: &ZipCentralEntry,
    max_bytes: u64,
    cancel: &AtomicBool,
) -> Result<Vec<u8>, CoreError> {
    file.seek(SeekFrom::Start(entry.local_header_offset))
        .map_err(map_zip_io)?;
    let mut local_hdr = [0u8; 30];
    file.read_exact(&mut local_hdr).map_err(map_zip_io)?;
    if read_u32_le(&local_hdr, 0) != Some(ZIP_SIG_LOCAL_HEADER) {
        return Err(CoreError::new(
            ErrorCode::InvalidPath,
            format!("ZIP 本地头签名损坏: {}", entry.name),
        ));
    }
    let name_len = read_u16_le(&local_hdr, 26).unwrap_or(0) as u64;
    let extra_len = read_u16_le(&local_hdr, 28).unwrap_or(0) as u64;
    let data_offset = entry.local_header_offset + 30 + name_len + extra_len;
    file.seek(SeekFrom::Start(data_offset))
        .map_err(map_zip_io)?;

    let limited = file.take(entry.compressed_size);
    let mut out = Vec::with_capacity(entry.uncompressed_size.min(1024 * 1024) as usize);
    let mut crc = Crc::new();
    let mut buf = vec![0u8; STREAM_BUF_BYTES];

    match entry.method {
        ZIP_METHOD_STORE => {
            let mut reader = limited;
            loop {
                check_cancel(cancel)?;
                let n = reader.read(&mut buf).map_err(map_zip_io)?;
                if n == 0 {
                    break;
                }
                if (out.len() as u64).saturating_add(n as u64) > max_bytes {
                    return Err(CoreError::new(
                        ErrorCode::TooLarge,
                        format!("ZIP 条目 `{}` 解压超出安全限制", entry.name),
                    ));
                }
                crc.update(&buf[..n]);
                out.extend_from_slice(&buf[..n]);
            }
        }
        ZIP_METHOD_DEFLATE => {
            let mut dec = DeflateDecoder::new(limited);
            loop {
                check_cancel(cancel)?;
                let n = dec.read(&mut buf).map_err(map_zip_io)?;
                if n == 0 {
                    break;
                }
                if (out.len() as u64).saturating_add(n as u64) > max_bytes {
                    return Err(CoreError::new(
                        ErrorCode::TooLarge,
                        format!("ZIP 条目 `{}` 解压超出安全限制", entry.name),
                    ));
                }
                crc.update(&buf[..n]);
                out.extend_from_slice(&buf[..n]);
            }
        }
        other => {
            return Err(CoreError::new(
                ErrorCode::UnsupportedEncoding,
                format!("ZIP 条目 `{}` 使用了不支持的压缩方式 ({other})", entry.name),
            ));
        }
    }

    if crc.sum() != entry.crc32 {
        return Err(CoreError::new(
            ErrorCode::InvalidPath,
            format!("ZIP 条目 `{}` CRC32 校验失败，归档可能已损坏", entry.name),
        ));
    }

    Ok(out)
}

fn parse_zip64_extra(
    extra: &[u8],
    uncompressed_size: &mut u64,
    compressed_size: &mut u64,
    local_header_offset: &mut u64,
) {
    let mut pos = 0usize;
    while pos + 4 <= extra.len() {
        let header_id = read_u16_le(extra, pos).unwrap_or(0);
        let data_size = read_u16_le(extra, pos + 2).unwrap_or(0) as usize;
        pos += 4;
        if pos + data_size > extra.len() {
            break;
        }
        if header_id == ZIP_EXTRA_ZIP64 {
            let mut zpos = pos;
            if *uncompressed_size == u32::MAX as u64 && zpos + 8 <= pos + data_size {
                if let Some(v) = read_u64_le(extra, zpos) {
                    *uncompressed_size = v;
                }
                zpos += 8;
            }
            if *compressed_size == u32::MAX as u64 && zpos + 8 <= pos + data_size {
                if let Some(v) = read_u64_le(extra, zpos) {
                    *compressed_size = v;
                }
                zpos += 8;
            }
            if *local_header_offset == u32::MAX as u64
                && zpos + 8 <= pos + data_size
                && let Some(v) = read_u64_le(extra, zpos)
            {
                *local_header_offset = v;
            }
            break;
        }
        pos += data_size;
    }
}

fn read_u16_le(buf: &[u8], offset: usize) -> Option<u16> {
    let bytes: [u8; 2] = buf.get(offset..offset + 2)?.try_into().ok()?;
    Some(u16::from_le_bytes(bytes))
}

fn read_u32_le(buf: &[u8], offset: usize) -> Option<u32> {
    let bytes: [u8; 4] = buf.get(offset..offset + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(bytes))
}

fn read_u64_le(buf: &[u8], offset: usize) -> Option<u64> {
    let bytes: [u8; 8] = buf.get(offset..offset + 8)?.try_into().ok()?;
    Some(u64::from_le_bytes(bytes))
}

fn map_zip_io(err: io::Error) -> CoreError {
    CoreError::new(
        ErrorCode::SourceUnreadable,
        format!("ZIP 归档读写失败: {err}"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn export_and_restore_preserves_bom_crlf_unicode_and_archives_stale_files() {
        let dir = tempdir().unwrap();
        let state_db = dir.path().join("state.sqlite");
        let config = dir.path().join("config.toml");
        let storage = LocalVaultStorage::open(&state_db, config).unwrap();

        let vault_root = dir.path().join("vault-src");
        fs::create_dir_all(&vault_root).unwrap();
        let created = storage
            .open_vault_with_kind_and_name(&vault_root, VaultKind::Notes, None, Some("中文笔记库"))
            .unwrap();

        let note_bytes = b"\xEF\xBB\xBF# \xE6\xA0\x87\xE9\xA2\x98\r\nLine 2\r\n";
        fs::create_dir_all(vault_root.join("目录")).unwrap();
        fs::write(vault_root.join("目录/测试笔记.md"), note_bytes).unwrap();
        let img_bytes = vec![0x89, 0x50, 0x4E, 0x47, 1, 2, 3, 4];
        fs::write(vault_root.join("cover.png"), &img_bytes).unwrap();

        let zip_path = dir.path().join("backups/test.zip");
        let cancel = AtomicBool::new(false);
        let rec = export_vault_backup_zip(
            &storage,
            &ExportBackupParams {
                vault_id: created.vault_id,
                output_zip_path: &zip_path,
                include_attachments: true,
                trigger: BackupTriggerKind::Manual,
                location: BackupLocation::Local,
            },
            &cancel,
        )
        .unwrap();
        assert_eq!(rec.markdown_count, 1);
        assert_eq!(rec.attachment_count, 1);
        assert!(zip_path.exists());

        // Restore as new vault
        let restored_root = dir.path().join("vault-restored");
        let new_out = restore_backup_as_new_vault(
            &storage,
            &zip_path,
            &restored_root,
            Some("恢复副本"),
            &cancel,
        )
        .unwrap();
        assert_eq!(new_out.restored_files, 2);
        assert_eq!(
            fs::read(restored_root.join("目录/测试笔记.md")).unwrap(),
            note_bytes
        );
        assert_eq!(
            fs::read(restored_root.join("cover.png")).unwrap(),
            img_bytes
        );

        // Mutate original vault and overwrite-restore: stale file must be moved to .weftleaf/trash/
        fs::write(vault_root.join("目录/测试笔记.md"), b"changed").unwrap();
        fs::write(vault_root.join("extra-new.md"), b"keep in trash").unwrap();

        let overwrite_out =
            restore_backup_into_existing_vault(&storage, created.vault_id, &zip_path, &cancel)
                .unwrap();
        assert_eq!(overwrite_out.restored_files, 2);
        assert_eq!(overwrite_out.archived_stale_files, 1);
        assert_eq!(
            fs::read(vault_root.join("目录/测试笔记.md")).unwrap(),
            note_bytes
        );
        assert!(!vault_root.join("extra-new.md").exists());
        let trash_dir = vault_root.join(".weftleaf/trash");
        let mut found_trashed = false;
        for entry in fs::read_dir(trash_dir).unwrap() {
            let p = entry.unwrap().path().join("extra-new.md");
            if p.exists() {
                assert_eq!(fs::read(p).unwrap(), b"keep in trash");
                found_trashed = true;
            }
        }
        assert!(
            found_trashed,
            "stale file must be preserved in .weftleaf/trash"
        );
    }

    #[test]
    fn export_rejects_output_inside_vault_directory() {
        let dir = tempdir().unwrap();
        let storage =
            LocalVaultStorage::open(&dir.path().join("state.sqlite"), dir.path().join("c.toml"))
                .unwrap();
        let vault_root = dir.path().join("my-vault");
        fs::create_dir_all(&vault_root).unwrap();
        let created = storage
            .open_vault_with_kind_and_name(&vault_root, VaultKind::Notes, None, None)
            .unwrap();
        let bad_out = vault_root.join("sub/bad.zip");
        let err = export_vault_backup_zip(
            &storage,
            &ExportBackupParams {
                vault_id: created.vault_id,
                output_zip_path: &bad_out,
                include_attachments: true,
                trigger: BackupTriggerKind::Manual,
                location: BackupLocation::Local,
            },
            &AtomicBool::new(false),
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidPath);
    }
}

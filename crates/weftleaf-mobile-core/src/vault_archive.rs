//! Standard ZIP export & local ZIP/directory import for sandbox vaults (ANDROID_SPEC §06 M4).
//!
//! Sole-writer invariants (AGENTS.md):
//! - All reads/writes to sandbox Vault files, `state.sqlite`, `sync_outbox`, and FTS5 `index.sqlite`
//!   stay strictly inside Rust `weftleaf-mobile-core`.
//! - Only file path handles and `MobileCancelToken` cross UniFFI (never giant `ByteArray` payloads).
//! - Preserves exact raw bytes (UTF-8 BOM, LF/CRLF, binary attachments) without re-encoding.
//! - Protects against Zip Slip, Zip Bomb, symlinks, and OS/metadata junk (`__MACOSX`, `.weftleaf/`).

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use flate2::{Compression, Crc};
use uuid::Uuid;
use weftleaf_core::{
    CreateVaultRequest, MemoryScope, SourceRevision, VAULT_MANIFEST_FILE, VAULT_MARKER_DIR,
    VaultId, VaultIndexPort, VaultKind, VaultManifest, VaultStoragePort,
    validate_vault_kind_and_scope,
};
use weftleaf_storage::path_security::{validate_relative_path, validate_vault_name};
use weftleaf_storage::safe_replace::sync_parent_dir;
use weftleaf_storage::{
    LocalVaultIndex, LocalVaultStorage, VaultFileKind, VaultScanScope, classify_vault_file_kind,
    scan_vault_files,
};

use crate::error::MobileError;
use crate::layout::SandboxLayout;
use crate::memory_view::ensure_notes_vault_writable;
use crate::sync::MobileSyncCoordinator;
use crate::types::{MemoryScopeDto, VaultKindDto};

const STREAM_BUF_BYTES: usize = 64 * 1024;
const MAX_ZIP_ENTRIES: usize = 50_000;
const MAX_SINGLE_ENTRY_BYTES: u64 = 256 * 1024 * 1024; // 256 MiB per file
const MAX_TOTAL_IMPORT_BYTES: u64 = 2 * 1024 * 1024 * 1024; // 2 GiB per import

const ZIP_SIG_LOCAL_HEADER: u32 = 0x0403_4b50;
const ZIP_SIG_CENTRAL_HEADER: u32 = 0x0201_4b50;
const ZIP_SIG_EOCD: u32 = 0x0605_4b50;
const ZIP_SIG_ZIP64_EOCD: u32 = 0x0606_4b50;
const ZIP_SIG_ZIP64_LOCATOR: u32 = 0x0706_4b50;
const ZIP_FLAG_UTF8: u16 = 0x0800;
const ZIP_METHOD_STORE: u16 = 0;
const ZIP_METHOD_DEFLATE: u16 = 8;
const ZIP_EXTRA_ZIP64: u16 = 0x0001;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, uniffi::Enum)]
pub enum ImportConflictPolicyDto {
    #[default]
    AutoRename,
    SkipExisting,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ExportVaultZipInput {
    pub vault_id: String,
    pub output_zip_path: String,
    #[uniffi(default = true)]
    pub include_attachments: bool,
    #[uniffi(default = true)]
    pub include_cached_remote_attachments: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ExportVaultZipResult {
    pub vault_id: String,
    pub vault_name: String,
    pub output_zip_path: String,
    pub exported_markdown_count: u64,
    pub exported_canvas_count: u64,
    pub exported_attachment_count: u64,
    pub included_cached_remote_count: u64,
    pub skipped_remote_only_count: u64,
    pub total_uncompressed_bytes: u64,
    pub archive_size_bytes: u64,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ImportVaultZipInput {
    pub source_zip_path: String,
    #[uniffi(default = None)]
    pub target_vault_id: Option<String>,
    #[uniffi(default = None)]
    pub new_vault_name: Option<String>,
    #[uniffi(default = None)]
    pub target_subfolder: Option<String>,
    #[uniffi(default = None)]
    pub conflict_policy: Option<ImportConflictPolicyDto>,
    #[uniffi(default = true)]
    pub strip_common_root_dir: bool,
    #[uniffi(default = None)]
    pub import_as_memory_scope: Option<MemoryScopeDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ImportVaultDirectoryInput {
    pub source_dir_path: String,
    #[uniffi(default = None)]
    pub target_vault_id: Option<String>,
    #[uniffi(default = None)]
    pub new_vault_name: Option<String>,
    #[uniffi(default = None)]
    pub target_subfolder: Option<String>,
    #[uniffi(default = None)]
    pub conflict_policy: Option<ImportConflictPolicyDto>,
    #[uniffi(default = None)]
    pub import_as_memory_scope: Option<MemoryScopeDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ImportVaultResult {
    pub vault_id: String,
    pub vault_name: String,
    pub vault_kind: VaultKindDto,
    pub created_new_vault: bool,
    pub imported_markdown_count: u64,
    pub imported_canvas_count: u64,
    pub imported_attachment_count: u64,
    pub renamed_conflict_count: u64,
    pub skipped_existing_count: u64,
    pub skipped_system_count: u64,
    pub total_imported_bytes: u64,
    pub indexed_sources: u64,
    pub elapsed_ms: u64,
}

// ── Export Vault to Standard ZIP ─────────────────────────────────────────────

pub(crate) fn execute_export_vault_to_zip(
    storage: &LocalVaultStorage,
    layout: &SandboxLayout,
    vault_id: VaultId,
    req: &ExportVaultZipInput,
    cancel: &AtomicBool,
) -> Result<ExportVaultZipResult, MobileError> {
    let started = Instant::now();
    check_cancel(cancel)?;

    let out_raw = req.output_zip_path.trim();
    if out_raw.is_empty() {
        return Err(MobileError::invalid_input("导出 ZIP 目标路径不能为空"));
    }
    let output_path = PathBuf::from(out_raw);
    let output_parent = output_path
        .parent()
        .ok_or_else(|| MobileError::invalid_input("导出 ZIP 路径缺少父目录"))?;
    fs::create_dir_all(output_parent)
        .map_err(|err| MobileError::permission_denied(format!("无法创建导出目标目录: {err}")))?;

    let vault = storage.state_db().get_vault(vault_id)?;
    let vault_root = PathBuf::from(&vault.root_path);
    let scan_scope = if req.include_attachments {
        VaultScanScope::AllSyncable
    } else {
        VaultScanScope::MarkdownOnly
    };
    let scan = scan_vault_files(&vault_root, Some(vault_id), scan_scope, cancel)?;
    if scan.cancelled {
        return Err(MobileError::cancelled("导出 ZIP 已取消"));
    }
    if let Some(err) = scan.traversal_error {
        return Err(MobileError::from(err));
    }

    let tmp_name = format!(".weftleaf-export-{}.zip.tmp", Uuid::new_v4());
    let tmp_path = output_parent.join(tmp_name);
    let tmp_file = OpenOptions::new()
        .write(true)
        .read(true)
        .create_new(true)
        .open(&tmp_path)
        .map_err(|err| MobileError::permission_denied(format!("创建临时 ZIP 文件失败: {err}")))?;

    let write_res = (|| -> Result<ExportStats, MobileError> {
        let mut writer = StreamingZipWriter::new(tmp_file);
        let mut exported_paths = HashSet::with_capacity(scan.files.len());
        let mut stats = ExportStats::default();

        for item in &scan.files {
            check_cancel(cancel)?;
            let abs = vault_root.join(&item.relative_path);
            let meta = match fs::symlink_metadata(&abs) {
                Ok(m) => m,
                Err(_) => continue,
            };
            if meta.file_type().is_symlink() || !meta.is_file() {
                continue;
            }
            let written_uncompressed =
                writer.write_file_entry(&item.relative_path, &abs, item.modified_at_ms, cancel)?;
            exported_paths.insert(item.relative_path.to_lowercase());
            stats.total_uncompressed_bytes = stats
                .total_uncompressed_bytes
                .saturating_add(written_uncompressed);
            match item.kind {
                VaultFileKind::Markdown => stats.markdown_count += 1,
                VaultFileKind::Canvas => stats.canvas_count += 1,
                VaultFileKind::Attachment => stats.attachment_count += 1,
            }
        }

        // Check lazy/remote attachments from sync_objects (never downloads over network!).
        if req.include_attachments
            && let Ok(sync_objects) = storage.state_db().list_sync_objects(vault_id)
        {
            for obj in sync_objects {
                check_cancel(cancel)?;
                if obj.base_deleted || obj.materialized_state != "metadata_only" {
                    continue;
                }
                let Some(rel_path) = obj.base_path.as_deref() else {
                    continue;
                };
                if exported_paths.contains(&rel_path.to_lowercase()) {
                    continue;
                }
                let kind = classify_vault_file_kind(rel_path);
                if req.include_cached_remote_attachments
                    && let Some(ref blob_id) = obj.base_blob_id
                {
                    let safe_name = blob_id.replace(':', "_");
                    let cache_path = layout.blobs_dir.join(vault_id.to_string()).join(safe_name);
                    if cache_path.is_file() {
                        let written = writer.write_file_entry(
                            rel_path,
                            &cache_path,
                            Some(obj.updated_at_ms),
                            cancel,
                        )?;
                        exported_paths.insert(rel_path.to_lowercase());
                        stats.total_uncompressed_bytes =
                            stats.total_uncompressed_bytes.saturating_add(written);
                        stats.included_cached_remote_count += 1;
                        match kind {
                            VaultFileKind::Markdown => stats.markdown_count += 1,
                            VaultFileKind::Canvas => stats.canvas_count += 1,
                            VaultFileKind::Attachment => stats.attachment_count += 1,
                        }
                        continue;
                    }
                }
                stats.skipped_remote_only_count += 1;
            }
        }

        let archive_size = writer.finish()?;
        stats.archive_size_bytes = archive_size;
        Ok(stats)
    })();

    let stats = match write_res {
        Ok(s) => s,
        Err(err) => {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }
    };

    if output_path.exists() {
        let _ = fs::remove_file(&output_path);
    }
    fs::rename(&tmp_path, &output_path).map_err(|err| {
        let _ = fs::remove_file(&tmp_path);
        MobileError::permission_denied(format!("写入最终导出 ZIP 失败: {err}"))
    })?;
    let _ = sync_parent_dir(&output_path);

    Ok(ExportVaultZipResult {
        vault_id: vault_id.to_string(),
        vault_name: vault.display_name,
        output_zip_path: output_path.to_string_lossy().into_owned(),
        exported_markdown_count: stats.markdown_count,
        exported_canvas_count: stats.canvas_count,
        exported_attachment_count: stats.attachment_count,
        included_cached_remote_count: stats.included_cached_remote_count,
        skipped_remote_only_count: stats.skipped_remote_only_count,
        total_uncompressed_bytes: stats.total_uncompressed_bytes,
        archive_size_bytes: stats.archive_size_bytes,
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

#[derive(Default)]
struct ExportStats {
    markdown_count: u64,
    canvas_count: u64,
    attachment_count: u64,
    included_cached_remote_count: u64,
    skipped_remote_only_count: u64,
    total_uncompressed_bytes: u64,
    archive_size_bytes: u64,
}

// ── Import Vault from Standard ZIP ───────────────────────────────────────────

pub(crate) fn execute_import_vault_from_zip(
    storage: &LocalVaultStorage,
    index: &LocalVaultIndex,
    sync: &MobileSyncCoordinator,
    layout: &SandboxLayout,
    req: &ImportVaultZipInput,
    cancel: &AtomicBool,
) -> Result<ImportVaultResult, MobileError> {
    let started = Instant::now();
    check_cancel(cancel)?;

    let src_raw = req.source_zip_path.trim();
    if src_raw.is_empty() {
        return Err(MobileError::invalid_input("待导入 ZIP 路径不能为空"));
    }
    let src_path = PathBuf::from(src_raw);
    let src_meta =
        fs::symlink_metadata(&src_path).map_err(|err| MobileError::SourceUnreadable {
            detail: format!("无法访问待导入 ZIP 文件 `{src_raw}`: {err}"),
        })?;
    if src_meta.file_type().is_symlink() || !src_meta.is_file() {
        return Err(MobileError::invalid_input(
            "待导入源必须是普通本地 ZIP 文件，不支持符号链接或目录",
        ));
    }

    let mut file = File::open(&src_path).map_err(|err| MobileError::SourceUnreadable {
        detail: format!("打开 ZIP 文件失败: {err}"),
    })?;
    let cd_entries = parse_zip_central_directory(&mut file)?;
    if cd_entries.len() > MAX_ZIP_ENTRIES {
        return Err(MobileError::TooLarge {
            detail: format!(
                "ZIP 条目数（{}）超过安全上限（{MAX_ZIP_ENTRIES}）",
                cd_entries.len()
            ),
        });
    }

    // Separate user files from system/OS/metadata entries, rejecting Zip Slip upfront.
    let mut skipped_system_count = 0u64;
    let mut manifest_entry: Option<&ZipCentralEntry> = None;
    let mut user_entries: Vec<(String, &ZipCentralEntry)> = Vec::new();
    let mut declared_total_bytes = 0u64;

    for entry in &cd_entries {
        check_cancel(cancel)?;
        if entry.is_symlink() {
            skipped_system_count += 1;
            continue;
        }
        let normalized = entry.name.replace('\\', "/");
        if normalized.ends_with('/') {
            continue;
        }
        let cleaned = normalized.trim_start_matches("./");
        if cleaned.is_empty() {
            continue;
        }
        if is_ignored_archive_path(cleaned) {
            if manifest_entry.is_none() && is_vault_manifest_path(cleaned) {
                manifest_entry = Some(entry);
            }
            skipped_system_count += 1;
            continue;
        }
        validate_archive_relative_path(cleaned)?;
        if entry.uncompressed_size > MAX_SINGLE_ENTRY_BYTES {
            return Err(MobileError::TooLarge {
                detail: format!(
                    "ZIP 内文件 `{cleaned}` 超过单文件安全上限（{} MiB）",
                    MAX_SINGLE_ENTRY_BYTES / (1024 * 1024)
                ),
            });
        }
        declared_total_bytes = declared_total_bytes.saturating_add(entry.uncompressed_size);
        if declared_total_bytes > MAX_TOTAL_IMPORT_BYTES {
            return Err(MobileError::TooLarge {
                detail: format!(
                    "ZIP 解压总大小超过安全上限（{} MiB）",
                    MAX_TOTAL_IMPORT_BYTES / (1024 * 1024)
                ),
            });
        }
        user_entries.push((cleaned.to_string(), entry));
    }

    if user_entries.is_empty() {
        return Err(MobileError::invalid_input(
            "ZIP 中未发现可导入的用户笔记或附件文件",
        ));
    }

    if req.strip_common_root_dir {
        strip_shared_root_segment(&mut user_entries);
    }

    // Auto-detect VaultKind::Memory when creating a new vault from an exported desktop memory archive.
    let detected_memory_scope = if req.target_vault_id.is_none()
        && req.import_as_memory_scope.is_none()
        && let Some(manifest_cd) = manifest_entry
    {
        read_zip_entry_to_bytes(&mut file, manifest_cd, 64 * 1024, cancel)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<VaultManifest>(&bytes).ok())
            .filter(|m| m.kind == VaultKind::Memory)
            .and_then(|m| {
                validate_vault_kind_and_scope(m.kind, m.memory_scope)
                    .ok()
                    .and(m.memory_scope)
            })
    } else {
        None
    };

    let (target_vault, created_new_vault) = resolve_or_create_import_target_vault(
        storage,
        layout,
        req.target_vault_id.as_deref(),
        req.new_vault_name.as_deref(),
        src_path.file_stem().and_then(|s| s.to_str()),
        req.import_as_memory_scope
            .map(Into::into)
            .or(detected_memory_scope),
    )?;
    let vault_id = target_vault.vault_id;
    let vault_root = target_vault.root_path.clone();
    let subfolder_prefix = normalize_optional_subfolder(req.target_subfolder.as_deref())?;
    let policy = req.conflict_policy.unwrap_or_default();

    let mut stats = ImportStats {
        skipped_system_count,
        ..Default::default()
    };

    for (rel_path, entry) in user_entries {
        check_cancel(cancel)?;
        let combined = combine_subfolder(&subfolder_prefix, &rel_path);
        let validated_rel = validate_relative_path(&combined, false)?;
        let (final_rel, dest_abs, was_renamed) =
            match resolve_import_destination(&vault_root, &validated_rel, policy)? {
                Some(triple) => triple,
                None => {
                    stats.skipped_existing_count += 1;
                    continue;
                }
            };

        let remaining_budget = MAX_TOTAL_IMPORT_BYTES.saturating_sub(stats.total_imported_bytes);
        let entry_budget = remaining_budget.min(MAX_SINGLE_ENTRY_BYTES);
        let (byte_len, revision) =
            extract_zip_entry_atomically(&mut file, entry, &dest_abs, entry_budget, cancel)?;

        commit_imported_file_metadata(
            storage,
            sync,
            vault_id,
            target_vault.kind,
            &final_rel,
            &revision,
            byte_len,
            was_renamed,
            &mut stats,
        )?;
    }

    let indexed_sources = refresh_imported_vault_index(index, vault_id, cancel);

    Ok(ImportVaultResult {
        vault_id: vault_id.to_string(),
        vault_name: target_vault.display_name,
        vault_kind: target_vault.kind.into(),
        created_new_vault,
        imported_markdown_count: stats.markdown_count,
        imported_canvas_count: stats.canvas_count,
        imported_attachment_count: stats.attachment_count,
        renamed_conflict_count: stats.renamed_conflict_count,
        skipped_existing_count: stats.skipped_existing_count,
        skipped_system_count: stats.skipped_system_count,
        total_imported_bytes: stats.total_imported_bytes,
        indexed_sources,
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

// ── Import Vault from Staged Local Directory ─────────────────────────────────

pub(crate) fn execute_import_vault_from_directory(
    storage: &LocalVaultStorage,
    index: &LocalVaultIndex,
    sync: &MobileSyncCoordinator,
    layout: &SandboxLayout,
    req: &ImportVaultDirectoryInput,
    cancel: &AtomicBool,
) -> Result<ImportVaultResult, MobileError> {
    let started = Instant::now();
    check_cancel(cancel)?;

    let src_raw = req.source_dir_path.trim();
    if src_raw.is_empty() {
        return Err(MobileError::invalid_input("待导入目录路径不能为空"));
    }
    let src_dir = PathBuf::from(src_raw);
    let src_meta = fs::symlink_metadata(&src_dir).map_err(|err| MobileError::SourceUnreadable {
        detail: format!("无法访问待导入目录 `{src_raw}`: {err}"),
    })?;
    if src_meta.file_type().is_symlink() || !src_meta.is_dir() {
        return Err(MobileError::invalid_input("待导入源必须是普通本地目录"));
    }

    let mut discovered: Vec<(String, PathBuf)> = Vec::new();
    let mut skipped_system_count = 0u64;
    collect_directory_files(
        &src_dir,
        &src_dir,
        &mut discovered,
        &mut skipped_system_count,
        cancel,
    )?;
    if discovered.is_empty() {
        return Err(MobileError::invalid_input("目录中未发现可导入的用户文件"));
    }
    if discovered.len() > MAX_ZIP_ENTRIES {
        return Err(MobileError::TooLarge {
            detail: format!(
                "目录文件数（{}）超过单次导入安全上限（{MAX_ZIP_ENTRIES}）",
                discovered.len()
            ),
        });
    }

    let detected_memory_scope =
        if req.target_vault_id.is_none() && req.import_as_memory_scope.is_none() {
            let manifest_path = src_dir.join(VAULT_MARKER_DIR).join(VAULT_MANIFEST_FILE);
            fs::read(&manifest_path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<VaultManifest>(&bytes).ok())
                .filter(|m| m.kind == VaultKind::Memory)
                .and_then(|m| {
                    validate_vault_kind_and_scope(m.kind, m.memory_scope)
                        .ok()
                        .and(m.memory_scope)
                })
        } else {
            None
        };

    let (target_vault, created_new_vault) = resolve_or_create_import_target_vault(
        storage,
        layout,
        req.target_vault_id.as_deref(),
        req.new_vault_name.as_deref(),
        src_dir.file_name().and_then(|s| s.to_str()),
        req.import_as_memory_scope
            .map(Into::into)
            .or(detected_memory_scope),
    )?;
    let vault_id = target_vault.vault_id;
    let vault_root = target_vault.root_path.clone();
    let subfolder_prefix = normalize_optional_subfolder(req.target_subfolder.as_deref())?;
    let policy = req.conflict_policy.unwrap_or_default();

    let mut stats = ImportStats {
        skipped_system_count,
        ..Default::default()
    };

    for (rel_path, abs_src) in discovered {
        check_cancel(cancel)?;
        let combined = combine_subfolder(&subfolder_prefix, &rel_path);
        let validated_rel = validate_relative_path(&combined, false)?;
        let (final_rel, dest_abs, was_renamed) =
            match resolve_import_destination(&vault_root, &validated_rel, policy)? {
                Some(triple) => triple,
                None => {
                    stats.skipped_existing_count += 1;
                    continue;
                }
            };

        let remaining_budget = MAX_TOTAL_IMPORT_BYTES.saturating_sub(stats.total_imported_bytes);
        let file_budget = remaining_budget.min(MAX_SINGLE_ENTRY_BYTES);
        let (byte_len, revision) = copy_file_atomically(&abs_src, &dest_abs, file_budget, cancel)?;

        commit_imported_file_metadata(
            storage,
            sync,
            vault_id,
            target_vault.kind,
            &final_rel,
            &revision,
            byte_len,
            was_renamed,
            &mut stats,
        )?;
    }

    let indexed_sources = refresh_imported_vault_index(index, vault_id, cancel);

    Ok(ImportVaultResult {
        vault_id: vault_id.to_string(),
        vault_name: target_vault.display_name,
        vault_kind: target_vault.kind.into(),
        created_new_vault,
        imported_markdown_count: stats.markdown_count,
        imported_canvas_count: stats.canvas_count,
        imported_attachment_count: stats.attachment_count,
        renamed_conflict_count: stats.renamed_conflict_count,
        skipped_existing_count: stats.skipped_existing_count,
        skipped_system_count: stats.skipped_system_count,
        total_imported_bytes: stats.total_imported_bytes,
        indexed_sources,
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

#[derive(Default)]
struct ImportStats {
    markdown_count: u64,
    canvas_count: u64,
    attachment_count: u64,
    renamed_conflict_count: u64,
    skipped_existing_count: u64,
    skipped_system_count: u64,
    total_imported_bytes: u64,
}

#[allow(clippy::too_many_arguments)]
fn commit_imported_file_metadata(
    storage: &LocalVaultStorage,
    sync: &MobileSyncCoordinator,
    vault_id: VaultId,
    vault_kind: VaultKind,
    final_rel: &str,
    revision: &SourceRevision,
    byte_len: u64,
    was_renamed: bool,
    stats: &mut ImportStats,
) -> Result<(), MobileError> {
    let identity =
        storage
            .state_db()
            .get_or_create_source_identity(vault_id, final_rel, Some(revision))?;
    if vault_kind == VaultKind::Notes {
        sync.enqueue_local_put_if_bound(vault_id, identity.source_id, final_rel, None);
    }

    stats.total_imported_bytes = stats.total_imported_bytes.saturating_add(byte_len);
    if was_renamed {
        stats.renamed_conflict_count += 1;
    }
    match classify_vault_file_kind(final_rel) {
        VaultFileKind::Markdown => stats.markdown_count += 1,
        VaultFileKind::Canvas => stats.canvas_count += 1,
        VaultFileKind::Attachment => stats.attachment_count += 1,
    }
    Ok(())
}

fn refresh_imported_vault_index(
    index: &LocalVaultIndex,
    vault_id: VaultId,
    cancel: &AtomicBool,
) -> u64 {
    match index.scan_vault_incremental(vault_id, cancel) {
        Ok(report) => report.indexed_files,
        Err(_) => {
            index.mark_vault_stale(vault_id);
            0
        }
    }
}

struct TargetVaultInfo {
    vault_id: VaultId,
    display_name: String,
    root_path: PathBuf,
    kind: VaultKind,
}

fn resolve_or_create_import_target_vault(
    storage: &LocalVaultStorage,
    layout: &SandboxLayout,
    target_vault_id: Option<&str>,
    requested_name: Option<&str>,
    fallback_stem: Option<&str>,
    memory_scope: Option<MemoryScope>,
) -> Result<(TargetVaultInfo, bool), MobileError> {
    if let Some(raw_id) = target_vault_id.map(str::trim).filter(|s| !s.is_empty()) {
        let vid: VaultId = raw_id.parse().map_err(MobileError::from)?;
        ensure_notes_vault_writable(storage, vid, "import_vault")?;
        let vault = storage.state_db().get_vault(vid)?;
        return Ok((
            TargetVaultInfo {
                vault_id: vault.vault_id,
                display_name: vault.display_name,
                root_path: vault.root_path,
                kind: vault.kind,
            },
            false,
        ));
    }

    let base_name = sanitize_vault_display_name(requested_name, fallback_stem);
    let kind = if memory_scope.is_some() {
        VaultKind::Memory
    } else {
        VaultKind::Notes
    };

    let chosen_name = allocate_unique_vault_dir_name(&layout.vaults_dir, &base_name);
    let created = storage.create_vault(&CreateVaultRequest {
        parent_dir: layout.vaults_dir.to_string_lossy().into_owned(),
        name: chosen_name,
        kind,
        memory_scope,
    })?;
    Ok((
        TargetVaultInfo {
            vault_id: created.vault_id,
            display_name: created.display_name,
            root_path: PathBuf::from(created.root_path),
            kind: created.kind,
        },
        true,
    ))
}

fn sanitize_vault_display_name(requested: Option<&str>, fallback_stem: Option<&str>) -> String {
    for candidate in [requested, fallback_stem].into_iter().flatten() {
        let cleaned: String = candidate
            .trim()
            .chars()
            .map(|c| match c {
                '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '-',
                c if c.is_control() => ' ',
                other => other,
            })
            .collect();
        let trimmed = cleaned.trim().trim_matches('.').trim();
        if !trimmed.is_empty() && validate_vault_name(trimmed).is_ok() {
            return trimmed.chars().take(64).collect();
        }
    }
    "导入知识库".to_string()
}

fn allocate_unique_vault_dir_name(vaults_dir: &Path, base_name: &str) -> String {
    if !vaults_dir.join(base_name).exists() {
        return base_name.to_string();
    }
    for n in 2..=999 {
        let candidate = format!("{base_name}-{n}");
        if !vaults_dir.join(&candidate).exists() {
            return candidate;
        }
    }
    format!("{base_name}-{}", &Uuid::new_v4().to_string()[..8])
}

fn normalize_optional_subfolder(raw: Option<&str>) -> Result<String, MobileError> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(String::new());
    };
    let clean = validate_relative_path(trimmed, true)?;
    Ok(clean.trim_end_matches('/').to_string())
}

fn combine_subfolder(prefix: &str, rel_path: &str) -> String {
    if prefix.is_empty() {
        rel_path.to_string()
    } else {
        format!("{prefix}/{rel_path}")
    }
}

fn resolve_import_destination(
    vault_root: &Path,
    validated_rel: &str,
    policy: ImportConflictPolicyDto,
) -> Result<Option<(String, PathBuf, bool)>, MobileError> {
    let direct_abs = vault_root.join(validated_rel);
    if !direct_abs.exists() && direct_abs.symlink_metadata().is_err() {
        return Ok(Some((validated_rel.to_string(), direct_abs, false)));
    }
    match policy {
        ImportConflictPolicyDto::SkipExisting => Ok(None),
        ImportConflictPolicyDto::AutoRename => {
            let (parent, filename) = match validated_rel.rsplit_once('/') {
                Some((p, f)) => (Some(p), f),
                None => (None, validated_rel),
            };
            let (stem, ext) = match filename.rsplit_once('.') {
                Some((s, e)) if !s.is_empty() => (s, Some(e)),
                _ => (filename, None),
            };
            for idx in 2..=9_999 {
                let next_name = match ext {
                    Some(e) => format!("{stem} ({idx}).{e}"),
                    None => format!("{stem} ({idx})"),
                };
                let next_rel = match parent {
                    Some(p) => format!("{p}/{next_name}"),
                    None => next_name,
                };
                let next_abs = vault_root.join(&next_rel);
                if !next_abs.exists() && next_abs.symlink_metadata().is_err() {
                    return Ok(Some((next_rel, next_abs, true)));
                }
            }
            Err(MobileError::internal(format!(
                "无法为冲突文件 `{validated_rel}` 分配唯一重命名路径"
            )))
        }
    }
}

fn collect_directory_files(
    root: &Path,
    dir: &Path,
    out: &mut Vec<(String, PathBuf)>,
    skipped_system: &mut u64,
    cancel: &AtomicBool,
) -> Result<(), MobileError> {
    check_cancel(cancel)?;
    let entries = fs::read_dir(dir).map_err(|err| MobileError::SourceUnreadable {
        detail: format!("读取目录 `{}` 失败: {err}", dir.display()),
    })?;
    let mut children: Vec<PathBuf> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|err| MobileError::SourceUnreadable {
            detail: format!("遍历目录项失败: {err}"),
        })?;
        children.push(entry.path());
    }
    children.sort();

    for path in children {
        check_cancel(cancel)?;
        let meta = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(_) => {
                *skipped_system += 1;
                continue;
            }
        };
        if meta.file_type().is_symlink() {
            *skipped_system += 1;
            continue;
        }
        let rel = path
            .strip_prefix(root)
            .map_err(|_| MobileError::invalid_input("导入路径越界"))?;
        let rel_str = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
        if is_ignored_archive_path(&rel_str) {
            *skipped_system += 1;
            continue;
        }
        if meta.is_dir() {
            collect_directory_files(root, &path, out, skipped_system, cancel)?;
        } else if meta.is_file() {
            validate_archive_relative_path(&rel_str)?;
            out.push((rel_str, path));
        }
    }
    Ok(())
}

fn copy_file_atomically(
    src_path: &Path,
    dest_abs: &Path,
    max_bytes: u64,
    cancel: &AtomicBool,
) -> Result<(u64, SourceRevision), MobileError> {
    let parent = dest_abs
        .parent()
        .ok_or_else(|| MobileError::invalid_input("目标文件缺少父目录"))?;
    fs::create_dir_all(parent)
        .map_err(|err| MobileError::permission_denied(format!("无法创建目标目录: {err}")))?;

    let tmp_path = parent.join(format!(".weftleaf-import-{}.tmp", Uuid::new_v4()));
    let mut reader = File::open(src_path).map_err(|err| MobileError::SourceUnreadable {
        detail: format!("读取源文件 `{}` 失败: {err}", src_path.display()),
    })?;
    let mut writer = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)
        .map_err(|err| MobileError::permission_denied(format!("创建临时目标文件失败: {err}")))?;

    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; STREAM_BUF_BYTES];
    let mut total = 0u64;

    let copy_res = (|| -> Result<(), MobileError> {
        loop {
            check_cancel(cancel)?;
            let read_n = reader
                .read(&mut buf)
                .map_err(|err| MobileError::SourceUnreadable {
                    detail: format!("读取源文件失败: {err}"),
                })?;
            if read_n == 0 {
                break;
            }
            total = total.saturating_add(read_n as u64);
            if total > max_bytes {
                return Err(MobileError::TooLarge {
                    detail: "导入文件大小超过安全上限".to_string(),
                });
            }
            hasher.update(&buf[..read_n]);
            writer
                .write_all(&buf[..read_n])
                .map_err(|err| MobileError::internal(format!("写入目标文件失败: {err}")))?;
        }
        writer
            .sync_all()
            .map_err(|err| MobileError::internal(format!("刷盘目标文件失败: {err}")))?;
        Ok(())
    })();

    drop(writer);
    if let Err(err) = copy_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    fs::rename(&tmp_path, dest_abs).map_err(|err| {
        let _ = fs::remove_file(&tmp_path);
        MobileError::permission_denied(format!("原子提交导入文件失败: {err}"))
    })?;
    let _ = sync_parent_dir(dest_abs);

    let revision = SourceRevision::parse(format!(
        "{}{}",
        SourceRevision::PREFIX,
        hasher.finalize().to_hex()
    ))?;
    Ok((total, revision))
}

// ── Path Hygiene Helpers ─────────────────────────────────────────────────────

fn is_ignored_archive_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    for seg in lower.split('/') {
        if seg == "__macosx"
            || seg == ".ds_store"
            || seg == "thumbs.db"
            || seg == "desktop.ini"
            || seg == ".weftleaf"
            || seg == ".git"
            || seg == ".obsidian"
            || seg == "node_modules"
            || seg == "target"
            || seg == ".venv"
            || seg == "__pycache__"
            || seg.starts_with("._")
            || seg.starts_with(".weftleaf-tmp-")
            || seg.starts_with(".weftleaf-bak-")
            || seg.starts_with(".weftleaf-import-")
            || seg.starts_with(".weftleaf-export-")
        {
            return true;
        }
    }
    false
}

fn is_vault_manifest_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower == ".weftleaf/vault.json" || lower.ends_with("/.weftleaf/vault.json")
}

fn validate_archive_relative_path(path: &str) -> Result<(), MobileError> {
    if path.is_empty()
        || path.starts_with('/')
        || path.contains('\0')
        || path.bytes().any(|b| b < 0x20)
    {
        return Err(MobileError::invalid_input(format!(
            "拒绝不安全的归档路径（疑似 Zip Slip 或控制字符）: `{path}`"
        )));
    }
    // Reject Windows drive-letter prefixes like `C:...`
    let bytes = path.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(MobileError::invalid_input(format!(
            "拒绝带盘符的归档路径: `{path}`"
        )));
    }
    for segment in path.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(MobileError::invalid_input(format!(
                "拒绝目录穿越归档路径: `{path}`"
            )));
        }
    }
    Ok(())
}

fn strip_shared_root_segment(entries: &mut [(String, &ZipCentralEntry)]) {
    if entries.is_empty() {
        return;
    }
    let Some((first_root, _)) = entries[0].0.split_once('/') else {
        return;
    };
    if first_root.is_empty() {
        return;
    }
    let all_share = entries.iter().all(|(p, _)| {
        p.split_once('/')
            .is_some_and(|(r, rest)| r == first_root && !rest.is_empty())
    });
    if all_share {
        let prefix_len = first_root.len() + 1;
        for (p, _) in entries.iter_mut() {
            p.drain(..prefix_len);
        }
    }
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), MobileError> {
    if cancel.load(Ordering::SeqCst) {
        return Err(MobileError::cancelled("归档操作已取消"));
    }
    Ok(())
}

fn should_store_uncompressed(path: &str) -> bool {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    matches!(
        ext.as_deref(),
        Some(
            "png"
                | "jpg"
                | "jpeg"
                | "webp"
                | "gif"
                | "heic"
                | "heif"
                | "avif"
                | "mp4"
                | "mov"
                | "mkv"
                | "webm"
                | "mp3"
                | "aac"
                | "m4a"
                | "ogg"
                | "opus"
                | "pdf"
                | "zip"
                | "gz"
                | "7z"
                | "rar"
                | "zst"
                | "br"
                | "woff2"
        )
    )
}

// ── Streaming RFC-Compliant ZIP Writer (UTF-8 + ZIP64) ───────────────────────

struct WrittenZipEntry {
    name_bytes: Vec<u8>,
    method: u16,
    dos_time: u16,
    dos_date: u16,
    crc32: u32,
    compressed_size: u64,
    uncompressed_size: u64,
    local_header_offset: u64,
}

struct StreamingZipWriter {
    writer: BufWriter<File>,
    entries: Vec<WrittenZipEntry>,
}

impl StreamingZipWriter {
    fn new(file: File) -> Self {
        Self {
            writer: BufWriter::with_capacity(STREAM_BUF_BYTES, file),
            entries: Vec::new(),
        }
    }

    fn write_file_entry(
        &mut self,
        relative_path: &str,
        abs_path: &Path,
        modified_unix_ms: Option<i64>,
        cancel: &AtomicBool,
    ) -> Result<u64, MobileError> {
        let name_bytes = relative_path.as_bytes().to_vec();
        if name_bytes.len() > u16::MAX as usize {
            return Err(MobileError::invalid_input(format!(
                "归档路径过长: `{relative_path}`"
            )));
        }

        let file_len = fs::metadata(abs_path)
            .map_err(|err| MobileError::SourceUnreadable {
                detail: format!("读取文件元信息失败 `{relative_path}`: {err}"),
            })?
            .len();
        let use_store = file_len == 0 || should_store_uncompressed(relative_path);
        let method = if use_store {
            ZIP_METHOD_STORE
        } else {
            ZIP_METHOD_DEFLATE
        };
        let (dos_time, dos_date) = unix_ms_to_dos_datetime(modified_unix_ms);

        let local_header_offset = self
            .writer
            .stream_position()
            .map_err(|err| MobileError::internal(format!("获取 ZIP 偏移失败: {err}")))?;

        // Reserve ZIP64 extra field in local header if file could exceed 4 GiB.
        let use_local_zip64 = file_len >= u32::MAX as u64;
        let local_extra_len: u16 = if use_local_zip64 { 20 } else { 0 };
        let version_needed: u16 = if use_local_zip64 { 45 } else { 20 };

        // Write placeholder Local File Header (30 bytes + name + optional 20-byte ZIP64 extra).
        write_u32_le(&mut self.writer, ZIP_SIG_LOCAL_HEADER)?;
        write_u16_le(&mut self.writer, version_needed)?;
        write_u16_le(&mut self.writer, ZIP_FLAG_UTF8)?;
        write_u16_le(&mut self.writer, method)?;
        write_u16_le(&mut self.writer, dos_time)?;
        write_u16_le(&mut self.writer, dos_date)?;
        write_u32_le(&mut self.writer, 0)?; // crc32 placeholder
        write_u32_le(&mut self.writer, if use_local_zip64 { u32::MAX } else { 0 })?; // comp placeholder
        write_u32_le(&mut self.writer, if use_local_zip64 { u32::MAX } else { 0 })?; // uncomp placeholder
        write_u16_le(&mut self.writer, name_bytes.len() as u16)?;
        write_u16_le(&mut self.writer, local_extra_len)?;
        self.writer
            .write_all(&name_bytes)
            .map_err(|err| MobileError::internal(format!("写入 ZIP 文件名失败: {err}")))?;
        if use_local_zip64 {
            write_u16_le(&mut self.writer, ZIP_EXTRA_ZIP64)?;
            write_u16_le(&mut self.writer, 16)?;
            write_u64_le(&mut self.writer, 0)?;
            write_u64_le(&mut self.writer, 0)?;
        }

        let data_start = self
            .writer
            .stream_position()
            .map_err(|err| MobileError::internal(format!("获取 ZIP 数据偏移失败: {err}")))?;

        let mut src = BufReader::with_capacity(
            STREAM_BUF_BYTES,
            File::open(abs_path).map_err(|err| MobileError::SourceUnreadable {
                detail: format!("打开待导出文件失败 `{relative_path}`: {err}"),
            })?,
        );
        let mut crc = Crc::new();
        let mut uncompressed_size = 0u64;
        let mut buf = vec![0u8; STREAM_BUF_BYTES];

        if use_store {
            loop {
                check_cancel(cancel)?;
                let n = src
                    .read(&mut buf)
                    .map_err(|err| MobileError::SourceUnreadable {
                        detail: format!("读取待导出文件失败 `{relative_path}`: {err}"),
                    })?;
                if n == 0 {
                    break;
                }
                crc.update(&buf[..n]);
                uncompressed_size = uncompressed_size.saturating_add(n as u64);
                self.writer
                    .write_all(&buf[..n])
                    .map_err(|err| MobileError::internal(format!("写入 ZIP 数据失败: {err}")))?;
            }
        } else {
            let mut encoder = DeflateEncoder::new(&mut self.writer, Compression::fast());
            loop {
                check_cancel(cancel)?;
                let n = src
                    .read(&mut buf)
                    .map_err(|err| MobileError::SourceUnreadable {
                        detail: format!("读取待导出文件失败 `{relative_path}`: {err}"),
                    })?;
                if n == 0 {
                    break;
                }
                crc.update(&buf[..n]);
                uncompressed_size = uncompressed_size.saturating_add(n as u64);
                encoder
                    .write_all(&buf[..n])
                    .map_err(|err| MobileError::internal(format!("压缩 ZIP 数据失败: {err}")))?;
            }
            encoder
                .finish()
                .map_err(|err| MobileError::internal(format!("结束 ZIP 压缩流失败: {err}")))?;
        }

        let data_end = self
            .writer
            .stream_position()
            .map_err(|err| MobileError::internal(format!("获取 ZIP 结束偏移失败: {err}")))?;
        let compressed_size = data_end.saturating_sub(data_start);
        let crc32 = crc.sum();

        // Patch Local File Header CRC32 and sizes in-place.
        self.writer
            .seek(SeekFrom::Start(local_header_offset + 14))
            .map_err(|err| MobileError::internal(format!("回写 ZIP 头部定位失败: {err}")))?;
        write_u32_le(&mut self.writer, crc32)?;
        if use_local_zip64 {
            write_u32_le(&mut self.writer, u32::MAX)?;
            write_u32_le(&mut self.writer, u32::MAX)?;
            self.writer
                .seek(SeekFrom::Start(
                    local_header_offset + 30 + name_bytes.len() as u64 + 4,
                ))
                .map_err(|err| {
                    MobileError::internal(format!("回写 ZIP64 扩展头定位失败: {err}"))
                })?;
            write_u64_le(&mut self.writer, uncompressed_size)?;
            write_u64_le(&mut self.writer, compressed_size)?;
        } else {
            write_u32_le(&mut self.writer, compressed_size as u32)?;
            write_u32_le(&mut self.writer, uncompressed_size as u32)?;
        }
        self.writer
            .seek(SeekFrom::Start(data_end))
            .map_err(|err| MobileError::internal(format!("恢复 ZIP 写位置失败: {err}")))?;

        self.entries.push(WrittenZipEntry {
            name_bytes,
            method,
            dos_time,
            dos_date,
            crc32,
            compressed_size,
            uncompressed_size,
            local_header_offset,
        });

        Ok(uncompressed_size)
    }

    fn finish(mut self) -> Result<u64, MobileError> {
        let cd_offset = self
            .writer
            .stream_position()
            .map_err(|err| MobileError::internal(format!("获取中央目录偏移失败: {err}")))?;

        for entry in &self.entries {
            let need_uncomp64 = entry.uncompressed_size >= u32::MAX as u64;
            let need_comp64 = entry.compressed_size >= u32::MAX as u64;
            let need_offset64 = entry.local_header_offset >= u32::MAX as u64;
            let mut extra = Vec::new();
            if need_uncomp64 || need_comp64 || need_offset64 {
                let mut payload = Vec::new();
                if need_uncomp64 {
                    payload.extend_from_slice(&entry.uncompressed_size.to_le_bytes());
                }
                if need_comp64 {
                    payload.extend_from_slice(&entry.compressed_size.to_le_bytes());
                }
                if need_offset64 {
                    payload.extend_from_slice(&entry.local_header_offset.to_le_bytes());
                }
                extra.extend_from_slice(&ZIP_EXTRA_ZIP64.to_le_bytes());
                extra.extend_from_slice(&(payload.len() as u16).to_le_bytes());
                extra.extend_from_slice(&payload);
            }
            let version_needed: u16 = if extra.is_empty() { 20 } else { 45 };

            write_u32_le(&mut self.writer, ZIP_SIG_CENTRAL_HEADER)?;
            write_u16_le(&mut self.writer, (3u16 << 8) | version_needed)?; // Unix + version
            write_u16_le(&mut self.writer, version_needed)?;
            write_u16_le(&mut self.writer, ZIP_FLAG_UTF8)?;
            write_u16_le(&mut self.writer, entry.method)?;
            write_u16_le(&mut self.writer, entry.dos_time)?;
            write_u16_le(&mut self.writer, entry.dos_date)?;
            write_u32_le(&mut self.writer, entry.crc32)?;
            write_u32_le(
                &mut self.writer,
                if need_comp64 {
                    u32::MAX
                } else {
                    entry.compressed_size as u32
                },
            )?;
            write_u32_le(
                &mut self.writer,
                if need_uncomp64 {
                    u32::MAX
                } else {
                    entry.uncompressed_size as u32
                },
            )?;
            write_u16_le(&mut self.writer, entry.name_bytes.len() as u16)?;
            write_u16_le(&mut self.writer, extra.len() as u16)?;
            write_u16_le(&mut self.writer, 0)?; // comment length
            write_u16_le(&mut self.writer, 0)?; // disk number start
            write_u16_le(&mut self.writer, 0)?; // internal file attrs
            write_u32_le(&mut self.writer, 0o100_644u32 << 16)?; // regular file 0644
            write_u32_le(
                &mut self.writer,
                if need_offset64 {
                    u32::MAX
                } else {
                    entry.local_header_offset as u32
                },
            )?;
            self.writer
                .write_all(&entry.name_bytes)
                .map_err(|err| MobileError::internal(format!("写入中央目录文件名失败: {err}")))?;
            if !extra.is_empty() {
                self.writer
                    .write_all(&extra)
                    .map_err(|err| MobileError::internal(format!("写入 ZIP64 扩展失败: {err}")))?;
            }
        }

        let cd_end = self
            .writer
            .stream_position()
            .map_err(|err| MobileError::internal(format!("获取中央目录结束偏移失败: {err}")))?;
        let cd_size = cd_end.saturating_sub(cd_offset);
        let entry_count = self.entries.len() as u64;

        let need_zip64_eocd = entry_count >= u16::MAX as u64
            || cd_size >= u32::MAX as u64
            || cd_offset >= u32::MAX as u64;
        if need_zip64_eocd {
            let zip64_eocd_offset = cd_end;
            write_u32_le(&mut self.writer, ZIP_SIG_ZIP64_EOCD)?;
            write_u64_le(&mut self.writer, 44)?; // remaining size of ZIP64 EOCD
            write_u16_le(&mut self.writer, (3u16 << 8) | 45)?;
            write_u16_le(&mut self.writer, 45)?;
            write_u32_le(&mut self.writer, 0)?; // disk number
            write_u32_le(&mut self.writer, 0)?; // cd start disk
            write_u64_le(&mut self.writer, entry_count)?;
            write_u64_le(&mut self.writer, entry_count)?;
            write_u64_le(&mut self.writer, cd_size)?;
            write_u64_le(&mut self.writer, cd_offset)?;

            write_u32_le(&mut self.writer, ZIP_SIG_ZIP64_LOCATOR)?;
            write_u32_le(&mut self.writer, 0)?;
            write_u64_le(&mut self.writer, zip64_eocd_offset)?;
            write_u32_le(&mut self.writer, 1)?;
        }

        write_u32_le(&mut self.writer, ZIP_SIG_EOCD)?;
        write_u16_le(&mut self.writer, 0)?; // disk number
        write_u16_le(&mut self.writer, 0)?; // cd start disk
        write_u16_le(&mut self.writer, entry_count.min(u16::MAX as u64) as u16)?;
        write_u16_le(&mut self.writer, entry_count.min(u16::MAX as u64) as u16)?;
        write_u32_le(&mut self.writer, cd_size.min(u32::MAX as u64) as u32)?;
        write_u32_le(&mut self.writer, cd_offset.min(u32::MAX as u64) as u32)?;
        write_u16_le(&mut self.writer, 0)?; // comment length

        self.writer
            .flush()
            .map_err(|err| MobileError::internal(format!("刷新 ZIP 缓冲失败: {err}")))?;
        let file = self
            .writer
            .into_inner()
            .map_err(|err| MobileError::internal(format!("提交 ZIP 文件失败: {err}")))?;
        file.sync_all()
            .map_err(|err| MobileError::internal(format!("ZIP 文件刷盘失败: {err}")))?;
        let final_len = file
            .metadata()
            .map_err(|err| MobileError::internal(format!("读取 ZIP 文件大小失败: {err}")))?
            .len();
        Ok(final_len)
    }
}

// ── Central-Directory ZIP Reader (Data-Descriptor + ZIP64 Safe) ──────────────

#[derive(Debug, Clone)]
struct ZipCentralEntry {
    name: String,
    method: u16,
    crc32: u32,
    compressed_size: u64,
    uncompressed_size: u64,
    local_header_offset: u64,
    version_made_by: u16,
    external_attr: u32,
}

impl ZipCentralEntry {
    fn is_symlink(&self) -> bool {
        let host_os = self.version_made_by >> 8;
        if host_os == 3 {
            let unix_mode = (self.external_attr >> 16) & 0o170_000;
            return unix_mode == 0o120_000;
        }
        false
    }
}

fn parse_zip_central_directory(file: &mut File) -> Result<Vec<ZipCentralEntry>, MobileError> {
    let file_len = file
        .metadata()
        .map_err(|err| MobileError::SourceUnreadable {
            detail: format!("无法读取 ZIP 文件大小: {err}"),
        })?
        .len();
    if file_len < 22 {
        return Err(MobileError::invalid_input(
            "文件不是有效的标准 ZIP 归档（长度不足）",
        ));
    }

    let tail_len = file_len.min(65_535 + 22) as usize;
    let tail_start = file_len - tail_len as u64;
    file.seek(SeekFrom::Start(tail_start))
        .map_err(|err| MobileError::SourceUnreadable {
            detail: format!("定位 ZIP 目录尾失败: {err}"),
        })?;
    let mut tail = vec![0u8; tail_len];
    file.read_exact(&mut tail)
        .map_err(|err| MobileError::SourceUnreadable {
            detail: format!("读取 ZIP 目录尾失败: {err}"),
        })?;

    let mut eocd_pos_in_tail = None;
    for i in (0..=tail_len - 22).rev() {
        if read_u32_le(&tail[i..i + 4]) == ZIP_SIG_EOCD {
            let comment_len = read_u16_le(&tail[i + 20..i + 22]) as usize;
            if i + 22 + comment_len == tail_len {
                eocd_pos_in_tail = Some(i);
                break;
            }
        }
    }
    let eocd_idx = eocd_pos_in_tail
        .ok_or_else(|| MobileError::invalid_input("未找到 ZIP 中央目录结束标记（EOCD）"))?;
    let eocd_abs_offset = tail_start + eocd_idx as u64;

    let mut total_entries = read_u16_le(&tail[eocd_idx + 10..eocd_idx + 12]) as u64;
    let mut cd_size = read_u32_le(&tail[eocd_idx + 12..eocd_idx + 16]) as u64;
    let mut cd_offset = read_u32_le(&tail[eocd_idx + 16..eocd_idx + 20]) as u64;

    if (total_entries == u16::MAX as u64
        || cd_size == u32::MAX as u64
        || cd_offset == u32::MAX as u64)
        && eocd_abs_offset >= 20
    {
        file.seek(SeekFrom::Start(eocd_abs_offset - 20))
            .map_err(|err| MobileError::SourceUnreadable {
                detail: format!("读取 ZIP64 定位器失败: {err}"),
            })?;
        let mut locator = [0u8; 20];
        file.read_exact(&mut locator)
            .map_err(|err| MobileError::SourceUnreadable {
                detail: format!("读取 ZIP64 定位器失败: {err}"),
            })?;
        if read_u32_le(&locator[0..4]) == ZIP_SIG_ZIP64_LOCATOR {
            let z64_offset = read_u64_le(&locator[8..16]);
            file.seek(SeekFrom::Start(z64_offset)).map_err(|err| {
                MobileError::SourceUnreadable {
                    detail: format!("读取 ZIP64 EOCD 失败: {err}"),
                }
            })?;
            let mut z64 = [0u8; 56];
            file.read_exact(&mut z64)
                .map_err(|err| MobileError::SourceUnreadable {
                    detail: format!("读取 ZIP64 EOCD 失败: {err}"),
                })?;
            if read_u32_le(&z64[0..4]) != ZIP_SIG_ZIP64_EOCD {
                return Err(MobileError::invalid_input("ZIP64 目录记录签名损坏"));
            }
            total_entries = read_u64_le(&z64[32..40]);
            cd_size = read_u64_le(&z64[40..48]);
            cd_offset = read_u64_le(&z64[48..56]);
        }
    }

    if total_entries > MAX_ZIP_ENTRIES as u64 {
        return Err(MobileError::TooLarge {
            detail: format!("ZIP 条目数（{total_entries}）超过安全上限（{MAX_ZIP_ENTRIES}）"),
        });
    }
    if cd_offset.saturating_add(cd_size) > file_len || cd_size > 128 * 1024 * 1024 {
        return Err(MobileError::invalid_input("ZIP 中央目录范围无效或损坏"));
    }

    file.seek(SeekFrom::Start(cd_offset))
        .map_err(|err| MobileError::SourceUnreadable {
            detail: format!("定位 ZIP 中央目录失败: {err}"),
        })?;
    let mut cd_buf = vec![0u8; cd_size as usize];
    file.read_exact(&mut cd_buf)
        .map_err(|err| MobileError::SourceUnreadable {
            detail: format!("读取 ZIP 中央目录失败: {err}"),
        })?;

    let mut entries = Vec::with_capacity(total_entries as usize);
    let mut cursor = 0usize;
    for _ in 0..total_entries {
        if cursor + 46 > cd_buf.len() {
            return Err(MobileError::invalid_input("ZIP 中央目录提前截断"));
        }
        if read_u32_le(&cd_buf[cursor..cursor + 4]) != ZIP_SIG_CENTRAL_HEADER {
            return Err(MobileError::invalid_input("ZIP 中央目录条目标记无效"));
        }
        let version_made_by = read_u16_le(&cd_buf[cursor + 4..cursor + 6]);
        let method = read_u16_le(&cd_buf[cursor + 10..cursor + 12]);
        let crc32 = read_u32_le(&cd_buf[cursor + 16..cursor + 20]);
        let mut comp_size = read_u32_le(&cd_buf[cursor + 20..cursor + 24]) as u64;
        let mut uncomp_size = read_u32_le(&cd_buf[cursor + 24..cursor + 28]) as u64;
        let name_len = read_u16_le(&cd_buf[cursor + 28..cursor + 30]) as usize;
        let extra_len = read_u16_le(&cd_buf[cursor + 30..cursor + 32]) as usize;
        let comment_len = read_u16_le(&cd_buf[cursor + 32..cursor + 34]) as usize;
        let external_attr = read_u32_le(&cd_buf[cursor + 38..cursor + 42]);
        let mut local_offset = read_u32_le(&cd_buf[cursor + 42..cursor + 46]) as u64;

        let name_start = cursor + 46;
        let extra_start = name_start + name_len;
        let next_cursor = extra_start + extra_len + comment_len;
        if next_cursor > cd_buf.len() {
            return Err(MobileError::invalid_input("ZIP 条目扩展字段越界"));
        }
        let name = String::from_utf8_lossy(&cd_buf[name_start..extra_start]).into_owned();
        let extra = &cd_buf[extra_start..extra_start + extra_len];

        if uncomp_size == u32::MAX as u64
            || comp_size == u32::MAX as u64
            || local_offset == u32::MAX as u64
        {
            parse_zip64_extra(extra, &mut uncomp_size, &mut comp_size, &mut local_offset);
        }

        entries.push(ZipCentralEntry {
            name,
            method,
            crc32,
            compressed_size: comp_size,
            uncompressed_size: uncomp_size,
            local_header_offset: local_offset,
            version_made_by,
            external_attr,
        });
        cursor = next_cursor;
    }

    Ok(entries)
}

fn parse_zip64_extra(
    extra: &[u8],
    uncomp_size: &mut u64,
    comp_size: &mut u64,
    local_offset: &mut u64,
) {
    let mut pos = 0usize;
    while pos + 4 <= extra.len() {
        let header_id = read_u16_le(&extra[pos..pos + 2]);
        let field_len = read_u16_le(&extra[pos + 2..pos + 4]) as usize;
        pos += 4;
        if pos + field_len > extra.len() {
            break;
        }
        if header_id == ZIP_EXTRA_ZIP64 {
            let mut fpos = pos;
            let end = pos + field_len;
            if *uncomp_size == u32::MAX as u64 && fpos + 8 <= end {
                *uncomp_size = read_u64_le(&extra[fpos..fpos + 8]);
                fpos += 8;
            }
            if *comp_size == u32::MAX as u64 && fpos + 8 <= end {
                *comp_size = read_u64_le(&extra[fpos..fpos + 8]);
                fpos += 8;
            }
            if *local_offset == u32::MAX as u64 && fpos + 8 <= end {
                *local_offset = read_u64_le(&extra[fpos..fpos + 8]);
            }
            break;
        }
        pos += field_len;
    }
}

fn seek_to_zip_entry_payload(file: &mut File, entry: &ZipCentralEntry) -> Result<(), MobileError> {
    file.seek(SeekFrom::Start(entry.local_header_offset))
        .map_err(|err| MobileError::SourceUnreadable {
            detail: format!("定位 ZIP 文件头失败 `{}`: {err}", entry.name),
        })?;
    let mut lh = [0u8; 30];
    file.read_exact(&mut lh)
        .map_err(|err| MobileError::SourceUnreadable {
            detail: format!("读取 ZIP 本地头失败 `{}`: {err}", entry.name),
        })?;
    if read_u32_le(&lh[0..4]) != ZIP_SIG_LOCAL_HEADER {
        return Err(MobileError::invalid_input(format!(
            "ZIP 条目 `{}` 本地头签名无效",
            entry.name
        )));
    }
    let name_len = read_u16_le(&lh[26..28]) as u64;
    let extra_len = read_u16_le(&lh[28..30]) as u64;
    file.seek(SeekFrom::Current((name_len + extra_len) as i64))
        .map_err(|err| MobileError::SourceUnreadable {
            detail: format!("定位 ZIP 数据流失败 `{}`: {err}", entry.name),
        })?;
    Ok(())
}

fn read_zip_entry_to_bytes(
    file: &mut File,
    entry: &ZipCentralEntry,
    max_bytes: u64,
    cancel: &AtomicBool,
) -> Result<Vec<u8>, MobileError> {
    check_cancel(cancel)?;
    if entry.uncompressed_size > max_bytes {
        return Err(MobileError::TooLarge {
            detail: format!("ZIP 条目 `{}` 超出读取上限", entry.name),
        });
    }
    seek_to_zip_entry_payload(file, entry)?;
    let limited = file.take(entry.compressed_size);
    let mut out = Vec::with_capacity(entry.uncompressed_size as usize);
    let mut crc = Crc::new();
    let mut buf = [0u8; 8192];

    let read_res = match entry.method {
        ZIP_METHOD_STORE => {
            copy_stream_into_vec(limited, &mut out, &mut crc, max_bytes, &mut buf, cancel)
        }
        ZIP_METHOD_DEFLATE => {
            let decoder = DeflateDecoder::new(limited);
            copy_stream_into_vec(decoder, &mut out, &mut crc, max_bytes, &mut buf, cancel)
        }
        other => {
            return Err(MobileError::UnsupportedEncoding {
                detail: format!("不支持的 ZIP 压缩方式 ({other})：`{}`", entry.name),
            });
        }
    };
    read_res?;
    if crc.sum() != entry.crc32 || out.len() as u64 != entry.uncompressed_size {
        return Err(MobileError::SourceUnreadable {
            detail: format!("ZIP 条目 `{}` 校验和或长度不一致", entry.name),
        });
    }
    Ok(out)
}

fn copy_stream_into_vec<R: Read>(
    mut reader: R,
    out: &mut Vec<u8>,
    crc: &mut Crc,
    max_bytes: u64,
    buf: &mut [u8],
    cancel: &AtomicBool,
) -> Result<(), MobileError> {
    loop {
        check_cancel(cancel)?;
        let n = reader
            .read(buf)
            .map_err(|err| MobileError::SourceUnreadable {
                detail: format!("解压 ZIP 数据失败: {err}"),
            })?;
        if n == 0 {
            break;
        }
        if (out.len() + n) as u64 > max_bytes {
            return Err(MobileError::TooLarge {
                detail: "解压字节数超过安全上限".to_string(),
            });
        }
        crc.update(&buf[..n]);
        out.extend_from_slice(&buf[..n]);
    }
    Ok(())
}

fn extract_zip_entry_atomically(
    file: &mut File,
    entry: &ZipCentralEntry,
    dest_abs: &Path,
    max_bytes: u64,
    cancel: &AtomicBool,
) -> Result<(u64, SourceRevision), MobileError> {
    let parent = dest_abs
        .parent()
        .ok_or_else(|| MobileError::invalid_input("目标文件缺少父目录"))?;
    fs::create_dir_all(parent)
        .map_err(|err| MobileError::permission_denied(format!("创建目标目录失败: {err}")))?;

    seek_to_zip_entry_payload(file, entry)?;
    let tmp_path = parent.join(format!(".weftleaf-import-{}.tmp", Uuid::new_v4()));
    let mut writer = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)
        .map_err(|err| MobileError::permission_denied(format!("创建临时解压文件失败: {err}")))?;

    let mut crc = Crc::new();
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; STREAM_BUF_BYTES];

    let extract_res = (|| -> Result<u64, MobileError> {
        let limited = file.take(entry.compressed_size);
        let written = match entry.method {
            ZIP_METHOD_STORE => stream_decode_to_writer(
                limited,
                &mut writer,
                &mut crc,
                &mut hasher,
                max_bytes,
                &mut buf,
                cancel,
            )?,
            ZIP_METHOD_DEFLATE => {
                let decoder = DeflateDecoder::new(limited);
                stream_decode_to_writer(
                    decoder,
                    &mut writer,
                    &mut crc,
                    &mut hasher,
                    max_bytes,
                    &mut buf,
                    cancel,
                )?
            }
            other => {
                return Err(MobileError::UnsupportedEncoding {
                    detail: format!(
                        "ZIP 条目 `{}` 使用了不支持的压缩方法 ({other})，仅支持 Store/Deflate",
                        entry.name
                    ),
                });
            }
        };
        if written != entry.uncompressed_size {
            return Err(MobileError::SourceUnreadable {
                detail: format!(
                    "ZIP 条目 `{}` 解压长度不匹配（预期 {}，实际 {written}）",
                    entry.name, entry.uncompressed_size
                ),
            });
        }
        if crc.sum() != entry.crc32 {
            return Err(MobileError::SourceUnreadable {
                detail: format!("ZIP 条目 `{}` CRC32 校验失败，归档可能已损坏", entry.name),
            });
        }
        writer
            .sync_all()
            .map_err(|err| MobileError::internal(format!("刷盘解压文件失败: {err}")))?;
        Ok(written)
    })();

    drop(writer);
    let written = match extract_res {
        Ok(w) => w,
        Err(err) => {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }
    };

    fs::rename(&tmp_path, dest_abs).map_err(|err| {
        let _ = fs::remove_file(&tmp_path);
        MobileError::permission_denied(format!("原子落盘导入文件失败: {err}"))
    })?;
    let _ = sync_parent_dir(dest_abs);

    let revision = SourceRevision::parse(format!(
        "{}{}",
        SourceRevision::PREFIX,
        hasher.finalize().to_hex()
    ))?;
    Ok((written, revision))
}

fn stream_decode_to_writer<R: Read>(
    mut reader: R,
    writer: &mut File,
    crc: &mut Crc,
    hasher: &mut blake3::Hasher,
    max_bytes: u64,
    buf: &mut [u8],
    cancel: &AtomicBool,
) -> Result<u64, MobileError> {
    let mut total = 0u64;
    loop {
        check_cancel(cancel)?;
        let n = reader
            .read(buf)
            .map_err(|err| MobileError::SourceUnreadable {
                detail: format!("读取或解压 ZIP 流失败: {err}"),
            })?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > max_bytes {
            return Err(MobileError::TooLarge {
                detail: "ZIP 解压字节数超出安全配额（疑似 Zip Bomb）".to_string(),
            });
        }
        crc.update(&buf[..n]);
        hasher.update(&buf[..n]);
        writer
            .write_all(&buf[..n])
            .map_err(|err| MobileError::internal(format!("写入解压文件失败: {err}")))?;
    }
    Ok(total)
}

// ── Binary / DOS Time Primitives ─────────────────────────────────────────────

fn write_u16_le<W: Write>(w: &mut W, v: u16) -> Result<(), MobileError> {
    w.write_all(&v.to_le_bytes())
        .map_err(|err| MobileError::internal(format!("写入 ZIP 字节失败: {err}")))
}

fn write_u32_le<W: Write>(w: &mut W, v: u32) -> Result<(), MobileError> {
    w.write_all(&v.to_le_bytes())
        .map_err(|err| MobileError::internal(format!("写入 ZIP 字节失败: {err}")))
}

fn write_u64_le<W: Write>(w: &mut W, v: u64) -> Result<(), MobileError> {
    w.write_all(&v.to_le_bytes())
        .map_err(|err| MobileError::internal(format!("写入 ZIP 字节失败: {err}")))
}

fn read_u16_le(bytes: &[u8]) -> u16 {
    u16::from_le_bytes([bytes[0], bytes[1]])
}

fn read_u32_le(bytes: &[u8]) -> u32 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

fn read_u64_le(bytes: &[u8]) -> u64 {
    u64::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ])
}

fn unix_ms_to_dos_datetime(unix_ms: Option<i64>) -> (u16, u16) {
    let secs = unix_ms
        .map(|ms| (ms / 1_000).max(0) as u64)
        .unwrap_or_else(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(1_767_225_600)
        });
    let days = (secs / 86_400) as i64;
    let rem_secs = (secs % 86_400) as u32;
    let hour = (rem_secs / 3_600).min(23) as u16;
    let minute = ((rem_secs % 3_600) / 60).min(59) as u16;
    let second = ((rem_secs % 60) / 2).min(29) as u16;

    // Howard Hinnant civil-from-days algorithm (UTC).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u16;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u16;
    let year = (if month <= 2 { y + 1 } else { y }).clamp(1980, 2107) as u16;

    let dos_time = (hour << 11) | (minute << 5) | second;
    let dos_date = ((year - 1980) << 9) | (month << 5) | day;
    (dos_time, dos_date)
}

#[allow(dead_code)]
fn _assert_io_send(_: io::Error) {}

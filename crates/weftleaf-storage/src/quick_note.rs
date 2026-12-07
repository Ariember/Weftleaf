//! Cross-platform offline fleeting-thought capture & inbox listing (`CLOUD_SYNC_SPEC` §07.3).
//!
//! Shared by Desktop (`weftleafd` + `weftleaf-desktop`), CLI (`weftleaf-cli`), and Mobile
//! (`weftleaf-mobile-core` / Android):
//! - Streams local attachment file paths with bounded 64 KiB memory + BLAKE3 hashing into
//!   `<inbox_folder>/assets/`, preserving exact bytes without re-compression.
//! - Also accepts validated inline clipboard images (`QuickNoteInlineImage`) for desktop screenshots.
//! - Enforces `OperationId` idempotency against `state.sqlite::operation_journal` so retries after
//!   crash/process-kill never duplicate notes or attachments.
//! - Indexes the newly captured note immediately in FTS5 when an index handle is available, without
//!   ever failing a committed local write if derived indexing is degraded.

use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use tracing::warn;
use weftleaf_core::{
    CaptureQuickNoteRequest, CaptureQuickNoteResponse, CoreError, CreateDocumentRequest,
    DEFAULT_INBOX_FOLDER, DEFAULT_INBOX_LIST_LIMIT, ErrorCode, InboxNoteSummary, IndexState,
    ListInboxNotesRequest, ListInboxNotesResponse, LocalImageFormat, MAX_IMPORT_FILE_BYTES,
    MAX_IMPORT_SOURCES, MAX_IMPORT_TOTAL_BYTES, MAX_INBOX_LIST_LIMIT, MAX_PREVIEW_IMAGE_BYTES,
    MAX_QUICK_NOTE_INLINE_IMAGES, OpenedDocument, QuickNoteImportedAttachment,
    QuickNoteInlineImage, SourceRevision, VaultId, VaultIndexPort, VaultStoragePort,
    detect_image_format_strict, inspect_image_dimensions, is_image_path, is_markdown_path,
    validate_image_dimensions, validate_user_file_stem,
};

use crate::indexer::LocalVaultIndex;
use crate::path_security::{resolve_within_vault, validate_relative_path};
use crate::safe_replace::sync_parent_dir;
use crate::storage::LocalVaultStorage;

const STREAM_BUFFER_BYTES: usize = 64 * 1024;
const MAX_TITLE_STEM_CHARS: usize = 48;
const MAX_INBOX_SCAN_DEPTH: usize = 4;
const MAX_INBOX_SNIPPET_CHARS: usize = 160;
const MAX_INBOX_PREVIEW_READ_BYTES: u64 = 64 * 1024;

const WINDOWS_RESERVED_STEMS: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

struct ValidatedAttachmentSource {
    src_path: PathBuf,
    original_name: String,
    stem: String,
    ext: Option<String>,
}

struct ValidatedInlineImage {
    bytes: Vec<u8>,
    original_name: String,
    stem: String,
    ext: String,
}

/// Captures an offline fleeting-thought note atomically into `<inbox_folder>` with optional
/// streamed file attachments and inline clipboard images.
pub fn execute_capture_quick_note(
    storage: &LocalVaultStorage,
    index: Option<&LocalVaultIndex>,
    req: &CaptureQuickNoteRequest,
) -> Result<CaptureQuickNoteResponse, CoreError> {
    let vault_id = req.vault_id;
    let op_id = req.operation_id;
    let vault = storage.state_db().get_vault(vault_id)?;

    // Step 1: Idempotent replay check BEFORE copying any attachments so retries after
    // process kill never duplicate files or create a second inbox note.
    if let Some(existing) = storage.state_db().lookup_operation(op_id)? {
        if existing.vault_id != vault_id.to_string() || existing.op_kind != "create_document" {
            return Err(CoreError::new(
                ErrorCode::RevisionConflict,
                "operation_id already belongs to a different operation or vault",
            ));
        }
        if existing.status == "committed"
            && let Some(json) = existing.result_json
        {
            let opened = serde_json::from_str::<OpenedDocument>(&json).map_err(|err| {
                CoreError::new(
                    ErrorCode::Internal,
                    format!("corrupt cached create_document journal payload: {err}"),
                )
            })?;
            let imported_attachments =
                reconstruct_replay_attachments(storage, vault_id, &vault.root_path, &opened);
            let index_state = index_captured_note(index, vault_id, &opened.relative_path);
            return Ok(CaptureQuickNoteResponse {
                document: opened,
                imported_attachments,
                index_state,
                replayed: true,
            });
        }
    }

    // Step 2: Validate inbox folder and payload content.
    let inbox_trimmed = req.inbox_folder.trim();
    let inbox_rel = if inbox_trimmed.is_empty() {
        DEFAULT_INBOX_FOLDER.to_string()
    } else {
        validate_relative_path(inbox_trimmed, true)?
    };

    let body_text = req.text.trim();
    let source_url = req
        .source_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if body_text.is_empty()
        && source_url.is_none()
        && req.attachment_paths.is_empty()
        && req.inline_images.is_empty()
    {
        return Err(CoreError::new(
            ErrorCode::InvalidPath,
            "闪念正文、来源链接与附件不能同时为空",
        ));
    }

    // Step 3: Validate every file attachment and inline image upfront before touching the vault.
    let (validated_sources, path_bytes) = validate_attachment_sources(&req.attachment_paths)?;
    let validated_inline = validate_inline_images(&req.inline_images, path_bytes)?;

    // Step 4: Save attachments safely into `<inbox_folder>/assets/` with rollback on failure.
    let mut created_attachments: Vec<(PathBuf, String)> =
        Vec::with_capacity(validated_sources.len() + validated_inline.len());
    let mut imported: Vec<QuickNoteImportedAttachment> =
        Vec::with_capacity(validated_sources.len() + validated_inline.len());

    let now = SystemTime::now();
    let (file_stamp, iso_stamp) = format_utc_timestamps(now);

    if !validated_sources.is_empty() || !validated_inline.is_empty() {
        let assets_dir_rel = if inbox_rel.is_empty() {
            "assets".to_string()
        } else {
            format!("{inbox_rel}/assets")
        };
        let assets_dir_abs = resolve_within_vault(&vault.root_path, &assets_dir_rel, false)?;
        if assets_dir_abs.exists() {
            if !assets_dir_abs.is_dir() {
                return Err(CoreError::new(
                    ErrorCode::InvalidPath,
                    format!("无法创建闪念附件目录：同路径已存在非目录文件 `{assets_dir_rel}`"),
                ));
            }
        } else {
            std::fs::create_dir_all(&assets_dir_abs).map_err(|err| {
                CoreError::new(
                    ErrorCode::PermissionDenied,
                    format!("无法创建闪念附件目录 `{assets_dir_rel}`: {err}"),
                )
            })?;
            let _ = sync_parent_dir(&assets_dir_abs);
        }
        let verified_assets_dir = resolve_within_vault(&vault.root_path, &assets_dir_rel, true)?;
        if !verified_assets_dir.is_dir() {
            return Err(CoreError::new(
                ErrorCode::InvalidPath,
                format!("闪念附件目录 `{assets_dir_rel}` 不是有效目录"),
            ));
        }

        for src in &validated_sources {
            match copy_attachment_streaming(
                storage,
                vault_id,
                &vault.root_path,
                &assets_dir_rel,
                src,
            ) {
                Ok((dest_abs, item)) => {
                    created_attachments.push((dest_abs, item.vault_relative_path.clone()));
                    imported.push(item);
                }
                Err(err) => {
                    rollback_created_attachments(storage, vault_id, &created_attachments);
                    return Err(err);
                }
            }
        }

        for (idx, inline) in validated_inline.iter().enumerate() {
            match write_inline_image(
                storage,
                vault_id,
                &vault.root_path,
                &assets_dir_rel,
                &file_stamp,
                idx,
                inline,
            ) {
                Ok((dest_abs, item)) => {
                    created_attachments.push((dest_abs, item.vault_relative_path.clone()));
                    imported.push(item);
                }
                Err(err) => {
                    rollback_created_attachments(storage, vault_id, &created_attachments);
                    return Err(err);
                }
            }
        }
    }

    // Step 5: Build clean source-first Markdown note and commit atomically via `create_document`.
    let display_title = derive_display_title(req.title.as_deref(), body_text, &file_stamp);
    let file_stem = derive_filename_stem(req.title.as_deref(), body_text, &file_stamp);
    let relative_path = if inbox_rel.is_empty() {
        format!("{file_stem}.md")
    } else {
        format!("{inbox_rel}/{file_stem}.md")
    };
    let normalized_tags = normalize_quick_note_tags(&req.tags);
    let markdown = render_quick_note_markdown(
        &display_title,
        &iso_stamp,
        body_text,
        source_url,
        &normalized_tags,
        &imported,
    );

    let opened = match storage.create_document(CreateDocumentRequest {
        vault_id,
        relative_path,
        content: markdown,
        operation_id: op_id,
        auto_rename_on_conflict: true,
    }) {
        Ok(doc) => doc,
        Err(err) => {
            rollback_created_attachments(storage, vault_id, &created_attachments);
            return Err(err);
        }
    };

    // Step 6: Immediately index the newly created Markdown note in FTS5 when available.
    let index_state = index_captured_note(index, vault_id, &opened.relative_path);

    Ok(CaptureQuickNoteResponse {
        document: opened,
        imported_attachments: imported,
        index_state,
        replayed: false,
    })
}

/// Lists recent fleeting-thought Markdown notes inside `<inbox_folder>`, sorted newest-first.
/// Works 100% offline directly from vault files without requiring FTS5 to be ready.
pub fn list_inbox_notes(
    storage: &LocalVaultStorage,
    req: &ListInboxNotesRequest,
) -> Result<ListInboxNotesResponse, CoreError> {
    let vault = storage.state_db().get_vault(req.vault_id)?;
    let inbox_raw = req
        .inbox_folder
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_INBOX_FOLDER);
    let inbox_rel = validate_relative_path(inbox_raw, true)?;
    let limit = req
        .limit
        .unwrap_or(DEFAULT_INBOX_LIST_LIMIT)
        .clamp(1, MAX_INBOX_LIST_LIMIT);

    let inbox_abs = resolve_within_vault(&vault.root_path, &inbox_rel, false)?;
    if !inbox_abs.exists() || !inbox_abs.is_dir() {
        return Ok(ListInboxNotesResponse {
            vault_id: req.vault_id,
            inbox_folder: inbox_rel,
            notes: Vec::new(),
            total_count: 0,
        });
    }
    let verified_dir = resolve_within_vault(&vault.root_path, &inbox_rel, true)?;

    let mut discovered: Vec<(String, PathBuf, Option<i64>, u64)> = Vec::new();
    collect_inbox_markdown_files(&verified_dir, &inbox_rel, 0, &mut discovered);

    discovered.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| b.0.cmp(&a.0)));
    let total_count = discovered.len();

    let mut notes = Vec::with_capacity(total_count.min(limit));
    for (rel_path, abs_path, modified_unix_ms, size_bytes) in discovered.into_iter().take(limit) {
        let source_id = storage
            .state_db()
            .find_source_identity_by_path(req.vault_id, &rel_path)
            .ok()
            .flatten()
            .map(|id| id.source_id);
        let parsed = read_inbox_note_summary(&rel_path, &abs_path, size_bytes);
        notes.push(InboxNoteSummary {
            source_id,
            relative_path: rel_path,
            title: parsed.title,
            snippet: parsed.snippet,
            created_at: parsed.created_at,
            source_url: parsed.source_url,
            tags: parsed.tags,
            attachment_count: parsed.attachment_count,
            modified_unix_ms,
            size_bytes,
        });
    }

    Ok(ListInboxNotesResponse {
        vault_id: req.vault_id,
        inbox_folder: inbox_rel,
        notes,
        total_count,
    })
}

fn index_captured_note(
    index: Option<&LocalVaultIndex>,
    vault_id: VaultId,
    relative_path: &str,
) -> IndexState {
    let Some(index) = index else {
        return IndexState::Unavailable;
    };
    match index.index_single_path(vault_id, relative_path) {
        Ok(()) => IndexState::Ready,
        Err(err) => {
            warn!(
                vault_id = %vault_id,
                path = %relative_path,
                error = %err,
                "quick-note saved locally but FTS5 single-path indexing failed"
            );
            index.mark_vault_stale(vault_id);
            IndexState::Stale
        }
    }
}

fn collect_inbox_markdown_files(
    dir_abs: &Path,
    dir_rel: &str,
    depth: usize,
    out: &mut Vec<(String, PathBuf, Option<i64>, u64)>,
) {
    if depth > MAX_INBOX_SCAN_DEPTH {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir_abs) else {
        return;
    };
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || name.eq_ignore_ascii_case("assets") {
            continue;
        }
        let child_rel = if dir_rel.is_empty() {
            name.clone()
        } else {
            format!("{dir_rel}/{name}")
        };
        let child_abs = entry.path();
        if ft.is_dir() {
            collect_inbox_markdown_files(&child_abs, &child_rel, depth + 1, out);
        } else if ft.is_file() && is_markdown_path(&child_rel) {
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            let modified_unix_ms = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis().min(i64::MAX as u128) as i64);
            out.push((child_rel, child_abs, modified_unix_ms, meta.len()));
        }
    }
}

struct ParsedInboxPreview {
    title: String,
    snippet: String,
    created_at: Option<String>,
    source_url: Option<String>,
    tags: Vec<String>,
    attachment_count: usize,
}

fn read_inbox_note_summary(rel_path: &str, abs_path: &Path, size_bytes: u64) -> ParsedInboxPreview {
    let fallback_title = rel_path
        .rsplit('/')
        .next()
        .unwrap_or(rel_path)
        .strip_suffix(".md")
        .unwrap_or(rel_path)
        .to_string();

    let Ok(mut file) = File::open(abs_path) else {
        return ParsedInboxPreview {
            title: fallback_title,
            snippet: String::new(),
            created_at: None,
            source_url: None,
            tags: Vec::new(),
            attachment_count: 0,
        };
    };

    let read_cap = size_bytes.min(MAX_INBOX_PREVIEW_READ_BYTES) as usize;
    let mut buf = vec![0u8; read_cap];
    let n = file.read(&mut buf).unwrap_or(0);
    buf.truncate(n);
    let raw = String::from_utf8_lossy(&buf);
    let text = raw.strip_prefix('\u{feff}').unwrap_or(&raw);

    let (frontmatter, body) = split_frontmatter(text);
    let mut created_at = None;
    let mut source_url = None;
    let mut tags = Vec::new();

    if let Some(fm) = frontmatter {
        for line in fm.lines() {
            let trimmed = line.trim();
            if let Some(val) = trimmed.strip_prefix("created_at:") {
                let v = val.trim().trim_matches('"');
                if !v.is_empty() {
                    created_at = Some(v.to_string());
                }
            } else if let Some(val) = trimmed.strip_prefix("source:") {
                let v = val.trim().trim_matches('"');
                if !v.is_empty() {
                    source_url = Some(v.to_string());
                }
            } else if let Some(val) = trimmed.strip_prefix("tags:") {
                let inner = val.trim().trim_start_matches('[').trim_end_matches(']');
                for item in inner.split(',') {
                    let clean = item.trim().trim_matches('"').trim_matches('\'');
                    if !clean.is_empty() {
                        tags.push(clean.to_string());
                    }
                }
            }
        }
    }

    let mut title = None;
    let mut snippet_lines = Vec::new();
    let mut attachment_count = 0usize;
    let mut in_attachments_section = false;

    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if title.is_none()
            && let Some(h1) = trimmed.strip_prefix("# ")
        {
            let h1 = h1.trim();
            if !h1.is_empty() {
                title = Some(h1.to_string());
                continue;
            }
        }
        if trimmed == "## 附件" {
            in_attachments_section = true;
            continue;
        }
        if in_attachments_section {
            if trimmed.starts_with("## ") {
                in_attachments_section = false;
            } else if trimmed.contains("](assets/") || trimmed.contains("](<assets/") {
                attachment_count += 1;
                continue;
            }
        } else if trimmed.contains("](assets/") || trimmed.contains("](<assets/") {
            attachment_count += 1;
        }
        if !in_attachments_section && !trimmed.starts_with("来源：<") {
            snippet_lines.push(trimmed);
            if snippet_lines.len() >= 3 {
                break;
            }
        }
    }

    let raw_snippet = snippet_lines.join(" ");
    let snippet: String = if raw_snippet.chars().count() > MAX_INBOX_SNIPPET_CHARS {
        let mut s: String = raw_snippet.chars().take(MAX_INBOX_SNIPPET_CHARS).collect();
        s.push('…');
        s
    } else {
        raw_snippet
    };

    ParsedInboxPreview {
        title: title.unwrap_or(fallback_title),
        snippet,
        created_at,
        source_url,
        tags,
        attachment_count,
    }
}

fn split_frontmatter(text: &str) -> (Option<&str>, &str) {
    let rest = if let Some(r) = text.strip_prefix("---\r\n") {
        r
    } else if let Some(r) = text.strip_prefix("---\n") {
        r
    } else {
        return (None, text);
    };
    if let Some(end) = rest.find("\n---\n") {
        (Some(&rest[..end]), &rest[end + 5..])
    } else if let Some(end) = rest.find("\r\n---\r\n") {
        (Some(&rest[..end]), &rest[end + 7..])
    } else {
        (None, text)
    }
}

fn validate_attachment_sources(
    raw_paths: &[String],
) -> Result<(Vec<ValidatedAttachmentSource>, u64), CoreError> {
    if raw_paths.len() > MAX_IMPORT_SOURCES {
        return Err(CoreError::new(
            ErrorCode::TooLarge,
            format!(
                "单次闪念最多支持导入 {MAX_IMPORT_SOURCES} 个附件（当前 {} 个）",
                raw_paths.len()
            ),
        ));
    }

    let mut total_bytes = 0u64;
    let mut out = Vec::with_capacity(raw_paths.len());
    for raw in raw_paths {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(CoreError::new(ErrorCode::InvalidPath, "附件路径不能为空"));
        }
        let path = PathBuf::from(trimmed);
        let sym_meta = std::fs::symlink_metadata(&path).map_err(|err| {
            let msg = format!("无法读取附件文件 `{trimmed}`: {err}");
            if err.kind() == std::io::ErrorKind::NotFound {
                CoreError::new(ErrorCode::NotFound, msg)
            } else {
                CoreError::new(ErrorCode::SourceUnreadable, msg)
            }
        })?;
        if sym_meta.file_type().is_symlink() {
            return Err(CoreError::new(
                ErrorCode::PermissionDenied,
                format!("拒绝导入符号链接附件 `{trimmed}`"),
            ));
        }
        if !sym_meta.is_file() {
            return Err(CoreError::new(
                ErrorCode::InvalidPath,
                format!("附件路径 `{trimmed}` 不是普通文件"),
            ));
        }
        let byte_len = sym_meta.len();
        if byte_len > MAX_IMPORT_FILE_BYTES {
            return Err(CoreError::new(
                ErrorCode::TooLarge,
                format!(
                    "附件 `{trimmed}` 大小（{byte_len} 字节）超过单文件上限（{MAX_IMPORT_FILE_BYTES} 字节）"
                ),
            ));
        }
        total_bytes = total_bytes.saturating_add(byte_len);
        if total_bytes > MAX_IMPORT_TOTAL_BYTES {
            return Err(CoreError::new(
                ErrorCode::TooLarge,
                format!(
                    "闪念附件总大小（{total_bytes} 字节）超过单次上限（{MAX_IMPORT_TOTAL_BYTES} 字节）"
                ),
            ));
        }

        let original_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("attachment")
            .to_string();
        let (stem, ext) = sanitize_attachment_filename(&original_name);
        out.push(ValidatedAttachmentSource {
            src_path: path,
            original_name,
            stem,
            ext,
        });
    }
    Ok((out, total_bytes))
}

fn validate_inline_images(
    raw_images: &[QuickNoteInlineImage],
    prior_total_bytes: u64,
) -> Result<Vec<ValidatedInlineImage>, CoreError> {
    if raw_images.len() > MAX_QUICK_NOTE_INLINE_IMAGES {
        return Err(CoreError::new(
            ErrorCode::TooLarge,
            format!(
                "单次闪念最多支持粘贴 {MAX_QUICK_NOTE_INLINE_IMAGES} 张图片（当前 {} 张）",
                raw_images.len()
            ),
        ));
    }

    let mut total_bytes = prior_total_bytes;
    let mut out = Vec::with_capacity(raw_images.len());
    for (idx, img) in raw_images.iter().enumerate() {
        if img.bytes.is_empty() {
            return Err(CoreError::new(ErrorCode::InvalidPath, "粘贴的图片内容为空"));
        }
        let byte_len = img.bytes.len() as u64;
        if byte_len > MAX_PREVIEW_IMAGE_BYTES {
            return Err(CoreError::new(
                ErrorCode::TooLarge,
                format!(
                    "粘贴图片大小（{byte_len} 字节）超过单张上限（{MAX_PREVIEW_IMAGE_BYTES} 字节）"
                ),
            ));
        }
        total_bytes = total_bytes.saturating_add(byte_len);
        if total_bytes > MAX_IMPORT_TOTAL_BYTES {
            return Err(CoreError::new(
                ErrorCode::TooLarge,
                format!(
                    "闪念附件总大小（{total_bytes} 字节）超过单次上限（{MAX_IMPORT_TOTAL_BYTES} 字节）"
                ),
            ));
        }
        let allow_svg = img.format == LocalImageFormat::Svg;
        let detected = detect_image_format_strict(&img.bytes, allow_svg).ok_or_else(|| {
            CoreError::new(
                ErrorCode::InvalidPath,
                format!("第 {} 张粘贴图片格式不受支持或数据损坏", idx + 1),
            )
        })?;
        let dims = inspect_image_dimensions(detected, &img.bytes);
        validate_image_dimensions(dims)
            .map_err(|msg| CoreError::new(ErrorCode::InvalidPath, msg))?;

        let ext = detected.extension().to_string();
        let (original_name, stem) = match img
            .suggested_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(suggested) => {
                let (s, _) = sanitize_attachment_filename(suggested);
                (suggested.to_string(), s)
            }
            None => (format!("pasted-image-{}.{ext}", idx + 1), String::new()),
        };
        out.push(ValidatedInlineImage {
            bytes: img.bytes.clone(),
            original_name,
            stem,
            ext,
        });
    }
    Ok(out)
}

fn copy_attachment_streaming(
    storage: &LocalVaultStorage,
    vault_id: VaultId,
    vault_root: &Path,
    assets_dir_rel: &str,
    src: &ValidatedAttachmentSource,
) -> Result<(PathBuf, QuickNoteImportedAttachment), CoreError> {
    const MAX_COLLISION_ATTEMPTS: u32 = 1000;

    for attempt in 0..=MAX_COLLISION_ATTEMPTS {
        let candidate_name = match (attempt, src.ext.as_deref()) {
            (0, Some(ext)) => format!("{}.{ext}", src.stem),
            (0, None) => src.stem.clone(),
            (1..=999, Some(ext)) => format!("{}-{attempt}.{ext}", src.stem),
            (1..=999, None) => format!("{}-{attempt}", src.stem),
            (_, Some(ext)) => {
                let unique = &uuid::Uuid::new_v4().simple().to_string()[..8];
                format!("{}-{unique}.{ext}", src.stem)
            }
            (_, None) => {
                let unique = &uuid::Uuid::new_v4().simple().to_string()[..8];
                format!("{}-{unique}", src.stem)
            }
        };

        let vault_rel =
            validate_relative_path(&format!("{assets_dir_rel}/{candidate_name}"), false)?;
        let dest_abs = resolve_within_vault(vault_root, &vault_rel, false)?;

        let mut dest_file = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&dest_abs)
        {
            Ok(file) => file,
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(CoreError::new(
                    ErrorCode::PermissionDenied,
                    format!("无法创建闪念附件目标文件 `{vault_rel}`: {err}"),
                ));
            }
        };

        let copy_result = stream_copy_and_hash(&src.src_path, &mut dest_file);
        match copy_result {
            Ok((copied_bytes, revision)) => {
                if let Err(err) = dest_file.sync_all() {
                    drop(dest_file);
                    let _ = std::fs::remove_file(&dest_abs);
                    return Err(CoreError::new(
                        ErrorCode::Internal,
                        format!("闪念附件落盘刷盘失败 `{vault_rel}`: {err}"),
                    ));
                }
                drop(dest_file);
                let _ = sync_parent_dir(&dest_abs);

                let source_id = storage
                    .state_db()
                    .get_or_create_source_identity(vault_id, &vault_rel, Some(&revision))
                    .ok()
                    .map(|id| id.source_id);
                let markdown_rel = format!("assets/{candidate_name}");
                let is_image = is_image_path(&candidate_name);

                return Ok((
                    dest_abs,
                    QuickNoteImportedAttachment {
                        source_id,
                        vault_relative_path: vault_rel,
                        markdown_relative_path: markdown_rel,
                        original_name: src.original_name.clone(),
                        byte_len: copied_bytes,
                        revision,
                        is_image,
                    },
                ));
            }
            Err(err) => {
                drop(dest_file);
                let _ = std::fs::remove_file(&dest_abs);
                return Err(err);
            }
        }
    }

    Err(CoreError::new(
        ErrorCode::Busy,
        format!("无法为附件 `{}` 分配不冲突的目标文件名", src.original_name),
    ))
}

fn write_inline_image(
    storage: &LocalVaultStorage,
    vault_id: VaultId,
    vault_root: &Path,
    assets_dir_rel: &str,
    file_stamp: &str,
    idx: usize,
    img: &ValidatedInlineImage,
) -> Result<(PathBuf, QuickNoteImportedAttachment), CoreError> {
    const MAX_COLLISION_ATTEMPTS: u32 = 1000;
    let base_stem = if img.stem.is_empty() {
        format!("pasted-{file_stamp}-{}", idx + 1)
    } else {
        img.stem.clone()
    };

    for attempt in 0..=MAX_COLLISION_ATTEMPTS {
        let candidate_name = match attempt {
            0 => format!("{base_stem}.{}", img.ext),
            1..=999 => format!("{base_stem}-{attempt}.{}", img.ext),
            _ => {
                let unique = &uuid::Uuid::new_v4().simple().to_string()[..8];
                format!("{base_stem}-{unique}.{}", img.ext)
            }
        };
        let vault_rel =
            validate_relative_path(&format!("{assets_dir_rel}/{candidate_name}"), false)?;
        let dest_abs = resolve_within_vault(vault_root, &vault_rel, false)?;

        let mut dest_file = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&dest_abs)
        {
            Ok(file) => file,
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(CoreError::new(
                    ErrorCode::PermissionDenied,
                    format!("无法创建闪念图片文件 `{vault_rel}`: {err}"),
                ));
            }
        };

        if let Err(err) = dest_file
            .write_all(&img.bytes)
            .and_then(|()| dest_file.sync_all())
        {
            drop(dest_file);
            let _ = std::fs::remove_file(&dest_abs);
            return Err(CoreError::new(
                ErrorCode::Internal,
                format!("闪念图片落盘失败 `{vault_rel}`: {err}"),
            ));
        }
        drop(dest_file);
        let _ = sync_parent_dir(&dest_abs);

        let revision = SourceRevision::from_bytes(&img.bytes);
        let source_id = storage
            .state_db()
            .get_or_create_source_identity(vault_id, &vault_rel, Some(&revision))
            .ok()
            .map(|id| id.source_id);
        let markdown_rel = format!("assets/{candidate_name}");
        return Ok((
            dest_abs,
            QuickNoteImportedAttachment {
                source_id,
                vault_relative_path: vault_rel,
                markdown_relative_path: markdown_rel,
                original_name: img.original_name.clone(),
                byte_len: img.bytes.len() as u64,
                revision,
                is_image: true,
            },
        ));
    }

    Err(CoreError::new(
        ErrorCode::Busy,
        format!(
            "无法为粘贴图片 `{}` 分配不冲突的目标文件名",
            img.original_name
        ),
    ))
}

fn stream_copy_and_hash(
    src_path: &Path,
    dest_file: &mut File,
) -> Result<(u64, SourceRevision), CoreError> {
    let mut reader = File::open(src_path).map_err(|err| {
        CoreError::new(
            ErrorCode::SourceUnreadable,
            format!("无法打开附件文件 `{}`: {err}", src_path.display()),
        )
    })?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; STREAM_BUFFER_BYTES];
    let mut total = 0u64;

    loop {
        let n = reader.read(&mut buf).map_err(|err| {
            CoreError::new(
                ErrorCode::SourceUnreadable,
                format!("读取附件文件失败 `{}`: {err}", src_path.display()),
            )
        })?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > MAX_IMPORT_FILE_BYTES {
            return Err(CoreError::new(
                ErrorCode::TooLarge,
                format!("附件在读取期间超过单文件大小上限（{MAX_IMPORT_FILE_BYTES} 字节）"),
            ));
        }
        hasher.update(&buf[..n]);
        dest_file.write_all(&buf[..n]).map_err(|err| {
            CoreError::new(ErrorCode::Internal, format!("写入附件文件失败: {err}"))
        })?;
    }

    let rev = SourceRevision::parse(format!("b3:{}", hasher.finalize().to_hex()))?;
    Ok((total, rev))
}

fn rollback_created_attachments(
    storage: &LocalVaultStorage,
    vault_id: VaultId,
    created: &[(PathBuf, String)],
) {
    for (abs_path, rel_path) in created {
        let _ = std::fs::remove_file(abs_path);
        let _ = sync_parent_dir(abs_path);
        let _ = storage
            .state_db()
            .mark_source_deleted_by_path(vault_id, rel_path);
    }
}

fn reconstruct_replay_attachments(
    storage: &LocalVaultStorage,
    vault_id: VaultId,
    vault_root: &Path,
    opened: &OpenedDocument,
) -> Vec<QuickNoteImportedAttachment> {
    let parent_dir = opened
        .relative_path
        .rsplit_once('/')
        .map(|(dir, _)| dir)
        .unwrap_or("");
    let parsed = weftleaf_core::markdown::parse_markdown(&opened.content);
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for link_ctx in parsed.links {
        let target = link_ctx.link.target_path;
        if !target.starts_with("assets/") || !seen.insert(target.clone()) {
            continue;
        }
        let vault_rel = if parent_dir.is_empty() {
            target.clone()
        } else {
            format!("{parent_dir}/{target}")
        };
        let Ok(clean_rel) = validate_relative_path(&vault_rel, false) else {
            continue;
        };
        let Ok(abs_path) = resolve_within_vault(vault_root, &clean_rel, true) else {
            continue;
        };
        let Ok(meta) = std::fs::metadata(&abs_path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let identity = storage
            .state_db()
            .find_source_identity_by_path(vault_id, &clean_rel)
            .ok()
            .flatten();
        let revision = identity
            .as_ref()
            .and_then(|id| id.last_known_revision.clone())
            .or_else(|| {
                std::fs::read(&abs_path)
                    .ok()
                    .map(|b| SourceRevision::from_bytes(&b))
            })
            .unwrap_or_else(|| SourceRevision::from_bytes(&[]));
        let original_name = clean_rel
            .rsplit('/')
            .next()
            .unwrap_or(&clean_rel)
            .to_string();
        out.push(QuickNoteImportedAttachment {
            source_id: identity.map(|id| id.source_id),
            vault_relative_path: clean_rel.clone(),
            markdown_relative_path: target,
            original_name,
            byte_len: meta.len(),
            revision,
            is_image: is_image_path(&clean_rel),
        });
    }
    out
}

fn sanitize_attachment_filename(raw_name: &str) -> (String, Option<String>) {
    let (raw_stem, raw_ext) = match raw_name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() && !e.is_empty() && e.len() <= 16 => (s, Some(e)),
        _ => (raw_name, None),
    };

    let stem = sanitize_filename_segment(raw_stem, 80, "attachment");
    let ext = raw_ext
        .map(|e| {
            e.chars()
                .filter(|ch| ch.is_ascii_alphanumeric())
                .collect::<String>()
                .to_ascii_lowercase()
        })
        .filter(|e| !e.is_empty());

    (stem, ext)
}

fn sanitize_filename_segment(raw: &str, max_chars: usize, fallback: &str) -> String {
    let mut cleaned = String::new();
    let mut last_was_space = false;
    for ch in raw.trim().chars() {
        if matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || (ch as u32) < 0x20
        {
            if !last_was_space && !cleaned.is_empty() {
                cleaned.push('-');
                last_was_space = true;
            }
            continue;
        }
        if ch.is_whitespace() {
            if !last_was_space && !cleaned.is_empty() {
                cleaned.push(' ');
                last_was_space = true;
            }
            continue;
        }
        cleaned.push(ch);
        last_was_space = false;
        if cleaned.chars().count() >= max_chars {
            break;
        }
    }

    let trimmed = cleaned.trim_matches(|c: char| c == '.' || c == ' ' || c == '-');
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return fallback.to_string();
    }

    let upper = trimmed
        .split('.')
        .next()
        .unwrap_or(trimmed)
        .to_ascii_uppercase();
    if WINDOWS_RESERVED_STEMS.contains(&upper.as_str()) {
        return format!("{fallback}-{trimmed}");
    }

    match validate_user_file_stem(trimmed) {
        Ok(valid) => valid,
        Err(_) => fallback.to_string(),
    }
}

fn derive_display_title(explicit_title: Option<&str>, body_text: &str, file_stamp: &str) -> String {
    if let Some(title) = explicit_title.map(str::trim).filter(|s| !s.is_empty()) {
        return title.lines().next().unwrap_or(title).trim().to_string();
    }
    if let Some(first_line) = body_text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
    {
        let stripped = first_line.trim_start_matches('#').trim();
        if !stripped.is_empty() {
            let truncated: String = stripped.chars().take(MAX_TITLE_STEM_CHARS).collect();
            return truncated.trim().to_string();
        }
    }
    format!("闪念 {file_stamp}")
}

fn derive_filename_stem(explicit_title: Option<&str>, body_text: &str, file_stamp: &str) -> String {
    let raw_hint = explicit_title
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            body_text
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .map(|line| line.trim_start_matches('#').trim())
                .filter(|line| !line.is_empty())
        });

    match raw_hint {
        Some(hint) => {
            let clean_hint = sanitize_filename_segment(hint, 36, "note");
            format!("{file_stamp}-{clean_hint}")
        }
        None => format!("闪念-{file_stamp}"),
    }
}

fn normalize_quick_note_tags(raw_tags: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in raw_tags {
        let trimmed = raw.trim().trim_start_matches('#').trim();
        if trimmed.is_empty() {
            continue;
        }
        let clean: String = trimmed
            .chars()
            .filter(|ch| !ch.is_control() && !matches!(ch, ',' | '[' | ']' | '\n' | '\r'))
            .collect();
        let clean = clean.trim();
        if clean.is_empty() {
            continue;
        }
        let key = clean.to_ascii_lowercase();
        if seen.insert(key) {
            out.push(clean.to_string());
        }
    }
    out
}

fn render_quick_note_markdown(
    title: &str,
    iso_stamp: &str,
    body_text: &str,
    source_url: Option<&str>,
    tags: &[String],
    attachments: &[QuickNoteImportedAttachment],
) -> String {
    let mut out = String::new();
    out.push_str("---\n");
    out.push_str(&format!("created_at: {iso_stamp}\n"));
    if let Some(url) = source_url {
        let clean_url = url.replace(['\r', '\n'], " ");
        out.push_str(
            &format!("source: \"{}\" \n", clean_url.replace('"', "\\\"")).replace(" \n", "\n"),
        );
    }
    if !tags.is_empty() {
        out.push_str("tags: [");
        out.push_str(&tags.join(", "));
        out.push_str("]\n");
    }
    out.push_str("---\n\n");

    out.push_str("# ");
    out.push_str(&title.replace(['\r', '\n'], " "));
    out.push('\n');

    if !body_text.is_empty() {
        out.push('\n');
        out.push_str(&body_text.replace("\r\n", "\n"));
        out.push('\n');
    }

    if let Some(url) = source_url {
        out.push('\n');
        out.push_str(&format!("来源：<{}>\n", url.replace(['\r', '\n'], "")));
    }

    if !attachments.is_empty() {
        out.push_str("\n## 附件\n\n");
        for att in attachments {
            let link_target = format_markdown_destination(&att.markdown_relative_path);
            let label = escape_markdown_label(&att.original_name);
            if att.is_image {
                out.push_str(&format!("![{label}]({link_target})\n"));
            } else {
                out.push_str(&format!("- [{label}]({link_target})\n"));
            }
        }
    }

    out
}

fn format_markdown_destination(rel_path: &str) -> String {
    if rel_path.contains(' ') || rel_path.contains('(') || rel_path.contains(')') {
        format!("<{rel_path}>")
    } else {
        rel_path.to_string()
    }
}

fn escape_markdown_label(raw: &str) -> String {
    raw.replace(['[', ']', '\r', '\n'], " ")
}

/// Converts `SystemTime` into UTC `(YYYYMMDD-HHMMSS, YYYY-MM-DDTHH:MM:SSZ)` without external date crates.
fn format_utc_timestamps(now: SystemTime) -> (String, String) {
    let secs = now.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let days = (secs / 86_400) as i64;
    let secs_of_day = secs % 86_400;
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);

    let compact = format!("{year:04}{m:02}{d:02}-{hour:02}{minute:02}{second:02}");
    let iso = format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z");
    (compact, iso)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use weftleaf_core::{OperationId, VaultStoragePort};

    fn minimal_png_1x1() -> Vec<u8> {
        vec![
            0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H',
            b'D', b'R', 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, b'I', b'D', b'A', b'T', 0x78,
            0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00,
            0x00, 0x00, 0x00, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82,
        ]
    }

    #[test]
    fn capture_quick_note_supports_inline_images_idempotent_replay_and_inbox_listing() {
        let tmp = tempfile::tempdir().unwrap();
        let profile = tmp.path().join("profile");
        let vault_dir = tmp.path().join("vault");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::create_dir_all(&vault_dir).unwrap();

        let storage = Arc::new(
            LocalVaultStorage::open(&profile.join("state.sqlite"), profile.join("config.toml"))
                .unwrap(),
        );
        let index =
            LocalVaultIndex::open(storage.state_db(), &profile.join("index.sqlite")).unwrap();
        let vault = storage.open_vault(&vault_dir).unwrap();

        let external_file = tmp.path().join("clip.txt");
        std::fs::write(&external_file, b"exact-bytes").unwrap();

        let png = minimal_png_1x1();
        let op_id = OperationId::new();
        let req = CaptureQuickNoteRequest {
            vault_id: vault.vault_id,
            inbox_folder: "Inbox".to_string(),
            title: Some("离线架构灵感".to_string()),
            text: "断网也能直接落盘并同步。".to_string(),
            source_url: Some("https://example.com/idea".to_string()),
            tags: vec!["#闪念".to_string(), "架构".to_string()],
            attachment_paths: vec![external_file.to_string_lossy().into_owned()],
            inline_images: vec![QuickNoteInlineImage {
                bytes: png.clone(),
                format: LocalImageFormat::Png,
                suggested_name: Some("screenshot.png".to_string()),
            }],
            operation_id: op_id,
        };

        let first = execute_capture_quick_note(&storage, Some(&index), &req).unwrap();
        assert!(!first.replayed);
        assert_eq!(first.index_state, IndexState::Ready);
        assert_eq!(first.imported_attachments.len(), 2);
        assert!(first.document.relative_path.starts_with("Inbox/"));
        assert!(first.document.content.contains("断网也能直接落盘并同步。"));
        assert!(first.document.content.contains("![screenshot.png](assets/"));
        assert!(
            first
                .document
                .content
                .contains("- [clip.txt](assets/clip.txt)")
        );

        // Verify exact lossless image bytes on disk.
        let saved_img_rel = &first.imported_attachments[1].vault_relative_path;
        assert_eq!(std::fs::read(vault_dir.join(saved_img_rel)).unwrap(), png);

        // Idempotent replay with same OperationId must not create a second note or duplicate files.
        let replay = execute_capture_quick_note(&storage, Some(&index), &req).unwrap();
        assert!(replay.replayed);
        assert_eq!(replay.document.source_id, first.document.source_id);
        assert_eq!(replay.document.relative_path, first.document.relative_path);
        assert_eq!(replay.imported_attachments.len(), 2);

        // List inbox notes works offline and extracts metadata cleanly.
        let listing = list_inbox_notes(
            &storage,
            &ListInboxNotesRequest {
                vault_id: vault.vault_id,
                inbox_folder: None,
                limit: Some(20),
            },
        )
        .unwrap();
        assert_eq!(listing.inbox_folder, "Inbox");
        assert_eq!(listing.total_count, 1);
        assert_eq!(listing.notes.len(), 1);
        let note = &listing.notes[0];
        assert_eq!(note.title, "离线架构灵感");
        assert_eq!(note.source_url.as_deref(), Some("https://example.com/idea"));
        assert_eq!(note.tags, vec!["闪念".to_string(), "架构".to_string()]);
        assert_eq!(note.attachment_count, 2);
        assert!(note.snippet.contains("断网也能直接落盘并同步"));
    }
}

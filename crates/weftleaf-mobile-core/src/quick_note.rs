//! Offline quick-note capture (`capture_quick_note`, ANDROID_SPEC §03.2 & §05.4).
//!
//! Designed for Android `ACTION_SEND` / `ACTION_SEND_MULTIPLE` and App Shortcut offline capture:
//! - Accepts staged local file paths (never raw ByteArrays across FFI) and streams them with
//!   bounded memory + BLAKE3 hashing into `<inbox_folder>/assets/`.
//! - Preserves exact attachment bytes without re-compression or mutation.
//! - Uses `OperationId` idempotency against `state.sqlite::operation_journal` so process-kill
//!   retries never duplicate notes or attachments.
//! - Immediately indexes the newly captured note in FTS5 so it is offline-searchable right away.

use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use tracing::warn;
use weftleaf_core::{
    CreateDocumentRequest, IndexState, MAX_IMPORT_FILE_BYTES, MAX_IMPORT_SOURCES,
    MAX_IMPORT_TOTAL_BYTES, OpenedDocument, OperationId, SourceRevision, VaultId, VaultIndexPort,
    VaultStoragePort, is_image_path, validate_user_file_stem,
};
use weftleaf_storage::path_security::{resolve_within_vault, validate_relative_path};
use weftleaf_storage::safe_replace::sync_parent_dir;
use weftleaf_storage::{LocalVaultIndex, LocalVaultStorage};

use crate::error::MobileError;
use crate::types::{
    DocumentView, ImportedAttachmentDto, IndexStateDto, QuickNoteInput, QuickNoteResult,
    SyncBadgeDto,
};

const STREAM_BUFFER_BYTES: usize = 64 * 1024;
const MAX_TITLE_STEM_CHARS: usize = 48;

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

pub(crate) fn execute_capture_quick_note(
    storage: &LocalVaultStorage,
    index: &LocalVaultIndex,
    vault_id: VaultId,
    op_id: OperationId,
    req: &QuickNoteInput,
) -> Result<QuickNoteResult, MobileError> {
    let vault = storage.state_db().get_vault(vault_id)?;

    // Step 1: Idempotent replay check BEFORE copying any attachments so retries after
    // process kill never duplicate files or create a second inbox note.
    if let Some(existing) = storage.state_db().lookup_operation(op_id)? {
        if existing.vault_id != vault_id.to_string() || existing.op_kind != "create_document" {
            return Err(MobileError::RevisionConflict {
                message: "operation_id already belongs to a different operation or vault"
                    .to_string(),
            });
        }
        if existing.status == "committed"
            && let Some(json) = existing.result_json
        {
            let opened = serde_json::from_str::<OpenedDocument>(&json).map_err(|err| {
                MobileError::internal(format!(
                    "corrupt cached create_document journal payload: {err}"
                ))
            })?;
            let imported_attachments =
                reconstruct_replay_attachments(storage, vault_id, &vault.root_path, &opened);
            let index_state = match index.index_single_path(vault_id, &opened.relative_path) {
                Ok(()) => IndexStateDto::Ready,
                Err(err) => {
                    warn!(error = %err, "failed to refresh FTS5 index on quick-note replay");
                    index.mark_vault_stale(vault_id);
                    IndexStateDto::Stale
                }
            };
            return Ok(QuickNoteResult {
                document: DocumentView::from(opened),
                imported_attachments,
                index_state,
                sync_badge: SyncBadgeDto::SavedLocal,
                replayed: true,
            });
        }
    }

    // Step 2: Validate inbox folder and payload content.
    let inbox_trimmed = req.inbox_folder.trim();
    let inbox_rel = if inbox_trimmed.is_empty() {
        "Inbox".to_string()
    } else {
        validate_relative_path(inbox_trimmed, true)?
    };

    let body_text = req.text.trim();
    let source_url = req
        .source_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if body_text.is_empty() && source_url.is_none() && req.attachment_temp_paths.is_empty() {
        return Err(MobileError::invalid_input(
            "闪念正文、来源链接与附件不能同时为空",
        ));
    }

    // Step 3: Validate every attachment source path upfront before writing anything to the vault.
    let validated_sources = validate_attachment_sources(&req.attachment_temp_paths)?;

    // Step 4: Copy attachments safely into `<inbox_folder>/assets/` with rollback on failure.
    let mut created_attachments: Vec<(PathBuf, String)> =
        Vec::with_capacity(validated_sources.len());
    let mut imported_dtos: Vec<ImportedAttachmentDto> = Vec::with_capacity(validated_sources.len());

    if !validated_sources.is_empty() {
        let assets_dir_rel = if inbox_rel.is_empty() {
            "assets".to_string()
        } else {
            format!("{inbox_rel}/assets")
        };
        let assets_dir_abs = resolve_within_vault(&vault.root_path, &assets_dir_rel, false)?;
        if assets_dir_abs.exists() {
            if !assets_dir_abs.is_dir() {
                return Err(MobileError::invalid_input(format!(
                    "无法创建闪念附件目录：同路径已存在非目录文件 `{assets_dir_rel}`"
                )));
            }
        } else {
            std::fs::create_dir_all(&assets_dir_abs).map_err(|err| {
                MobileError::permission_denied(format!(
                    "无法创建闪念附件目录 `{assets_dir_rel}`: {err}"
                ))
            })?;
            let _ = sync_parent_dir(&assets_dir_abs);
        }
        // Re-verify created directory stays strictly inside vault root.
        let verified_assets_dir = resolve_within_vault(&vault.root_path, &assets_dir_rel, true)?;
        if !verified_assets_dir.is_dir() {
            return Err(MobileError::invalid_input(format!(
                "闪念附件目录 `{assets_dir_rel}` 不是有效目录"
            )));
        }

        for src in &validated_sources {
            match copy_attachment_streaming(
                storage,
                vault_id,
                &vault.root_path,
                &assets_dir_rel,
                src,
            ) {
                Ok((dest_abs, dto)) => {
                    created_attachments.push((dest_abs, dto.vault_relative_path.clone()));
                    imported_dtos.push(dto);
                }
                Err(err) => {
                    rollback_created_attachments(storage, vault_id, &created_attachments);
                    return Err(err);
                }
            }
        }
    }

    // Step 5: Build clean source-first Markdown note and commit atomically via `create_document`.
    let now = SystemTime::now();
    let (file_stamp, iso_stamp) = format_utc_timestamps(now);
    let display_title = derive_display_title(req.title.as_deref(), body_text, &file_stamp);
    let file_stem = derive_filename_stem(req.title.as_deref(), body_text, &file_stamp);
    let relative_path = if inbox_rel.is_empty() {
        format!("{file_stem}.md")
    } else {
        format!("{inbox_rel}/{file_stem}.md")
    };
    let normalized_tags = normalize_tags(&req.tags);
    let markdown = render_quick_note_markdown(
        &display_title,
        &iso_stamp,
        body_text,
        source_url,
        &normalized_tags,
        &imported_dtos,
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
            return Err(err.into());
        }
    };

    // Step 6: Immediately index the newly created Markdown note in FTS5 so it is searchable offline.
    // Never fail a committed local write if derived indexing reports an error.
    let index_state = match index.index_single_path(vault_id, &opened.relative_path) {
        Ok(()) => IndexStateDto::Ready,
        Err(err) => {
            warn!(
                vault_id = %vault_id,
                path = %opened.relative_path,
                error = %err,
                "quick-note saved locally but FTS5 single-path indexing failed"
            );
            index.mark_vault_stale(vault_id);
            IndexState::Stale.into()
        }
    };

    Ok(QuickNoteResult {
        document: DocumentView::from(opened),
        imported_attachments: imported_dtos,
        index_state,
        sync_badge: SyncBadgeDto::SavedLocal,
        replayed: false,
    })
}

fn validate_attachment_sources(
    raw_paths: &[String],
) -> Result<Vec<ValidatedAttachmentSource>, MobileError> {
    if raw_paths.len() > MAX_IMPORT_SOURCES {
        return Err(MobileError::TooLarge {
            message: format!(
                "单次闪念最多支持导入 {MAX_IMPORT_SOURCES} 个附件（当前 {} 个）",
                raw_paths.len()
            ),
        });
    }

    let mut total_bytes = 0u64;
    let mut out = Vec::with_capacity(raw_paths.len());
    for raw in raw_paths {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(MobileError::invalid_input("附件临时路径不能为空"));
        }
        let path = PathBuf::from(trimmed);
        let sym_meta = std::fs::symlink_metadata(&path).map_err(|err| {
            let msg = format!("无法读取附件临时文件 `{trimmed}`: {err}");
            if err.kind() == std::io::ErrorKind::NotFound {
                MobileError::NotFound { message: msg }
            } else {
                MobileError::SourceUnreadable { message: msg }
            }
        })?;
        if sym_meta.file_type().is_symlink() {
            return Err(MobileError::permission_denied(format!(
                "拒绝导入符号链接附件 `{trimmed}`"
            )));
        }
        if !sym_meta.is_file() {
            return Err(MobileError::invalid_input(format!(
                "附件路径 `{trimmed}` 不是普通文件"
            )));
        }
        let byte_len = sym_meta.len();
        if byte_len > MAX_IMPORT_FILE_BYTES {
            return Err(MobileError::TooLarge {
                message: format!(
                    "附件 `{trimmed}` 大小（{byte_len} 字节）超过单文件上限（{MAX_IMPORT_FILE_BYTES} 字节）"
                ),
            });
        }
        total_bytes = total_bytes.saturating_add(byte_len);
        if total_bytes > MAX_IMPORT_TOTAL_BYTES {
            return Err(MobileError::TooLarge {
                message: format!(
                    "闪念附件总大小（{total_bytes} 字节）超过单次上限（{MAX_IMPORT_TOTAL_BYTES} 字节）"
                ),
            });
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
    Ok(out)
}

fn copy_attachment_streaming(
    storage: &LocalVaultStorage,
    vault_id: VaultId,
    vault_root: &Path,
    assets_dir_rel: &str,
    src: &ValidatedAttachmentSource,
) -> Result<(PathBuf, ImportedAttachmentDto), MobileError> {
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
                return Err(MobileError::permission_denied(format!(
                    "无法创建闪念附件目标文件 `{vault_rel}`: {err}"
                )));
            }
        };

        let copy_result = stream_copy_and_hash(&src.src_path, &mut dest_file);
        match copy_result {
            Ok((copied_bytes, revision)) => {
                if let Err(err) = dest_file.sync_all() {
                    drop(dest_file);
                    let _ = std::fs::remove_file(&dest_abs);
                    return Err(MobileError::internal(format!(
                        "闪念附件落盘刷盘失败 `{vault_rel}`: {err}"
                    )));
                }
                drop(dest_file);
                let _ = sync_parent_dir(&dest_abs);

                let source_id = storage
                    .state_db()
                    .get_or_create_source_identity(vault_id, &vault_rel, Some(&revision))
                    .ok()
                    .map(|id| id.source_id.to_string());
                let markdown_rel = format!("assets/{candidate_name}");
                let is_image = is_image_path(&candidate_name);

                return Ok((
                    dest_abs,
                    ImportedAttachmentDto {
                        source_id,
                        vault_relative_path: vault_rel,
                        markdown_relative_path: markdown_rel,
                        original_name: src.original_name.clone(),
                        byte_len: copied_bytes,
                        revision: revision.to_string(),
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

    Err(MobileError::Busy {
        message: format!("无法为附件 `{}` 分配不冲突的目标文件名", src.original_name),
    })
}

fn stream_copy_and_hash(
    src_path: &Path,
    dest_file: &mut File,
) -> Result<(u64, SourceRevision), MobileError> {
    let mut reader = File::open(src_path).map_err(|err| MobileError::SourceUnreadable {
        message: format!("无法打开附件临时文件 `{}`: {err}", src_path.display()),
    })?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; STREAM_BUFFER_BYTES];
    let mut total = 0u64;

    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|err| MobileError::SourceUnreadable {
                message: format!("读取附件临时文件失败 `{}`: {err}", src_path.display()),
            })?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > MAX_IMPORT_FILE_BYTES {
            return Err(MobileError::TooLarge {
                message: format!(
                    "附件在读取期间超过单文件大小上限（{MAX_IMPORT_FILE_BYTES} 字节）"
                ),
            });
        }
        hasher.update(&buf[..n]);
        dest_file
            .write_all(&buf[..n])
            .map_err(|err| MobileError::internal(format!("写入附件文件失败: {err}")))?;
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
) -> Vec<ImportedAttachmentDto> {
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
            .and_then(|id| id.last_known_revision.as_ref())
            .map(ToString::to_string)
            .unwrap_or_default();
        let original_name = clean_rel
            .rsplit('/')
            .next()
            .unwrap_or(&clean_rel)
            .to_string();
        out.push(ImportedAttachmentDto {
            source_id: identity.map(|id| id.source_id.to_string()),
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

fn normalize_tags(raw_tags: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in raw_tags {
        let trimmed = raw.trim().trim_start_matches('#').trim();
        if trimmed.is_empty() {
            continue;
        }
        // Keep tags clean on a single YAML line.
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
    attachments: &[ImportedAttachmentDto],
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

    // Howard Hinnant's civil_from_days algorithm (exact proleptic Gregorian calendar).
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

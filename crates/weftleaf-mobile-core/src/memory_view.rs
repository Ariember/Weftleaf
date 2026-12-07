//! Read-only `VaultKind::Memory` card listing and detail projection for mobile (ANDROID_SPEC §06 M4).
//!
//! Mobile M4 reserves a strictly read-only memory-card viewer backed by `weftleaf-core`'s
//! frontmatter/description parser and `weftleaf-storage`'s `state.sqlite` metadata.
//! All memory mutations remain governed by Desktop / controlled MCP workflows.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use weftleaf_core::{
    MemoryScope, VaultId, VaultKind, VaultStoragePort, effective_description, extract_memory_body,
    extract_memory_header,
};
use weftleaf_storage::{LocalVaultStorage, VaultFileKind, VaultScanScope, scan_vault_files};

use crate::error::MobileError;
use crate::types::{MemoryScopeDto, TextEncodingDto};

const DEFAULT_MEMORY_PAGE_LIMIT: usize = 50;
const MAX_MEMORY_PAGE_LIMIT: usize = 200;
const MAX_MEMORY_CARD_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ListMemoryCardsInput {
    pub vault_id: String,
    #[uniffi(default = None)]
    pub query: Option<String>,
    #[uniffi(default = None)]
    pub tag_filter: Option<String>,
    #[uniffi(default = None)]
    pub cursor: Option<u64>,
    #[uniffi(default = None)]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct MemoryCardSummaryDto {
    pub vault_id: String,
    pub source_id: Option<String>,
    pub relative_path: String,
    pub short_id: Option<String>,
    pub title: String,
    pub description: String,
    pub tags: Vec<String>,
    pub is_protected: bool,
    pub memory_scope: Option<MemoryScopeDto>,
    pub modified_unix_ms: Option<i64>,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct MemoryCardPageDto {
    pub vault_id: String,
    pub vault_name: String,
    pub memory_scope: Option<MemoryScopeDto>,
    pub read_only: bool,
    pub cards: Vec<MemoryCardSummaryDto>,
    pub total_count: u64,
    pub next_cursor: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct MemoryCardDetailDto {
    pub vault_id: String,
    pub source_id: Option<String>,
    pub relative_path: String,
    pub short_id: Option<String>,
    pub title: String,
    pub description: String,
    pub body_markdown: String,
    pub raw_markdown: String,
    pub tags: Vec<String>,
    pub is_protected: bool,
    pub memory_scope: Option<MemoryScopeDto>,
    pub encoding: TextEncodingDto,
    pub modified_unix_ms: Option<i64>,
    pub size_bytes: u64,
    pub read_only: bool,
}

pub(crate) fn ensure_notes_vault_writable(
    storage: &LocalVaultStorage,
    vault_id: VaultId,
    operation: &str,
) -> Result<(), MobileError> {
    let vault = storage.state_db().get_vault(vault_id)?;
    if vault.kind == VaultKind::Memory {
        return Err(MobileError::permission_denied(format!(
            "记忆库（VaultKind::Memory）在移动端为只读视图，禁止执行 `{operation}`；请在桌面端或受控 MCP 客户端治理记忆条目。"
        )));
    }
    Ok(())
}

pub(crate) fn execute_list_memory_cards(
    storage: &LocalVaultStorage,
    vault_id: VaultId,
    req: &ListMemoryCardsInput,
) -> Result<MemoryCardPageDto, MobileError> {
    let vault = storage.state_db().get_vault(vault_id)?;
    if vault.kind != VaultKind::Memory {
        return Err(MobileError::invalid_input(format!(
            "仓库 `{}` 不是记忆库（VaultKind::Memory），无法打开只读记忆卡视图",
            vault.display_name
        )));
    }

    let offset = usize::try_from(req.cursor.unwrap_or(0))
        .map_err(|_| MobileError::invalid_input("cursor exceeds platform usize range"))?;
    let limit = req
        .limit
        .map(|l| (l as usize).clamp(1, MAX_MEMORY_PAGE_LIMIT))
        .unwrap_or(DEFAULT_MEMORY_PAGE_LIMIT);

    let db_entries = storage
        .state_db()
        .list_memory_entries_for_vault(vault_id, false, false)
        .unwrap_or_default();
    let db_by_path: HashMap<String, weftleaf_core::MemoryEntrySummary> = db_entries
        .into_iter()
        .map(|entry| (entry.relative_path.clone(), entry))
        .collect();

    let cancel = AtomicBool::new(false);
    let scan = scan_vault_files(
        Path::new(&vault.root_path),
        Some(vault_id),
        VaultScanScope::MarkdownOnly,
        &cancel,
    )?;
    if let Some(err) = scan.traversal_error {
        return Err(MobileError::from(err));
    }

    let scope_dto = vault.memory_scope.map(MemoryScopeDto::from);
    let query_lower = req
        .query
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase);
    let tag_filter_lower = req
        .tag_filter
        .as_deref()
        .map(|s| s.trim().trim_start_matches('#').to_lowercase())
        .filter(|s| !s.is_empty());

    let mut cards = Vec::with_capacity(scan.files.len());
    for file in scan.files {
        if file.kind != VaultFileKind::Markdown || file.file_size > MAX_MEMORY_CARD_BYTES {
            continue;
        }
        let abs_path = Path::new(&vault.root_path).join(&file.relative_path);
        let raw_bytes = match std::fs::read(&abs_path) {
            Ok(bytes) => bytes,
            Err(_) => continue,
        };
        let raw_text = String::from_utf8_lossy(&raw_bytes);
        let header = extract_memory_header(&raw_text);
        let db_meta = db_by_path.get(&file.relative_path);

        let fallback_title = Path::new(&file.relative_path)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| file.relative_path.clone());
        let title = db_meta
            .map(|m| m.title.clone())
            .filter(|t| !t.trim().is_empty())
            .or_else(|| header.h1_title.clone())
            .unwrap_or(fallback_title);
        let description = db_meta
            .map(|m| m.description.clone())
            .filter(|d| !d.trim().is_empty())
            .unwrap_or_else(|| effective_description(&header));
        let tags = header.tags;
        let source_id = db_meta
            .map(|m| m.source_id.to_string())
            .or_else(|| {
                storage
                    .state_db()
                    .find_source_identity_by_path(vault_id, &file.relative_path)
                    .ok()
                    .flatten()
                    .map(|id| id.source_id.to_string())
            });
        let is_protected = db_meta
            .map(|m| m.protected)
            .unwrap_or(vault.memory_scope == Some(MemoryScope::Global));

        if let Some(ref tag_q) = tag_filter_lower
            && !tags.iter().any(|t| t.to_lowercase() == *tag_q)
        {
            continue;
        }
        if let Some(ref q) = query_lower {
            let matches_title = title.to_lowercase().contains(q);
            let matches_desc = description.to_lowercase().contains(q);
            let matches_path = file.relative_path.to_lowercase().contains(q);
            let matches_tag = tags.iter().any(|t| t.to_lowercase().contains(q));
            let matches_short = db_meta
                .map(|m| m.short_id.to_lowercase().contains(q))
                .unwrap_or(false);
            if !(matches_title || matches_desc || matches_path || matches_tag || matches_short) {
                continue;
            }
        }

        cards.push(MemoryCardSummaryDto {
            vault_id: vault_id.to_string(),
            source_id,
            relative_path: file.relative_path,
            short_id: db_meta.map(|m| m.short_id.clone()),
            title,
            description,
            tags,
            is_protected,
            memory_scope: scope_dto,
            modified_unix_ms: file.modified_at_ms,
            size_bytes: file.file_size,
        });
    }

    cards.sort_by(|a, b| {
        b.modified_unix_ms
            .unwrap_or(0)
            .cmp(&a.modified_unix_ms.unwrap_or(0))
            .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
    });

    let total_count = cards.len() as u64;
    let page_cards: Vec<MemoryCardSummaryDto> =
        cards.into_iter().skip(offset).take(limit).collect();
    let next_offset = (offset + page_cards.len()) as u64;
    let next_cursor = (next_offset < total_count).then_some(next_offset);

    Ok(MemoryCardPageDto {
        vault_id: vault_id.to_string(),
        vault_name: vault.display_name,
        memory_scope: scope_dto,
        read_only: true,
        cards: page_cards,
        total_count,
        next_cursor,
    })
}

pub(crate) fn execute_read_memory_card(
    storage: &LocalVaultStorage,
    vault_id: VaultId,
    relative_path: &str,
) -> Result<MemoryCardDetailDto, MobileError> {
    let vault = storage.state_db().get_vault(vault_id)?;
    if vault.kind != VaultKind::Memory {
        return Err(MobileError::invalid_input(format!(
            "仓库 `{}` 不是记忆库（VaultKind::Memory）",
            vault.display_name
        )));
    }

    let opened = storage.open_document(vault_id, relative_path)?;
    let header = extract_memory_header(&opened.content);
    let body_markdown = extract_memory_body(&opened.content);

    let db_meta = storage
        .state_db()
        .list_memory_entries_for_vault(vault_id, true, false)
        .ok()
        .and_then(|list| {
            list.into_iter()
                .find(|entry| entry.relative_path == opened.relative_path)
        });

    let fallback_title = Path::new(&opened.relative_path)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| opened.relative_path.clone());
    let title = db_meta
        .as_ref()
        .map(|m| m.title.clone())
        .filter(|t| !t.trim().is_empty())
        .or_else(|| header.h1_title.clone())
        .unwrap_or(fallback_title);
    let description = db_meta
        .as_ref()
        .map(|m| m.description.clone())
        .filter(|d| !d.trim().is_empty())
        .unwrap_or_else(|| effective_description(&header));
    let tags = header.tags;
    let is_protected = db_meta
        .as_ref()
        .map(|m| m.protected)
        .unwrap_or(vault.memory_scope == Some(MemoryScope::Global));

    let abs_path = Path::new(&vault.root_path).join(&opened.relative_path);
    let meta = std::fs::metadata(&abs_path).ok();
    let size_bytes = meta
        .as_ref()
        .map(|m| m.len())
        .unwrap_or(opened.content.len() as u64);
    let modified_unix_ms = meta
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64);

    Ok(MemoryCardDetailDto {
        vault_id: vault_id.to_string(),
        source_id: Some(opened.source_id.to_string()),
        relative_path: opened.relative_path,
        short_id: db_meta.map(|m| m.short_id),
        title,
        description,
        body_markdown,
        raw_markdown: opened.content,
        tags,
        is_protected,
        memory_scope: vault.memory_scope.map(MemoryScopeDto::from),
        encoding: opened.encoding.into(),
        modified_unix_ms,
        size_bytes,
        read_only: true,
    })
}

//! Offline quick-note capture & inbox listing (`capture_quick_note`, `list_inbox_notes`).
//!
//! Thin UniFFI adapter delegating 100% of storage logic to `weftleaf_storage::quick_note` so
//! Desktop, CLI, and Android share identical Markdown formatting, streaming BLAKE3 attachment copy,
//! rollback semantics, and `OperationId` idempotent replay.

use weftleaf_core::{CaptureQuickNoteRequest, ListInboxNotesRequest, OperationId, VaultId};
use weftleaf_storage::{LocalVaultIndex, LocalVaultStorage};

use crate::error::MobileError;
use crate::types::{
    DocumentView, ImportedAttachmentDto, InboxNoteSummaryDto, InboxNotesPageDto,
    ListInboxNotesInput, QuickNoteInput, QuickNoteResult, SyncBadgeDto,
};

pub(crate) fn execute_capture_quick_note(
    storage: &LocalVaultStorage,
    index: &LocalVaultIndex,
    vault_id: VaultId,
    op_id: OperationId,
    req: &QuickNoteInput,
) -> Result<QuickNoteResult, MobileError> {
    let core_req = CaptureQuickNoteRequest {
        vault_id,
        inbox_folder: req.inbox_folder.clone(),
        title: req.title.clone(),
        text: req.text.clone(),
        source_url: req.source_url.clone(),
        tags: req.tags.clone(),
        attachment_paths: req.attachment_temp_paths.clone(),
        inline_images: Vec::new(),
        operation_id: op_id,
    };

    let res = weftleaf_storage::execute_capture_quick_note(storage, Some(index), &core_req)?;
    Ok(QuickNoteResult {
        document: DocumentView::from(res.document),
        imported_attachments: res
            .imported_attachments
            .into_iter()
            .map(|att| ImportedAttachmentDto {
                source_id: att.source_id.map(|id| id.to_string()),
                vault_relative_path: att.vault_relative_path,
                markdown_relative_path: att.markdown_relative_path,
                original_name: att.original_name,
                byte_len: att.byte_len,
                revision: att.revision.to_string(),
                is_image: att.is_image,
            })
            .collect(),
        index_state: res.index_state.into(),
        sync_badge: SyncBadgeDto::SavedLocal,
        replayed: res.replayed,
    })
}

pub(crate) fn execute_list_inbox_notes(
    storage: &LocalVaultStorage,
    vault_id: VaultId,
    req: &ListInboxNotesInput,
) -> Result<InboxNotesPageDto, MobileError> {
    let core_req = ListInboxNotesRequest {
        vault_id,
        inbox_folder: req.inbox_folder.clone(),
        limit: req.limit.map(|v| v as usize),
    };
    let res = weftleaf_storage::list_inbox_notes(storage, &core_req)?;
    Ok(InboxNotesPageDto {
        vault_id: res.vault_id.to_string(),
        inbox_folder: res.inbox_folder,
        notes: res
            .notes
            .into_iter()
            .map(|n| InboxNoteSummaryDto {
                source_id: n.source_id.map(|id| id.to_string()),
                relative_path: n.relative_path,
                title: n.title,
                snippet: n.snippet,
                created_at: n.created_at,
                source_url: n.source_url,
                tags: n.tags,
                attachment_count: n.attachment_count as u64,
                modified_unix_ms: n.modified_unix_ms,
                size_bytes: n.size_bytes,
            })
            .collect(),
        total_count: res.total_count as u64,
    })
}

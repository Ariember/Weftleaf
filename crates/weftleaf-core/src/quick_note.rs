use serde::{Deserialize, Serialize};

use crate::document::OpenedDocument;
use crate::index::LocalImageFormat;
use crate::model::{IndexState, OperationId, SourceId, SourceRevision, VaultId};
use crate::shortcuts::{canonicalize_keystroke, parse_keystroke};

/// Default vault-relative folder for offline fleeting-thought captures (`CLOUD_SYNC_SPEC` §07.3).
pub const DEFAULT_INBOX_FOLDER: &str = "Inbox";

/// Default Windows global hotkey for opening the offline fleeting-thought inbox.
pub const DEFAULT_GLOBAL_QUICK_CAPTURE_HOTKEY: &str = "alt-shift-n";

/// Default number of recent inbox notes returned by `list_inbox_notes`.
pub const DEFAULT_INBOX_LIST_LIMIT: usize = 50;

/// Hard upper bound on inbox notes returned in one listing frame.
pub const MAX_INBOX_LIST_LIMIT: usize = 200;

/// Maximum number of inline clipboard images attached in a single quick-note capture.
pub const MAX_QUICK_NOTE_INLINE_IMAGES: usize = 10;

/// Validated inline image bytes (e.g. from desktop clipboard screenshot paste) attached to a quick note.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuickNoteInlineImage {
    pub bytes: Vec<u8>,
    pub format: LocalImageFormat,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_name: Option<String>,
}

/// Cross-platform offline fleeting-thought capture request shared by desktop, CLI, and mobile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureQuickNoteRequest {
    pub vault_id: VaultId,
    /// Vault-relative inbox folder (empty defaults to `"Inbox"`).
    #[serde(default)]
    pub inbox_folder: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default)]
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Local file paths on disk to stream losslessly into `<inbox_folder>/assets/`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachment_paths: Vec<String>,
    /// Optional in-memory pasted images (e.g. desktop clipboard bitmaps) to save losslessly.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inline_images: Vec<QuickNoteInlineImage>,
    /// Idempotency key backed by `state.sqlite::operation_journal`.
    pub operation_id: OperationId,
}

/// Metadata for a single attachment saved alongside a fleeting-thought note.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuickNoteImportedAttachment {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<SourceId>,
    pub vault_relative_path: String,
    pub markdown_relative_path: String,
    pub original_name: String,
    pub byte_len: u64,
    pub revision: SourceRevision,
    pub is_image: bool,
}

/// Result returned after committing an offline fleeting-thought capture.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureQuickNoteResponse {
    pub document: OpenedDocument,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub imported_attachments: Vec<QuickNoteImportedAttachment>,
    pub index_state: IndexState,
    pub replayed: bool,
}

/// Lightweight summary of a recent fleeting-thought note inside the inbox folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxNoteSummary {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<SourceId>,
    pub relative_path: String,
    pub title: String,
    pub snippet: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    pub attachment_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified_unix_ms: Option<i64>,
    pub size_bytes: u64,
}

/// Request to list recent notes inside a vault's fleeting-thought inbox folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListInboxNotesRequest {
    pub vault_id: VaultId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inbox_folder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

/// Response listing recent fleeting-thought notes ordered newest-first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListInboxNotesResponse {
    pub vault_id: VaultId,
    pub inbox_folder: String,
    pub notes: Vec<InboxNoteSummary>,
    pub total_count: usize,
}

/// Pending desktop activation intent dispatched by `weftleafd` (e.g. Windows global hotkey or tray).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopUiIntent {
    OpenQuickCapture,
}

/// Normalizes a user-configured inbox folder into a safe vault-relative directory path,
/// falling back to [`DEFAULT_INBOX_FOLDER`] when empty or invalid.
pub fn normalize_inbox_folder(raw: &str) -> String {
    let trimmed = raw.trim().replace('\\', "/");
    let stripped = trimmed.trim_matches('/');
    if stripped.is_empty() || stripped.len() > 120 {
        return DEFAULT_INBOX_FOLDER.to_string();
    }
    let mut parts = Vec::new();
    for seg in stripped.split('/') {
        let s = seg.trim();
        if s.is_empty()
            || s == "."
            || s == ".."
            || s.eq_ignore_ascii_case(".weftleaf")
            || s.eq_ignore_ascii_case(".git")
            || s.contains('\0')
            || s.chars()
                .any(|c| matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') || (c as u32) < 0x20)
        {
            return DEFAULT_INBOX_FOLDER.to_string();
        }
        parts.push(s);
    }
    if parts.is_empty() {
        DEFAULT_INBOX_FOLDER.to_string()
    } else {
        parts.join("/")
    }
}

/// Validates and canonicalizes a Windows global hotkey string (e.g. `"alt-shift-n"`).
///
/// Requires at least one modifier (`ctrl`/`alt`/`shift`) and a single printable letter/digit,
/// `space`, or function key (`f1`..=`f12`) so it maps deterministically to Win32 `RegisterHotKey`.
pub fn normalize_global_hotkey(raw: &str) -> Option<String> {
    let normalized_sep = raw.trim().replace('+', "-").replace(' ', "");
    let canon = canonicalize_keystroke(&normalized_sep)?;
    let parsed = parse_keystroke(&canon)?;
    if !(parsed.ctrl || parsed.alt || parsed.shift) {
        return None;
    }
    let key = parsed.key.as_str();
    let valid_key = (key.len() == 1 && key.bytes().all(|b| b.is_ascii_alphanumeric()))
        || key == "space"
        || matches!(
            key,
            "f1" | "f2" | "f3" | "f4" | "f5" | "f6" | "f7" | "f8" | "f9" | "f10" | "f11" | "f12"
        );
    valid_key.then_some(canon)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_inbox_folder_handles_valid_and_unsafe_paths() {
        assert_eq!(normalize_inbox_folder(""), "Inbox");
        assert_eq!(
            normalize_inbox_folder("  /Inbox/Fleeting\\ "),
            "Inbox/Fleeting"
        );
        assert_eq!(normalize_inbox_folder("../escape"), "Inbox");
        assert_eq!(normalize_inbox_folder(".weftleaf/inbox"), "Inbox");
        assert_eq!(normalize_inbox_folder("闪念/收件箱"), "闪念/收件箱");
    }

    #[test]
    fn normalize_global_hotkey_requires_modifier_and_supported_key() {
        assert_eq!(
            normalize_global_hotkey("Alt+Shift+N"),
            Some("alt-shift-n".to_string())
        );
        assert_eq!(
            normalize_global_hotkey("ctrl-alt-space"),
            Some("ctrl-alt-space".to_string())
        );
        assert_eq!(normalize_global_hotkey("n"), None);
        assert_eq!(normalize_global_hotkey("ctrl-enter"), None);
    }
}

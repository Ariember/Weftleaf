//! Document operations and modal workflows for Move File, Merge Note, and Version History.

use std::time::{SystemTime, UNIX_EPOCH};

use gpui_kit::{Context, Window};
use similar::{ChangeTag, TextDiff};
use weftleaf_core::{
    BufferRevision, CreateDocumentSnapshotRequest, ExistingPropertyAction, LineEnding,
    MergeDocumentsRequest, MoveDocumentRequest, NotePropertyValue, OperationId, QuickOpenRequest,
    RestoreDocumentSnapshotRequest, SaveDocumentOutcome, SnapshotId, VaultKind, is_markdown_path,
    parse_property_list_input, plan_upsert_frontmatter_property, validate_property_key,
    validate_relative_folder_path,
};

use crate::tabs::TabId;
use crate::view_models::{
    ActiveOverlay, AddPropertyModalState, MergeNoteModalState, MoveDocumentModalState,
    PropertyValueKind, SaveState, VersionHistoryModalState, VersionHistoryViewMode, parent_dir,
};
use crate::views::{WeftleafApp, display_note_name};

/// Maximum diff lines materialized in the Version History comparison view to keep rendering smooth.
const MAX_DIFF_LINES: usize = 1_500;

/// Quick-pick preset for common YAML frontmatter note properties.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PropertyPreset {
    pub key: &'static str,
    pub label: &'static str,
    pub kind: PropertyValueKind,
    pub prefill_today: bool,
}

pub(crate) const PROPERTY_PRESETS: &[PropertyPreset] = &[
    PropertyPreset {
        key: "tags",
        label: "tags (标签)",
        kind: PropertyValueKind::List,
        prefill_today: false,
    },
    PropertyPreset {
        key: "aliases",
        label: "aliases (别名)",
        kind: PropertyValueKind::List,
        prefill_today: false,
    },
    PropertyPreset {
        key: "description",
        label: "description (简介)",
        kind: PropertyValueKind::Text,
        prefill_today: false,
    },
    PropertyPreset {
        key: "date",
        label: "date (日期)",
        kind: PropertyValueKind::Text,
        prefill_today: true,
    },
    PropertyPreset {
        key: "author",
        label: "author (作者)",
        kind: PropertyValueKind::Text,
        prefill_today: false,
    },
    PropertyPreset {
        key: "status",
        label: "status (状态)",
        kind: PropertyValueKind::Text,
        prefill_today: false,
    },
];

/// Formats current UTC date as `YYYY-MM-DD` without extra date dependencies.
pub(crate) fn current_date_ymd() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let days = (secs / 86_400) as i64;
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
    format!("{year:04}-{m:02}-{d:02}")
}

/// Builds a typed [`NotePropertyValue`] from the modal inputs for preview or commit.
pub(crate) fn build_note_property_value(
    key: &str,
    kind: PropertyValueKind,
    raw_value: &str,
    bool_value: bool,
) -> NotePropertyValue {
    match kind {
        PropertyValueKind::Text => NotePropertyValue::Text(raw_value.trim().to_string()),
        PropertyValueKind::List => {
            let is_tags = matches!(key.trim().to_ascii_lowercase().as_str(), "tags" | "tag");
            NotePropertyValue::List(parse_property_list_input(raw_value, is_tags))
        }
        PropertyValueKind::Boolean => NotePropertyValue::Boolean(bool_value),
        PropertyValueKind::Number => NotePropertyValue::Number(raw_value.trim().to_string()),
    }
}

/// Option presented inside the "将文件移动到..." folder picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MoveFolderOption {
    Existing(String),
    CreateNew(String),
}

impl MoveFolderOption {
    pub(crate) fn target_dir(&self) -> &str {
        match self {
            Self::Existing(dir) | Self::CreateNew(dir) => dir,
        }
    }

    pub(crate) fn is_create_new(&self) -> bool {
        matches!(self, Self::CreateNew(_))
    }
}

/// Filters vault directories for the move-file picker and offers a "create new folder" option
/// when the user enters a valid relative folder path that does not yet exist.
pub(crate) fn filtered_move_folders(
    folders: &[String],
    raw_query: &str,
) -> Vec<MoveFolderOption> {
    let trimmed = raw_query.trim();
    let needle = trimmed.to_ascii_lowercase();
    let mut out: Vec<MoveFolderOption> = folders
        .iter()
        .filter(|dir| {
            if needle.is_empty() {
                return true;
            }
            if dir.is_empty() {
                return "/".contains(&needle)
                    || "根目录".contains(trimmed)
                    || "root".contains(&needle);
            }
            dir.to_ascii_lowercase().contains(&needle)
        })
        .cloned()
        .map(MoveFolderOption::Existing)
        .collect();

    if !trimmed.is_empty()
        && let Ok(clean) = validate_relative_folder_path(trimmed)
        && !clean.is_empty()
        && !folders.iter().any(|f| f.eq_ignore_ascii_case(&clean))
    {
        out.push(MoveFolderOption::CreateNew(clean));
    }

    out
}

/// Formats a vault-relative folder path for display (`""` -> `笔记库根目录 (/)`).
pub(crate) fn display_folder_label(dir: &str) -> String {
    if dir.is_empty() {
        "笔记库根目录 (/)".to_string()
    } else {
        dir.to_string()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DiffLineKind {
    Context,
    Added,
    Removed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiffLine {
    pub kind: DiffLineKind,
    pub old_line: Option<usize>,
    pub new_line: Option<usize>,
    pub text: String,
}

/// Computes bounded line-by-line diff comparing a historical snapshot (`old`) against current
/// document text (`new`). Returns `(lines, truncated)`.
pub(crate) fn compute_line_diff(old: &str, new: &str) -> (Vec<DiffLine>, bool) {
    let diff = TextDiff::from_lines(old, new);
    let mut out = Vec::new();
    let mut truncated = false;
    for change in diff.iter_all_changes() {
        if out.len() >= MAX_DIFF_LINES {
            truncated = true;
            break;
        }
        let kind = match change.tag() {
            ChangeTag::Equal => DiffLineKind::Context,
            ChangeTag::Insert => DiffLineKind::Added,
            ChangeTag::Delete => DiffLineKind::Removed,
        };
        let raw = change.value().trim_end_matches(['\r', '\n']);
        out.push(DiffLine {
            kind,
            old_line: change.old_index().map(|i| i + 1),
            new_line: change.new_index().map(|i| i + 1),
            text: raw.to_string(),
        });
    }
    (out, truncated)
}

/// Translates a persisted snapshot reason code into a concise Chinese badge label.
pub(crate) fn format_snapshot_reason(reason: &str) -> &'static str {
    match reason {
        "auto_save" => "自动保存",
        "manual" => "手动快照",
        "before_restore" => "恢复前备份",
        "before_merge" => "合并前备份",
        "conflict_backup" => "冲突备份",
        _ => "历史版本",
    }
}

impl WeftleafApp {
    // ── Move File ("将文件移动到...") ──────────────────────────────────────────

    pub(crate) fn open_move_document_dialog(
        &mut self,
        relative_path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(vault_id) = self.vault.as_ref().map(|v| v.vault_id) else {
            return;
        };
        self.dismiss_inline_block_edit();
        self.vault_switcher_open = false;

        let current_dir = parent_dir(&relative_path).to_string();
        self.move_modal_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
        self.active_overlay = Some(ActiveOverlay::MoveDocument(MoveDocumentModalState {
            relative_path,
            current_dir,
            folders: vec![String::new()],
            selected: 0,
            loading: true,
            busy: false,
            error: None,
        }));
        cx.notify();

        self.latest_doc_ops_seq = self.latest_doc_ops_seq.wrapping_add(1);
        let seq = self.latest_doc_ops_seq;
        let client = self.service_client.clone();

        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client.list_vault_directories(vault_id).await;
            let _ = this.update(cx, |view, cx| {
                if view.latest_doc_ops_seq != seq {
                    return;
                }
                if let Some(ActiveOverlay::MoveDocument(state)) = view.active_overlay.as_mut() {
                    state.loading = false;
                    match res {
                        Ok(dirs) => {
                            state.folders = if dirs.is_empty() {
                                vec![String::new()]
                            } else {
                                dirs
                            };
                            // Pre-select the first folder different from `current_dir` if available.
                            if let Some(idx) = state
                                .folders
                                .iter()
                                .position(|d| !d.eq_ignore_ascii_case(&state.current_dir))
                            {
                                state.selected = idx;
                            } else {
                                state.selected = 0;
                            }
                        }
                        Err(err) => {
                            state.error = Some(err.message);
                        }
                    }
                    cx.notify();
                }
            });
        });
        self._doc_ops_task = Some(task);
    }

    pub(crate) fn confirm_move_document_selected(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ActiveOverlay::MoveDocument(state)) = self.active_overlay.clone() else {
            return;
        };
        if state.busy {
            return;
        }
        let query = self.move_modal_input.read(cx).value().to_string();
        let options = filtered_move_folders(&state.folders, &query);
        if options.is_empty() {
            if let Some(ActiveOverlay::MoveDocument(s)) = self.active_overlay.as_mut() {
                if let Err(msg) = validate_relative_folder_path(&query) {
                    s.error = Some(msg.to_string());
                } else {
                    s.error = Some("没有匹配的目标文件夹".to_string());
                }
                cx.notify();
            }
            return;
        }
        let idx = state.selected.min(options.len().saturating_sub(1));
        let chosen = options[idx].clone();
        self.execute_move_document(
            state.relative_path,
            chosen.target_dir().to_string(),
            chosen.is_create_new(),
            window,
            cx,
        );
    }

    pub(crate) fn execute_move_document(
        &mut self,
        relative_path: String,
        target_dir: String,
        create_missing_dirs: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(vault_id) = self.vault.as_ref().map(|v| v.vault_id) else {
            return;
        };
        let current_dir = parent_dir(&relative_path);
        if current_dir.eq_ignore_ascii_case(&target_dir) {
            self.close_active_overlay(window, cx);
            return;
        }

        // Flush dirty active document first so moving never races with unsaved edits.
        let mut pre_save: Option<(
            weftleaf_core::SourceId,
            BufferRevision,
            Option<weftleaf_core::LineEnding>,
            weftleaf_core::SaveDocumentRequest,
        )> = None;
        let mut expected_revision: Option<weftleaf_core::SourceRevision> = None;
        if let Some(session) = self.session.as_mut()
            && session.relative_path.eq_ignore_ascii_case(&relative_path)
        {
            if session.dirty && session.can_auto_save() {
                let (buf_rev, req) = session.begin_save(|| self.editor.current_text(cx), false);
                let saved_eol = req.options.line_ending_override;
                pre_save = Some((session.source_id, buf_rev, saved_eol, (*req).clone()));
                self._auto_save_task = None;
            } else {
                expected_revision = Some(session.base_revision.clone());
            }
        }

        if let Some(ActiveOverlay::MoveDocument(state)) = self.active_overlay.as_mut() {
            state.busy = true;
            state.error = None;
        }
        self.banner_error = None;
        self.info_notice = None;
        cx.notify();

        let client = self.service_client.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let mut active_rev = expected_revision;
            if let Some((target_source, saved_buf_rev, saved_eol, save_req)) = pre_save {
                match client.save_document(save_req).await {
                    Ok(SaveDocumentOutcome::Saved { new_revision, .. }) => {
                        active_rev = Some(new_revision.clone());
                        let _ = this.update(cx, |view, cx| {
                            if let Some(session) = view.session.as_mut()
                                && session.source_id == target_source
                            {
                                session.acknowledge_save(
                                    new_revision.clone(),
                                    saved_buf_rev,
                                    saved_eol,
                                );
                                view.editor
                                    .update_cached_revision(target_source, new_revision.clone());
                                view.tabs
                                    .sync_saved_source(target_source, &new_revision, None);
                            }
                            cx.notify();
                        });
                    }
                    Ok(SaveDocumentOutcome::Conflict {
                        expected_revision,
                        observed_revision,
                        recovery_ref,
                        reason,
                        ..
                    }) => {
                        let _ = this.update(cx, |view, cx| {
                            if let Some(session) = view.session.as_mut()
                                && session.source_id == target_source
                            {
                                session.dirty = true;
                                session.clear_pending_save();
                                session.save_state = SaveState::Conflict {
                                    expected_revision,
                                    observed_revision,
                                    recovery_ref,
                                    reason,
                                };
                            }
                            view.active_overlay = None;
                            view.info_notice = Some(
                                "保存时检测到外部冲突，已中止移动，请先处理冲突".to_string(),
                            );
                            cx.notify();
                        });
                        return;
                    }
                    Ok(SaveDocumentOutcome::CommittedWithConflict {
                        new_revision,
                        conflicting_backup_ref,
                        ..
                    }) => {
                        let _ = this.update(cx, |view, cx| {
                            if let Some(session) = view.session.as_mut()
                                && session.source_id == target_source
                            {
                                session.acknowledge_save(new_revision, saved_buf_rev, saved_eol);
                                session.save_state = SaveState::CommittedWithConflict {
                                    conflicting_backup_ref,
                                };
                            }
                            view.active_overlay = None;
                            view.info_notice = Some(
                                "保存时存在外部写入冲突，已中止移动，请先确认内容".to_string(),
                            );
                            cx.notify();
                        });
                        return;
                    }
                    Err(err) => {
                        let _ = this.update(cx, |view, cx| {
                            if let Some(session) = view.session.as_mut()
                                && session.source_id == target_source
                            {
                                session.clear_pending_save();
                                session.save_state = SaveState::Error {
                                    code: err.code,
                                    message: err.message.clone(),
                                    operation_id: err.operation_id,
                                };
                            }
                            if let Some(ActiveOverlay::MoveDocument(state)) =
                                view.active_overlay.as_mut()
                            {
                                state.busy = false;
                                state.error = Some(err.message.clone());
                            }
                            view.banner_error = Some(err);
                            cx.notify();
                        });
                        return;
                    }
                }
            }

            let move_res = client
                .move_document(MoveDocumentRequest {
                    vault_id,
                    relative_path: relative_path.clone(),
                    target_dir: target_dir.clone(),
                    expected_revision: active_rev,
                    create_missing_dirs,
                    operation_id: OperationId::new(),
                })
                .await;

            let _ = this.update_in(cx, |view, window, cx| {
                match move_res {
                    Ok(res) => {
                        view.active_overlay = None;
                        let old_rel = res.old_relative_path.clone();
                        let new_rel = res.new_relative_path.clone();

                        if let Some(session) = view.session.as_mut()
                            && session.relative_path.eq_ignore_ascii_case(&old_rel)
                        {
                            session.relative_path = new_rel.clone();
                            let sid = session.source_id;
                            if let Some(ref rev) = res.new_revision {
                                session.base_revision = rev.clone();
                                view.editor.update_cached_revision(sid, rev.clone());
                            }
                            let cloned = session.clone();
                            view.sync_active_tab_document(&cloned);
                        }
                        if let Some(canvas) = view.canvas_session.as_mut()
                            && canvas.relative_path.eq_ignore_ascii_case(&old_rel)
                        {
                            canvas.relative_path = new_rel.clone();
                            if let Some(ref rev) = res.new_revision {
                                canvas.base_revision = rev.clone();
                            }
                        }
                        if let Some(fp) = view.file_preview.as_mut()
                            && fp.preview.relative_path.eq_ignore_ascii_case(&old_rel)
                        {
                            fp.preview.relative_path = new_rel.clone();
                        }

                        if let Some(sid) = res.source_id
                            && let Some(ref rev) = res.new_revision
                        {
                            view.sync_saved_source_all_panes(sid, rev, Some(&new_rel), cx);
                        }
                        view.propagate_rename_all_panes(&old_rel, &new_rel, cx);
                        view.history.rename_note(&old_rel, &new_rel);
                        view.rename_favorite_note(&old_rel, &new_rel, cx);
                        view.current_dir = parent_dir(&new_rel).to_string();

                        view.refresh_browsed_directory(vault_id, parent_dir(&old_rel), window, cx);
                        if res.created_dir {
                            view.refresh_browsed_directory(vault_id, "", window, cx);
                        }
                        view.reveal_in_tree(&new_rel, true, window, cx);
                        if !view.sidebar_filter_input.read(cx).value().trim().is_empty() {
                            view.run_sidebar_filter(window, cx);
                        }
                        view.schedule_post_save_index_refresh(vault_id, window, cx);
                        if view
                            .vault
                            .as_ref()
                            .is_some_and(|v| v.vault_id == vault_id && v.kind == VaultKind::Memory)
                        {
                            view.refresh_memory_workspace_lists(cx);
                        }

                        let dest_label = display_folder_label(parent_dir(&new_rel));
                        view.info_notice = Some(format!("已移动至：{dest_label}"));
                        view.restore_focus(window, cx);
                    }
                    Err(err) => {
                        if let Some(ActiveOverlay::MoveDocument(state)) =
                            view.active_overlay.as_mut()
                        {
                            state.busy = false;
                            state.error = Some(err.message);
                        } else {
                            view.banner_error = Some(err);
                        }
                    }
                }
                cx.notify();
            });
        });
        self._file_op_task = Some(task);
    }

    // ── Merge Note ("将该笔记合并到...") ───────────────────────────────────────

    pub(crate) fn open_merge_note_dialog(
        &mut self,
        source_relative_path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.vault.is_none() || !is_markdown_path(&source_relative_path) {
            return;
        }
        self.dismiss_inline_block_edit();
        self.vault_switcher_open = false;

        self.merge_modal_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
        self.active_overlay = Some(ActiveOverlay::MergeNote(MergeNoteModalState {
            source_relative_path,
            candidates: Vec::new(),
            selected: 0,
            delete_source: true,
            loading: true,
            busy: false,
            error: None,
        }));
        cx.notify();
        self.refresh_merge_note_candidates(window, cx);
    }

    pub(crate) fn refresh_merge_note_candidates(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(vault_id) = self.vault.as_ref().map(|v| v.vault_id) else {
            return;
        };
        let Some(ActiveOverlay::MergeNote(state)) = self.active_overlay.as_mut() else {
            return;
        };
        let source_rel = state.source_relative_path.clone();
        state.loading = true;
        state.error = None;
        let query = self.merge_modal_input.read(cx).value().to_string();

        self.latest_doc_ops_seq = self.latest_doc_ops_seq.wrapping_add(1);
        let seq = self.latest_doc_ops_seq;
        let client = self.service_client.clone();

        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client
                .quick_open(QuickOpenRequest {
                    vault_id,
                    query,
                    tag_filter: None,
                    limit: Some(40),
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.latest_doc_ops_seq != seq {
                    return;
                }
                if let Some(ActiveOverlay::MergeNote(state)) = view.active_overlay.as_mut() {
                    state.loading = false;
                    match res {
                        Ok(items) => {
                            state.candidates = items
                                .into_iter()
                                .filter(|item| {
                                    is_markdown_path(&item.relative_path)
                                        && !item.relative_path.eq_ignore_ascii_case(&source_rel)
                                })
                                .collect();
                            state.selected = 0;
                        }
                        Err(err) => {
                            state.error = Some(err.message);
                        }
                    }
                    cx.notify();
                }
            });
        });
        self._doc_ops_task = Some(task);
    }

    pub(crate) fn toggle_merge_delete_source(&mut self, cx: &mut Context<Self>) {
        if let Some(ActiveOverlay::MergeNote(state)) = self.active_overlay.as_mut()
            && !state.busy
        {
            state.delete_source = !state.delete_source;
            cx.notify();
        }
    }

    pub(crate) fn confirm_merge_note_selected(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ActiveOverlay::MergeNote(state)) = self.active_overlay.clone() else {
            return;
        };
        if state.busy || state.loading {
            return;
        }
        let Some(chosen) = state
            .candidates
            .get(state.selected)
            .or_else(|| state.candidates.first())
        else {
            if let Some(ActiveOverlay::MergeNote(s)) = self.active_overlay.as_mut() {
                s.error = Some("请选择一个目标笔记".to_string());
                cx.notify();
            }
            return;
        };
        self.execute_merge_note(
            state.source_relative_path,
            chosen.relative_path.clone(),
            state.delete_source,
            window,
            cx,
        );
    }

    pub(crate) fn execute_merge_note(
        &mut self,
        source_relative_path: String,
        target_relative_path: String,
        delete_source: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(vault_id) = self.vault.as_ref().map(|v| v.vault_id) else {
            return;
        };
        if source_relative_path.eq_ignore_ascii_case(&target_relative_path) {
            return;
        }

        // Flush dirty active note if it is either the source or the target note.
        let mut pre_save: Option<(
            weftleaf_core::SourceId,
            BufferRevision,
            Option<weftleaf_core::LineEnding>,
            weftleaf_core::SaveDocumentRequest,
            bool, // true if active is source, false if target
        )> = None;
        let mut expected_source_rev: Option<weftleaf_core::SourceRevision> = None;
        let mut expected_target_rev: Option<weftleaf_core::SourceRevision> = None;

        if let Some(session) = self.session.as_mut() {
            let is_source = session
                .relative_path
                .eq_ignore_ascii_case(&source_relative_path);
            let is_target = session
                .relative_path
                .eq_ignore_ascii_case(&target_relative_path);
            if is_source || is_target {
                if session.dirty && session.can_auto_save() {
                    let (buf_rev, req) = session.begin_save(|| self.editor.current_text(cx), false);
                    let saved_eol = req.options.line_ending_override;
                    pre_save = Some((
                        session.source_id,
                        buf_rev,
                        saved_eol,
                        (*req).clone(),
                        is_source,
                    ));
                    self._auto_save_task = None;
                } else if is_source {
                    expected_source_rev = Some(session.base_revision.clone());
                } else {
                    expected_target_rev = Some(session.base_revision.clone());
                }
            }
        }

        if let Some(ActiveOverlay::MergeNote(state)) = self.active_overlay.as_mut() {
            state.busy = true;
            state.error = None;
        }
        self.banner_error = None;
        self.info_notice = None;
        cx.notify();

        let client = self.service_client.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let mut src_rev = expected_source_rev;
            let mut dst_rev = expected_target_rev;

            if let Some((saved_sid, saved_buf_rev, saved_eol, save_req, is_source)) = pre_save {
                match client.save_document(save_req).await {
                    Ok(SaveDocumentOutcome::Saved { new_revision, .. }) => {
                        if is_source {
                            src_rev = Some(new_revision.clone());
                        } else {
                            dst_rev = Some(new_revision.clone());
                        }
                        let _ = this.update(cx, |view, cx| {
                            if let Some(session) = view.session.as_mut()
                                && session.source_id == saved_sid
                            {
                                session.acknowledge_save(
                                    new_revision.clone(),
                                    saved_buf_rev,
                                    saved_eol,
                                );
                                view.editor
                                    .update_cached_revision(saved_sid, new_revision.clone());
                                view.tabs
                                    .sync_saved_source(saved_sid, &new_revision, None);
                            }
                            cx.notify();
                        });
                    }
                    Ok(SaveDocumentOutcome::Conflict {
                        expected_revision,
                        observed_revision,
                        recovery_ref,
                        reason,
                        ..
                    }) => {
                        let _ = this.update(cx, |view, cx| {
                            if let Some(session) = view.session.as_mut()
                                && session.source_id == saved_sid
                            {
                                session.dirty = true;
                                session.clear_pending_save();
                                session.save_state = SaveState::Conflict {
                                    expected_revision,
                                    observed_revision,
                                    recovery_ref,
                                    reason,
                                };
                            }
                            view.active_overlay = None;
                            view.info_notice = Some(
                                "保存时检测到外部冲突，已中止合并，请先处理冲突".to_string(),
                            );
                            cx.notify();
                        });
                        return;
                    }
                    Ok(SaveDocumentOutcome::CommittedWithConflict {
                        new_revision,
                        conflicting_backup_ref,
                        ..
                    }) => {
                        let _ = this.update(cx, |view, cx| {
                            if let Some(session) = view.session.as_mut()
                                && session.source_id == saved_sid
                            {
                                session.acknowledge_save(new_revision, saved_buf_rev, saved_eol);
                                session.save_state = SaveState::CommittedWithConflict {
                                    conflicting_backup_ref,
                                };
                            }
                            view.active_overlay = None;
                            view.info_notice = Some(
                                "保存时存在外部写入冲突，已中止合并，请先确认内容".to_string(),
                            );
                            cx.notify();
                        });
                        return;
                    }
                    Err(err) => {
                        let _ = this.update(cx, |view, cx| {
                            if let Some(ActiveOverlay::MergeNote(state)) =
                                view.active_overlay.as_mut()
                            {
                                state.busy = false;
                                state.error = Some(err.message.clone());
                            }
                            view.banner_error = Some(err);
                            cx.notify();
                        });
                        return;
                    }
                }
            }

            let merge_res = client
                .merge_documents(MergeDocumentsRequest {
                    vault_id,
                    source_relative_path: source_relative_path.clone(),
                    target_relative_path: target_relative_path.clone(),
                    expected_source_revision: src_rev,
                    expected_target_revision: dst_rev,
                    delete_source,
                    operation_id: OperationId::new(),
                })
                .await;

            let _ = this.update_in(cx, |view, window, cx| {
                match merge_res {
                    Ok(res) => {
                        view.active_overlay = None;
                        let target_rel = res.target_relative_path.clone();
                        let source_rel = res.source_relative_path.clone();

                        // Reload target editor buffer if currently open or cached.
                        let active_was_source = view.session.as_ref().is_some_and(|s| {
                            s.relative_path.eq_ignore_ascii_case(&source_rel)
                        });
                        if let Some(session) = view.session.as_mut()
                            && session.relative_path.eq_ignore_ascii_case(&target_rel)
                        {
                            session.base_revision = res.target_new_revision.clone();
                            session.buffer_revision = BufferRevision::new(1);
                            session.dirty = false;
                            session.save_state = SaveState::Saved;
                            let sid = session.source_id;
                            view.editor.reload_preserving_cursor(
                                sid,
                                res.target_new_revision.clone(),
                                &res.target_updated_content,
                                window,
                                cx,
                            );
                            let cloned = session.clone();
                            view.sync_active_tab_document(&cloned);
                        } else {
                            view.editor.reload_preserving_cursor(
                                res.target_source_id,
                                res.target_new_revision.clone(),
                                &res.target_updated_content,
                                window,
                                cx,
                            );
                        }
                        view.sync_saved_source_all_panes(
                            res.target_source_id,
                            &res.target_new_revision,
                            Some(&target_rel),
                            cx,
                        );

                        if res.source_deleted {
                            if let Some(sid) = res.source_source_id {
                                view.editor.evict_document(sid);
                            }
                            view.remove_favorite_note(&source_rel, cx);
                            view.history.remove_note(&source_rel);
                            let _ = view.tabs.close_tabs_for_path(&source_rel);
                            view.propagate_delete_inactive_panes(&source_rel, window, cx);
                        }

                        if active_was_source || res.source_deleted {
                            view.request_open_document_at_line(
                                target_rel.clone(),
                                None,
                                true,
                                window,
                                cx,
                            );
                        }

                        view.refresh_browsed_directory(
                            vault_id,
                            parent_dir(&source_rel),
                            window,
                            cx,
                        );
                        view.refresh_browsed_directory(
                            vault_id,
                            parent_dir(&target_rel),
                            window,
                            cx,
                        );
                        if !view.sidebar_filter_input.read(cx).value().trim().is_empty() {
                            view.run_sidebar_filter(window, cx);
                        }
                        view.schedule_post_save_index_refresh(vault_id, window, cx);
                        if view
                            .vault
                            .as_ref()
                            .is_some_and(|v| v.vault_id == vault_id && v.kind == VaultKind::Memory)
                        {
                            view.refresh_memory_workspace_lists(cx);
                        }

                        let src_name = display_note_name(
                            source_rel.rsplit('/').next().unwrap_or(&source_rel),
                        );
                        let dst_name = display_note_name(
                            target_rel.rsplit('/').next().unwrap_or(&target_rel),
                        );
                        view.info_notice = Some(if res.source_deleted {
                            format!("已将〈{src_name}〉合并至〈{dst_name}〉，原笔记已移至回收站")
                        } else {
                            format!("已将〈{src_name}〉合并至〈{dst_name}〉")
                        });
                    }
                    Err(err) => {
                        if let Some(ActiveOverlay::MergeNote(state)) = view.active_overlay.as_mut()
                        {
                            state.busy = false;
                            state.error = Some(err.message);
                        } else {
                            view.banner_error = Some(err);
                        }
                    }
                }
                cx.notify();
            });
        });
        self._file_op_task = Some(task);
    }

    // ── Version History ("打开版本历史") ───────────────────────────────────────

    pub(crate) fn open_version_history_dialog(
        &mut self,
        relative_path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.vault.is_none() {
            return;
        }
        self.dismiss_inline_block_edit();
        self.vault_switcher_open = false;

        self.active_overlay = Some(ActiveOverlay::VersionHistory(VersionHistoryModalState {
            relative_path: relative_path.clone(),
            current_revision: None,
            current_content: String::new(),
            read_only: false,
            snapshots: Vec::new(),
            selected_id: None,
            selected_content: None,
            loading_list: true,
            loading_snapshot: false,
            busy: false,
            view_mode: VersionHistoryViewMode::Preview,
            error: None,
            notice: None,
        }));
        window.focus(&self.focus_handle, cx);
        cx.notify();
        self.reload_version_history(relative_path, None, window, cx);
    }

    pub(crate) fn reload_version_history(
        &mut self,
        relative_path: String,
        prefer_snapshot_id: Option<SnapshotId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(vault_id) = self.vault.as_ref().map(|v| v.vault_id) else {
            return;
        };
        if let Some(ActiveOverlay::VersionHistory(state)) = self.active_overlay.as_mut() {
            state.loading_list = true;
            state.error = None;
        }
        self.latest_doc_ops_seq = self.latest_doc_ops_seq.wrapping_add(1);
        let seq = self.latest_doc_ops_seq;
        let client = self.service_client.clone();

        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client
                .list_document_history(vault_id, relative_path.clone())
                .await;
            let first_to_load: Option<SnapshotId> = match &res {
                Ok(hist) => prefer_snapshot_id
                    .filter(|id| hist.snapshots.iter().any(|s| s.snapshot_id == *id))
                    .or_else(|| hist.snapshots.first().map(|s| s.snapshot_id)),
                Err(_) => None,
            };

            let _ = this.update_in(cx, |view, window, cx| {
                if view.latest_doc_ops_seq != seq {
                    return;
                }
                if let Some(ActiveOverlay::VersionHistory(state)) = view.active_overlay.as_mut() {
                    state.loading_list = false;
                    match res {
                        Ok(hist) => {
                            state.current_revision = Some(hist.current_revision);
                            state.current_content = hist.current_content;
                            state.read_only = hist.read_only;
                            state.snapshots = hist.snapshots;
                            state.selected_id = first_to_load;
                            if first_to_load.is_none() {
                                state.selected_content = None;
                                state.loading_snapshot = false;
                            }
                        }
                        Err(err) => {
                            state.error = Some(err.message);
                        }
                    }
                    cx.notify();
                }
                if let Some(snap_id) = first_to_load {
                    view.select_version_history_snapshot(snap_id, window, cx);
                }
            });
        });
        self._doc_ops_task = Some(task);
    }

    pub(crate) fn select_version_history_snapshot(
        &mut self,
        snapshot_id: SnapshotId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(vault_id) = self.vault.as_ref().map(|v| v.vault_id) else {
            return;
        };
        if let Some(ActiveOverlay::VersionHistory(state)) = self.active_overlay.as_mut() {
            state.selected_id = Some(snapshot_id);
            state.loading_snapshot = true;
            state.error = None;
            cx.notify();
        } else {
            return;
        }

        self.latest_doc_ops_seq = self.latest_doc_ops_seq.wrapping_add(1);
        let seq = self.latest_doc_ops_seq;
        let client = self.service_client.clone();

        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client.read_document_snapshot(vault_id, snapshot_id).await;
            let _ = this.update(cx, |view, cx| {
                if view.latest_doc_ops_seq != seq {
                    return;
                }
                if let Some(ActiveOverlay::VersionHistory(state)) = view.active_overlay.as_mut()
                    && state.selected_id == Some(snapshot_id)
                {
                    state.loading_snapshot = false;
                    match res {
                        Ok(detail) => {
                            state.selected_content = Some(detail.content);
                        }
                        Err(err) => {
                            state.selected_content = None;
                            state.error = Some(err.message);
                        }
                    }
                    cx.notify();
                }
            });
        });
        self._doc_ops_task = Some(task);
    }

    pub(crate) fn set_version_history_view_mode(
        &mut self,
        mode: VersionHistoryViewMode,
        cx: &mut Context<Self>,
    ) {
        if let Some(ActiveOverlay::VersionHistory(state)) = self.active_overlay.as_mut()
            && state.view_mode != mode
        {
            state.view_mode = mode;
            cx.notify();
        }
    }

    pub(crate) fn create_manual_version_snapshot(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(vault_id) = self.vault.as_ref().map(|v| v.vault_id) else {
            return;
        };
        let Some(ActiveOverlay::VersionHistory(state)) = self.active_overlay.as_mut() else {
            return;
        };
        if state.busy {
            return;
        }
        let relative_path = state.relative_path.clone();
        state.busy = true;
        state.error = None;
        state.notice = None;
        cx.notify();

        // Flush active dirty note first if it matches `relative_path`.
        let mut pre_save: Option<(
            weftleaf_core::SourceId,
            BufferRevision,
            Option<weftleaf_core::LineEnding>,
            weftleaf_core::SaveDocumentRequest,
        )> = None;
        if let Some(session) = self.session.as_mut()
            && session.relative_path.eq_ignore_ascii_case(&relative_path)
            && session.dirty
            && session.can_auto_save()
        {
            let (buf_rev, req) = session.begin_save(|| self.editor.current_text(cx), false);
            let saved_eol = req.options.line_ending_override;
            pre_save = Some((session.source_id, buf_rev, saved_eol, (*req).clone()));
            self._auto_save_task = None;
        }

        let client = self.service_client.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            if let Some((saved_sid, saved_buf_rev, saved_eol, save_req)) = pre_save
                && let Ok(SaveDocumentOutcome::Saved { new_revision, .. }) =
                    client.save_document(save_req).await
            {
                let _ = this.update(cx, |view, cx| {
                    if let Some(session) = view.session.as_mut()
                        && session.source_id == saved_sid
                    {
                        session.acknowledge_save(new_revision.clone(), saved_buf_rev, saved_eol);
                        view.editor
                            .update_cached_revision(saved_sid, new_revision.clone());
                        view.tabs
                            .sync_saved_source(saved_sid, &new_revision, None);
                    }
                    cx.notify();
                });
            }

            let res = client
                .create_document_snapshot(CreateDocumentSnapshotRequest {
                    vault_id,
                    relative_path: relative_path.clone(),
                    reason: Some("manual".to_string()),
                })
                .await;

            let _ = this.update_in(cx, |view, window, cx| {
                let mut created_id = None;
                if let Some(ActiveOverlay::VersionHistory(state)) = view.active_overlay.as_mut() {
                    state.busy = false;
                    match res {
                        Ok(summary) => {
                            created_id = Some(summary.snapshot_id);
                            state.notice = Some("已创建当前版本快照".to_string());
                        }
                        Err(err) => {
                            state.error = Some(err.message);
                        }
                    }
                    cx.notify();
                }
                if let Some(id) = created_id {
                    view.reload_version_history(relative_path, Some(id), window, cx);
                }
            });
        });
        self._file_op_task = Some(task);
    }

    pub(crate) fn restore_selected_version_snapshot(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(vault_id) = self.vault.as_ref().map(|v| v.vault_id) else {
            return;
        };
        let Some(ActiveOverlay::VersionHistory(state)) = self.active_overlay.as_mut() else {
            return;
        };
        if state.busy || state.read_only {
            return;
        }
        let Some(snapshot_id) = state.selected_id else {
            return;
        };
        let relative_path = state.relative_path.clone();
        let expected_revision = state.current_revision.clone();
        state.busy = true;
        state.error = None;
        state.notice = None;
        cx.notify();

        let client = self.service_client.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client
                .restore_document_snapshot(RestoreDocumentSnapshotRequest {
                    vault_id,
                    relative_path: relative_path.clone(),
                    snapshot_id,
                    expected_revision,
                    operation_id: OperationId::new(),
                })
                .await;

            let _ = this.update_in(cx, |view, window, cx| {
                let mut restored_ok = false;
                let mut backup_id = None;
                match res {
                    Ok(restored) => {
                        restored_ok = true;
                        backup_id = restored.backup_snapshot_id;
                        if let Some(session) = view.session.as_mut()
                            && session.relative_path.eq_ignore_ascii_case(&restored.relative_path)
                        {
                            session.base_revision = restored.new_revision.clone();
                            session.buffer_revision = BufferRevision::new(1);
                            session.dirty = false;
                            session.save_state = SaveState::Saved;
                            let sid = session.source_id;
                            view.editor.reload_preserving_cursor(
                                sid,
                                restored.new_revision.clone(),
                                &restored.restored_content,
                                window,
                                cx,
                            );
                            let cloned = session.clone();
                            view.sync_active_tab_document(&cloned);
                        } else {
                            view.editor.reload_preserving_cursor(
                                restored.source_id,
                                restored.new_revision.clone(),
                                &restored.restored_content,
                                window,
                                cx,
                            );
                        }
                        view.sync_saved_source_all_panes(
                            restored.source_id,
                            &restored.new_revision,
                            Some(&restored.relative_path),
                            cx,
                        );
                        view.schedule_post_save_index_refresh(vault_id, window, cx);

                        if let Some(ActiveOverlay::VersionHistory(state)) =
                            view.active_overlay.as_mut()
                        {
                            state.busy = false;
                            state.notice = Some(if backup_id.is_some() {
                                "已恢复该版本，原内容已自动保存为「恢复前备份」".to_string()
                            } else {
                                "当前文档内容已与所选版本一致".to_string()
                            });
                        }
                        let name = display_note_name(
                            restored
                                .relative_path
                                .rsplit('/')
                                .next()
                                .unwrap_or(&restored.relative_path),
                        );
                        view.info_notice = Some(format!("已恢复历史版本：{name}"));
                    }
                    Err(err) => {
                        if let Some(ActiveOverlay::VersionHistory(state)) =
                            view.active_overlay.as_mut()
                        {
                            state.busy = false;
                            state.error = Some(err.message);
                        } else {
                            view.banner_error = Some(err);
                        }
                    }
                }
                cx.notify();
                if restored_ok {
                    view.reload_version_history(
                        relative_path,
                        backup_id.or(Some(snapshot_id)),
                        window,
                        cx,
                    );
                }
            });
        });
        self._file_op_task = Some(task);
    }

    // ── Add Note Property ("增加笔记属性") ──────────────────────────────────

    pub(crate) fn open_add_property_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.session.as_ref() else {
            self.info_notice = Some("请先打开一篇 Markdown 笔记后再添加属性".to_string());
            cx.notify();
            return;
        };
        if !is_markdown_path(&session.relative_path) {
            self.info_notice = Some("仅 Markdown 笔记支持 YAML frontmatter 属性".to_string());
            cx.notify();
            return;
        }
        if session.is_readonly() {
            self.info_notice = Some("当前笔记为只读状态，无法添加属性".to_string());
            cx.notify();
            return;
        }

        let relative_path = session.relative_path.clone();
        self.dismiss_inline_block_edit();
        self.vault_switcher_open = false;
        self.active_overlay = Some(ActiveOverlay::AddProperty(AddPropertyModalState {
            relative_path,
            value_kind: PropertyValueKind::Text,
            bool_value: true,
            append_to_existing_list: true,
            error: None,
        }));
        self.property_key_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
        self.property_value_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
        });
        cx.notify();
    }

    pub(crate) fn open_add_property_dialog_for_tab(
        &mut self,
        tab_id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(is_note) = self.tabs.get(tab_id).map(|t| t.target.is_note()) else {
            return;
        };
        if !is_note {
            return;
        }
        if self.tabs.active_id() != Some(tab_id) {
            self.request_switch_tab(tab_id, window, cx);
            if self.tabs.active_id() != Some(tab_id) {
                return;
            }
        }
        self.open_add_property_dialog(window, cx);
    }

    pub(crate) fn apply_property_preset(
        &mut self,
        preset: PropertyPreset,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ActiveOverlay::AddProperty(state)) = self.active_overlay.as_mut() else {
            return;
        };
        state.value_kind = preset.kind;
        state.error = None;
        self.property_key_input.update(cx, |input, cx| {
            input.set_value(preset.key, window, cx);
        });
        if preset.prefill_today {
            let today = current_date_ymd();
            self.property_value_input.update(cx, |input, cx| {
                if input.value().trim().is_empty() {
                    input.set_value(today, window, cx);
                }
                input.focus(window, cx);
            });
        } else if preset.kind != PropertyValueKind::Boolean {
            self.property_value_input.update(cx, |input, cx| {
                input.focus(window, cx);
            });
        }
        cx.notify();
    }

    pub(crate) fn set_add_property_kind(
        &mut self,
        kind: PropertyValueKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(ActiveOverlay::AddProperty(state)) = self.active_overlay.as_mut() {
            state.value_kind = kind;
            state.error = None;
            if kind != PropertyValueKind::Boolean
                && !self.property_key_input.read(cx).value().trim().is_empty()
            {
                self.property_value_input.update(cx, |input, cx| {
                    input.focus(window, cx);
                });
            }
            cx.notify();
        }
    }

    pub(crate) fn set_add_property_bool(&mut self, value: bool, cx: &mut Context<Self>) {
        if let Some(ActiveOverlay::AddProperty(state)) = self.active_overlay.as_mut() {
            state.bool_value = value;
            state.error = None;
            cx.notify();
        }
    }

    pub(crate) fn set_add_property_append_mode(&mut self, append: bool, cx: &mut Context<Self>) {
        if let Some(ActiveOverlay::AddProperty(state)) = self.active_overlay.as_mut() {
            state.append_to_existing_list = append;
            state.error = None;
            cx.notify();
        }
    }

    pub(crate) fn confirm_add_property_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ActiveOverlay::AddProperty(state)) = self.active_overlay.clone() else {
            return;
        };
        let Some(session) = self.session.as_ref() else {
            self.close_active_overlay(window, cx);
            return;
        };
        if session.is_readonly() {
            if let Some(ActiveOverlay::AddProperty(s)) = self.active_overlay.as_mut() {
                s.error = Some("当前笔记为只读状态，无法写入属性".to_string());
            }
            cx.notify();
            return;
        }
        if session.relative_path != state.relative_path {
            self.close_active_overlay(window, cx);
            return;
        }

        let key_raw = self.property_key_input.read(cx).value().to_string();
        let val_raw = self.property_value_input.read(cx).value().to_string();
        let clean_key = match validate_property_key(&key_raw) {
            Ok(k) => k,
            Err(err) => {
                if let Some(ActiveOverlay::AddProperty(s)) = self.active_overlay.as_mut() {
                    s.error = Some(err);
                }
                cx.notify();
                return;
            }
        };

        let prop_value =
            build_note_property_value(&clean_key, state.value_kind, &val_raw, state.bool_value);
        let list_action = if state.append_to_existing_list {
            ExistingPropertyAction::AppendList
        } else {
            ExistingPropertyAction::Replace
        };
        let default_eol = session
            .explicit_eol_override
            .unwrap_or(session.encoding.line_ending);
        let effective_eol = match default_eol {
            LineEnding::Crlf => LineEnding::Crlf,
            LineEnding::Lf | LineEnding::Mixed | LineEnding::None => LineEnding::Lf,
        };

        let doc_text = self.editor.current_text(cx);
        let edit = match plan_upsert_frontmatter_property(
            &doc_text,
            &clean_key,
            &prop_value,
            list_action,
            effective_eol,
        ) {
            Ok(edit) => edit,
            Err(err) => {
                if let Some(ActiveOverlay::AddProperty(s)) = self.active_overlay.as_mut() {
                    s.error = Some(err);
                }
                cx.notify();
                return;
            }
        };

        if !edit.range.is_empty() || !edit.replacement.is_empty() {
            let applied = self.editor.replace_byte_range(
                edit.range,
                &edit.replacement,
                window,
                cx,
            );
            if !applied {
                if let Some(ActiveOverlay::AddProperty(s)) = self.active_overlay.as_mut() {
                    s.error = Some("写入属性失败：文档缓冲区已变化，请重试".to_string());
                }
                cx.notify();
                return;
            }
            self.flush_active_document_if_dirty(window, cx);
        }

        self.info_notice = Some(if edit.updated_existing {
            format!("已更新笔记属性：{clean_key}")
        } else {
            format!("已添加笔记属性：{clean_key}")
        });
        self.close_active_overlay(window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filtered_move_folders_filters_existing_and_offers_new_folder_creation() {
        let folders = vec![
            "".to_string(),
            "Inbox".to_string(),
            "Notes/2026".to_string(),
        ];

        let all = filtered_move_folders(&folders, "");
        assert_eq!(all.len(), 3);
        assert_eq!(all[0], MoveFolderOption::Existing("".to_string()));

        let root_hit = filtered_move_folders(&folders, "根目录");
        assert_eq!(root_hit[0], MoveFolderOption::Existing("".to_string()));

        let new_dir = filtered_move_folders(&folders, "Archive/Q4");
        assert_eq!(
            new_dir,
            vec![MoveFolderOption::CreateNew("Archive/Q4".to_string())]
        );

        // Unsafe path is rejected and never offered as CreateNew.
        let unsafe_dir = filtered_move_folders(&folders, "../outside");
        assert!(unsafe_dir.is_empty());

        // Existing folder (case-insensitive) does not duplicate as CreateNew.
        let existing_ci = filtered_move_folders(&folders, "inbox");
        assert_eq!(
            existing_ci,
            vec![MoveFolderOption::Existing("Inbox".to_string())]
        );
    }

    #[test]
    fn compute_line_diff_marks_added_removed_and_context_lines() {
        let (lines, truncated) = compute_line_diff("a\nb\nc\n", "a\nb2\nc\nd\n");
        assert!(!truncated);
        assert!(lines.iter().any(|l| l.kind == DiffLineKind::Context && l.text == "a"));
        assert!(lines.iter().any(|l| l.kind == DiffLineKind::Removed && l.text == "b"));
        assert!(lines.iter().any(|l| l.kind == DiffLineKind::Added && l.text == "b2"));
        assert!(lines.iter().any(|l| l.kind == DiffLineKind::Added && l.text == "d"));
    }

    #[test]
    fn format_snapshot_reason_maps_known_and_unknown_codes() {
        assert_eq!(format_snapshot_reason("auto_save"), "自动保存");
        assert_eq!(format_snapshot_reason("manual"), "手动快照");
        assert_eq!(format_snapshot_reason("before_restore"), "恢复前备份");
        assert_eq!(format_snapshot_reason("before_merge"), "合并前备份");
        assert_eq!(format_snapshot_reason("other"), "历史版本");
    }
}

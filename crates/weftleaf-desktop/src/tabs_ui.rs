//! Workspace tab strip (`TabBar::folder()`), multi-tab lifecycle management,
//! per-tab navigation header, and context menus for tabs and sidebar notes.

use std::path::{Component, Path, PathBuf};

use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Disableable as _, Icon, IconName, Side, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Anchor, ClipboardItem, Context, FontWeight, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, WeakEntity,
    Window, WindowControlArea, div, hsla, px,
};
use weftleaf_core::{
    CreateDocumentRequest, DeleteDocumentRequest, FilePreviewCategory, OperationId,
    RenameDocumentRequest, SaveDocumentOutcome, VaultKind, is_markdown_path, strip_canvas_ext,
    validate_user_file_stem,
};
use weftleaf_markdown::MermaidDisplayMode;

use crate::canvas_state::CanvasSession;
use crate::file_preview_view::category_icon;
use crate::icons::{WeftleafIcon, compact_icon_button, icon_size, sized_icon};
use crate::split_panes::{PaneId, SplitAxis};
use crate::tabs::{TabId, TabManager, TabTarget};
use crate::ui::Segmented;
use crate::view_models::{
    ActiveOverlay, EditorSession, InspectorTab, NavigationHistory, PendingNavigation, SaveState,
    SidebarTab, ViewMode, parent_dir,
};
use crate::views::{WeftleafApp, display_note_name};

/// Resolves a vault-relative path safely to an absolute OS path inside `vault_root`.
/// Rejects parent traversal (`..`), prefixes, and root components as defense-in-depth.
pub(crate) fn resolve_vault_absolute_path(
    vault_root: &str,
    relative_path: &str,
) -> Option<PathBuf> {
    if vault_root.is_empty() {
        return None;
    }
    let mut full = PathBuf::from(vault_root);
    let cleaned = relative_path.replace('\\', "/");
    for seg in cleaned.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." || seg.contains(':') {
            return None;
        }
        let p = Path::new(seg);
        let mut comps = p.components();
        match (comps.next(), comps.next()) {
            (Some(Component::Normal(part)), None) => full.push(part),
            _ => return None,
        }
    }
    Some(full)
}

/// Builds a vault-relative sibling copy path (e.g. `dir/笔记.md` -> `dir/笔记 副本.md`).
/// Daemon `auto_rename_on_conflict` handles numbering if `笔记 副本.md` already exists.
pub(crate) fn build_note_copy_path(relative_path: &str) -> String {
    let (dir, name) = match relative_path.rsplit_once('/') {
        Some((d, n)) => (Some(d), n),
        None => (None, relative_path),
    };
    let lower = name.to_ascii_lowercase();
    let (stem, ext) = if lower.ends_with(".markdown") {
        (
            &name[..name.len() - ".markdown".len()],
            &name[name.len() - ".markdown".len()..],
        )
    } else if lower.ends_with(".md") {
        (
            &name[..name.len() - ".md".len()],
            &name[name.len() - ".md".len()..],
        )
    } else {
        (name, ".md")
    };
    let stem = if stem.is_empty() { "未命名" } else { stem };
    let copy_name = format!("{stem} 副本{ext}");
    match dir {
        Some(d) if !d.is_empty() => format!("{d}/{copy_name}"),
        _ => copy_name,
    }
}

/// Formats a Markdown wikilink target (`[[stem]]`) for quick clipboard copy.
pub(crate) fn build_wikilink_text(relative_path: &str) -> String {
    let file_name = relative_path.rsplit('/').next().unwrap_or(relative_path);
    format!("[[{}]]", display_note_name(file_name))
}

impl WeftleafApp {
    /// Saves the currently active workspace fields back into the active [`WorkspaceTab`].
    pub(crate) fn stash_active_tab(&mut self) {
        let Some(active_id) = self.tabs.active_id() else {
            return;
        };
        if let Some(tab) = self.tabs.get_mut(active_id) {
            tab.view_mode = self.view_mode;
            tab.mermaid_preview_mode = self.mermaid_preview_mode;
            tab.history = self.history.clone();
            if self.graph_open {
                tab.target = TabTarget::Graph;
                tab.session = None;
                tab.canvas_session = None;
                tab.file_preview = None;
                tab.note_metadata = None;
            } else if let Some(session) = &self.session {
                tab.target = TabTarget::Note {
                    relative_path: session.relative_path.clone(),
                };
                tab.session = Some(session.clone());
                tab.canvas_session = None;
                tab.file_preview = None;
                tab.note_metadata = self.note_metadata.clone();
            } else if let Some(canvas) = &self.canvas_session {
                tab.target = TabTarget::Canvas {
                    relative_path: canvas.relative_path.clone(),
                };
                tab.session = None;
                tab.canvas_session = Some(canvas.clone());
                tab.file_preview = None;
                tab.note_metadata = None;
            } else if let Some(fp) = &self.file_preview {
                tab.target = TabTarget::FilePreview {
                    relative_path: fp.preview.relative_path.clone(),
                };
                tab.session = None;
                tab.canvas_session = None;
                tab.file_preview = Some(fp.clone());
                tab.note_metadata = None;
            } else if tab.target.is_empty() {
                tab.session = None;
                tab.canvas_session = None;
                tab.file_preview = None;
                tab.note_metadata = None;
            }
        }
    }

    /// Ensures the active tab's target & cached session mirror a freshly opened/saved document.
    pub(crate) fn sync_active_tab_document(&mut self, session: &EditorSession) {
        let tab_id = self
            .tabs
            .ensure_active_tab(self.view_mode, self.mermaid_preview_mode);
        if let Some(tab) = self.tabs.get_mut(tab_id) {
            tab.target = TabTarget::Note {
                relative_path: session.relative_path.clone(),
            };
            tab.view_mode = self.view_mode;
            tab.mermaid_preview_mode = self.mermaid_preview_mode;
            tab.history = self.history.clone();
            tab.session = Some(session.clone());
            tab.canvas_session = None;
            tab.file_preview = None;
        }
        self.scroll_active_tab_into_view();
    }

    /// Ensures the active tab mirrors a freshly opened/saved infinite canvas session.
    pub(crate) fn sync_active_tab_canvas(&mut self, canvas: &CanvasSession) {
        let tab_id = self
            .tabs
            .ensure_active_tab(self.view_mode, self.mermaid_preview_mode);
        if let Some(tab) = self.tabs.get_mut(tab_id) {
            tab.target = TabTarget::Canvas {
                relative_path: canvas.relative_path.clone(),
            };
            tab.history = self.history.clone();
            tab.session = None;
            tab.canvas_session = Some(canvas.clone());
            tab.file_preview = None;
            tab.note_metadata = None;
        }
        self.scroll_active_tab_into_view();
    }

    /// Ensures the active tab mirrors a freshly opened non-Markdown file preview.
    pub(crate) fn sync_active_tab_file_preview(&mut self, relative_path: &str) {
        let tab_id = self
            .tabs
            .ensure_active_tab(self.view_mode, self.mermaid_preview_mode);
        if let Some(tab) = self.tabs.get_mut(tab_id) {
            tab.target = TabTarget::FilePreview {
                relative_path: relative_path.to_string(),
            };
            tab.history = self.history.clone();
            tab.session = None;
            tab.canvas_session = None;
            tab.file_preview = self.file_preview.clone();
            tab.note_metadata = None;
        }
        self.scroll_active_tab_into_view();
    }

    /// Discards an unsaveable dirty active buffer (only called when the user explicitly chooses
    /// "放弃修改" on the confirmation banner), evicting it from `EditorAdapter` if unshared.
    pub(crate) fn discard_active_dirty_session(&mut self) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        let source_id = session.source_id;
        session.dirty = false;
        session.clear_pending_save();
        session.save_state = SaveState::Saved;
        if let Some(tab) = self.tabs.active_mut() {
            tab.session = None;
        }
        let shared = self.is_source_referenced_elsewhere(source_id, self.tabs.active_id());
        if !shared {
            self.editor.evict_document(source_id);
        }
    }

    pub(crate) fn scroll_active_tab_into_view(&self) {
        if let Some(ix) = self.tabs.active_index() {
            self.tab_bar_scroll.scroll_to_item(ix);
        }
    }

    fn active_session_needs_flush(&self) -> bool {
        !self.graph_open
            && (self
                .session
                .as_ref()
                .is_some_and(|s| s.dirty || matches!(s.save_state, SaveState::Saving))
                || self
                    .canvas_session
                    .as_ref()
                    .is_some_and(|c| c.dirty || matches!(c.save_state, SaveState::Saving)))
    }

    // ── Public tab actions (safe with real-time save & conflict guards) ────────

    pub(crate) fn request_switch_tab(
        &mut self,
        tab_id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tabs.active_id() == Some(tab_id) || self.tabs.get(tab_id).is_none() {
            return;
        }
        if self.active_session_needs_flush() {
            self.flush_or_confirm_navigation(PendingNavigation::SwitchTab(tab_id), window, cx);
            return;
        }
        self.switch_to_tab_now(tab_id, window, cx);
    }

    pub(crate) fn switch_to_tab_now(
        &mut self,
        tab_id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tabs.get(tab_id).is_none() {
            return;
        }
        if self.tabs.active_id() == Some(tab_id) {
            self.scroll_active_tab_into_view();
            cx.notify();
            return;
        }
        self.dismiss_inline_block_edit();
        self.commit_canvas_inline_edit(window, cx);
        self.close_canvas_popovers(cx);
        self.stash_active_tab();
        self.tabs.set_active(tab_id);
        self.load_active_tab_into_workspace(window, cx);
    }

    /// Loads `self.tabs.active()` into `WeftleafApp`'s live workspace fields.
    /// Does NOT stash the previous tab — call `stash_active_tab()` beforehand when switching.
    pub(crate) fn load_active_tab_into_workspace(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.latest_open_seq = self.latest_open_seq.saturating_add(1);
        self.pending_navigation = None;
        self.banner_error = None;
        self.stale_locate_notice = None;
        self._auto_save_task = None;
        self._recovery_task = None;
        self.reset_outline_for_document_switch(window, cx);

        let Some(tab) = self.tabs.active().cloned() else {
            self.graph_open = false;
            self.graph.interaction.reset();
            self.session = None;
            self.canvas_session = None;
            self.canvas_ui.dismiss_all();
            self.file_preview = None;
            self.note_metadata = None;
            self.preview_loading = false;
            self.history.clear();
            self.restore_focus(window, cx);
            cx.notify();
            return;
        };

        self.view_mode = tab.view_mode;
        self.mermaid_preview_mode = tab.mermaid_preview_mode;
        self.mermaid_mode_generation = self.mermaid_mode_generation.wrapping_add(1);
        self.history = tab.history.clone();

        match tab.target {
            TabTarget::Empty => {
                self.graph_open = false;
                self.graph.interaction.reset();
                self.session = None;
                self.canvas_session = None;
                self.canvas_ui.dismiss_all();
                self.file_preview = None;
                self.note_metadata = None;
                self.preview_loading = false;
                self.restore_focus(window, cx);
            }
            TabTarget::Graph => {
                self.graph_open = true;
                self.session = None;
                self.canvas_session = None;
                self.canvas_ui.dismiss_all();
                self.file_preview = None;
                self.note_metadata = None;
                self.preview_loading = false;
                let needs_load = self.graph.sim.vault_id != self.vault.as_ref().map(|v| v.vault_id)
                    || self.graph.sim.index_generation
                        != self.index_status.as_ref().map(|s| s.generation)
                    || (self.graph.raw_graph.is_none() && !self.graph.loading);
                if needs_load {
                    self.refresh_vault_graph(true, window, cx);
                } else {
                    self.schedule_graph_frame_if_needed(window, cx);
                }
                self.restore_focus(window, cx);
            }
            TabTarget::Note { relative_path } => {
                self.graph_open = false;
                self.graph.interaction.reset();
                self.canvas_session = None;
                self.canvas_ui.dismiss_all();
                self.file_preview = None;
                self.preview_loading = false;
                let reusable = tab
                    .session
                    .or_else(|| self.tabs.cached_session_for_path(&relative_path).cloned());
                if let Some(mut session) = reusable
                    && self.editor.has_cached_document(session.source_id)
                {
                    if let Some(buf_rev) = self.editor.activate_cached_document(session.source_id) {
                        session.buffer_revision = buf_rev;
                    }
                    self.session = Some(session);
                    self.note_metadata = tab.note_metadata;
                    self.check_active_document_external_state(window, cx);
                    self.refresh_active_note_metadata(window, cx);
                    self.restore_focus(window, cx);
                } else {
                    self.session = None;
                    self.note_metadata = None;
                    self.open_document_now(relative_path, None, false, window, cx);
                }
            }
            TabTarget::Canvas { relative_path } => {
                self.graph_open = false;
                self.graph.interaction.reset();
                self.session = None;
                self.file_preview = None;
                self.note_metadata = None;
                self.canvas_ui.dismiss_all();
                if let Some(canvas) = tab.canvas_session {
                    self.canvas_session = Some(canvas);
                    self.preview_loading = false;
                    self.check_active_canvas_external_state(window, cx);
                    self.load_canvas_file_snippets(window, cx);
                    self.restore_focus(window, cx);
                } else {
                    self.canvas_session = None;
                    self.open_canvas_now(relative_path, false, window, cx);
                }
            }
            TabTarget::FilePreview { relative_path } => {
                self.graph_open = false;
                self.graph.interaction.reset();
                self.session = None;
                self.canvas_session = None;
                self.canvas_ui.dismiss_all();
                self.note_metadata = None;
                if let Some(fp) = tab.file_preview {
                    self.file_preview = Some(fp);
                    self.preview_loading = false;
                    self.restore_focus(window, cx);
                } else {
                    self.file_preview = None;
                    self.open_file_preview_now(relative_path, false, window, cx);
                }
            }
        }
        self.scroll_active_tab_into_view();
        cx.notify();
    }

    pub(crate) fn request_open_path_in_new_tab(
        &mut self,
        relative_path: String,
        target_line: Option<u32>,
        activate: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !activate {
            let was_empty = self.tabs.is_empty();
            let target = TabTarget::from_relative_path(relative_path.clone());
            let new_id =
                self.tabs
                    .open_new_tab(target, self.view_mode, self.mermaid_preview_mode, false);
            if was_empty {
                // First tab ever opened becomes active immediately.
                self.tabs.set_active(new_id);
                self.load_active_tab_into_workspace(window, cx);
            } else {
                cx.notify();
            }
            return;
        }
        if self.active_session_needs_flush() {
            self.flush_or_confirm_navigation(
                PendingNavigation::OpenPathInNewTab {
                    relative_path,
                    target_line,
                },
                window,
                cx,
            );
            return;
        }
        self.open_path_in_new_tab_now(relative_path, target_line, window, cx);
    }

    pub(crate) fn open_path_in_new_tab_now(
        &mut self,
        relative_path: String,
        target_line: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dismiss_inline_block_edit();
        self.commit_canvas_inline_edit(window, cx);
        self.close_canvas_popovers(cx);
        self.stash_active_tab();
        let target = TabTarget::from_relative_path(relative_path.clone());
        let cached = if is_markdown_path(&relative_path) {
            self.cached_session_for_path_any_pane(&relative_path)
        } else {
            None
        };
        let new_id =
            self.tabs
                .open_new_tab(target, self.view_mode, self.mermaid_preview_mode, true);
        if let Some(session) = cached
            && self.editor.has_cached_document(session.source_id)
        {
            if let Some(tab) = self.tabs.get_mut(new_id) {
                tab.session = Some(session);
            }
            self.load_active_tab_into_workspace(window, cx);
            if let Some(line) = target_line {
                self.jump_editor_to_line(line, window, cx);
            }
            return;
        }
        self.graph_open = false;
        self.graph.interaction.reset();
        self.session = None;
        self.file_preview = None;
        self.note_metadata = None;
        self.history = NavigationHistory::default();
        self.open_path_now(relative_path, target_line, false, window, cx);
        self.scroll_active_tab_into_view();
    }

    pub(crate) fn request_new_empty_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_session_needs_flush() {
            self.flush_or_confirm_navigation(PendingNavigation::NewEmptyTab, window, cx);
            return;
        }
        self.new_empty_tab_now(window, cx);
    }

    pub(crate) fn new_empty_tab_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_inline_block_edit();
        self.commit_canvas_inline_edit(window, cx);
        self.close_canvas_popovers(cx);
        self.stash_active_tab();
        self.tabs.open_new_tab(
            TabTarget::Empty,
            self.view_mode,
            self.mermaid_preview_mode,
            true,
        );
        self.load_active_tab_into_workspace(window, cx);
    }

    pub(crate) fn request_close_active_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(active_id) = self.tabs.active_id() else {
            return;
        };
        self.request_close_tab(active_id, window, cx);
    }

    pub(crate) fn request_close_tab(
        &mut self,
        tab_id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.get(tab_id) else {
            return;
        };
        if tab.pinned {
            return;
        }
        if self.tabs.active_id() == Some(tab_id) && self.active_session_needs_flush() {
            self.flush_or_confirm_navigation(PendingNavigation::CloseTab(tab_id), window, cx);
            return;
        }
        self.close_tab_now(tab_id, window, cx);
    }

    pub(crate) fn close_tab_now(
        &mut self,
        tab_id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let was_active = self.tabs.active_id() == Some(tab_id);
        if was_active {
            self.dismiss_inline_block_edit();
        }
        if !self.tabs.close_tab(tab_id) {
            return;
        }
        let active_pane = self.split_layout.active_pane();
        if self.tabs.is_empty() && self.close_pane_if_empty(active_pane, window, cx) {
            return;
        }
        if was_active {
            self.load_active_tab_into_workspace(window, cx);
        } else {
            cx.notify();
        }
    }

    pub(crate) fn request_close_other_tabs(
        &mut self,
        keep_id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.tabs.has_closable_other_tabs(keep_id) {
            return;
        }
        if self.tabs.close_others_affects_active(keep_id) && self.active_session_needs_flush() {
            self.flush_or_confirm_navigation(
                PendingNavigation::CloseOtherTabs(keep_id),
                window,
                cx,
            );
            return;
        }
        self.close_other_tabs_now(keep_id, window, cx);
    }

    pub(crate) fn close_other_tabs_now(
        &mut self,
        keep_id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let active_removed = self.tabs.close_others_affects_active(keep_id);
        if active_removed {
            self.dismiss_inline_block_edit();
        } else {
            self.stash_active_tab();
        }
        if self.tabs.close_other_tabs(keep_id) == 0 {
            return;
        }
        if active_removed {
            self.load_active_tab_into_workspace(window, cx);
        } else {
            self.scroll_active_tab_into_view();
            cx.notify();
        }
    }

    #[allow(dead_code)]
    pub(crate) fn request_close_tabs_to_right(
        &mut self,
        anchor_id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.tabs.has_closable_tabs_to_right(anchor_id) {
            return;
        }
        if self.tabs.close_right_affects_active(anchor_id) && self.active_session_needs_flush() {
            self.flush_or_confirm_navigation(
                PendingNavigation::CloseTabsToRight(anchor_id),
                window,
                cx,
            );
            return;
        }
        self.close_tabs_to_right_now(anchor_id, window, cx);
    }

    pub(crate) fn close_tabs_to_right_now(
        &mut self,
        anchor_id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let active_removed = self.tabs.close_right_affects_active(anchor_id);
        if active_removed {
            self.dismiss_inline_block_edit();
        } else {
            self.stash_active_tab();
        }
        if self.tabs.close_tabs_to_right(anchor_id) == 0 {
            return;
        }
        if active_removed {
            self.load_active_tab_into_workspace(window, cx);
        } else {
            self.scroll_active_tab_into_view();
            cx.notify();
        }
    }

    pub(crate) fn request_close_all_tabs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tabs.has_any_closable_tabs() {
            return;
        }
        if self.tabs.close_all_affects_active() && self.active_session_needs_flush() {
            self.flush_or_confirm_navigation(PendingNavigation::CloseAllTabs, window, cx);
            return;
        }
        self.close_all_tabs_now(window, cx);
    }

    pub(crate) fn close_all_tabs_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let active_removed = self.tabs.close_all_affects_active();
        if active_removed {
            self.dismiss_inline_block_edit();
        } else {
            self.stash_active_tab();
        }
        if self.tabs.close_all_unpinned() == 0 {
            return;
        }
        let active_pane = self.split_layout.active_pane();
        if self.tabs.is_empty() && self.close_pane_if_empty(active_pane, window, cx) {
            return;
        }
        if active_removed {
            self.load_active_tab_into_workspace(window, cx);
        } else {
            cx.notify();
        }
    }

    pub(crate) fn toggle_pin_tab(&mut self, tab_id: TabId, cx: &mut Context<Self>) {
        if self.tabs.toggle_pin(tab_id).is_some() {
            self.scroll_active_tab_into_view();
            cx.notify();
        }
    }

    #[allow(dead_code)]
    pub(crate) fn duplicate_tab_action(
        &mut self,
        tab_id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tabs.get(tab_id).is_none() {
            return;
        }
        let is_active = self.tabs.active_id() == Some(tab_id);
        if is_active {
            self.stash_active_tab();
            if let Some(dup_id) = self.tabs.duplicate_tab(tab_id, true) {
                self.tabs.set_active(dup_id);
                self.scroll_active_tab_into_view();
                cx.notify();
            }
            return;
        }
        // Duplicating an inactive tab into the foreground switches tabs safely.
        if let Some(dup_id) = self.tabs.duplicate_tab(tab_id, false) {
            self.request_switch_tab(dup_id, window, cx);
        }
    }

    pub(crate) fn set_tab_view_mode(
        &mut self,
        tab_id: TabId,
        mode: ViewMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tabs.active_id() == Some(tab_id) {
            self.set_view_mode(mode, window, cx);
        } else if let Some(tab) = self.tabs.get_mut(tab_id) {
            tab.view_mode = mode;
            cx.notify();
        }
    }

    pub(crate) fn cycle_tab(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(next_id) = self.tabs.step_active_id(delta) {
            self.request_switch_tab(next_id, window, cx);
        }
    }

    #[allow(dead_code)]
    pub(crate) fn reload_tab_from_disk(
        &mut self,
        tab_id: TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = self.tabs.get(tab_id).map(|t| t.target.clone()) else {
            return;
        };
        if self.tabs.active_id() != Some(tab_id) {
            if let Some(tab) = self.tabs.get_mut(tab_id) {
                tab.session = None;
                tab.canvas_session = None;
                tab.file_preview = None;
                tab.note_metadata = None;
            }
            self.request_switch_tab(tab_id, window, cx);
            return;
        }
        match target {
            TabTarget::Note { relative_path } => {
                if let Some(session) = &self.session {
                    self.editor.evict_document(session.source_id);
                }
                self.open_document_now(relative_path, None, false, window, cx);
            }
            TabTarget::Canvas { relative_path } => {
                self.open_canvas_now(relative_path, false, window, cx);
            }
            TabTarget::FilePreview { relative_path } => {
                self.open_file_preview_now(relative_path, false, window, cx);
            }
            TabTarget::Graph => {
                self.refresh_vault_graph(false, window, cx);
            }
            TabTarget::Empty => {}
        }
    }

    pub(crate) fn open_active_note_search(
        &mut self,
        replace_mode: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = &self.session else {
            return;
        };
        if replace_mode && session.is_readonly() {
            return;
        }
        if self.view_mode.is_rendered() {
            self.set_view_mode(ViewMode::Source, window, cx);
        }
        self.editor.open_search(replace_mode, window, cx);
        cx.notify();
    }

    pub(crate) fn open_tab_search(
        &mut self,
        tab_id: TabId,
        replace_mode: bool,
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
        self.open_active_note_search(replace_mode, window, cx);
    }

    pub(crate) fn open_active_note_inspector(
        &mut self,
        inspector_tab: InspectorTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.session.is_none() {
            return;
        }
        if !self.inspector_open {
            self.inspector_open = true;
            self.user_config.inspector_open = true;
            self.persist_user_config(cx);
        }
        self.set_inspector_tab(inspector_tab, window, cx);
    }

    pub(crate) fn open_tab_inspector(
        &mut self,
        tab_id: TabId,
        inspector_tab: InspectorTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tabs.get(tab_id).is_none() {
            return;
        }
        if self.tabs.active_id() != Some(tab_id) {
            self.request_switch_tab(tab_id, window, cx);
            if self.tabs.active_id() != Some(tab_id) {
                return;
            }
        }
        if !self.inspector_open {
            self.inspector_open = true;
            self.user_config.inspector_open = true;
            self.persist_user_config(cx);
        }
        self.set_inspector_tab(inspector_tab, window, cx);
    }

    pub(crate) fn reveal_path_in_sidebar(
        &mut self,
        relative_path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.sidebar_open {
            self.sidebar_open = true;
            self.user_config.sidebar_open = true;
            self.persist_user_config(cx);
        }
        self.sidebar_tab = SidebarTab::Files;
        self.current_dir = parent_dir(&relative_path).to_string();
        self.reveal_in_tree(&relative_path, false, window, cx);
    }

    /// Creates a real sibling copy of a Markdown note through `weftleafd` IPC.
    pub(crate) fn duplicate_note_file(
        &mut self,
        relative_path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !is_markdown_path(&relative_path) {
            return;
        }
        let Some(vault_id) = self.vault.as_ref().map(|v| v.vault_id) else {
            return;
        };
        let copy_path = build_note_copy_path(&relative_path);
        let client = self.service_client.clone();

        let task = cx.spawn_in(window, async move |this, cx| {
            let content = match client.open_document(vault_id, relative_path).await {
                Ok(doc) => doc.content,
                Err(err) => {
                    let _ = this.update(cx, |view, cx| {
                        view.banner_error = Some(err);
                        cx.notify();
                    });
                    return;
                }
            };
            let res = client
                .create_document(CreateDocumentRequest {
                    vault_id,
                    relative_path: copy_path.clone(),
                    content,
                    operation_id: OperationId::new(),
                    auto_rename_on_conflict: true,
                })
                .await;
            let _ = this.update_in(cx, |view, window, cx| {
                match res {
                    Ok(doc) => {
                        let created = doc.relative_path.clone();
                        view.reveal_in_tree(&created, true, window, cx);
                        view.refresh_index_status(window, cx);
                    }
                    Err(err) => {
                        if err.code == weftleaf_core::ErrorCode::TransportDisconnected {
                            view.refresh_browsed_directory(
                                vault_id,
                                parent_dir(&copy_path),
                                window,
                                cx,
                            );
                        }
                        view.banner_error = Some(err);
                    }
                }
                cx.notify();
            });
        });
        self._doc_task = Some(task);
    }

    /// Opens the centered rename modal pre-filled with the current file stem.
    pub(crate) fn open_rename_dialog(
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
        let is_md = is_markdown_path(&relative_path);
        let initial_stem = editable_file_stem(&relative_path);
        let stem_len = initial_stem.len();
        self.rename_modal_input.update(cx, |input, cx| {
            input.set_value(initial_stem, window, cx);
            input.set_selected_range(0..stem_len, cx);
            input.focus(window, cx);
        });
        self.active_overlay = Some(ActiveOverlay::RenameDocument {
            relative_path,
            is_markdown: is_md,
            error: None,
        });
        cx.notify();
    }

    /// Validates and submits the active `RenameDocument` modal.
    pub(crate) fn confirm_rename_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ActiveOverlay::RenameDocument {
            relative_path,
            is_markdown,
            ..
        }) = self.active_overlay.clone()
        else {
            return;
        };

        let raw_input = self.rename_modal_input.read(cx).value().to_string();
        let trimmed = raw_input.trim();
        let current_stem = editable_file_stem(&relative_path);
        if trimmed == current_stem {
            self.close_active_overlay(window, cx);
            return;
        }
        let clean_stem = match validate_user_file_stem(trimmed) {
            Ok(stem) => stem,
            Err(msg) => {
                self.active_overlay = Some(ActiveOverlay::RenameDocument {
                    relative_path,
                    is_markdown,
                    error: Some(msg.to_string()),
                });
                cx.notify();
                return;
            }
        };

        self.active_overlay = None;
        self.execute_rename_document(relative_path, clean_stem, false, window, cx);
    }

    /// Renames `relative_path` via `weftleafd` IPC, flushing any unsaved edits on that active
    /// document first. Normal Markdown notes only rename the title/filename without mutating body
    /// headings; Memory vault entries keep their structured `#` header synchronized.
    pub(crate) fn execute_rename_document(
        &mut self,
        relative_path: String,
        new_name: String,
        focus_body_after: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(vault) = self.vault.as_ref() else {
            return;
        };
        let vault_id = vault.vault_id;
        let is_memory_vault = vault.kind == VaultKind::Memory;

        // If renaming the currently active dirty Markdown note, flush it first (with title-sync
        // disabled so save doesn't race with our explicit rename) and pass its resulting revision.
        let mut pre_save: Option<(
            weftleaf_core::SourceId,
            weftleaf_core::BufferRevision,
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

        let is_md = is_markdown_path(&relative_path);
        let client = self.service_client.clone();
        self.banner_error = None;
        cx.notify();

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
                            view.banner_error = Some(err);
                            cx.notify();
                        });
                        return;
                    }
                }
            }

            let rename_res = client
                .rename_document(RenameDocumentRequest {
                    vault_id,
                    relative_path: relative_path.clone(),
                    new_name,
                    sync_primary_heading: is_md && is_memory_vault,
                    expected_revision: active_rev,
                    operation_id: OperationId::new(),
                })
                .await;

            let _ = this.update_in(cx, |view, window, cx| {
                match rename_res {
                    Ok(res) => {
                        let old_rel = res.old_relative_path.clone();
                        let new_rel = res.new_relative_path.clone();

                        // Update active session / canvas / file preview if matching.
                        if let Some(session) = view.session.as_mut()
                            && session.relative_path.eq_ignore_ascii_case(&old_rel)
                        {
                            session.relative_path = new_rel.clone();
                            let sid = session.source_id;
                            if let Some(ref rev) = res.new_revision {
                                session.base_revision = rev.clone();
                                if let Some(ref updated_text) = res.updated_content {
                                    view.editor.reload_preserving_cursor(
                                        sid,
                                        rev.clone(),
                                        updated_text,
                                        window,
                                        cx,
                                    );
                                    session.buffer_revision = weftleaf_core::BufferRevision::new(1);
                                    session.dirty = false;
                                    session.save_state = SaveState::Saved;
                                } else {
                                    view.editor.update_cached_revision(sid, rev.clone());
                                }
                            }
                            let cloned = session.clone();
                            view.sync_active_tab_document(&cloned);
                        } else if let Some(sid) = res.source_id
                            && let Some(ref rev) = res.new_revision
                        {
                            if let Some(ref updated_text) = res.updated_content {
                                view.editor.reload_preserving_cursor(
                                    sid,
                                    rev.clone(),
                                    updated_text,
                                    window,
                                    cx,
                                );
                            } else {
                                view.editor.update_cached_revision(sid, rev.clone());
                            }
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
                            if let Some(session) = view.session.as_ref()
                                && session.relative_path.eq_ignore_ascii_case(&new_rel)
                            {
                                let sid = session.source_id;
                                view.refresh_active_memory_detail(vault_id, sid, window, cx);
                            }
                        }

                        if focus_body_after {
                            if view.view_mode == crate::view_models::ViewMode::Preview {
                                view.focus_body_after_preview_title_enter(window, cx);
                            } else {
                                view.editor.focus(window, cx);
                            }
                        }
                    }
                    Err(err) => {
                        view.banner_error = Some(err);
                    }
                }
                cx.notify();
            });
        });
        self._file_op_task = Some(task);
    }

    /// Opens the confirmation dialog before moving a vault file to the OS Recycle Bin.
    pub(crate) fn open_delete_confirm_dialog(
        &mut self,
        relative_path: String,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.vault.is_none() {
            return;
        }
        self.dismiss_inline_block_edit();
        self.vault_switcher_open = false;
        self.active_overlay = Some(ActiveOverlay::ConfirmDeleteDocument { relative_path });
        cx.notify();
    }

    /// Confirms deletion from `ActiveOverlay::ConfirmDeleteDocument`, deleting via `weftleafd` IPC
    /// and cleaning up open tabs, editor cache, favorites, navigation history, and sidebar tree.
    pub(crate) fn confirm_delete_document(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ActiveOverlay::ConfirmDeleteDocument { relative_path }) =
            self.active_overlay.take()
        else {
            return;
        };
        let Some(vault_id) = self.vault.as_ref().map(|v| v.vault_id) else {
            return;
        };
        let client = self.service_client.clone();
        self.banner_error = None;
        cx.notify();

        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client
                .delete_document(DeleteDocumentRequest {
                    vault_id,
                    relative_path: relative_path.clone(),
                    move_to_trash: true,
                    operation_id: OperationId::new(),
                })
                .await;

            let _ =
                this.update_in(cx, |view, window, cx| {
                    match res {
                        Ok(deleted) => {
                            let rel = deleted.relative_path.clone();
                            if let Some(sid) = deleted.source_id {
                                view.editor.evict_document(sid);
                            }
                            view.remove_favorite_note(&rel, cx);
                            view.history.remove_note(&rel);

                            let active_matches_deleted =
                                view.session
                                    .as_ref()
                                    .is_some_and(|s| s.relative_path.eq_ignore_ascii_case(&rel))
                                    || view.canvas_session.as_ref().is_some_and(|c| {
                                        c.relative_path.eq_ignore_ascii_case(&rel)
                                    })
                                    || view.file_preview.as_ref().is_some_and(|f| {
                                        f.preview.relative_path.eq_ignore_ascii_case(&rel)
                                    });

                            let active_tab_closed = view.tabs.close_tabs_for_path(&rel);
                            let active_pane = view.split_layout.active_pane();
                            let collapsed_active = view.tabs.is_empty()
                                && view.close_pane_if_empty(active_pane, window, cx);
                            if !collapsed_active && (active_tab_closed || active_matches_deleted) {
                                view.dismiss_inline_block_edit();
                                view.load_active_tab_into_workspace(window, cx);
                            }
                            view.propagate_delete_inactive_panes(&rel, window, cx);

                            view.refresh_browsed_directory(vault_id, parent_dir(&rel), window, cx);
                            if !view.sidebar_filter_input.read(cx).value().trim().is_empty() {
                                view.run_sidebar_filter(window, cx);
                            }
                            view.schedule_post_save_index_refresh(vault_id, window, cx);

                            let is_memory_vault = view.vault.as_ref().is_some_and(|v| {
                                v.vault_id == vault_id && v.kind == VaultKind::Memory
                            });
                            if is_memory_vault {
                                if view.memory_gov.active_detail.as_ref().is_some_and(|d| {
                                    d.entry.relative_path.eq_ignore_ascii_case(&rel)
                                }) {
                                    view.memory_gov.clear();
                                }
                                view.refresh_memory_workspace_lists(cx);
                            }

                            let _ = deleted.moved_to_trash;
                        }
                        Err(err) => {
                            view.banner_error = Some(err);
                        }
                    }
                    cx.notify();
                });
        });
        self._file_op_task = Some(task);
    }

    pub(crate) fn copy_text_with_notice(
        &mut self,
        text: String,
        _notice: &'static str,
        cx: &mut Context<Self>,
    ) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    pub(crate) fn reveal_vault_path_in_os(&self, relative_path: &str, cx: &gpui_kit::App) {
        if let Some(vault) = &self.vault
            && let Some(full) = resolve_vault_absolute_path(&vault.root_path, relative_path)
        {
            cx.reveal_path(&full);
        }
    }

    pub(crate) fn open_vault_path_with_system(&self, relative_path: &str, cx: &gpui_kit::App) {
        if FilePreviewCategory::from_path(relative_path) == FilePreviewCategory::Executable {
            return;
        }
        if let Some(vault) = &self.vault
            && let Some(full) = resolve_vault_absolute_path(&vault.root_path, relative_path)
        {
            cx.open_with_system(&full);
        }
    }

    // ── Context menu builders ─────────────────────────────────────────────────

    /// Right-click context menu for a file row in the sidebar tree, filter list, or favorites list.
    pub(crate) fn build_sidebar_file_menu(
        app: WeakEntity<Self>,
        relative_path: String,
        vault_root: Option<String>,
        mut popup: PopupMenu,
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let is_md = is_markdown_path(&relative_path);
        let allow_system_open =
            FilePreviewCategory::from_path(&relative_path) != FilePreviewCategory::Executable;
        let is_favorited = app
            .upgrade()
            .is_some_and(|e| e.read(cx).is_path_favorited(&relative_path));
        let has_vault_root = vault_root.is_some();

        // ── Group 1: Open targets ──
        {
            let app = app.clone();
            let rel = relative_path.clone();
            popup = popup.item(
                PopupMenuItem::new("在新标签页中打开")
                    .icon(sized_icon(WeftleafIcon::FilePlus, 14.0))
                    .on_click(move |_, window, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.current_dir = parent_dir(&rel).to_string();
                            view.request_open_path_in_new_tab(rel.clone(), None, true, window, cx);
                        });
                    }),
            );
        }
        {
            let app = app.clone();
            let rel = relative_path.clone();
            popup = popup.item(
                PopupMenuItem::new("在新标签组中打开")
                    .icon(sized_icon(WeftleafIcon::SplitView, 14.0))
                    .on_click(move |_, window, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.current_dir = parent_dir(&rel).to_string();
                            view.open_path_in_new_split_group(
                                rel.clone(),
                                SplitAxis::Horizontal,
                                window,
                                cx,
                            );
                        });
                    }),
            );
        }
        {
            let app = app.clone();
            let rel = relative_path.clone();
            popup = popup.item(
                PopupMenuItem::new("在新窗口中打开")
                    .icon(sized_icon(WeftleafIcon::AppWindow, 14.0))
                    .on_click(move |_, window, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.current_dir = parent_dir(&rel).to_string();
                            view.open_path_in_new_window(rel.clone(), window, cx);
                        });
                    }),
            );
        }

        // ── Group 2: Duplicate, move, favorite & merge ──
        popup = popup.separator();
        {
            let app = app.clone();
            let rel = relative_path.clone();
            popup = popup.item(
                PopupMenuItem::new("创建副本")
                    .icon(sized_icon(WeftleafIcon::Copy, 14.0))
                    .disabled(!is_md)
                    .on_click(move |_, window, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.duplicate_note_file(rel.clone(), window, cx);
                        });
                    }),
            );
        }
        {
            let app = app.clone();
            let rel = relative_path.clone();
            popup = popup.item(
                PopupMenuItem::new("将文件移动到...")
                    .icon(sized_icon(WeftleafIcon::FolderMove, 14.0))
                    .disabled(!has_vault_root)
                    .on_click(move |_, window, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.open_move_document_dialog(rel.clone(), window, cx);
                        });
                    }),
            );
        }
        {
            let app = app.clone();
            let rel = relative_path.clone();
            let (fav_label, fav_icon) = if is_favorited {
                ("取消收藏", WeftleafIcon::BookmarkOff)
            } else {
                ("收藏", WeftleafIcon::Bookmark)
            };
            popup = popup.item(
                PopupMenuItem::new(fav_label)
                    .icon(sized_icon(fav_icon, 14.0))
                    .disabled(!has_vault_root)
                    .on_click(move |_, _, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.toggle_favorite_note(rel.clone(), cx);
                        });
                    }),
            );
        }
        {
            let app = app.clone();
            let rel = relative_path.clone();
            popup = popup.item(
                PopupMenuItem::new("将该笔记合并到...")
                    .icon(sized_icon(WeftleafIcon::GitMerge, 14.0))
                    .disabled(!is_md || !has_vault_root)
                    .on_click(move |_, window, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.open_merge_note_dialog(rel.clone(), window, cx);
                        });
                    }),
            );
        }
        {
            let app = app.clone();
            let rel = relative_path.clone();
            popup = popup.item(
                PopupMenuItem::new("导出为 PDF")
                    .icon(sized_icon(WeftleafIcon::FileDown, 14.0))
                    .disabled(!is_md)
                    .on_click(move |_, window, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.open_export_pdf_for_path(rel.clone(), window, cx);
                        });
                    }),
            );
        }

        // ── Group 3: Copy path submenu ──
        popup = popup.separator();
        popup = build_copy_path_submenu(
            popup,
            app.clone(),
            relative_path.clone(),
            vault_root.clone(),
            is_md,
            window,
            cx,
        );

        // ── Group 4: Version history ──
        {
            let app = app.clone();
            let rel = relative_path.clone();
            let can_history = has_vault_root && (is_md || weftleaf_core::is_canvas_path(&rel));
            popup = popup.separator().item(
                PopupMenuItem::new("打开版本历史")
                    .icon(sized_icon(WeftleafIcon::History, 14.0))
                    .disabled(!can_history)
                    .on_click(move |_, window, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.open_version_history_dialog(rel.clone(), window, cx);
                        });
                    }),
            );
        }

        // ── Group 5: OS integration ──
        popup = popup.separator();
        {
            let app = app.clone();
            let rel = relative_path.clone();
            popup = popup.item(
                PopupMenuItem::new("使用默认应用打开")
                    .icon(sized_icon(WeftleafIcon::ArrowUpRight, 14.0))
                    .disabled(!has_vault_root || !allow_system_open)
                    .on_click(move |_, _, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.open_vault_path_with_system(&rel, cx);
                        });
                    }),
            );
        }
        {
            let app = app.clone();
            let rel = relative_path.clone();
            popup = popup.item(
                PopupMenuItem::new("在系统资源管理器中显示")
                    .icon(sized_icon(WeftleafIcon::ArrowUpRight, 14.0))
                    .disabled(!has_vault_root)
                    .on_click(move |_, _, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.reveal_vault_path_in_os(&rel, cx);
                        });
                    }),
            );
        }

        // ── Group 6: Rename & Delete ──
        let can_manage = has_vault_root;
        popup = popup.separator();
        {
            let app = app.clone();
            let rel = relative_path.clone();
            popup = popup.item(
                PopupMenuItem::new("重命名")
                    .icon(sized_icon(WeftleafIcon::PenLine, 14.0))
                    .disabled(!can_manage)
                    .on_click(move |_, window, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.open_rename_dialog(rel.clone(), window, cx);
                        });
                    }),
            );
        }
        {
            let app = app.clone();
            let rel = relative_path;
            popup = popup.item(
                PopupMenuItem::new("删除")
                    .icon(sized_icon(WeftleafIcon::Trash2, 14.0))
                    .danger()
                    .disabled(!can_manage)
                    .on_click(move |_, window, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.open_delete_confirm_dialog(rel.clone(), window, cx);
                        });
                    }),
            );
        }
        popup
    }

    /// Right-click context menu for a folder row in the sidebar file tree.
    pub(crate) fn build_sidebar_folder_menu(
        app: WeakEntity<Self>,
        folder_rel: String,
        expanded: bool,
        vault_root: Option<String>,
        mut popup: PopupMenu,
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        {
            let app = app.clone();
            let dir = folder_rel.clone();
            popup = popup.item(
                PopupMenuItem::new("在此文件夹新建笔记")
                    .icon(sized_icon(WeftleafIcon::SquarePen, 14.0))
                    .on_click(move |_, window, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.current_dir = dir.clone();
                            view.create_untitled_note(window, cx);
                        });
                    }),
            );
        }
        {
            let app = app.clone();
            let dir = folder_rel.clone();
            popup = popup.item(
                PopupMenuItem::new(if expanded {
                    "折叠文件夹"
                } else {
                    "展开文件夹"
                })
                .icon(sized_icon(
                    if expanded {
                        WeftleafIcon::ChevronDown
                    } else {
                        WeftleafIcon::ChevronRight
                    },
                    14.0,
                ))
                .on_click(move |_, window, cx| {
                    let _ = app.update(cx, |view, cx| {
                        view.toggle_tree_folder(dir.clone(), window, cx);
                    });
                }),
            );
        }
        popup = popup.separator();
        popup = build_copy_path_submenu(
            popup,
            app.clone(),
            folder_rel.clone(),
            vault_root.clone(),
            false,
            window,
            cx,
        );
        if vault_root.is_some() {
            popup = popup.separator().item(
                PopupMenuItem::new("在系统资源管理器中显示")
                    .icon(sized_icon(WeftleafIcon::FolderSearch, 14.0))
                    .on_click(move |_, _, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.reveal_vault_path_in_os(&folder_rel, cx);
                        });
                    }),
            );
        }
        popup
    }

    /// Dropdown menu for the tab-bar chevron (`v`) next to the right sidebar toggle.
    pub(crate) fn build_pane_tab_list_menu(
        app: WeakEntity<Self>,
        pane_id: PaneId,
        mut popup: PopupMenu,
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let Some(entity) = app.upgrade() else {
            return popup;
        };
        let state = {
            let view = entity.read(cx);
            let is_active_pane = view.split_layout.active_pane() == pane_id;
            let (tabs_ref, pane_graph_open, pane_session, pane_canvas, pane_fp) = if is_active_pane
            {
                (
                    &view.tabs,
                    view.graph_open,
                    view.session.as_ref(),
                    view.canvas_session.as_ref(),
                    view.file_preview.as_ref(),
                )
            } else if let Some(pane) = view.inactive_panes.get(&pane_id) {
                (
                    &pane.tabs,
                    pane.graph_open,
                    pane.session.as_ref(),
                    pane.canvas_session.as_ref(),
                    pane.file_preview.as_ref(),
                )
            } else {
                return popup;
            };

            let active_live_title = if pane_graph_open {
                Some("关系图谱".to_string())
            } else if let Some(s) = pane_session {
                let name = s
                    .relative_path
                    .rsplit('/')
                    .next()
                    .unwrap_or(&s.relative_path);
                Some(display_note_name(name).to_string())
            } else if let Some(c) = pane_canvas {
                let name = c
                    .relative_path
                    .rsplit('/')
                    .next()
                    .unwrap_or(&c.relative_path);
                Some(strip_canvas_ext(name).to_string())
            } else {
                pane_fp.map(|fp| {
                    fp.preview
                        .relative_path
                        .rsplit('/')
                        .next()
                        .unwrap_or(&fp.preview.relative_path)
                        .to_string()
                })
            };

            let palette = view.palette;
            TabListMenuState::from_pane_tabs(
                tabs_ref,
                view.vault.is_some(),
                |rel| view.is_path_favorited(rel),
                active_live_title.as_deref(),
                |rel| category_icon(FilePreviewCategory::from_path(rel), palette).0,
            )
        };

        popup = popup.min_w(px(220.0)).check_side(Side::Right);
        let viewport_h = window.viewport_size().height;
        if viewport_h > px(0.0) {
            let max_h = (viewport_h - px(80.0)).min(px(520.0)).max(px(200.0));
            popup = popup.scrollable(true).max_h(max_h);
        }

        // ── Group 1: Stacked tabs (unavailable) & bookmark current pane tabs ──
        popup = popup.item(
            PopupMenuItem::new("堆叠标签页")
                .icon(sized_icon(WeftleafIcon::Layers, 14.0))
                .disabled(!state.can_stack_tabs()),
        );
        {
            let app = app.clone();
            let paths = state.unfavorited_paths.clone();
            popup = popup.item(
                PopupMenuItem::new(state.bookmark_label())
                    .icon(sized_icon(WeftleafIcon::Bookmark, 14.0))
                    .disabled(!state.can_bookmark_tabs())
                    .on_click(move |_, _, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.favorite_note_paths(&paths, cx);
                        });
                    }),
            );
        }

        // ── Group 2: Close all unpinned tabs in this pane ──
        popup = popup.separator();
        {
            let app = app.clone();
            popup = popup.item(
                PopupMenuItem::new("全部关闭")
                    .icon(sized_icon(WeftleafIcon::Close, 14.0))
                    .disabled(!state.can_close_all())
                    .on_click(move |_, window, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.activate_pane(pane_id, window, cx);
                            view.request_close_all_tabs(window, cx);
                        });
                    }),
            );
        }

        // ── Group 3: Open tabs list with leading icon and active right checkmark ──
        if !state.entries.is_empty() {
            popup = popup.separator();
            for entry in state.entries {
                let app = app.clone();
                let tab_id = entry.tab_id;
                popup = popup.item(
                    PopupMenuItem::new(entry.title)
                        .icon(sized_icon(entry.icon, 14.0))
                        .checked(entry.is_active)
                        .on_click(move |_, window, cx| {
                            let _ = app.update(cx, |view, cx| {
                                view.activate_pane(pane_id, window, cx);
                                view.request_switch_tab(tab_id, window, cx);
                            });
                        }),
                );
            }
        }

        popup
    }

    /// Right-click context menu for a workspace tab in a specific split pane's TabBar.
    pub(crate) fn build_pane_tab_context_menu(
        app: WeakEntity<Self>,
        pane_id: PaneId,
        tab_index: usize,
        mut popup: PopupMenu,
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let Some(entity) = app.upgrade() else {
            return popup;
        };
        let (tab_id, state) = {
            let view = entity.read(cx);
            let is_active_pane = view.split_layout.active_pane() == pane_id;
            let (tabs_ref, live_view_mode, live_session) = if is_active_pane {
                (&view.tabs, view.view_mode, view.session.as_ref())
            } else if let Some(pane) = view.inactive_panes.get(&pane_id) {
                (&pane.tabs, pane.view_mode, pane.session.as_ref())
            } else {
                return popup;
            };
            let Some(tab) = tabs_ref.get_by_index(tab_index) else {
                return popup;
            };
            let is_active = tabs_ref.active_id() == Some(tab.id);
            let view_mode = if is_active {
                live_view_mode
            } else {
                tab.view_mode
            };
            let is_readonly = if is_active {
                live_session.is_some_and(EditorSession::is_readonly)
            } else {
                tab.session.as_ref().is_some_and(EditorSession::is_readonly)
            };
            let relative_path = tab.target.relative_path().map(str::to_string);
            let allow_system_open = relative_path.as_deref().is_some_and(|rel| {
                FilePreviewCategory::from_path(rel) != FilePreviewCategory::Executable
            });
            (
                tab.id,
                TabContextMenuState {
                    pinned: tab.pinned,
                    is_note: tab.target.is_note(),
                    is_readonly,
                    view_mode,
                    has_other_closable: tabs_ref.has_closable_other_tabs(tab.id),
                    has_any_closable: tabs_ref.has_any_closable_tabs(),
                    can_split: view.split_layout.can_split(),
                    relative_path,
                    vault_root: view.vault.as_ref().map(|v| v.root_path.clone()),
                    allow_system_open,
                    is_memory_vault: view
                        .vault
                        .as_ref()
                        .is_some_and(|v| v.kind == VaultKind::Memory),
                },
            )
        };

        popup = popup.min_w(px(230.0)).check_side(Side::Right);
        let viewport_h = window.viewport_size().height;
        if viewport_h > px(0.0) && viewport_h < px(760.0) {
            popup = popup
                .scrollable(true)
                .max_h((viewport_h - px(24.0)).max(px(280.0)));
        }

        // ── Section 1: Close controls ──
        {
            let app = app.clone();
            popup = popup.item(
                PopupMenuItem::new("关闭")
                    .icon(sized_icon(WeftleafIcon::Close, 14.0))
                    .disabled(!state.can_close())
                    .on_click(move |_, window, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.activate_pane(pane_id, window, cx);
                            view.request_close_tab(tab_id, window, cx);
                        });
                    }),
            );
        }
        {
            let app = app.clone();
            popup = popup.item(
                PopupMenuItem::new("关闭其他标签页")
                    .icon(sized_icon(WeftleafIcon::Close, 14.0))
                    .disabled(!state.has_other_closable)
                    .on_click(move |_, window, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.activate_pane(pane_id, window, cx);
                            view.request_close_other_tabs(tab_id, window, cx);
                        });
                    }),
            );
        }
        {
            let app = app.clone();
            popup = popup.item(
                PopupMenuItem::new("全部关闭")
                    .icon(sized_icon(WeftleafIcon::Close, 14.0))
                    .disabled(!state.has_any_closable)
                    .on_click(move |_, window, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.activate_pane(pane_id, window, cx);
                            view.request_close_all_tabs(window, cx);
                        });
                    }),
            );
        }

        // ── Section 2: Pin, Link, Backlinks & View Mode ──
        popup = popup.separator();
        {
            let app = app.clone();
            popup = popup.item(
                PopupMenuItem::new(if state.pinned {
                    "取消锁定"
                } else {
                    "锁定"
                })
                .icon(sized_icon(
                    if state.pinned {
                        WeftleafIcon::PinOff
                    } else {
                        WeftleafIcon::Pin
                    },
                    14.0,
                ))
                .on_click(move |_, window, cx| {
                    let _ = app.update(cx, |view, cx| {
                        view.activate_pane(pane_id, window, cx);
                        view.toggle_pin_tab(tab_id, cx);
                    });
                }),
            );
        }
        popup = popup.item(
            PopupMenuItem::new("关联标签页...")
                .icon(sized_icon(WeftleafIcon::Link, 14.0))
                .disabled(true),
        );
        popup = popup.item(
            PopupMenuItem::new("在标签页中显示反向链接")
                .icon(sized_icon(WeftleafIcon::LinkIncoming, 14.0))
                .disabled(true),
        );
        {
            let app = app.clone();
            popup = popup.item(
                PopupMenuItem::new("阅读视图")
                    .icon(sized_icon(WeftleafIcon::BookOpen, 14.0))
                    .checked(state.is_note && state.view_mode == ViewMode::Reading)
                    .disabled(!state.is_note)
                    .on_click(move |_, window, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.activate_pane(pane_id, window, cx);
                            view.set_tab_view_mode(tab_id, ViewMode::Reading, window, cx);
                        });
                    }),
            );
        }
        {
            let app = app.clone();
            popup = popup.item(
                PopupMenuItem::new("源码模式")
                    .icon(sized_icon(WeftleafIcon::Code, 14.0))
                    .checked(state.is_note && state.view_mode == ViewMode::Source)
                    .disabled(!state.is_note)
                    .on_click(move |_, window, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.activate_pane(pane_id, window, cx);
                            view.set_tab_view_mode(tab_id, ViewMode::Source, window, cx);
                        });
                    }),
            );
        }
        {
            let app = app.clone();
            popup = popup.item(
                PopupMenuItem::new("实时阅览")
                    .icon(sized_icon(WeftleafIcon::PenLine, 14.0))
                    .checked(state.is_note && state.view_mode == ViewMode::Preview)
                    .disabled(!state.is_note)
                    .on_click(move |_, window, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.activate_pane(pane_id, window, cx);
                            view.set_tab_view_mode(tab_id, ViewMode::Preview, window, cx);
                        });
                    }),
            );
        }

        // ── Section 3: Window & Split Panes ──
        popup = popup.separator();
        {
            let app = app.clone();
            popup = popup.item(
                PopupMenuItem::new("移动至新窗口")
                    .icon(sized_icon(WeftleafIcon::MoveToWindow, 14.0))
                    .disabled(!state.can_move_to_new_window())
                    .on_click(move |_, window, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.open_pane_tab_in_new_window(pane_id, tab_id, true, window, cx);
                        });
                    }),
            );
        }
        {
            let app = app.clone();
            popup = popup.item(
                PopupMenuItem::new("左右分屏")
                    .icon(sized_icon(WeftleafIcon::SplitHorizontal, 14.0))
                    .disabled(!state.can_split)
                    .on_click(move |_, window, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.split_pane_with_tab(
                                pane_id,
                                Some(tab_id),
                                SplitAxis::Horizontal,
                                window,
                                cx,
                            );
                        });
                    }),
            );
        }
        {
            let app = app.clone();
            popup = popup.item(
                PopupMenuItem::new("上下分屏")
                    .icon(sized_icon(WeftleafIcon::SplitVertical, 14.0))
                    .disabled(!state.can_split)
                    .on_click(move |_, window, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.split_pane_with_tab(
                                pane_id,
                                Some(tab_id),
                                SplitAxis::Vertical,
                                window,
                                cx,
                            );
                        });
                    }),
            );
        }
        {
            let app = app.clone();
            popup = popup.item(
                PopupMenuItem::new("在新窗口中打开")
                    .icon(sized_icon(WeftleafIcon::OpenInNewWindow, 14.0))
                    .on_click(move |_, window, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.open_pane_tab_in_new_window(pane_id, tab_id, false, window, cx);
                        });
                    }),
            );
        }

        // ── Section 4: Note Operations ──
        popup = popup.separator();
        {
            let app = app.clone();
            let rel_rename = state.relative_path.clone();
            popup = popup.item(
                PopupMenuItem::new("重命名")
                    .icon(sized_icon(WeftleafIcon::PenLine, 14.0))
                    .disabled(!state.can_rename())
                    .on_click(move |_, window, cx| {
                        if let Some(rel) = rel_rename.clone() {
                            let _ = app.update(cx, |view, cx| {
                                view.open_rename_dialog(rel, window, cx);
                            });
                        }
                    }),
            );
        }
        popup = popup.item(
            PopupMenuItem::new("收藏")
                .icon(sized_icon(WeftleafIcon::Bookmark, 14.0))
                .disabled(true),
        );
        {
            let app = app.clone();
            let rel_merge = state.relative_path.clone();
            popup = popup.item(
                PopupMenuItem::new("将该笔记合并到...")
                    .icon(sized_icon(WeftleafIcon::GitMerge, 14.0))
                    .disabled(!state.can_merge())
                    .on_click(move |_, window, cx| {
                        if let Some(rel) = rel_merge.clone() {
                            let _ = app.update(cx, |view, cx| {
                                view.open_merge_note_dialog(rel, window, cx);
                            });
                        }
                    }),
            );
        }
        {
            let app = app.clone();
            popup = popup.item(
                PopupMenuItem::new("增加笔记属性")
                    .icon(sized_icon(WeftleafIcon::CirclePlus, 14.0))
                    .disabled(!state.can_add_property())
                    .on_click(move |_, window, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.activate_pane(pane_id, window, cx);
                            view.open_add_property_dialog_for_tab(tab_id, window, cx);
                        });
                    }),
            );
        }
        {
            let app = app.clone();
            popup = popup.item(
                PopupMenuItem::new("导出为 PDF")
                    .icon(sized_icon(WeftleafIcon::FileDown, 14.0))
                    .disabled(!state.can_export_pdf())
                    .on_click(move |_, window, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.open_export_pdf_for_tab(tab_id, window, cx);
                        });
                    }),
            );
        }

        // ── Section 5: Find & Replace ──
        popup = popup.separator();
        {
            let app = app.clone();
            popup = popup.item(
                PopupMenuItem::new("查找...")
                    .icon(sized_icon(WeftleafIcon::FileSearch, 14.0))
                    .disabled(!state.can_find())
                    .on_click(move |_, window, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.open_tab_search(tab_id, false, window, cx);
                        });
                    }),
            );
        }
        {
            let app = app.clone();
            popup = popup.item(
                PopupMenuItem::new("替换...")
                    .icon(sized_icon(WeftleafIcon::FileSearch, 14.0))
                    .disabled(!state.can_replace())
                    .on_click(move |_, window, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.open_tab_search(tab_id, true, window, cx);
                        });
                    }),
            );
        }

        // ── Section 6: Copy Path ──
        popup = popup.separator();
        if let Some(rel) = state.relative_path.clone() {
            popup = build_copy_path_submenu(
                popup,
                app.clone(),
                rel,
                state.vault_root.clone(),
                state.is_note,
                window,
                cx,
            );
        } else {
            popup = popup.item(disabled_submenu_item(WeftleafIcon::Clipboard, "复制路径"));
        }

        // ── Section 7: History & Open Current Note Views ──
        popup = popup.separator();
        {
            let app = app.clone();
            let rel_hist = state.relative_path.clone();
            popup = popup.item(
                PopupMenuItem::new("打开版本历史")
                    .icon(sized_icon(WeftleafIcon::History, 14.0))
                    .disabled(!state.can_open_version_history())
                    .on_click(move |_, window, cx| {
                        if let Some(rel) = rel_hist.clone() {
                            let _ = app.update(cx, |view, cx| {
                                view.open_version_history_dialog(rel, window, cx);
                            });
                        }
                    }),
            );
        }
        if state.can_open_note_views() {
            popup = build_open_note_views_submenu(popup, app.clone(), Some(tab_id), window, cx);
        } else {
            popup = popup.item(disabled_submenu_item(
                WeftleafIcon::Link,
                "打开当前笔记的...",
            ));
        }

        // ── Section 8: External Apps & Sidebar Reveal ──
        popup = popup.separator();
        {
            let app = app.clone();
            let rel_open = state.relative_path.clone();
            popup = popup.item(
                PopupMenuItem::new("使用默认应用打开")
                    .icon(sized_icon(WeftleafIcon::ArrowUpRight, 14.0))
                    .disabled(!state.can_open_with_default_app())
                    .on_click(move |_, _, cx| {
                        if let Some(rel) = rel_open.as_deref() {
                            let _ = app.update(cx, |view, cx| {
                                view.open_vault_path_with_system(rel, cx);
                            });
                        }
                    }),
            );
        }
        {
            let app = app.clone();
            let rel_os = state.relative_path.clone();
            popup = popup.item(
                PopupMenuItem::new("在系统资源管理器中显示")
                    .icon(sized_icon(WeftleafIcon::ArrowUpRight, 14.0))
                    .disabled(!state.can_reveal_in_os())
                    .on_click(move |_, _, cx| {
                        if let Some(rel) = rel_os.as_deref() {
                            let _ = app.update(cx, |view, cx| {
                                view.reveal_vault_path_in_os(rel, cx);
                            });
                        }
                    }),
            );
        }
        {
            let app = app.clone();
            let rel_reveal = state.relative_path.clone();
            popup = popup.item(
                PopupMenuItem::new("在文件列表中显示当前文件")
                    .icon(sized_icon(WeftleafIcon::Folder, 14.0))
                    .disabled(!state.can_reveal_in_sidebar())
                    .on_click(move |_, window, cx| {
                        if let Some(rel) = rel_reveal.clone() {
                            let _ = app.update(cx, |view, cx| {
                                view.reveal_path_in_sidebar(rel, window, cx);
                            });
                        }
                    }),
            );
        }

        // ── Section 9: Destructive Delete ──
        popup = popup.separator();
        {
            let app = app.clone();
            let rel_delete = state.relative_path.clone();
            popup = popup.item(
                PopupMenuItem::new("删除文件")
                    .icon(sized_icon(WeftleafIcon::Trash2, 14.0))
                    .danger()
                    .disabled(!state.can_delete())
                    .on_click(move |_, window, cx| {
                        if let Some(rel) = rel_delete.clone() {
                            let _ = app.update(cx, |view, cx| {
                                view.open_delete_confirm_dialog(rel, window, cx);
                            });
                        }
                    }),
            );
        }

        popup
    }

    /// Dropdown menu for the "More options" (`⋮`) button beside the note view-mode switcher.
    pub(crate) fn build_note_more_menu(
        app: WeakEntity<Self>,
        popup: PopupMenu,
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let Some(entity) = app.upgrade() else {
            return popup;
        };
        let pane_id = entity.read(cx).split_layout.active_pane();
        Self::build_pane_note_more_menu(app, pane_id, popup, window, cx)
    }

    /// Dropdown menu for the "More options" (`⋮`) button on a specific split pane's note header.
    pub(crate) fn build_pane_note_more_menu(
        app: WeakEntity<Self>,
        pane_id: PaneId,
        mut popup: PopupMenu,
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let Some(entity) = app.upgrade() else {
            return popup;
        };
        let state = {
            let view = entity.read(cx);
            let session = if view.split_layout.active_pane() == pane_id {
                view.session.as_ref()
            } else {
                view.inactive_panes
                    .get(&pane_id)
                    .and_then(|p| p.session.as_ref())
            };
            let Some(session) = session else {
                return popup;
            };
            let relative_path = session.relative_path.clone();
            let allow_system_open =
                FilePreviewCategory::from_path(&relative_path) != FilePreviewCategory::Executable;
            let is_favorited = view.is_path_favorited(&relative_path);
            NoteMoreMenuState {
                is_readonly: session.is_readonly(),
                is_favorited,
                can_split: view.split_layout.can_split(),
                relative_path,
                vault_root: view.vault.as_ref().map(|v| v.root_path.clone()),
                allow_system_open,
                is_memory_vault: view
                    .vault
                    .as_ref()
                    .is_some_and(|v| v.kind == VaultKind::Memory),
            }
        };

        popup = popup.min_w(px(230.0)).check_side(Side::Right);
        let viewport_h = window.viewport_size().height;
        let available_h = viewport_h - px(100.0);
        if viewport_h > px(0.0) && available_h < px(640.0) {
            popup = popup.scrollable(true).max_h(available_h.max(px(240.0)));
        }

        // ── Section 1: Split Panes & Window ──
        {
            let app = app.clone();
            popup = popup.item(
                PopupMenuItem::new("左右分屏")
                    .icon(sized_icon(WeftleafIcon::SplitHorizontal, 14.0))
                    .disabled(!state.can_split)
                    .on_click(move |_, window, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.split_pane_with_tab(
                                pane_id,
                                None,
                                SplitAxis::Horizontal,
                                window,
                                cx,
                            );
                        });
                    }),
            );
        }
        {
            let app = app.clone();
            popup = popup.item(
                PopupMenuItem::new("上下分屏")
                    .icon(sized_icon(WeftleafIcon::SplitVertical, 14.0))
                    .disabled(!state.can_split)
                    .on_click(move |_, window, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.split_pane_with_tab(
                                pane_id,
                                None,
                                SplitAxis::Vertical,
                                window,
                                cx,
                            );
                        });
                    }),
            );
        }
        {
            let app = app.clone();
            popup = popup.item(
                PopupMenuItem::new("在新窗口中打开")
                    .icon(sized_icon(WeftleafIcon::OpenInNewWindow, 14.0))
                    .on_click(move |_, window, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.activate_pane(pane_id, window, cx);
                            view.open_active_tab_in_new_window(window, cx);
                        });
                    }),
            );
        }

        // ── Section 2: Note Operations ──
        popup = popup.separator();
        {
            let app = app.clone();
            let rel = state.relative_path.clone();
            popup = popup.item(
                PopupMenuItem::new("重命名")
                    .icon(sized_icon(WeftleafIcon::PenLine, 14.0))
                    .disabled(!state.can_rename())
                    .on_click(move |_, window, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.open_rename_dialog(rel.clone(), window, cx);
                        });
                    }),
            );
        }
        {
            let app = app.clone();
            let rel = state.relative_path.clone();
            popup = popup.item(
                PopupMenuItem::new("将文件移动到...")
                    .icon(sized_icon(WeftleafIcon::FolderMove, 14.0))
                    .disabled(!state.can_move())
                    .on_click(move |_, window, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.open_move_document_dialog(rel.clone(), window, cx);
                        });
                    }),
            );
        }
        {
            let app = app.clone();
            let rel = state.relative_path.clone();
            popup = popup.item(
                PopupMenuItem::new(state.favorite_label())
                    .icon(sized_icon(state.favorite_icon(), 14.0))
                    .disabled(!state.can_toggle_favorite())
                    .on_click(move |_, _, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.toggle_favorite_note(rel.clone(), cx);
                        });
                    }),
            );
        }
        {
            let app = app.clone();
            let rel = state.relative_path.clone();
            popup = popup.item(
                PopupMenuItem::new("将该笔记合并到...")
                    .icon(sized_icon(WeftleafIcon::GitMerge, 14.0))
                    .disabled(!state.can_merge())
                    .on_click(move |_, window, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.open_merge_note_dialog(rel.clone(), window, cx);
                        });
                    }),
            );
        }
        {
            let app = app.clone();
            popup = popup.item(
                PopupMenuItem::new("增加笔记属性")
                    .icon(sized_icon(WeftleafIcon::CirclePlus, 14.0))
                    .disabled(!state.can_add_property())
                    .on_click(move |_, window, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.activate_pane(pane_id, window, cx);
                            view.open_add_property_dialog(window, cx);
                        });
                    }),
            );
        }
        {
            let app = app.clone();
            popup = popup.item(
                PopupMenuItem::new("导出为 PDF")
                    .icon(sized_icon(WeftleafIcon::FileDown, 14.0))
                    .disabled(!state.can_export_pdf())
                    .on_click(move |_, window, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.activate_pane(pane_id, window, cx);
                            view.open_export_pdf_for_active_note(window, cx);
                        });
                    }),
            );
        }

        // ── Section 3: Find & Replace ──
        popup = popup.separator();
        {
            let app = app.clone();
            popup = popup.item(
                PopupMenuItem::new("查找...")
                    .icon(sized_icon(WeftleafIcon::FileSearch, 14.0))
                    .disabled(!state.can_find())
                    .on_click(move |_, window, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.activate_pane(pane_id, window, cx);
                            view.open_active_note_search(false, window, cx);
                        });
                    }),
            );
        }
        {
            let app = app.clone();
            popup = popup.item(
                PopupMenuItem::new("替换...")
                    .icon(sized_icon(WeftleafIcon::FileSearch, 14.0))
                    .disabled(!state.can_replace())
                    .on_click(move |_, window, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.activate_pane(pane_id, window, cx);
                            view.open_active_note_search(true, window, cx);
                        });
                    }),
            );
        }

        // ── Section 4: Copy Path ──
        popup = popup.separator();
        if state.can_copy_path() {
            popup = build_copy_path_submenu(
                popup,
                app.clone(),
                state.relative_path.clone(),
                state.vault_root.clone(),
                true,
                window,
                cx,
            );
        } else {
            popup = popup.item(disabled_submenu_item(WeftleafIcon::Clipboard, "复制路径"));
        }

        // ── Section 5: History & Open Current Note Views ──
        {
            let app = app.clone();
            let rel = state.relative_path.clone();
            popup = popup.separator().item(
                PopupMenuItem::new("打开版本历史")
                    .icon(sized_icon(WeftleafIcon::History, 14.0))
                    .disabled(!state.can_open_version_history())
                    .on_click(move |_, window, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.open_version_history_dialog(rel.clone(), window, cx);
                        });
                    }),
            );
        }
        popup = build_open_note_views_submenu(popup, app.clone(), None, window, cx);

        // ── Section 6: External Apps & Sidebar Reveal ──
        popup = popup.separator();
        {
            let app = app.clone();
            let rel = state.relative_path.clone();
            popup = popup.item(
                PopupMenuItem::new("使用默认应用打开")
                    .icon(sized_icon(WeftleafIcon::ArrowUpRight, 14.0))
                    .disabled(!state.can_open_with_default_app())
                    .on_click(move |_, _, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.open_vault_path_with_system(&rel, cx);
                        });
                    }),
            );
        }
        {
            let app = app.clone();
            let rel = state.relative_path.clone();
            popup = popup.item(
                PopupMenuItem::new("在系统资源管理器中显示")
                    .icon(sized_icon(WeftleafIcon::ArrowUpRight, 14.0))
                    .disabled(!state.can_reveal_in_os())
                    .on_click(move |_, _, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.reveal_vault_path_in_os(&rel, cx);
                        });
                    }),
            );
        }
        {
            let app = app.clone();
            let can_reveal = state.can_reveal_in_sidebar();
            let rel = state.relative_path.clone();
            popup = popup.item(
                PopupMenuItem::new("在文件列表中显示当前文件")
                    .icon(sized_icon(WeftleafIcon::Folder, 14.0))
                    .disabled(!can_reveal)
                    .on_click(move |_, window, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.reveal_path_in_sidebar(rel.clone(), window, cx);
                        });
                    }),
            );
        }

        // ── Section 7: Destructive Delete ──
        popup = popup.separator();
        {
            let app = app.clone();
            let can_delete = state.can_delete();
            let rel = state.relative_path;
            popup = popup.item(
                PopupMenuItem::new("删除文件")
                    .icon(sized_icon(WeftleafIcon::Trash2, 14.0))
                    .danger()
                    .disabled(!can_delete)
                    .on_click(move |_, window, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.open_delete_confirm_dialog(rel.clone(), window, cx);
                        });
                    }),
            );
        }

        popup
    }

    /// Attaches the right-click context menu to a sidebar file row element.
    pub(crate) fn wrap_sidebar_file_row(
        &self,
        id: SharedString,
        relative_path: String,
        row: impl IntoElement,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let app = cx.entity().downgrade();
        let vault_root = self.vault.as_ref().map(|v| v.root_path.clone());
        div()
            .id(id)
            .child(row)
            .context_menu(move |popup, window, cx| {
                Self::build_sidebar_file_menu(
                    app.clone(),
                    relative_path.clone(),
                    vault_root.clone(),
                    popup,
                    window,
                    cx,
                )
            })
    }

    /// Attaches the right-click context menu to a sidebar folder row element.
    pub(crate) fn wrap_sidebar_folder_row(
        &self,
        id: SharedString,
        folder_rel: String,
        expanded: bool,
        row: impl IntoElement,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let app = cx.entity().downgrade();
        let vault_root = self.vault.as_ref().map(|v| v.root_path.clone());
        div()
            .id(id)
            .child(row)
            .context_menu(move |popup, window, cx| {
                Self::build_sidebar_folder_menu(
                    app.clone(),
                    folder_rel.clone(),
                    expanded,
                    vault_root.clone(),
                    popup,
                    window,
                    cx,
                )
            })
    }

    // ── Folder TabBar + Per-Tab Navigation Header ─────────────────────────────

    /// Total horizontal width occupied by the integrated window controls (`—`, `❐`, `✕`).
    pub(crate) fn window_controls_width(window: &Window) -> f32 {
        if cfg!(target_os = "macos") || cfg!(target_family = "wasm") {
            return 0.0;
        }
        let controls = window.window_controls();
        let count = usize::from(controls.minimize) + usize::from(controls.maximize) + 1;
        count as f32 * 46.0
    }

    /// Renders native-feel Windows/Linux window controls (`—`, `❐`/`□`, `✕`) flush to
    /// the top-right corner, sitting right beside the right-sidebar toggle like Obsidian.
    pub(crate) fn render_window_controls(&self, window: &Window) -> impl IntoElement {
        if cfg!(target_os = "macos") || cfg!(target_family = "wasm") {
            return div().into_any_element();
        }

        let p = self.palette;
        let is_windows = cfg!(target_os = "windows");
        let is_linux = cfg!(target_os = "linux");
        let controls = window.window_controls();
        let is_maximized = window.is_maximized();
        let hover_bg = p.hover_bg;
        let active_bg = p.hover_bg.blend(hsla(0.0, 0.0, 0.0, 0.06));
        let close_hover_bg = hsla(5.0 / 360.0, 0.75, 0.44, 1.0);
        let close_active_bg = hsla(5.0 / 360.0, 0.78, 0.38, 1.0);
        let close_hover_fg = hsla(0.0, 0.0, 1.0, 1.0);

        let make_control =
            |id: &'static str, icon: IconName, area: WindowControlArea, is_close: bool| {
                div()
                    .id(id)
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .w(px(46.0))
                    .h_full()
                    .text_color(p.icon)
                    .hover(move |s| {
                        if is_close {
                            s.bg(close_hover_bg).text_color(close_hover_fg)
                        } else {
                            s.bg(hover_bg).text_color(p.text_primary)
                        }
                    })
                    .active(move |s| {
                        if is_close {
                            s.bg(close_active_bg).text_color(close_hover_fg)
                        } else {
                            s.bg(active_bg).text_color(p.text_primary)
                        }
                    })
                    .when(is_windows, |el| el.window_control_area(area))
                    .when(is_linux, |el| {
                        el.on_mouse_down(MouseButton::Left, |_, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                        })
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            match area {
                                WindowControlArea::Min => window.minimize_window(),
                                WindowControlArea::Max => window.zoom_window(),
                                WindowControlArea::Close => window.remove_window(),
                                WindowControlArea::Drag => {}
                            }
                        })
                    })
                    .child(Icon::new(icon).with_size(px(14.0)))
            };

        div()
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .h_full()
            .when(controls.minimize, |el| {
                el.child(make_control(
                    "window-control-minimize",
                    IconName::WindowMinimize,
                    WindowControlArea::Min,
                    false,
                ))
            })
            .when(controls.maximize, |el| {
                el.child(make_control(
                    "window-control-maximize",
                    if is_maximized {
                        IconName::WindowRestore
                    } else {
                        IconName::WindowMaximize
                    },
                    WindowControlArea::Max,
                    false,
                ))
            })
            .child(make_control(
                "window-control-close",
                IconName::WindowClose,
                WindowControlArea::Close,
                true,
            ))
            .into_any_element()
    }

    /// Compact back/forward buttons placed at the start of per-tab content headers.
    pub(crate) fn render_history_nav_buttons(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .gap(px(2.0))
            .child(
                compact_icon_button("nav-back", WeftleafIcon::ChevronLeft, "后退 (Alt+←)")
                    .disabled(!self.history.can_go_back())
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.navigate_back(window, cx);
                    })),
            )
            .child(
                compact_icon_button("nav-forward", WeftleafIcon::ChevronRight, "前进 (Alt+→)")
                    .disabled(!self.history.can_go_forward())
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.navigate_forward(window, cx);
                    })),
            )
    }

    /// Renders the per-tab Markdown note header bar (Obsidian-style breadcrumb + save badge +
    /// Mermaid mode toggle + single-button source/preview toggle).
    pub(crate) fn render_note_tab_header(
        &self,
        session: &EditorSession,
        doc_has_mermaid: bool,
        mermaid_mode: MermaidDisplayMode,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = self.palette;
        let save_badge = Some(&session.save_state).filter(|s| !matches!(s, SaveState::Saved));
        let mode = self.view_mode;
        let next_mode = mode.toggle_editable();
        let app_for_more = cx.entity().downgrade();

        let full_path_tip: SharedString = session.relative_path.clone().into();
        div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .w_full()
            .min_w_0()
            .gap_x(px(10.0))
            .gap_y(px(6.0))
            .pb(px(8.0))
            .border_b_1()
            .border_color(p.border)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .flex_basis(px(180.0))
                    .min_w_0()
                    .items_center()
                    .gap(px(6.0))
                    .overflow_hidden()
                    .child(self.render_history_nav_buttons(cx))
                    .child(div().flex_none().w(px(1.0)).h(px(14.0)).bg(p.border))
                    .child(div().flex_none().flex().items_center().child(
                        sized_icon(WeftleafIcon::FileText, icon_size::INLINE).text_color(p.icon),
                    ))
                    .child(
                        div()
                            .id("note-header-path")
                            .flex()
                            .flex_row()
                            .min_w_0()
                            .items_center()
                            .gap(px(6.0))
                            .overflow_hidden()
                            .tooltip(move |window, cx| {
                                Tooltip::new(full_path_tip.clone()).build(window, cx)
                            })
                            .when_some(
                                session
                                    .relative_path
                                    .rsplit_once('/')
                                    .map(|(dir, _)| dir.replace('/', " / ")),
                                |el, dir| {
                                    el.child(
                                        div()
                                            .min_w_0()
                                            .flex_shrink(10.0)
                                            .truncate()
                                            .text_size(px(12.5))
                                            .text_color(p.text_secondary)
                                            .child(format!("{dir} /")),
                                    )
                                },
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_shrink(1.0)
                                    .truncate()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.text_primary)
                                    .child(
                                        display_note_name(
                                            session
                                                .relative_path
                                                .rsplit('/')
                                                .next()
                                                .unwrap_or(&session.relative_path),
                                        )
                                        .to_string(),
                                    ),
                            ),
                    )
                    .when(session.dirty, |el| {
                        el.child(
                            div()
                                .flex_none()
                                .size(px(7.0))
                                .rounded_full()
                                .bg(p.status_warn),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .flex_none()
                    .max_w_full()
                    .items_center()
                    .gap(px(8.0))
                    .when_some(save_badge, |el, state| {
                        let (bg, fg) = match state {
                            SaveState::Saved => (p.accent_soft, p.status_ok),
                            SaveState::Unsaved | SaveState::Saving => {
                                (p.status_warn_bg, p.status_warn)
                            }
                            SaveState::Conflict { .. }
                            | SaveState::CommittedWithConflict { .. }
                            | SaveState::Error { .. } => (p.status_err_bg, p.status_err),
                        };
                        el.child(
                            div()
                                .px(px(8.0))
                                .py(px(2.0))
                                .rounded_full()
                                .bg(bg)
                                .text_color(fg)
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .child(state.badge_label()),
                        )
                    })
                    .when(doc_has_mermaid, |el| {
                        let selected = if mermaid_mode == MermaidDisplayMode::Diagram {
                            Some(0)
                        } else if mermaid_mode == MermaidDisplayMode::Source {
                            Some(1)
                        } else {
                            None
                        };
                        el.child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(p.text_secondary)
                                        .child("Mermaid"),
                                )
                                .child(
                                    Segmented::new("note-mermaid-mode", p)
                                        .compact()
                                        .selected(selected)
                                        .item(
                                            "图表",
                                            cx.listener(|view, _, _, cx| {
                                                view.set_mermaid_preview_mode(
                                                    MermaidDisplayMode::Diagram,
                                                    cx,
                                                );
                                            }),
                                        )
                                        .item(
                                            "源码",
                                            cx.listener(|view, _, _, cx| {
                                                view.set_mermaid_preview_mode(
                                                    MermaidDisplayMode::Source,
                                                    cx,
                                                );
                                            }),
                                        ),
                                ),
                        )
                    })
                    .when(session.is_readonly(), |el| {
                        el.child(
                            div()
                                .px(px(7.0))
                                .py(px(1.0))
                                .rounded_full()
                                .bg(p.status_warn_bg)
                                .text_size(px(11.0))
                                .text_color(p.status_warn)
                                .child("只读"),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_none()
                            .items_center()
                            .gap(px(2.0))
                            .child(
                                compact_icon_button(
                                    "note-view-mode",
                                    mode.header_toggle_icon(),
                                    mode.header_toggle_tooltip(),
                                )
                                .on_click(cx.listener(
                                    move |view, _, window, cx| {
                                        view.set_view_mode(next_mode, window, cx);
                                    },
                                )),
                            )
                            .child(
                                compact_icon_button(
                                    "note-header-more",
                                    WeftleafIcon::EllipsisVertical,
                                    "更多选项",
                                )
                                .dropdown_menu_with_anchor(
                                    Anchor::TopRight,
                                    move |popup, window, cx| {
                                        Self::build_note_more_menu(
                                            app_for_more.clone(),
                                            popup,
                                            window,
                                            cx,
                                        )
                                    },
                                ),
                            ),
                    ),
            )
    }

    pub(crate) fn set_mermaid_preview_mode(
        &mut self,
        mode: MermaidDisplayMode,
        cx: &mut Context<Self>,
    ) {
        self.mermaid_preview_mode = mode;
        self.mermaid_mode_generation = self.mermaid_mode_generation.wrapping_add(1);
        if let Some(tab) = self.tabs.active_mut() {
            tab.mermaid_preview_mode = mode;
        }
        cx.notify();
    }
}

/// One tab entry shown in the tab-bar dropdown menu (`v`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TabListMenuEntry {
    pub tab_id: TabId,
    pub title: String,
    pub icon: WeftleafIcon,
    pub is_active: bool,
}

/// Pure, unit-testable state backing the tab-bar dropdown menu (`v`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TabListMenuState {
    pub has_vault: bool,
    pub total_bookmarkable_count: usize,
    pub unfavorited_paths: Vec<String>,
    pub has_any_closable: bool,
    pub entries: Vec<TabListMenuEntry>,
}

impl TabListMenuState {
    pub(crate) fn from_pane_tabs<F, I>(
        tabs: &TabManager,
        has_vault: bool,
        mut is_favorited: F,
        active_live_title: Option<&str>,
        mut preview_icon: I,
    ) -> Self
    where
        F: FnMut(&str) -> bool,
        I: FnMut(&str) -> WeftleafIcon,
    {
        let active_id = tabs.active_id();
        let mut seen_paths = std::collections::HashSet::new();
        let mut total_bookmarkable_count = 0usize;
        let mut unfavorited_paths = Vec::new();
        let mut entries = Vec::with_capacity(tabs.tabs().len());

        for tab in tabs.tabs() {
            let is_active = active_id == Some(tab.id);
            if let Some(rel) = tab.target.relative_path() {
                let dedup_key = rel.to_ascii_lowercase();
                if seen_paths.insert(dedup_key) {
                    total_bookmarkable_count += 1;
                    if !is_favorited(rel) {
                        unfavorited_paths.push(rel.to_string());
                    }
                }
            }

            let title = if is_active {
                active_live_title
                    .map(str::to_string)
                    .unwrap_or_else(|| tab.title())
            } else {
                tab.title()
            };
            let icon = match &tab.target {
                TabTarget::Empty => WeftleafIcon::File,
                TabTarget::Graph => WeftleafIcon::GitFork,
                TabTarget::Note { .. } => WeftleafIcon::FileText,
                TabTarget::Canvas { .. } => WeftleafIcon::LayoutDashboard,
                TabTarget::FilePreview { relative_path } => preview_icon(relative_path),
            };
            entries.push(TabListMenuEntry {
                tab_id: tab.id,
                title,
                icon,
                is_active,
            });
        }

        Self {
            has_vault,
            total_bookmarkable_count,
            unfavorited_paths,
            has_any_closable: tabs.has_any_closable_tabs(),
            entries,
        }
    }

    pub(crate) fn can_stack_tabs(&self) -> bool {
        false
    }

    pub(crate) fn can_bookmark_tabs(&self) -> bool {
        self.has_vault && !self.unfavorited_paths.is_empty()
    }

    pub(crate) fn bookmark_label(&self) -> String {
        if !self.unfavorited_paths.is_empty() {
            format!("收藏当前 {} 个标签页", self.unfavorited_paths.len())
        } else if self.total_bookmarkable_count > 0 {
            format!("已收藏当前 {} 个标签页", self.total_bookmarkable_count)
        } else {
            "收藏当前 0 个标签页".to_string()
        }
    }

    pub(crate) fn can_close_all(&self) -> bool {
        self.has_any_closable
    }
}

/// Pure capability state for the workspace tab context menu, extracted for unit testing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TabContextMenuState {
    pub pinned: bool,
    pub is_note: bool,
    pub is_readonly: bool,
    pub view_mode: ViewMode,
    pub has_other_closable: bool,
    pub has_any_closable: bool,
    pub can_split: bool,
    pub relative_path: Option<String>,
    pub vault_root: Option<String>,
    pub allow_system_open: bool,
    #[allow(dead_code)]
    pub is_memory_vault: bool,
}

impl TabContextMenuState {
    pub(crate) fn can_close(&self) -> bool {
        !self.pinned
    }

    pub(crate) fn can_move_to_new_window(&self) -> bool {
        !self.pinned
    }

    pub(crate) fn can_find(&self) -> bool {
        self.is_note
    }

    pub(crate) fn can_replace(&self) -> bool {
        self.is_note && !self.is_readonly
    }

    pub(crate) fn can_open_note_views(&self) -> bool {
        self.is_note
    }

    pub(crate) fn can_open_with_default_app(&self) -> bool {
        self.relative_path.is_some() && self.vault_root.is_some() && self.allow_system_open
    }

    pub(crate) fn can_reveal_in_os(&self) -> bool {
        self.relative_path.is_some() && self.vault_root.is_some()
    }

    pub(crate) fn can_reveal_in_sidebar(&self) -> bool {
        self.relative_path.is_some()
    }

    pub(crate) fn can_rename(&self) -> bool {
        self.relative_path.is_some() && self.vault_root.is_some()
    }

    pub(crate) fn can_delete(&self) -> bool {
        self.relative_path.is_some() && self.vault_root.is_some()
    }

    pub(crate) fn can_export_pdf(&self) -> bool {
        self.is_note && self.relative_path.is_some()
    }

    pub(crate) fn can_merge(&self) -> bool {
        self.is_note && self.relative_path.is_some() && self.vault_root.is_some()
    }

    pub(crate) fn can_add_property(&self) -> bool {
        self.is_note && !self.is_readonly
    }

    pub(crate) fn can_open_version_history(&self) -> bool {
        self.vault_root.is_some()
            && self
                .relative_path
                .as_deref()
                .is_some_and(|p| is_markdown_path(p) || weftleaf_core::is_canvas_path(p))
    }
}

/// Extracts the editable stem of any vault file (stripping `.md`/`.markdown`/`.canvas` or last extension).
pub(crate) fn editable_file_stem(relative_path: &str) -> String {
    let file_name = relative_path.rsplit('/').next().unwrap_or(relative_path);
    let lower = file_name.to_ascii_lowercase();
    if lower.ends_with(".markdown") {
        file_name[..file_name.len() - ".markdown".len()].to_string()
    } else if lower.ends_with(".md") {
        file_name[..file_name.len() - ".md".len()].to_string()
    } else if lower.ends_with(".canvas") {
        file_name[..file_name.len() - ".canvas".len()].to_string()
    } else if let Some(dot) = file_name.rfind('.')
        && dot > 0
    {
        file_name[..dot].to_string()
    } else {
        file_name.to_string()
    }
}

/// Pure capability state for the active note header "More options" dropdown menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NoteMoreMenuState {
    pub is_readonly: bool,
    pub is_favorited: bool,
    pub can_split: bool,
    pub relative_path: String,
    pub vault_root: Option<String>,
    pub allow_system_open: bool,
    #[allow(dead_code)]
    pub is_memory_vault: bool,
}

impl NoteMoreMenuState {
    pub(crate) fn favorite_label(&self) -> &'static str {
        if self.is_favorited {
            "取消收藏"
        } else {
            "收藏"
        }
    }

    pub(crate) fn favorite_icon(&self) -> WeftleafIcon {
        if self.is_favorited {
            WeftleafIcon::BookmarkOff
        } else {
            WeftleafIcon::Bookmark
        }
    }

    pub(crate) fn can_toggle_favorite(&self) -> bool {
        !self.relative_path.is_empty() && self.vault_root.is_some()
    }

    pub(crate) fn can_find(&self) -> bool {
        true
    }

    pub(crate) fn can_replace(&self) -> bool {
        !self.is_readonly
    }

    pub(crate) fn can_copy_path(&self) -> bool {
        !self.relative_path.is_empty()
    }

    pub(crate) fn can_open_with_default_app(&self) -> bool {
        !self.relative_path.is_empty() && self.vault_root.is_some() && self.allow_system_open
    }

    pub(crate) fn can_reveal_in_os(&self) -> bool {
        !self.relative_path.is_empty() && self.vault_root.is_some()
    }

    pub(crate) fn can_reveal_in_sidebar(&self) -> bool {
        !self.relative_path.is_empty()
    }

    pub(crate) fn can_rename(&self) -> bool {
        !self.relative_path.is_empty() && self.vault_root.is_some()
    }

    pub(crate) fn can_delete(&self) -> bool {
        !self.relative_path.is_empty() && self.vault_root.is_some()
    }

    pub(crate) fn can_export_pdf(&self) -> bool {
        !self.relative_path.is_empty()
    }

    pub(crate) fn can_move(&self) -> bool {
        !self.relative_path.is_empty() && self.vault_root.is_some()
    }

    pub(crate) fn can_merge(&self) -> bool {
        !self.relative_path.is_empty()
            && self.vault_root.is_some()
            && is_markdown_path(&self.relative_path)
    }

    pub(crate) fn can_add_property(&self) -> bool {
        !self.is_readonly && !self.relative_path.is_empty() && is_markdown_path(&self.relative_path)
    }

    pub(crate) fn can_open_version_history(&self) -> bool {
        !self.relative_path.is_empty() && self.vault_root.is_some()
    }
}

/// Renders a disabled menu row visually matching a submenu trigger (leading icon + label + right
/// chevron) without attaching a live submenu that could pop open an empty box on hover.
fn disabled_submenu_item(icon: WeftleafIcon, label: &'static str) -> PopupMenuItem {
    PopupMenuItem::element(move |_, _| {
        div()
            .flex()
            .flex_row()
            .flex_1()
            .min_w_0()
            .gap(px(8.0))
            .items_center()
            .justify_between()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(label),
            )
            .child(sized_icon(WeftleafIcon::ChevronRight, 12.0))
    })
    .accessibility_label(label)
    .icon(sized_icon(icon, 14.0))
    .disabled(true)
}

fn build_open_note_views_submenu(
    popup: PopupMenu,
    app: WeakEntity<WeftleafApp>,
    tab_id: Option<TabId>,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    popup.submenu_with_icon(
        Some(sized_icon(WeftleafIcon::Link, 14.0)),
        "打开当前笔记的...",
        window,
        cx,
        move |mut sub, _, _| {
            for (inspector_tab, label) in [
                (InspectorTab::Backlinks, "反向链接"),
                (InspectorTab::OutgoingLinks, "出链"),
                (InspectorTab::Outline, "大纲"),
                (InspectorTab::Properties, "笔记属性"),
            ] {
                let app = app.clone();
                sub = sub.item(
                    PopupMenuItem::new(label)
                        .icon(sized_icon(inspector_tab.icon(), 14.0))
                        .on_click(move |_, window, cx| {
                            let _ = app.update(cx, |view, cx| {
                                if let Some(id) = tab_id {
                                    view.open_tab_inspector(id, inspector_tab, window, cx);
                                } else {
                                    view.open_active_note_inspector(inspector_tab, window, cx);
                                }
                            });
                        }),
                );
            }
            sub = sub.separator().item(
                PopupMenuItem::new("局部关系图谱")
                    .icon(sized_icon(WeftleafIcon::GitFork, 14.0))
                    .disabled(true),
            );
            sub
        },
    )
}

fn build_copy_path_submenu(
    popup: PopupMenu,
    app: WeakEntity<WeftleafApp>,
    relative_path: String,
    vault_root: Option<String>,
    include_wikilink: bool,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    popup.submenu_with_icon(
        Some(sized_icon(WeftleafIcon::Clipboard, 14.0)),
        "复制路径",
        window,
        cx,
        move |mut sub, _, _| {
            {
                let app = app.clone();
                let rel = relative_path.clone();
                sub = sub.item(
                    PopupMenuItem::new("复制库内相对路径").on_click(move |_, _, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.copy_text_with_notice(rel.clone(), "已复制库内相对路径", cx);
                        });
                    }),
                );
            }
            if let Some(root) = vault_root.as_deref()
                && let Some(abs) = resolve_vault_absolute_path(root, &relative_path)
            {
                let abs_str = abs.to_string_lossy().into_owned();
                let app = app.clone();
                sub = sub.item(
                    PopupMenuItem::new("复制绝对路径").on_click(move |_, _, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.copy_text_with_notice(abs_str.clone(), "已复制绝对路径", cx);
                        });
                    }),
                );
            }
            if include_wikilink {
                let wiki = build_wikilink_text(&relative_path);
                let app = app.clone();
                sub = sub.item(PopupMenuItem::new(format!("复制双链 {wiki}")).on_click(
                    move |_, _, cx| {
                        let _ = app.update(cx, |view, cx| {
                            view.copy_text_with_notice(wiki.clone(), "已复制笔记双链", cx);
                        });
                    },
                ));
            }
            sub
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_vault_absolute_path_rejects_traversal_and_joins_unicode() {
        let root = r"C:\Users\Demo\Vault";
        let ok = resolve_vault_absolute_path(root, "信息论与编码/二元对称信道.md").unwrap();
        assert!(ok.ends_with(Path::new("信息论与编码").join("二元对称信道.md")));

        assert!(resolve_vault_absolute_path(root, "../escape.md").is_none());
        assert!(resolve_vault_absolute_path(root, "a/../../escape.md").is_none());
        assert!(resolve_vault_absolute_path(root, "C:/Windows/win.ini").is_none());
        assert!(resolve_vault_absolute_path("", "note.md").is_none());
    }

    #[test]
    fn build_note_copy_path_preserves_folder_and_extension() {
        assert_eq!(build_note_copy_path("note.md"), "note 副本.md");
        assert_eq!(
            build_note_copy_path("信息论/信息熵.md"),
            "信息论/信息熵 副本.md"
        );
        assert_eq!(
            build_note_copy_path("docs/guide.markdown"),
            "docs/guide 副本.markdown"
        );
    }

    #[test]
    fn build_wikilink_text_strips_markdown_extension() {
        assert_eq!(
            build_wikilink_text("信息论与编码/贝叶斯公式.md"),
            "[[贝叶斯公式]]"
        );
    }

    #[test]
    fn tab_context_menu_state_gates_actions_by_tab_kind_and_flags() {
        let note_state = TabContextMenuState {
            pinned: false,
            is_note: true,
            is_readonly: false,
            view_mode: ViewMode::Source,
            has_other_closable: true,
            has_any_closable: true,
            can_split: true,
            relative_path: Some("docs/guide.md".to_string()),
            vault_root: Some(r"C:\Vault".to_string()),
            allow_system_open: true,
            is_memory_vault: false,
        };
        assert!(note_state.can_close());
        assert!(note_state.can_move_to_new_window());
        assert!(note_state.can_split);
        assert!(note_state.can_find());
        assert!(note_state.can_replace());
        assert!(note_state.can_open_note_views());
        assert!(note_state.can_open_with_default_app());
        assert!(note_state.can_reveal_in_os());
        assert!(note_state.can_reveal_in_sidebar());
        assert!(note_state.can_rename());
        assert!(note_state.can_delete());
        assert!(note_state.can_export_pdf());
        assert!(note_state.can_merge());
        assert!(note_state.can_add_property());
        assert!(note_state.can_open_version_history());

        let memory_note = TabContextMenuState {
            is_memory_vault: true,
            ..note_state.clone()
        };
        assert!(memory_note.can_rename());
        assert!(memory_note.can_delete());
        assert!(memory_note.can_export_pdf());

        let readonly_pinned_note = TabContextMenuState {
            pinned: true,
            is_readonly: true,
            ..note_state.clone()
        };
        assert!(!readonly_pinned_note.can_close());
        assert!(!readonly_pinned_note.can_move_to_new_window());
        assert!(readonly_pinned_note.can_find());
        assert!(!readonly_pinned_note.can_replace());
        assert!(!readonly_pinned_note.can_add_property());

        let empty_tab = TabContextMenuState {
            pinned: false,
            is_note: false,
            is_readonly: false,
            view_mode: ViewMode::Source,
            has_other_closable: false,
            has_any_closable: true,
            can_split: true,
            relative_path: None,
            vault_root: Some(r"C:\Vault".to_string()),
            allow_system_open: false,
            is_memory_vault: false,
        };
        assert!(empty_tab.can_close());
        assert!(!empty_tab.can_find());
        assert!(!empty_tab.can_replace());
        assert!(!empty_tab.can_open_note_views());
        assert!(!empty_tab.can_open_with_default_app());
        assert!(!empty_tab.can_reveal_in_os());
        assert!(!empty_tab.can_reveal_in_sidebar());
        assert!(!empty_tab.can_rename());
        assert!(!empty_tab.can_delete());
        assert!(!empty_tab.can_export_pdf());
        assert!(!empty_tab.can_merge());
        assert!(!empty_tab.can_add_property());
        assert!(!empty_tab.can_open_version_history());

        let exe_preview = TabContextMenuState {
            relative_path: Some("tools/demo.exe".to_string()),
            allow_system_open: false,
            ..empty_tab
        };
        assert!(!exe_preview.can_open_with_default_app());
        assert!(exe_preview.can_reveal_in_os());
        assert!(exe_preview.can_reveal_in_sidebar());
    }

    #[test]
    fn note_more_menu_state_gates_actions_and_favorite_toggle() {
        let note = NoteMoreMenuState {
            is_readonly: false,
            is_favorited: false,
            can_split: true,
            relative_path: "信息论与编码/二元对称信道.md".to_string(),
            vault_root: Some(r"C:\Vault".to_string()),
            allow_system_open: true,
            is_memory_vault: false,
        };
        assert_eq!(note.favorite_label(), "收藏");
        assert_eq!(note.favorite_icon(), WeftleafIcon::Bookmark);
        assert!(note.can_toggle_favorite());
        assert!(note.can_find());
        assert!(note.can_replace());
        assert!(note.can_copy_path());
        assert!(note.can_open_with_default_app());
        assert!(note.can_reveal_in_os());
        assert!(note.can_reveal_in_sidebar());
        assert!(note.can_rename());
        assert!(note.can_delete());
        assert!(note.can_export_pdf());
        assert!(note.can_move());
        assert!(note.can_merge());
        assert!(note.can_add_property());
        assert!(note.can_open_version_history());

        let mem_note = NoteMoreMenuState {
            is_memory_vault: true,
            ..note.clone()
        };
        assert!(mem_note.can_rename());
        assert!(mem_note.can_delete());

        let readonly_fav = NoteMoreMenuState {
            is_readonly: true,
            is_favorited: true,
            ..note.clone()
        };
        assert_eq!(readonly_fav.favorite_label(), "取消收藏");
        assert_eq!(readonly_fav.favorite_icon(), WeftleafIcon::BookmarkOff);
        assert!(readonly_fav.can_toggle_favorite());
        assert!(readonly_fav.can_find());
        assert!(!readonly_fav.can_replace());
        assert!(!readonly_fav.can_add_property());

        let no_vault = NoteMoreMenuState {
            vault_root: None,
            allow_system_open: false,
            ..note
        };
        assert!(!no_vault.can_toggle_favorite());
        assert!(!no_vault.can_open_with_default_app());
        assert!(!no_vault.can_reveal_in_os());
        assert!(no_vault.can_reveal_in_sidebar());
        assert!(no_vault.can_copy_path());
    }

    #[test]
    fn tab_list_menu_state_tracks_bookmarks_close_all_and_active_tab() {
        let mut tabs = TabManager::new();
        let tab1 = tabs.open_new_tab(
            TabTarget::Note {
                relative_path: "课程/实验报告.md".to_string(),
            },
            ViewMode::Preview,
            MermaidDisplayMode::Diagram,
            false,
        );
        let tab2 = tabs.open_new_tab(
            TabTarget::Note {
                relative_path: "课程/数字信号处理知识点.md".to_string(),
            },
            ViewMode::Preview,
            MermaidDisplayMode::Diagram,
            false,
        );
        // Duplicate open tab of the same note should only be counted once for bookmarking.
        let tab3 = tabs.open_new_tab(
            TabTarget::Note {
                relative_path: "课程/数字信号处理知识点.md".to_string(),
            },
            ViewMode::Source,
            MermaidDisplayMode::Diagram,
            false,
        );
        let tab_empty = tabs.open_new_tab(
            TabTarget::Empty,
            ViewMode::Preview,
            MermaidDisplayMode::Diagram,
            false,
        );
        assert!(tabs.set_active(tab2));

        // 1 of 2 unique file tabs already favorited -> label reports remaining 1.
        let state = TabListMenuState::from_pane_tabs(
            &tabs,
            true,
            |rel| rel == "课程/实验报告.md",
            Some("数字信号处理知识点"),
            |_| WeftleafIcon::File,
        );
        assert!(!state.can_stack_tabs());
        assert!(state.can_bookmark_tabs());
        assert_eq!(state.bookmark_label(), "收藏当前 1 个标签页");
        assert_eq!(
            state.unfavorited_paths,
            vec!["课程/数字信号处理知识点.md".to_string()]
        );
        assert!(state.can_close_all());
        assert_eq!(state.entries.len(), 4);
        assert_eq!(state.entries[0].tab_id, tab1);
        assert_eq!(state.entries[0].title, "实验报告");
        assert_eq!(state.entries[0].icon, WeftleafIcon::FileText);
        assert!(!state.entries[0].is_active);
        assert_eq!(state.entries[1].tab_id, tab2);
        assert_eq!(state.entries[1].title, "数字信号处理知识点");
        assert!(state.entries[1].is_active);
        assert_eq!(state.entries[2].tab_id, tab3);
        assert!(!state.entries[2].is_active);
        assert_eq!(state.entries[3].tab_id, tab_empty);
        assert_eq!(state.entries[3].icon, WeftleafIcon::File);

        // When every file tab is already favorited, bookmark action becomes disabled.
        let all_fav =
            TabListMenuState::from_pane_tabs(&tabs, true, |_| true, None, |_| WeftleafIcon::File);
        assert!(!all_fav.can_bookmark_tabs());
        assert_eq!(all_fav.bookmark_label(), "已收藏当前 2 个标签页");

        // Without an open vault, bookmarking is disabled even when paths exist.
        let no_vault =
            TabListMenuState::from_pane_tabs(&tabs, false, |_| false, None, |_| WeftleafIcon::File);
        assert!(!no_vault.can_bookmark_tabs());
        assert_eq!(no_vault.bookmark_label(), "收藏当前 2 个标签页");

        // When all remaining tabs are pinned and non-file-backed, close-all and bookmark are disabled.
        let mut pinned_only = TabManager::new();
        let g = pinned_only.open_new_tab(
            TabTarget::Graph,
            ViewMode::Preview,
            MermaidDisplayMode::Diagram,
            true,
        );
        assert_eq!(pinned_only.toggle_pin(g), Some(true));
        let pinned_state = TabListMenuState::from_pane_tabs(
            &pinned_only,
            true,
            |_| false,
            None,
            |_| WeftleafIcon::File,
        );
        assert!(!pinned_state.can_bookmark_tabs());
        assert_eq!(pinned_state.bookmark_label(), "收藏当前 0 个标签页");
        assert!(!pinned_state.can_close_all());
        assert_eq!(pinned_state.entries.len(), 1);
        assert_eq!(pinned_state.entries[0].tab_id, g);
        assert_eq!(pinned_state.entries[0].icon, WeftleafIcon::GitFork);
        assert!(pinned_state.entries[0].is_active);
    }
}

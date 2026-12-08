//! Split-pane actions, multi-pane rendering (`h_resizable` / `v_resizable`),
//! popout window spawning ("在新窗口中打开" / "移动至新窗口"), and cross-pane /
//! cross-window document synchronization for `WeftleafApp`.

use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu};
use gpui_kit::component::resizable::{ResizableState, h_resizable, resizable_panel, v_resizable};
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Disableable as _, Selectable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Anchor, AnyElement, AppContext as _, Bounds, Context, DispatchPhase, FontWeight,
    InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, PinchEvent, Pixels,
    ScrollDelta, ScrollEvent, ScrollHandle, StatefulInteractiveElement as _, Styled as _,
    TitlebarOptions, Window, WindowBounds, WindowControlArea, WindowOptions, canvas, div, point,
    px, relative, size, transparent_black,
};
use weftleaf_core::{
    BufferRevision, FilePreviewCategory, SourceId, SourceRevision, is_markdown_path,
    strip_canvas_ext,
};
use weftleaf_markdown::{MarkdownTheme, MermaidDisplayMode};

use crate::commands::effective_shortcut_label_display;
use crate::file_preview_view::category_icon;
use crate::icons::{
    WeftleafIcon, compact_icon_button, icon_size, labeled_icon_button, sized_icon,
    sized_icon_button,
};
use crate::image_paste::PasteInsertTarget;
use crate::inline_edit::note_file_stem;
use crate::split_panes::{PaneId, PaneState, SplitAxis, SplitNode, WindowRegistry};
use crate::tabs::{TabId, TabManager, TabTarget, WorkspaceTab};
use crate::theme::{radius, resolve_text_font, ui_rem};
use crate::ui::Segmented;
use crate::vault_manager::VaultManagerPage;
use crate::view_models::{
    EditorSession, NavigationHistory, PendingNavigation, SaveState, ViewMode,
};
use crate::views::{StartupOptions, WeftleafApp, app_logo, display_note_name, shortcut_hint};

/// Minimum width of a horizontally split pane.
const MIN_HORIZONTAL_PANE_WIDTH: f32 = 220.0;
/// Minimum height of a vertically split pane.
const MIN_VERTICAL_PANE_HEIGHT: f32 = 160.0;
/// Height of tab bars touching the top window chrome (integrated titlebar height).
pub(crate) const TOP_TAB_BAR_HEIGHT: f32 = 42.0;
/// Height of internal split-pane tab bars below a vertical divider.
const INNER_TAB_BAR_HEIGHT: f32 = 36.0;

impl WeftleafApp {
    /// Resets the workspace back to a single clean pane (called on vault switches/clears).
    pub(crate) fn reset_split_panes(&mut self) {
        self.split_layout.reset_single();
        self.inactive_panes.clear();
        self.split_resizable_states.clear();
        self.active_source_mirror_scroll = ScrollHandle::new();
    }

    /// Returns the first inactive pane that holds unsaved changes, if any.
    pub(crate) fn find_dirty_inactive_pane(&self) -> Option<PaneId> {
        self.split_layout
            .leaf_ids()
            .into_iter()
            .filter(|&id| id != self.split_layout.active_pane())
            .find(|id| {
                self.inactive_panes
                    .get(id)
                    .is_some_and(PaneState::has_dirty_session)
            })
    }

    /// Returns whether `source_id` is still referenced by any tab across all panes.
    pub(crate) fn is_source_referenced_elsewhere(
        &self,
        source_id: SourceId,
        exclude_active_tab: Option<TabId>,
    ) -> bool {
        let in_active_pane = self.tabs.tabs().iter().any(|t| {
            Some(t.id) != exclude_active_tab
                && t.session.as_ref().is_some_and(|s| s.source_id == source_id)
        });
        if in_active_pane {
            return true;
        }
        self.inactive_panes.values().any(|pane| {
            pane.session
                .as_ref()
                .is_some_and(|s| s.source_id == source_id)
                || pane
                    .tabs
                    .tabs()
                    .iter()
                    .any(|t| t.session.as_ref().is_some_and(|s| s.source_id == source_id))
        })
    }

    /// Looks up a cached `EditorSession` for `relative_path` across the active pane and all
    /// inactive split panes.
    pub(crate) fn cached_session_for_path_any_pane(
        &self,
        relative_path: &str,
    ) -> Option<EditorSession> {
        if let Some(s) = &self.session
            && s.relative_path.eq_ignore_ascii_case(relative_path)
        {
            return Some(s.clone());
        }
        if let Some(s) = self.tabs.cached_session_for_path(relative_path) {
            return Some(s.clone());
        }
        for pane in self.inactive_panes.values() {
            if let Some(s) = &pane.session
                && s.relative_path.eq_ignore_ascii_case(relative_path)
            {
                return Some(s.clone());
            }
            if let Some(s) = pane.tabs.cached_session_for_path(relative_path) {
                return Some(s.clone());
            }
        }
        None
    }

    /// Packs the active pane's live fields into a [`PaneState`] and installs `incoming` as the
    /// live workspace.
    fn swap_live_workspace_with(&mut self, mut incoming: PaneState) -> PaneState {
        std::mem::swap(&mut self.tabs, &mut incoming.tabs);
        std::mem::swap(&mut self.tab_bar_scroll, &mut incoming.tab_bar_scroll);
        std::mem::swap(&mut self.view_mode, &mut incoming.view_mode);
        std::mem::swap(
            &mut self.mermaid_preview_mode,
            &mut incoming.mermaid_preview_mode,
        );
        std::mem::swap(
            &mut self.mermaid_mode_generation,
            &mut incoming.mermaid_mode_generation,
        );
        std::mem::swap(&mut self.history, &mut incoming.history);
        std::mem::swap(&mut self.graph_open, &mut incoming.graph_open);
        std::mem::swap(&mut self.session, &mut incoming.session);
        std::mem::swap(&mut self.canvas_session, &mut incoming.canvas_session);
        std::mem::swap(&mut self.file_preview, &mut incoming.file_preview);
        std::mem::swap(&mut self.preview_loading, &mut incoming.preview_loading);
        std::mem::swap(&mut self.preview_scroll, &mut incoming.preview_scroll);
        std::mem::swap(&mut self.preview_selection, &mut incoming.preview_selection);
        std::mem::swap(&mut self.preview_cache, &mut incoming.preview_cache);
        std::mem::swap(
            &mut self.active_source_mirror_scroll,
            &mut incoming.source_mirror_scroll,
        );
        std::mem::swap(&mut self.note_metadata, &mut incoming.note_metadata);
        incoming
    }

    /// Syncs `EditorAdapter`, outline state, and metadata after the active pane changes.
    fn sync_runtime_after_pane_activation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.latest_open_seq = self.latest_open_seq.saturating_add(1);
        self.pending_navigation = None;
        self.banner_error = None;
        self.stale_locate_notice = None;
        self._auto_save_task = None;
        self._recovery_task = None;
        self.reset_outline_for_document_switch(window, cx);

        if let Some(session) = self.session.as_mut() {
            let source_id = session.source_id;
            let rel_path = session.relative_path.clone();
            if self.editor.has_cached_document(source_id) {
                if let Some(buf_rev) = self.editor.activate_cached_document(source_id) {
                    session.buffer_revision = buf_rev;
                }
                self.refresh_active_note_metadata(window, cx);
            } else {
                self.session = None;
                self.open_document_now(rel_path, None, false, window, cx);
            }
        } else if let Some(tab) = self.tabs.active().cloned() {
            match tab.target {
                TabTarget::Note { relative_path } if self.session.is_none() => {
                    self.open_document_now(relative_path, None, false, window, cx);
                }
                TabTarget::Canvas { relative_path } if self.canvas_session.is_none() => {
                    self.open_canvas_now(relative_path, false, window, cx);
                }
                TabTarget::FilePreview { relative_path } if self.file_preview.is_none() => {
                    self.open_file_preview_now(relative_path, false, window, cx);
                }
                TabTarget::Graph => {
                    self.graph_open = true;
                    let needs_load = self.graph.sim.vault_id
                        != self.vault.as_ref().map(|v| v.vault_id)
                        || (self.graph.raw_graph.is_none() && !self.graph.loading);
                    if needs_load {
                        self.refresh_vault_graph(true, window, cx);
                    } else {
                        self.schedule_graph_frame_if_needed(window, cx);
                    }
                }
                _ => {}
            }
        }
        self.scroll_active_tab_into_view();
    }

    /// Activates `pane_id`, swapping its state into `WeftleafApp`'s live workspace fields.
    pub(crate) fn activate_pane(
        &mut self,
        pane_id: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let old_pane = self.split_layout.active_pane();
        if old_pane == pane_id {
            return;
        }
        let Some(incoming) = self.inactive_panes.remove(&pane_id) else {
            return;
        };

        self.dismiss_inline_block_edit();
        self.commit_inline_title_edit(false, window, cx);
        self.commit_canvas_inline_edit(window, cx);
        self.close_canvas_popovers(cx);
        self.flush_active_document_if_dirty(window, cx);
        self.flush_active_canvas_if_dirty(window, cx);
        self.stash_active_tab();

        let old_state = self.swap_live_workspace_with(incoming);
        self.inactive_panes.insert(old_pane, old_state);
        self.split_layout.set_active_pane(pane_id);
        self.sync_runtime_after_pane_activation(window, cx);
        cx.notify();
    }

    /// Splits `source_pane` along `axis`, cloning `tab_id` (or `source_pane`'s active tab)
    /// into the newly created sibling pane and activating it.
    pub(crate) fn split_pane_with_tab(
        &mut self,
        source_pane: PaneId,
        tab_id: Option<TabId>,
        axis: SplitAxis,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.split_layout.active_pane() != source_pane {
            self.activate_pane(source_pane, window, cx);
        }
        if !self.split_layout.can_split() {
            return;
        }

        self.dismiss_inline_block_edit();
        self.commit_inline_title_edit(false, window, cx);
        self.commit_canvas_inline_edit(window, cx);
        self.close_canvas_popovers(cx);
        self.stash_active_tab();

        let source_tab = tab_id
            .and_then(|id| self.tabs.get(id).cloned())
            .or_else(|| self.tabs.active().cloned());

        let new_pane = match source_tab {
            Some(tab) => self.build_cloned_pane_state(&tab),
            None => {
                let mut pane = PaneState::new_empty(self.view_mode, self.mermaid_preview_mode);
                pane.tabs.open_new_tab(
                    TabTarget::Empty,
                    self.view_mode,
                    self.mermaid_preview_mode,
                    true,
                );
                pane
            }
        };

        let Some((split_id, new_pane_id)) = self.split_layout.split_pane(source_pane, axis) else {
            return;
        };
        let resizable_state = cx.new(|_| ResizableState::default());
        self.split_resizable_states
            .insert(split_id, resizable_state);
        self.inactive_panes.insert(new_pane_id, new_pane);

        self.activate_pane(new_pane_id, window, cx);
        cx.notify();
    }

    /// Splits the currently active pane along `axis` with a copy of its active tab.
    pub(crate) fn split_active_pane(
        &mut self,
        axis: SplitAxis,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pane_id = self.split_layout.active_pane();
        let tab_id = self.tabs.active_id();
        self.split_pane_with_tab(pane_id, tab_id, axis, window, cx);
    }

    /// Opens a vault-relative file in a newly created horizontal split pane ("在新标签组中打开").
    pub(crate) fn open_path_in_new_split_group(
        &mut self,
        relative_path: String,
        axis: SplitAxis,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.split_layout.can_split() {
            self.request_open_path_in_new_tab(relative_path, None, true, window, cx);
            return;
        }
        self.dismiss_inline_block_edit();
        self.commit_inline_title_edit(false, window, cx);
        self.commit_canvas_inline_edit(window, cx);
        self.close_canvas_popovers(cx);
        self.stash_active_tab();

        let source_pane = self.split_layout.active_pane();
        let Some((split_id, new_pane_id)) = self.split_layout.split_pane(source_pane, axis) else {
            return;
        };
        let mut new_pane = PaneState::new_empty(self.view_mode, self.mermaid_preview_mode);
        let target = TabTarget::from_relative_path(relative_path.clone());
        let cached = if is_markdown_path(&relative_path) {
            self.cached_session_for_path_any_pane(&relative_path)
        } else {
            None
        };
        let new_tab_id =
            new_pane
                .tabs
                .open_new_tab(target, self.view_mode, self.mermaid_preview_mode, true);
        if let Some(session) = cached
            && self.editor.has_cached_document(session.source_id)
        {
            if let Some(tab) = new_pane.tabs.get_mut(new_tab_id) {
                tab.session = Some(session.clone());
            }
            new_pane.session = Some(session);
        }

        let resizable_state = cx.new(|_| ResizableState::default());
        self.split_resizable_states
            .insert(split_id, resizable_state);
        self.inactive_panes.insert(new_pane_id, new_pane);

        self.activate_pane(new_pane_id, window, cx);
        cx.notify();
    }

    fn build_cloned_pane_state(&self, tab: &WorkspaceTab) -> PaneState {
        let mut pane = PaneState::new_empty(tab.view_mode, tab.mermaid_preview_mode);
        let mut cloned_tab = WorkspaceTab::new(
            TabId(0),
            tab.target.clone(),
            tab.view_mode,
            tab.mermaid_preview_mode,
        );
        cloned_tab.history = tab.history.clone();
        cloned_tab.session = tab.session.clone();
        cloned_tab.canvas_session = tab.canvas_session.clone();
        cloned_tab.file_preview = tab.file_preview.clone();
        cloned_tab.note_metadata = tab.note_metadata.clone();

        let id = pane.tabs.open_new_tab(
            cloned_tab.target.clone(),
            cloned_tab.view_mode,
            cloned_tab.mermaid_preview_mode,
            true,
        );
        if let Some(t) = pane.tabs.get_mut(id) {
            t.history = cloned_tab.history.clone();
            t.session = cloned_tab.session.clone();
            t.canvas_session = cloned_tab.canvas_session.clone();
            t.file_preview = cloned_tab.file_preview.clone();
            t.note_metadata = cloned_tab.note_metadata.clone();
        }
        pane.history = cloned_tab.history;
        pane.graph_open = cloned_tab.target.is_graph();
        pane.session = cloned_tab.session;
        pane.canvas_session = cloned_tab.canvas_session;
        pane.file_preview = cloned_tab.file_preview;
        pane.note_metadata = cloned_tab.note_metadata;
        pane
    }

    /// Collapses `pane_id` when it has zero open tabs and at least one other pane exists.
    pub(crate) fn close_pane_if_empty(
        &mut self,
        pane_id: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.split_layout.is_split() {
            return false;
        }
        let is_empty = if pane_id == self.split_layout.active_pane() {
            self.tabs.is_empty()
        } else {
            self.inactive_panes
                .get(&pane_id)
                .is_some_and(|p| p.tabs.is_empty())
        };
        if !is_empty {
            return false;
        }
        self.close_pane_now(pane_id, window, cx);
        true
    }

    /// Closes `pane_id` immediately (if split) and hands focus to its surviving neighbor.
    pub(crate) fn close_pane_now(
        &mut self,
        pane_id: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.split_layout.is_split() {
            return;
        }
        let was_active = self.split_layout.active_pane() == pane_id;
        let Some((next_active, removed_split)) = self.split_layout.remove_pane(pane_id) else {
            return;
        };
        if let Some(split_id) = removed_split {
            self.split_resizable_states.remove(&split_id);
        }

        if was_active {
            self.dismiss_inline_block_edit();
            self.commit_inline_title_edit(false, window, cx);
            self.commit_canvas_inline_edit(window, cx);
            self.close_canvas_popovers(cx);
            if let Some(fallback) = self.inactive_panes.remove(&next_active) {
                let _discarded = self.swap_live_workspace_with(fallback);
                self.sync_runtime_after_pane_activation(window, cx);
            }
        } else {
            self.inactive_panes.remove(&pane_id);
        }
        cx.notify();
    }

    /// Closes the currently active split pane (flushing dirty edits first if needed).
    pub(crate) fn request_close_active_split_pane(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.split_layout.is_split() {
            return;
        }
        let pane_id = self.split_layout.active_pane();
        let needs_flush = !self.graph_open
            && (self
                .session
                .as_ref()
                .is_some_and(|s| s.dirty || matches!(s.save_state, SaveState::Saving))
                || self
                    .canvas_session
                    .as_ref()
                    .is_some_and(|c| c.dirty || matches!(c.save_state, SaveState::Saving)));
        if needs_flush {
            self.flush_or_confirm_navigation(
                PendingNavigation::CloseSplitPane(pane_id),
                window,
                cx,
            );
            return;
        }
        self.close_pane_now(pane_id, window, cx);
    }

    /// Moves focus to the next (`delta = 1`) or previous (`delta = -1`) split pane.
    pub(crate) fn cycle_split_pane(
        &mut self,
        delta: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(next_pane) = self
            .split_layout
            .adjacent_pane(self.split_layout.active_pane(), delta)
        {
            self.activate_pane(next_pane, window, cx);
        }
    }

    // ── Popout Window ("在新窗口中打开" / "移动至新窗口") ──────────────────────

    /// Requests opening `target` in a standalone popout OS window.
    /// If the currently active buffer for that target has unsaved edits, flushes it to disk
    /// first so the new window loads the latest revision cleanly.
    pub(crate) fn request_open_target_in_new_window(
        &mut self,
        target: TabTarget,
        view_mode: ViewMode,
        mermaid_mode: MermaidDisplayMode,
        close_source: Option<(PaneId, TabId)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let active_matches_dirty = target.relative_path().is_some_and(|rel| {
            self.session.as_ref().is_some_and(|s| {
                s.relative_path.eq_ignore_ascii_case(rel)
                    && (s.dirty || matches!(s.save_state, SaveState::Saving))
            }) || self.canvas_session.as_ref().is_some_and(|c| {
                c.relative_path.eq_ignore_ascii_case(rel)
                    && (c.dirty || matches!(c.save_state, SaveState::Saving))
            })
        });
        if active_matches_dirty {
            self.flush_or_confirm_navigation(
                PendingNavigation::OpenInNewWindow {
                    target,
                    view_mode,
                    mermaid_mode,
                    close_source,
                },
                window,
                cx,
            );
            return;
        }
        self.open_target_in_new_window_now(
            target,
            view_mode,
            mermaid_mode,
            close_source,
            window,
            cx,
        );
    }

    /// Spawns a standalone Weftleaf popout window immediately for `target`.
    pub(crate) fn open_target_in_new_window_now(
        &mut self,
        target: TabTarget,
        view_mode: ViewMode,
        mermaid_mode: MermaidDisplayMode,
        close_source: Option<(PaneId, TabId)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let vault = self.vault.as_ref().map(|v| v.root_path.clone());
        let files = target
            .relative_path()
            .map(|p| vec![p.to_string()])
            .unwrap_or_default();
        let title_str = format!("{} — Weftleaf · 笺织", target.display_title());

        let startup = StartupOptions {
            vault,
            files,
            mode: Some(view_mode),
            open_graph: target.is_graph(),
            theme_override: self.theme_override,
            inspector_open: false,
            mermaid_mode: Some(mermaid_mode),
            open_settings: false,
            open_quick_capture: false,
            no_tray: true,
            is_popout: true,
            open_empty_tab: target.is_empty(),
        };

        let parent_bounds = window.bounds();
        let popout_size = size(px(960.0), px(700.0));
        let popout_origin = point(
            parent_bounds.origin.x + px(36.0),
            parent_bounds.origin.y + px(36.0),
        );
        let bounds = Bounds::new(popout_origin, popout_size);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(480.0), px(360.0))),
            titlebar: Some(TitlebarOptions {
                title: Some(title_str.into()),
                appears_transparent: true,
                traffic_light_position: Some(point(px(9.0), px(13.0))),
            }),
            focus: true,
            show: true,
            ..Default::default()
        };

        let client = self.service_client.clone();
        match gpui_kit::open_window(options, cx, move |win, cx| {
            let initial_status = client.request_status(0);
            cx.new(|cx| WeftleafApp::new(client, initial_status, startup, win, cx))
        }) {
            Ok(_) => {
                if let Some((source_pane, source_tab)) = close_source {
                    if self.split_layout.active_pane() != source_pane {
                        self.activate_pane(source_pane, window, cx);
                    }
                    self.close_tab_now(source_tab, window, cx);
                }
            }
            Err(err) => {
                tracing::error!(error = ?err, "failed to open popout Weftleaf window");
                self.banner_error = Some(weftleaf_core::CoreError::new(
                    weftleaf_core::ErrorCode::Internal,
                    format!("无法打开新窗口：{err}"),
                ));
                cx.notify();
            }
        }
    }

    /// Opens the currently active tab (note, canvas, file preview, graph, or empty) in a new window.
    pub(crate) fn open_active_tab_in_new_window(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.stash_active_tab();
        let (target, view_mode, mermaid_mode) = if let Some(tab) = self.tabs.active() {
            (
                tab.target.clone(),
                self.view_mode,
                self.mermaid_preview_mode,
            )
        } else if let Some(session) = &self.session {
            (
                TabTarget::Note {
                    relative_path: session.relative_path.clone(),
                },
                self.view_mode,
                self.mermaid_preview_mode,
            )
        } else {
            (TabTarget::Empty, self.view_mode, self.mermaid_preview_mode)
        };
        self.request_open_target_in_new_window(target, view_mode, mermaid_mode, None, window, cx);
    }

    /// Opens a specific tab inside `pane_id` in a new window, optionally removing it from `pane_id`
    /// ("移动至新窗口").
    pub(crate) fn open_pane_tab_in_new_window(
        &mut self,
        pane_id: PaneId,
        tab_id: TabId,
        move_tab: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.split_layout.active_pane() != pane_id {
            self.activate_pane(pane_id, window, cx);
        }
        self.stash_active_tab();
        let Some(tab) = self.tabs.get(tab_id).cloned() else {
            return;
        };
        if move_tab && tab.pinned {
            return;
        }
        let close_source = move_tab.then_some((pane_id, tab_id));
        self.request_open_target_in_new_window(
            tab.target,
            tab.view_mode,
            tab.mermaid_preview_mode,
            close_source,
            window,
            cx,
        );
    }

    /// Opens a vault-relative file path directly in a new popout window (sidebar context menu).
    pub(crate) fn open_path_in_new_window(
        &mut self,
        relative_path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = TabTarget::from_relative_path(relative_path);
        self.request_open_target_in_new_window(
            target,
            self.view_mode,
            self.mermaid_preview_mode,
            None,
            window,
            cx,
        );
    }

    // ── Cross-pane & Cross-window Synchronization ─────────────────────────────

    /// Propagates a committed save (`source_id`, `revision`, optional rename) to the active pane,
    /// all inactive split panes, and other open Weftleaf windows.
    pub(crate) fn sync_saved_source_all_panes(
        &mut self,
        source_id: SourceId,
        revision: &SourceRevision,
        new_rel: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        self.tabs.sync_saved_source(source_id, revision, new_rel);
        for pane in self.inactive_panes.values_mut() {
            pane.tabs.sync_saved_source(source_id, revision, new_rel);
            if let Some(s) = pane.session.as_mut()
                && s.source_id == source_id
            {
                s.base_revision = revision.clone();
                s.dirty = false;
                s.clear_pending_save();
                s.save_state = SaveState::Saved;
                s.external_notice = None;
                if let Some(rel) = new_rel {
                    s.relative_path = rel.to_string();
                }
            }
            if let Some(c) = pane.canvas_session.as_mut()
                && c.source_id == source_id
            {
                c.base_revision = revision.clone();
                c.dirty = false;
                c.save_state = SaveState::Saved;
                c.external_notice = None;
                if let Some(rel) = new_rel {
                    c.relative_path = rel.to_string();
                }
            }
        }
        self.notify_other_windows_external_sync(cx);
    }

    /// Propagates live typing dirty/revision updates to any inactive pane displaying `source_id`
    /// so its dirty dot and live Markdown preview stay in lockstep.
    pub(crate) fn propagate_editor_dirty_to_other_panes(
        &mut self,
        source_id: SourceId,
        new_rev: BufferRevision,
    ) {
        for pane in self.inactive_panes.values_mut() {
            if let Some(s) = pane.session.as_mut()
                && s.source_id == source_id
            {
                s.buffer_revision = new_rev;
                s.dirty = true;
                if !matches!(s.save_state, SaveState::Conflict { .. } | SaveState::Saving) {
                    s.save_state = SaveState::Unsaved;
                }
            }
            for tab in pane.tabs.tabs_mut() {
                if let Some(s) = tab.session.as_mut()
                    && s.source_id == source_id
                {
                    s.buffer_revision = new_rev;
                    s.dirty = true;
                }
            }
        }
    }

    /// Propagates a file rename across all split panes and notifies other open windows.
    pub(crate) fn propagate_rename_all_panes(
        &mut self,
        old_rel: &str,
        new_rel: &str,
        cx: &mut Context<Self>,
    ) {
        self.tabs.rename_note(old_rel, new_rel);
        for pane in self.inactive_panes.values_mut() {
            pane.tabs.rename_note(old_rel, new_rel);
            pane.history.rename_note(old_rel, new_rel);
            if let Some(s) = pane.session.as_mut()
                && s.relative_path.eq_ignore_ascii_case(old_rel)
            {
                s.relative_path = new_rel.to_string();
            }
            if let Some(c) = pane.canvas_session.as_mut()
                && c.relative_path.eq_ignore_ascii_case(old_rel)
            {
                c.relative_path = new_rel.to_string();
            }
            if let Some(fp) = pane.file_preview.as_mut()
                && fp.preview.relative_path.eq_ignore_ascii_case(old_rel)
            {
                fp.preview.relative_path = new_rel.to_string();
            }
        }
        self.notify_other_windows_external_sync(cx);
    }

    /// Propagates a file deletion across inactive split panes, collapsing any pane that becomes empty.
    pub(crate) fn propagate_delete_inactive_panes(
        &mut self,
        deleted_rel: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let inactive_ids: Vec<PaneId> = self.inactive_panes.keys().copied().collect();
        let mut panes_to_collapse = Vec::new();
        for pane_id in inactive_ids {
            if let Some(pane) = self.inactive_panes.get_mut(&pane_id) {
                pane.history.remove_note(deleted_rel);
                let active_closed = pane.tabs.close_tabs_for_path(deleted_rel);
                let live_matches =
                    pane.session
                        .as_ref()
                        .is_some_and(|s| s.relative_path.eq_ignore_ascii_case(deleted_rel))
                        || pane
                            .canvas_session
                            .as_ref()
                            .is_some_and(|c| c.relative_path.eq_ignore_ascii_case(deleted_rel))
                        || pane.file_preview.as_ref().is_some_and(|f| {
                            f.preview.relative_path.eq_ignore_ascii_case(deleted_rel)
                        });
                if active_closed || live_matches {
                    pane.session = None;
                    pane.canvas_session = None;
                    pane.file_preview = None;
                    pane.note_metadata = None;
                    pane.graph_open = false;
                    if let Some(next_tab) = pane.tabs.active().cloned() {
                        pane.view_mode = next_tab.view_mode;
                        pane.mermaid_preview_mode = next_tab.mermaid_preview_mode;
                        pane.history = next_tab.history;
                        pane.graph_open = next_tab.target.is_graph();
                        pane.session = next_tab.session;
                        pane.canvas_session = next_tab.canvas_session;
                        pane.file_preview = next_tab.file_preview;
                        pane.note_metadata = next_tab.note_metadata;
                    }
                }
                if pane.tabs.is_empty() {
                    panes_to_collapse.push(pane_id);
                }
            }
        }
        for pane_id in panes_to_collapse {
            self.close_pane_if_empty(pane_id, window, cx);
        }
        self.notify_other_windows_external_sync(cx);
    }

    /// Asks all other open Weftleaf windows to check for external updates on their active docs.
    pub(crate) fn notify_other_windows_external_sync(&self, cx: &mut Context<Self>) {
        let others = WindowRegistry::other_windows(cx.entity_id(), cx);
        if others.is_empty() {
            return;
        }
        cx.defer(move |cx| {
            for handle in others {
                if let Some(entity) = handle.upgrade() {
                    entity.update(cx, |other, cx| {
                        other.external_sync_requested = true;
                        cx.notify();
                    });
                }
            }
        });
    }

    // ── Multi-Pane Tree & Leaf Rendering ──────────────────────────────────────

    /// Renders the entire workspace center area (single pane OR recursive resizable split tree).
    pub(crate) fn render_workspace_split_tree(
        &mut self,
        reserved_top_right_controls_w: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.external_sync_requested {
            self.external_sync_requested = false;
            self.check_active_document_external_state(window, cx);
            self.check_active_canvas_external_state(window, cx);
            if let Some(vault_id) = self.vault.as_ref().map(|v| v.vault_id) {
                self.refresh_browsed_directory(vault_id, &self.current_dir.clone(), window, cx);
            }
        }

        let root = self.split_layout.root().clone();
        self.render_split_node(&root, reserved_top_right_controls_w, window, cx)
    }

    fn render_split_node(
        &mut self,
        node: &SplitNode,
        reserved_top_right_controls_w: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match node {
            SplitNode::Leaf(pane_id) => {
                self.render_pane_leaf(*pane_id, reserved_top_right_controls_w, window, cx)
            }
            SplitNode::Split {
                id,
                axis,
                first,
                second,
            } => {
                let state = self
                    .split_resizable_states
                    .entry(*id)
                    .or_insert_with(|| cx.new(|_| ResizableState::default()))
                    .clone();
                let first_el =
                    self.render_split_node(first, reserved_top_right_controls_w, window, cx);
                let second_el =
                    self.render_split_node(second, reserved_top_right_controls_w, window, cx);

                match axis {
                    SplitAxis::Horizontal => h_resizable(("split-h", id.0))
                        .with_state(&state)
                        .child(
                            resizable_panel()
                                .size_range(px(MIN_HORIZONTAL_PANE_WIDTH)..Pixels::MAX)
                                .child(first_el),
                        )
                        .child(
                            resizable_panel()
                                .size_range(px(MIN_HORIZONTAL_PANE_WIDTH)..Pixels::MAX)
                                .child(second_el),
                        )
                        .into_any_element(),
                    SplitAxis::Vertical => v_resizable(("split-v", id.0))
                        .with_state(&state)
                        .child(
                            resizable_panel()
                                .size_range(px(MIN_VERTICAL_PANE_HEIGHT)..Pixels::MAX)
                                .child(first_el),
                        )
                        .child(
                            resizable_panel()
                                .size_range(px(MIN_VERTICAL_PANE_HEIGHT)..Pixels::MAX)
                                .child(second_el),
                        )
                        .into_any_element(),
                }
            }
        }
    }

    fn render_pane_leaf(
        &mut self,
        pane_id: PaneId,
        reserved_top_right_controls_w: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = self.palette;
        let is_active_pane = self.split_layout.active_pane() == pane_id;
        let is_split = self.split_layout.is_split();
        let is_touching_top = self.split_layout.is_touching_top(pane_id);
        let is_top_right = self.split_layout.top_right_leaf() == pane_id;

        let tab_bar = self.render_pane_tab_bar(
            pane_id,
            is_active_pane,
            is_split,
            is_touching_top,
            is_top_right,
            if is_top_right {
                reserved_top_right_controls_w
            } else {
                0.0
            },
            window,
            cx,
        );
        let body = if is_active_pane {
            self.render_active_pane_body(pane_id, window, cx)
        } else {
            self.render_inactive_pane_body(pane_id, window, cx)
        };

        div()
            .id(("workspace-pane", pane_id.0))
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .size_full()
            .bg(p.panel_bg)
            .when(!is_active_pane, |el| {
                el.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |view, _, window, cx| {
                        view.activate_pane(pane_id, window, cx);
                    }),
                )
            })
            .child(tab_bar)
            .child(body)
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_pane_tab_bar(
        &self,
        pane_id: PaneId,
        is_active_pane: bool,
        is_split: bool,
        is_touching_top: bool,
        is_top_right: bool,
        reserved_right_w: f32,
        _window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = self.palette;
        let tab_bar_bg = p.tab_bar_bg();
        let bar_height = if is_touching_top {
            TOP_TAB_BAR_HEIGHT
        } else {
            INNER_TAB_BAR_HEIGHT
        };

        let (tabs_ref, scroll_ref, pane_graph_open, pane_session, pane_canvas, pane_fp): (
            &TabManager,
            &ScrollHandle,
            bool,
            Option<&EditorSession>,
            Option<&crate::canvas_state::CanvasSession>,
            Option<&crate::view_models::FilePreviewSession>,
        ) = if is_active_pane {
            (
                &self.tabs,
                &self.tab_bar_scroll,
                self.graph_open,
                self.session.as_ref(),
                self.canvas_session.as_ref(),
                self.file_preview.as_ref(),
            )
        } else if let Some(pane) = self.inactive_panes.get(&pane_id) {
            (
                &pane.tabs,
                &pane.tab_bar_scroll,
                pane.graph_open,
                pane.session.as_ref(),
                pane.canvas_session.as_ref(),
                pane.file_preview.as_ref(),
            )
        } else {
            return div().h(px(bar_height)).bg(tab_bar_bg).into_any_element();
        };

        let active_id = tabs_ref.active_id();
        let active_index = tabs_ref.active_index();
        let app_weak = cx.entity().downgrade();

        let drag_spacer = div()
            .flex_1()
            .min_w(px(24.0))
            .h_full()
            .when(is_touching_top, |d| {
                d.window_control_area(WindowControlArea::Drag)
            });

        let new_tab_and_drag = div()
            .flex()
            .flex_row()
            .flex_1()
            .items_center()
            .h_full()
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .h_full()
                    .pb(px(4.0))
                    .pl(px(4.0))
                    .child(
                        compact_icon_button(
                            ("tab-bar-new-tab", pane_id.0),
                            WeftleafIcon::Plus,
                            "新建标签页 (Ctrl+T)",
                        )
                        .on_click(cx.listener(
                            move |view, _, window, cx| {
                                view.activate_pane(pane_id, window, cx);
                                view.request_new_empty_tab(window, cx);
                            },
                        )),
                    ),
            )
            .child(drag_spacer);

        let inspector_visible = self.is_inspector_visible();
        let inspector_enabled =
            !self.graph_open && (self.session.is_some() || self.vault.is_some());
        let show_inspector_btn = !self.is_popout && is_top_right;
        let show_tab_list_btn = !tabs_ref.is_empty();
        let app_for_tab_list = app_weak.clone();

        let right_controls = div()
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .gap(px(2.0))
            .h_full()
            .pl(px(4.0))
            .when(!show_inspector_btn && !is_touching_top, |el| el.pr(px(4.0)))
            .when(show_tab_list_btn, |el| {
                el.child(
                    sized_icon_button(
                        ("tab-bar-list-menu", pane_id.0),
                        WeftleafIcon::ChevronDown,
                        "标签页列表",
                        icon_size::TOOLBAR,
                        icon_size::COMPACT_BUTTON,
                    )
                    .dropdown_menu_with_anchor(
                        Anchor::TopRight,
                        move |popup: PopupMenu, window, cx| {
                            Self::build_pane_tab_list_menu(
                                app_for_tab_list.clone(),
                                pane_id,
                                popup,
                                window,
                                cx,
                            )
                        },
                    ),
                )
            })
            .when(show_inspector_btn, |el| {
                el.child(
                    compact_icon_button(
                        "toggle-inspector-btn",
                        if inspector_visible {
                            WeftleafIcon::PanelRightClose
                        } else {
                            WeftleafIcon::PanelRightOpen
                        },
                        "切换右侧栏 (Ctrl+Shift+O)",
                    )
                    .disabled(!inspector_enabled)
                    .selected(inspector_visible)
                    .when(inspector_visible, |b| b.text_color(p.icon_active))
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.toggle_inspector(cx);
                    })),
                )
            })
            .when(is_touching_top, |el| {
                el.child(
                    div()
                        .w(px(6.0))
                        .h_full()
                        .window_control_area(WindowControlArea::Drag),
                )
            })
            .when(reserved_right_w > 0.5, |el| {
                el.child(div().flex_none().w(px(reserved_right_w)).h_full())
            });

        if tabs_ref.is_empty() {
            return div()
                .relative()
                .flex()
                .flex_row()
                .flex_none()
                .w_full()
                .min_w_0()
                .h(px(bar_height))
                .items_center()
                .bg(tab_bar_bg)
                .border_b_1()
                .border_color(p.border)
                .pl(px(6.0))
                .child(
                    compact_icon_button(
                        ("tab-bar-new-tab-empty", pane_id.0),
                        WeftleafIcon::Plus,
                        "新建标签页 (Ctrl+T)",
                    )
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.activate_pane(pane_id, window, cx);
                        view.request_new_empty_tab(window, cx);
                    })),
                )
                .child(div().flex_1().h_full().when(is_touching_top, |d| {
                    d.window_control_area(WindowControlArea::Drag)
                }))
                .child(right_controls)
                .into_any_element();
        }

        let tab_ids: Vec<TabId> = tabs_ref.tabs().iter().map(|t| t.id).collect();
        let tab_elements: Vec<Tab> = tabs_ref
            .tabs()
            .iter()
            .map(|tab| {
                let tab_id = tab.id;
                let is_active = active_id == Some(tab_id);
                let is_dirty = if is_active {
                    pane_session.is_some_and(|s| s.dirty) || pane_canvas.is_some_and(|c| c.dirty)
                } else {
                    tab.is_dirty()
                };
                let title = if is_active {
                    if pane_graph_open {
                        "关系图谱".to_string()
                    } else if let Some(s) = pane_session {
                        let name = s
                            .relative_path
                            .rsplit('/')
                            .next()
                            .unwrap_or(&s.relative_path);
                        display_note_name(name).to_string()
                    } else if let Some(c) = pane_canvas {
                        let name = c
                            .relative_path
                            .rsplit('/')
                            .next()
                            .unwrap_or(&c.relative_path);
                        strip_canvas_ext(name).to_string()
                    } else if let Some(fp) = pane_fp {
                        fp.preview
                            .relative_path
                            .rsplit('/')
                            .next()
                            .unwrap_or(&fp.preview.relative_path)
                            .to_string()
                    } else {
                        tab.title()
                    }
                } else {
                    tab.title()
                };

                let (lead_icon, lead_color) = match &tab.target {
                    TabTarget::Empty => (WeftleafIcon::File, p.icon),
                    TabTarget::Graph => (
                        WeftleafIcon::GitFork,
                        if is_active && is_active_pane {
                            p.accent
                        } else {
                            p.icon
                        },
                    ),
                    TabTarget::Note { .. } => (
                        WeftleafIcon::FileText,
                        if is_active && is_active_pane {
                            p.icon_hover
                        } else {
                            p.icon
                        },
                    ),
                    TabTarget::Canvas { .. } => (
                        WeftleafIcon::LayoutDashboard,
                        if is_active && is_active_pane {
                            p.accent
                        } else {
                            p.icon
                        },
                    ),
                    TabTarget::FilePreview { relative_path } => {
                        let (icon, color) =
                            category_icon(FilePreviewCategory::from_path(relative_path), p);
                        (
                            icon,
                            if is_active && is_active_pane {
                                color
                            } else {
                                p.icon
                            },
                        )
                    }
                };

                let uid = (pane_id.0 << 32) ^ tab_id.0;
                let suffix_el = if tab.pinned {
                    div()
                        .id(("tab-unpin", uid))
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(18.0))
                        .rounded(radius::XS)
                        .cursor_pointer()
                        .text_color(p.accent)
                        .hover(|s| s.bg(p.hover_bg))
                        .tooltip(|window, cx| {
                            Tooltip::new("已锁定标签页（点击取消锁定）").build(window, cx)
                        })
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.activate_pane(pane_id, window, cx);
                            view.toggle_pin_tab(tab_id, cx);
                        }))
                        .child(sized_icon(WeftleafIcon::Pin, 12.0))
                        .into_any_element()
                } else {
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(4.0))
                        .when(is_dirty, |el| {
                            el.child(div().size(px(6.0)).rounded_full().bg(p.status_warn))
                        })
                        .child(
                            div()
                                .id(("tab-close", uid))
                                .flex()
                                .items_center()
                                .justify_center()
                                .size(px(18.0))
                                .rounded(radius::XS)
                                .cursor_pointer()
                                .text_color(p.icon)
                                .hover(|s| s.bg(p.hover_bg).text_color(p.text_primary))
                                .tooltip(|window, cx| Tooltip::new("关闭标签页").build(window, cx))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                    cx.stop_propagation();
                                })
                                .on_click(cx.listener(move |view, _, window, cx| {
                                    view.activate_pane(pane_id, window, cx);
                                    view.request_close_tab(tab_id, window, cx);
                                }))
                                .child(sized_icon(WeftleafIcon::Close, 12.0)),
                        )
                        .into_any_element()
                };

                Tab::new()
                    .label(title)
                    .prefix(sized_icon(lead_icon, 13.5).text_color(lead_color))
                    .suffix(suffix_el)
                    .on_mouse_down(
                        MouseButton::Middle,
                        cx.listener(move |view, _, window, cx| {
                            cx.stop_propagation();
                            view.activate_pane(pane_id, window, cx);
                            view.request_close_tab(tab_id, window, cx);
                        }),
                    )
            })
            .collect();

        let mut bar = TabBar::new(("workspace-tabs", pane_id.0))
            .folder()
            .bg(transparent_black())
            .flex_1()
            .min_w_0()
            .max_width(px(210.0))
            .track_scroll(scroll_ref)
            .last_empty_space(new_tab_and_drag)
            .children(tab_elements)
            .on_click(cx.listener(move |view, ix: &usize, window, cx| {
                view.activate_pane(pane_id, window, cx);
                if let Some(&tab_id) = tab_ids.get(*ix) {
                    view.request_switch_tab(tab_id, window, cx);
                }
            }))
            .context_menu(move |ix, popup, window, cx| {
                Self::build_pane_tab_context_menu(app_weak.clone(), pane_id, ix, popup, window, cx)
            });

        if let Some(ix) = active_index {
            bar = bar.selected_index(ix);
        }

        div()
            .relative()
            .flex()
            .flex_row()
            .flex_none()
            .w_full()
            .min_w_0()
            .h(px(bar_height))
            .items_end()
            .bg(tab_bar_bg)
            .when(is_split && is_active_pane, |el| {
                // Crisp subtle accent indicator at the top of the focused split pane.
                el.child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .h(px(2.0))
                        .bg(p.accent.opacity(0.65)),
                )
            })
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .h(px(1.0))
                    .bg(p.border),
            )
            .child(bar)
            .child(right_controls)
            .into_any_element()
    }

    fn render_active_pane_body(
        &mut self,
        pane_id: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = self.palette;
        let readonly = self.session.as_ref().is_none_or(EditorSession::is_readonly);
        let show_preview = !self.graph_open
            && self.session.is_some()
            && self.view_mode.is_rendered();
        let show_editor = !self.graph_open
            && self.session.is_some()
            && self.view_mode.is_source();

        let graph_pane = if self.graph_open {
            Some(self.render_graph_workspace(window, cx))
        } else {
            None
        };
        let doc_has_mermaid = show_preview && self.active_doc_has_mermaid(cx);
        let mermaid_mode = self.mermaid_preview_mode;
        let preview_pane = if show_preview {
            Some(self.render_preview_pane_for(pane_id, window, cx))
        } else {
            None
        };
        let canvas_open =
            !self.graph_open && self.session.is_none() && self.canvas_session.is_some();
        let canvas_pane = if canvas_open {
            Some(self.render_canvas_workspace(window, cx))
        } else {
            None
        };
        let file_preview_pane = if !self.graph_open
            && self.session.is_none()
            && self.canvas_session.is_none()
            && self.file_preview.is_some()
        {
            Some(self.render_file_preview_panel(cx))
        } else {
            None
        };

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .w_full()
            .bg(p.panel_bg)
            .when(!self.graph_open && !canvas_open, |el| {
                el.px(px(18.0)).py(px(12.0)).gap(px(10.0))
            })
            .when_some(self.render_banners(cx), |el, banners| el.child(banners))
            .when_some(graph_pane, |el, graph| el.child(graph))
            .when_some(canvas_pane, |el, canvas_el| el.child(canvas_el))
            .when(!self.graph_open && !canvas_open, |el| {
                el.when_some(self.session.as_ref(), |el, session| {
                    el.child(self.render_note_tab_header(
                        session,
                        doc_has_mermaid,
                        mermaid_mode,
                        cx,
                    ))
                    .when_some(self.render_memory_governance_bar(session, cx), |el, bar| {
                        el.child(bar)
                    })
                    .child({
                        let quick_font_enabled = self.user_config.quick_font_size_adjustment
                            && self.active_overlay.is_none()
                            && !self.vault_switcher_open;
                        let editor_font_family = resolve_text_font(&self.user_config, cx);
                        let editor_font_size =
                            self.user_config.editor_font_size * self.user_config.ui_zoom;
                        let weak_for_wheel = cx.entity().downgrade();
                        div()
                            .relative()
                            .flex()
                            .flex_row()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .gap(px(12.0))
                            .when(quick_font_enabled, |row| {
                                row.capture_pinch(cx.listener(
                                    |view, event: &PinchEvent, window, cx| {
                                        if view.user_config.quick_font_size_adjustment
                                            && view.active_overlay.is_none()
                                            && !view.vault_switcher_open
                                            && event.delta.abs() >= 0.04
                                        {
                                            let step = if event.delta > 0.0 { 1.0 } else { -1.0 };
                                            view.adjust_note_font_size(step, window, cx);
                                            cx.stop_propagation();
                                        }
                                    },
                                ))
                            })
                            .when(show_editor, |row| {
                                let weak_for_paste = cx.entity().downgrade();
                                let max_source_width =
                                    self.user_config.preview_max_width * self.user_config.ui_zoom;
                                row.child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .items_center()
                                        .flex_1()
                                        .min_w_0()
                                        .min_h_0()
                                        .h_full()
                                        .w_full()
                                        .px(px(40.0))
                                        .pt(px(12.0))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|view, _, window, cx| {
                                                view.editor.focus(window, cx);
                                            }),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .flex_col()
                                                .flex_1()
                                                .w_full()
                                                .max_w(px(max_source_width))
                                                .mx_auto()
                                                .min_w_0()
                                                .min_h_0()
                                                .h_full()
                                                .child(self.render_source_document_title(
                                                    session, &p, cx,
                                                ))
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .min_h_0()
                                                        .w_full()
                                                        .child(
                                                            self.editor
                                                                .render_editor(
                                                                    &p,
                                                                    readonly,
                                                                    editor_font_family,
                                                                    editor_font_size,
                                                                    self.user_config
                                                                        .editor_line_height,
                                                                )
                                                                .on_paste(
                                                                    move |clipboard, window, cx| {
                                                                        weak_for_paste
                                                                            .update(
                                                                                cx,
                                                                                |view, cx| {
                                                                                    view.handle_editor_paste(
                                                                                        clipboard,
                                                                                        PasteInsertTarget::MainEditor,
                                                                                        window,
                                                                                        cx,
                                                                                    )
                                                                                },
                                                                            )
                                                                            .unwrap_or(false)
                                                                    },
                                                                ),
                                                        ),
                                                ),
                                        ),
                                )
                            })
                            .when_some(preview_pane, |row, prev| {
                                row.child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .min_h_0()
                                        .h_full()
                                        .child(prev),
                                )
                            })
                            .when(quick_font_enabled, |row| {
                                row.child(
                                    canvas(
                                        |bounds, _, _| bounds,
                                        move |bounds, _, window, _cx| {
                                            let weak = weak_for_wheel.clone();
                                            window.on_mouse_event(
                                                move |event: &ScrollEvent, phase, window, cx| {
                                                    if phase == DispatchPhase::Capture
                                                        && event.modifiers.control
                                                        && bounds.contains(&event.position)
                                                    {
                                                        let y_dir = match event.delta {
                                                            ScrollDelta::Lines(pt) => pt.y,
                                                            ScrollDelta::Pixels(pt) => {
                                                                f32::from(pt.y)
                                                            }
                                                        };
                                                        if y_dir.abs() > f32::EPSILON {
                                                            let step = if y_dir > 0.0 {
                                                                1.0
                                                            } else {
                                                                -1.0
                                                            };
                                                            let _ = weak.update(cx, |view, cx| {
                                                                if view
                                                                    .user_config
                                                                    .quick_font_size_adjustment
                                                                    && view.active_overlay.is_none()
                                                                    && !view.vault_switcher_open
                                                                    && !view.graph_open
                                                                {
                                                                    view.adjust_note_font_size(
                                                                        step, window, cx,
                                                                    );
                                                                }
                                                            });
                                                            cx.stop_propagation();
                                                        }
                                                    }
                                                },
                                            );
                                        },
                                    )
                                    .absolute()
                                    .inset_0(),
                                )
                            })
                    })
                })
                .when_some(file_preview_pane, |el, fp_view| el.child(fp_view))
                .when(
                    self.session.is_none() && self.file_preview.is_none() && self.preview_loading,
                    |el| {
                        el.child(
                            div()
                                .flex()
                                .flex_1()
                                .items_center()
                                .justify_center()
                                .text_size(ui_rem(13.0))
                                .text_color(p.text_secondary)
                                .child("正在加载文件预览…"),
                        )
                    },
                )
                .when(
                    self.session.is_none() && self.file_preview.is_none() && !self.preview_loading,
                    |el| el.child(self.render_empty_workspace_state(pane_id, true, cx)),
                )
            })
            .into_any_element()
    }

    fn render_inactive_pane_body(
        &mut self,
        pane_id: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = self.palette;
        let Some(mut pane) = self.inactive_panes.remove(&pane_id) else {
            return div().flex_1().bg(p.panel_bg).into_any_element();
        };

        let body = if pane.graph_open {
            div()
                .flex()
                .flex_col()
                .flex_1()
                .items_center()
                .justify_center()
                .gap(px(10.0))
                .bg(p.panel_bg)
                .child(sized_icon(WeftleafIcon::GitFork, 32.0).text_color(p.accent))
                .child(
                    div()
                        .text_size(ui_rem(15.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.text_primary)
                        .child("关系图谱"),
                )
                .child(
                    div()
                        .text_size(ui_rem(12.5))
                        .text_color(p.text_secondary)
                        .child("点击此窗格以激活交互式图谱视图"),
                )
                .into_any_element()
        } else if let Some(canvas) = pane.canvas_session.as_ref() {
            let title = strip_canvas_ext(
                canvas
                    .relative_path
                    .rsplit('/')
                    .next()
                    .unwrap_or(&canvas.relative_path),
            )
            .to_string();
            let node_count = canvas.doc.nodes.len();
            let edge_count = canvas.doc.edges.len();
            div()
                .flex()
                .flex_col()
                .flex_1()
                .items_center()
                .justify_center()
                .gap(px(10.0))
                .bg(p.panel_bg)
                .child(sized_icon(WeftleafIcon::LayoutDashboard, 32.0).text_color(p.accent))
                .child(
                    div()
                        .text_size(ui_rem(15.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.text_primary)
                        .child(title),
                )
                .child(
                    div()
                        .text_size(ui_rem(12.5))
                        .text_color(p.text_secondary)
                        .child(format!(
                            "{node_count} 个节点 · {edge_count} 条连线 · 点击此窗格以编辑白板"
                        )),
                )
                .into_any_element()
        } else if let Some(session) = pane.session.clone() {
            let show_preview = pane.view_mode.is_rendered();
            let show_editor = pane.view_mode.is_source();

            let live_text = self
                .editor
                .text_for_source(session.source_id, cx)
                .unwrap_or_default();
            let live_buf_rev = self
                .editor
                .buffer_revision_for_source(session.source_id)
                .unwrap_or(session.buffer_revision);

            let parsed_for_pane = if show_preview {
                Some(
                    pane.preview_cache
                        .get_or_parse(session.source_id, live_buf_rev, &live_text),
                )
            } else {
                None
            };
            let doc_has_mermaid = parsed_for_pane
                .as_ref()
                .is_some_and(|doc| doc.has_mermaid());

            let preview_el = if let Some(parsed) = parsed_for_pane {
                Some(self.render_markdown_preview_with(
                    pane_id,
                    false,
                    pane.view_mode,
                    &session,
                    parsed,
                    pane.mermaid_preview_mode,
                    pane.mermaid_mode_generation,
                    pane.preview_scroll.clone(),
                    pane.preview_selection.clone(),
                    window,
                    cx,
                ))
            } else {
                None
            };

            let header = self.render_inactive_note_header(
                pane_id,
                &session,
                &pane.history,
                pane.view_mode,
                doc_has_mermaid,
                pane.mermaid_preview_mode,
                cx,
            );
            let source_el = show_editor.then(|| {
                self.render_inactive_source_view(
                    pane_id,
                    &session,
                    &live_text,
                    &pane.source_mirror_scroll,
                    cx,
                )
            });

            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .w_full()
                .bg(p.panel_bg)
                .px(px(18.0))
                .py(px(12.0))
                .gap(px(10.0))
                .child(header)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .gap(px(12.0))
                        .when_some(source_el, |row, src| row.child(src))
                        .when_some(preview_el, |row, prev| {
                            row.child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .min_h_0()
                                    .h_full()
                                    .child(prev),
                            )
                        }),
                )
                .into_any_element()
        } else if let Some(fp) = pane.file_preview.as_ref() {
            let filename = fp
                .preview
                .relative_path
                .rsplit('/')
                .next()
                .unwrap_or(&fp.preview.relative_path)
                .to_string();
            let (cat_icon, cat_color) = category_icon(fp.preview.category, p);
            div()
                .flex()
                .flex_col()
                .flex_1()
                .items_center()
                .justify_center()
                .gap(px(10.0))
                .bg(p.panel_bg)
                .child(sized_icon(cat_icon, 32.0).text_color(cat_color))
                .child(
                    div()
                        .text_size(ui_rem(14.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.text_primary)
                        .child(filename),
                )
                .child(
                    div()
                        .text_size(ui_rem(12.5))
                        .text_color(p.text_secondary)
                        .child("点击此窗格以查看完整文件预览"),
                )
                .into_any_element()
        } else {
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .w_full()
                .bg(p.panel_bg)
                .px(px(18.0))
                .py(px(12.0))
                .child(self.render_empty_workspace_state(pane_id, false, cx))
                .into_any_element()
        };

        self.inactive_panes.insert(pane_id, pane);
        body
    }

    #[allow(clippy::too_many_arguments)]
    fn render_inactive_note_header(
        &self,
        pane_id: PaneId,
        session: &EditorSession,
        history: &NavigationHistory,
        mode: ViewMode,
        doc_has_mermaid: bool,
        mermaid_mode: MermaidDisplayMode,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let p = self.palette;
        let save_badge = Some(&session.save_state).filter(|s| !matches!(s, SaveState::Saved));
        let next_mode = mode.toggle_editable();
        let app_for_more = cx.entity().downgrade();

        let full_path_tip: gpui_kit::SharedString = session.relative_path.clone().into();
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
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_none()
                            .items_center()
                            .gap(px(2.0))
                            .child(
                                compact_icon_button(
                                    ("nav-back", pane_id.0),
                                    WeftleafIcon::ChevronLeft,
                                    "后退 (Alt+←)",
                                )
                                .disabled(!history.can_go_back())
                                .on_click(cx.listener(
                                    move |view, _, window, cx| {
                                        view.activate_pane(pane_id, window, cx);
                                        view.navigate_back(window, cx);
                                    },
                                )),
                            )
                            .child(
                                compact_icon_button(
                                    ("nav-forward", pane_id.0),
                                    WeftleafIcon::ChevronRight,
                                    "前进 (Alt+→)",
                                )
                                .disabled(!history.can_go_forward())
                                .on_click(cx.listener(
                                    move |view, _, window, cx| {
                                        view.activate_pane(pane_id, window, cx);
                                        view.navigate_forward(window, cx);
                                    },
                                )),
                            ),
                    )
                    .child(div().flex_none().w(px(1.0)).h(px(14.0)).bg(p.border))
                    .child(div().flex_none().flex().items_center().child(
                        sized_icon(WeftleafIcon::FileText, icon_size::INLINE).text_color(p.icon),
                    ))
                    .child(
                        div()
                            .id(("inactive-note-header-path", pane_id.0))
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
                                    .text_color(p.text_secondary)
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
                                    Segmented::new(("note-mermaid-mode", pane_id.0), p)
                                        .compact()
                                        .selected(selected)
                                        .item(
                                            "图表",
                                            cx.listener(move |view, _, window, cx| {
                                                view.activate_pane(pane_id, window, cx);
                                                view.set_mermaid_preview_mode(
                                                    MermaidDisplayMode::Diagram,
                                                    cx,
                                                );
                                            }),
                                        )
                                        .item(
                                            "源码",
                                            cx.listener(move |view, _, window, cx| {
                                                view.activate_pane(pane_id, window, cx);
                                                view.set_mermaid_preview_mode(
                                                    MermaidDisplayMode::Source,
                                                    cx,
                                                );
                                            }),
                                        ),
                                ),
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
                                    ("note-view-mode", pane_id.0),
                                    mode.header_toggle_icon(),
                                    mode.header_toggle_tooltip(),
                                )
                                .on_click(cx.listener(
                                    move |view, _, window, cx| {
                                        view.activate_pane(pane_id, window, cx);
                                        view.set_view_mode(next_mode, window, cx);
                                    },
                                )),
                            )
                            .child(
                                compact_icon_button(
                                    ("note-header-more", pane_id.0),
                                    WeftleafIcon::EllipsisVertical,
                                    "更多选项",
                                )
                                .dropdown_menu_with_anchor(
                                    Anchor::TopRight,
                                    move |popup: PopupMenu, window, cx| {
                                        Self::build_pane_note_more_menu(
                                            app_for_more.clone(),
                                            pane_id,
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

    /// Renders a live-synchronized, independently scrollable source view for an inactive split
    /// pane. Clicking anywhere activates the pane and hands focus directly to the live `Editor`.
    fn render_inactive_source_view(
        &self,
        pane_id: PaneId,
        session: &EditorSession,
        text: &str,
        scroll_handle: &ScrollHandle,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = self.palette;
        let editor_font_family = resolve_text_font(&self.user_config, cx);
        let zoom = self.user_config.ui_zoom;
        let editor_font_size = self.user_config.editor_font_size * zoom;
        let show_line_numbers = self.user_config.editor_line_numbers;
        let display_title = note_file_stem(&session.relative_path).to_string();
        let title_font_size = self.user_config.preview_font_size * zoom * 1.72;
        let title_color = MarkdownTheme::for_dark(p.is_dark).text_heading;

        let mut lines_col = div()
            .flex()
            .flex_col()
            .w_full()
            .font_family(editor_font_family.clone())
            .text_size(px(editor_font_size))
            .line_height(relative(self.user_config.editor_line_height))
            .text_color(p.text_primary);

        // Cap mirror line rows to keep inactive pane paint fast on huge files while still showing
        // a faithful live preview; clicking immediately activates the full virtualized editor.
        const MAX_MIRROR_LINES: usize = 600;
        let mut total_lines = 0usize;
        for (idx, line) in text.split('\n').enumerate() {
            total_lines = idx + 1;
            if idx >= MAX_MIRROR_LINES {
                continue;
            }
            let clean = line.strip_suffix('\r').unwrap_or(line);
            let row = div()
                .flex()
                .flex_row()
                .w_full()
                .min_h(px(editor_font_size * self.user_config.editor_line_height))
                .when(show_line_numbers, |r| {
                    r.child(
                        div()
                            .flex_none()
                            .w(px(40.0))
                            .pr(px(10.0))
                            .text_right()
                            .text_size(px((editor_font_size * 0.82).max(10.5)))
                            .text_color(p.text_secondary.opacity(0.65))
                            .child(format!("{}", idx + 1)),
                    )
                })
                .child(div().flex_1().min_w_0().child(if clean.is_empty() {
                    " ".to_string()
                } else {
                    clean.to_string()
                }));
            lines_col = lines_col.child(row);
        }
        if total_lines > MAX_MIRROR_LINES {
            lines_col = lines_col.child(
                div()
                    .pt(px(8.0))
                    .text_size(ui_rem(12.0))
                    .text_color(p.text_secondary)
                    .child(format!(
                        "… 还有 {} 行（点击此窗格以进入完整编辑）",
                        total_lines - MAX_MIRROR_LINES
                    )),
            );
        }

        let max_source_width = self.user_config.preview_max_width * zoom;
        div()
            .flex()
            .flex_col()
            .items_center()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .w_full()
            .px(px(40.0))
            .pt(px(12.0))
            .cursor_text()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, _, window, cx| {
                    view.activate_pane(pane_id, window, cx);
                    view.editor.focus(window, cx);
                }),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .w_full()
                    .max_w(px(max_source_width))
                    .mx_auto()
                    .min_w_0()
                    .min_h_0()
                    .h_full()
                    .child(
                        div()
                            .flex_none()
                            .w_full()
                            .px(px(4.0))
                            .pt(px(8.0))
                            .pb(px(10.0))
                            .font_family(editor_font_family)
                            .text_size(px(title_font_size))
                            .line_height(relative(1.28))
                            .font_weight(FontWeight::BOLD)
                            .text_color(title_color)
                            .child(display_title),
                    )
                    .child(
                        div()
                            .id(("inactive-source-scroll", pane_id.0))
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .w_full()
                            .overflow_y_scroll()
                            .track_scroll(scroll_handle)
                            .child(lines_col),
                    ),
            )
            .into_any_element()
    }

    fn render_empty_workspace_state(
        &self,
        pane_id: PaneId,
        is_active_pane: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = self.palette;
        let is_empty_tab = if is_active_pane {
            self.tabs.active().is_some_and(|t| t.target.is_empty())
        } else {
            self.inactive_panes
                .get(&pane_id)
                .is_some_and(|pane| pane.tabs.active().is_some_and(|t| t.target.is_empty()))
        };

        div()
            .flex()
            .flex_col()
            .flex_1()
            .items_center()
            .justify_center()
            .gap(px(14.0))
            .child(app_logo(72.0))
            .child(
                div()
                    .mt(px(4.0))
                    .text_size(ui_rem(20.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_primary)
                    .child(if is_empty_tab {
                        "新标签页"
                    } else {
                        "笺织 Weftleaf"
                    }),
            )
            .child(
                div()
                    .text_size(ui_rem(13.0))
                    .text_color(p.text_secondary)
                    .child(if self.vault.is_some() {
                        "从左侧单击笔记在此标签页打开，或右键笔记在新标签页打开"
                    } else {
                        "本地 Markdown 笔记，安静、可靠、属于你"
                    }),
            )
            .when(self.vault.is_some(), |el| {
                el.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .mt(px(6.0))
                        .child(
                            labeled_icon_button(
                                ("empty-new-note", pane_id.0),
                                WeftleafIcon::FilePlus,
                                "新建笔记",
                                icon_size::BUTTON_LABEL,
                                false,
                            )
                            .primary()
                            .on_click(cx.listener(
                                move |view, _, window, cx| {
                                    view.activate_pane(pane_id, window, cx);
                                    view.create_untitled_note(window, cx);
                                },
                            )),
                        )
                        .child(
                            labeled_icon_button(
                                ("empty-quick-open", pane_id.0),
                                WeftleafIcon::FileSearch,
                                "快速打开",
                                icon_size::BUTTON_LABEL,
                                false,
                            )
                            .outline()
                            .on_click(cx.listener(
                                move |view, _, window, cx| {
                                    view.activate_pane(pane_id, window, cx);
                                    view.open_quick_open(window, cx);
                                },
                            )),
                        )
                        .child(
                            labeled_icon_button(
                                ("empty-new-canvas", pane_id.0),
                                WeftleafIcon::LayoutDashboard,
                                "新建白板",
                                icon_size::BUTTON_LABEL,
                                false,
                            )
                            .outline()
                            .on_click(cx.listener(
                                move |view, _, window, cx| {
                                    view.activate_pane(pane_id, window, cx);
                                    view.create_untitled_canvas(window, cx);
                                },
                            )),
                        )
                        .child(
                            labeled_icon_button(
                                ("empty-open-graph", pane_id.0),
                                WeftleafIcon::GitFork,
                                "关系图谱",
                                icon_size::BUTTON_LABEL,
                                false,
                            )
                            .outline()
                            .on_click(cx.listener(
                                move |view, _, window, cx| {
                                    view.activate_pane(pane_id, window, cx);
                                    view.open_graph_view(true, window, cx);
                                },
                            )),
                        ),
                )
            })
            .when(self.vault.is_none(), |el| {
                el.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(10.0))
                        .mt(px(6.0))
                        .child(
                            labeled_icon_button(
                                ("empty-manage-vaults", pane_id.0),
                                WeftleafIcon::Vault,
                                "管理 / 新建仓库",
                                icon_size::BUTTON_HERO,
                                false,
                            )
                            .primary()
                            .h(px(34.0))
                            .on_click(cx.listener(
                                move |view, _, window, cx| {
                                    view.activate_pane(pane_id, window, cx);
                                    view.open_vault_manager(VaultManagerPage::Home, window, cx);
                                },
                            )),
                        )
                        .child(
                            labeled_icon_button(
                                ("empty-open-vault", pane_id.0),
                                WeftleafIcon::FolderOpen,
                                "打开本地文件夹",
                                icon_size::BUTTON_HERO,
                                false,
                            )
                            .outline()
                            .h(px(34.0))
                            .on_click(cx.listener(
                                move |view, _, window, cx| {
                                    view.activate_pane(pane_id, window, cx);
                                    view.prompt_open_vault(window, cx);
                                },
                            )),
                        ),
                )
            })
            .when(is_active_pane && self.user_config.shortcuts.enabled, |el| {
                let hints = [
                    ("quick_open", "快速打开"),
                    ("toggle_graph", "关系图谱"),
                    ("global_search", "全库搜索"),
                    ("new_document", "新建笔记"),
                    ("command_palette", "命令面板"),
                ];
                let active_hints: Vec<(String, &'static str)> = hints
                    .into_iter()
                    .filter_map(|(id, label)| {
                        effective_shortcut_label_display(&self.user_config.shortcuts, id)
                            .map(|keys| (keys, label))
                    })
                    .collect();
                el.when(!active_hints.is_empty(), |row_el| {
                    row_el.child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .justify_center()
                            .gap(px(18.0))
                            .mt(px(10.0))
                            .text_size(ui_rem(12.0))
                            .text_color(p.text_secondary)
                            .children(
                                active_hints
                                    .into_iter()
                                    .map(|(keys, label)| shortcut_hint(keys, label, p)),
                            ),
                    )
                })
            })
            .into_any_element()
    }
}

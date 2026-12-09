//! Native GPUI infinite whiteboard (JSON Canvas 1.0) renderer, overlays, and IPC persistence.
//!
//! Models Obsidian Canvas ergonomics faithfully:
//! - Infinite dot-grid viewport with smooth cursor-anchored zoom, pan, and fit-to-content
//! - Text cards, Vault note/file cards (with live snippet preview & one-click open),
//!   Web link cards, and Group containers (dragging a group moves contained nodes)
//! - Smooth cubic Bézier edges with directional/bidirectional arrows, labels, and port-to-port wiring
//! - Floating Obsidian-style bottom creation dock, top-right zoom/history bar, and
//!   context-sensitive selection bar (6 preset colors, edit, duplicate, z-order, delete)
//! - Native IME-safe inline `Textarea` / `Input` editing & debounced daemon IPC auto-save.

use std::cell::Cell;
use std::collections::HashSet;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Disableable as _, Selectable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, AppContext as _, BorderStyle, Bounds, ContentMask, Context, Corners,
    CursorStyle, Edges, Entity, Font, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement as _,
    PathBuilder, Pixels, Point, ScrollDelta, ScrollEvent, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, TextAlign, TextRun, Window, black,
    canvas, div, point, px, quad, relative, rgb, size, transparent_black,
};
use weftleaf_core::{
    CANVAS_DEFAULT_FILENAME, CanvasColorPreset, CanvasDocument, CanvasEdge, CanvasNode,
    CanvasNodeKind, CanvasPoint, CreateDocumentRequest, DocumentExternalState,
    DocumentWriteOptions, EdgeEnd, EdgeSide, OperationId, QuickOpenItem, QuickOpenRequest,
    SaveDocumentOutcome, SaveDocumentRequest, is_markdown_path, strip_canvas_ext,
};

use crate::canvas_state::{
    CanvasCamera, CanvasDragMode, CanvasHit, CanvasSession, EdgeEndpointKind, ResizeHandle,
    compute_edge_bezier, eval_cubic_bezier, resolve_edge_bezier,
};
use crate::icons::{WeftleafIcon, compact_icon_button, sized_icon};
use crate::tabs::TabTarget;
use crate::theme::{WeftleafPalette, radius, ui_rem};
use crate::ui::elevation;
use crate::view_models::{ExternalChangeNotice, NavTarget, SaveState};
use crate::views::{WeftleafApp, display_note_name};

const MAX_LAZY_FILE_SNIPPETS: usize = 24;
const DOUBLE_CLICK_MAX_MS: u128 = 500;
const DOUBLE_CLICK_MAX_DIST: f32 = 8.0;

/// Active inline editor mounted over a canvas node or edge.
pub enum CanvasInlineEdit {
    TextNode {
        node_id: String,
        input: Entity<TextareaState>,
        _subs: Vec<Subscription>,
    },
    GroupLabel {
        node_id: String,
        input: Entity<InputState>,
        _subs: Vec<Subscription>,
    },
    LinkUrl {
        node_id: String,
        input: Entity<InputState>,
        _subs: Vec<Subscription>,
    },
    EdgeLabel {
        edge_id: String,
        input: Entity<InputState>,
        _subs: Vec<Subscription>,
    },
}

impl CanvasInlineEdit {
    pub fn is_composing(&self, cx: &App) -> bool {
        match self {
            Self::TextNode { input, .. } => input.read(cx).is_composing(),
            Self::GroupLabel { input, .. }
            | Self::LinkUrl { input, .. }
            | Self::EdgeLabel { input, .. } => input.read(cx).is_composing(),
        }
    }

    pub fn editing_node_id(&self) -> Option<&str> {
        match self {
            Self::TextNode { node_id, .. }
            | Self::GroupLabel { node_id, .. }
            | Self::LinkUrl { node_id, .. } => Some(node_id.as_str()),
            Self::EdgeLabel { .. } => None,
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        match self {
            Self::TextNode { input, .. } => {
                input.update(cx, |state, cx| state.focus(window, cx));
            }
            Self::GroupLabel { input, .. }
            | Self::LinkUrl { input, .. }
            | Self::EdgeLabel { input, .. } => {
                input.update(cx, |state, cx| state.focus(window, cx));
            }
        }
    }
}

/// UI-only transient state for the active canvas viewport.
pub struct CanvasUiState {
    pub bounds: Rc<Cell<Bounds<Pixels>>>,
    pub inline_edit: Option<CanvasInlineEdit>,
    pub note_picker_open: bool,
    pub note_picker_input: Entity<InputState>,
    pub note_picker_items: Vec<QuickOpenItem>,
    pub note_picker_loading: bool,
    pub note_picker_seq: u64,
    pub link_modal_open: bool,
    pub link_modal_input: Entity<InputState>,
    pub last_click: Option<(Instant, f32, f32)>,
    pub _note_picker_task: Option<gpui_kit::Task<()>>,
    pub _snippet_task: Option<gpui_kit::Task<()>>,
    pub _canvas_save_task: Option<gpui_kit::Task<()>>,
    pub _canvas_auto_save_task: Option<gpui_kit::Task<()>>,
    _subs: Vec<Subscription>,
}

impl CanvasUiState {
    pub fn new(window: &mut Window, cx: &mut Context<WeftleafApp>) -> Self {
        let note_picker_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("搜索要加入白板的笔记…"));
        let link_modal_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("https://example.com"));

        let sub_picker = cx.subscribe_in(
            &note_picker_input,
            window,
            |view, _, event, window, cx| match event {
                InputEvent::Change => view.refresh_canvas_note_picker(window, cx),
                InputEvent::PressEnter { .. } => {
                    if let Some(first) = view.canvas_ui.note_picker_items.first().cloned() {
                        view.add_canvas_file_card_from_picker(first.relative_path, window, cx);
                    }
                }
                _ => {}
            },
        );
        let sub_link = cx.subscribe_in(&link_modal_input, window, |view, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                view.confirm_canvas_link_modal(window, cx);
            }
        });

        Self {
            bounds: Rc::new(Cell::new(Bounds::default())),
            inline_edit: None,
            note_picker_open: false,
            note_picker_input,
            note_picker_items: Vec::new(),
            note_picker_loading: false,
            note_picker_seq: 0,
            link_modal_open: false,
            link_modal_input,
            last_click: None,
            _note_picker_task: None,
            _snippet_task: None,
            _canvas_save_task: None,
            _canvas_auto_save_task: None,
            _subs: vec![sub_picker, sub_link],
        }
    }

    pub fn viewport_size(&self) -> (f32, f32) {
        let b = self.bounds.get();
        let w: f32 = b.size.width.into();
        let h: f32 = b.size.height.into();
        (w.max(1.0), h.max(1.0))
    }

    pub fn local_coords(&self, pos: Point<Pixels>) -> (f32, f32) {
        let b = self.bounds.get();
        let x: f32 = (pos.x - b.origin.x).into();
        let y: f32 = (pos.y - b.origin.y).into();
        (x, y)
    }

    pub fn is_composing(&self, cx: &App) -> bool {
        self.inline_edit
            .as_ref()
            .is_some_and(|e| e.is_composing(cx))
            || (self.note_picker_open && self.note_picker_input.read(cx).is_composing())
            || (self.link_modal_open && self.link_modal_input.read(cx).is_composing())
    }

    pub fn has_modal_or_edit(&self) -> bool {
        self.inline_edit.is_some() || self.note_picker_open || self.link_modal_open
    }

    pub fn dismiss_all(&mut self) {
        self.inline_edit = None;
        self.note_picker_open = false;
        self.link_modal_open = false;
        self.last_click = None;
    }
}

/// Resolved semantic color bundle for a canvas node or edge.
#[derive(Clone, Copy)]
struct ResolvedCanvasColor {
    border: Hsla,
    fill: Hsla,
    group_fill: Hsla,
    accent: Hsla,
}

fn parse_hex_color(hex: &str) -> Option<Hsla> {
    let s = hex.trim().strip_prefix('#')?;
    if s.len() != 6 {
        return None;
    }
    let val = u32::from_str_radix(s, 16).ok()?;
    Some(rgb(val).into())
}

fn preset_swatch_color(preset: CanvasColorPreset, is_dark: bool) -> Hsla {
    let hex = match (preset, is_dark) {
        (CanvasColorPreset::Red, false) => 0xE05252,
        (CanvasColorPreset::Red, true) => 0xE56B6F,
        (CanvasColorPreset::Orange, false) => 0xE08338,
        (CanvasColorPreset::Orange, true) => 0xEA9A56,
        (CanvasColorPreset::Yellow, false) => 0xD1A02A,
        (CanvasColorPreset::Yellow, true) => 0xE2BA57,
        (CanvasColorPreset::Green, false) => 0x3D9970,
        (CanvasColorPreset::Green, true) => 0x58B88C,
        (CanvasColorPreset::Cyan, false) => 0x2F9EB3,
        (CanvasColorPreset::Cyan, true) => 0x4FB8CC,
        (CanvasColorPreset::Purple, false) => 0x8A63D2,
        (CanvasColorPreset::Purple, true) => 0xA683E6,
    };
    rgb(hex).into()
}

fn resolve_node_colors(color: Option<&str>, p: WeftleafPalette) -> ResolvedCanvasColor {
    let custom = color.and_then(|c| {
        CanvasColorPreset::from_code(c)
            .map(|preset| preset_swatch_color(preset, p.is_dark))
            .or_else(|| parse_hex_color(c))
    });

    if let Some(accent) = custom {
        ResolvedCanvasColor {
            border: accent.opacity(if p.is_dark { 0.72 } else { 0.65 }),
            fill: if p.is_dark {
                p.surface.blend(accent.opacity(0.11))
            } else {
                p.surface.blend(accent.opacity(0.06))
            },
            group_fill: accent.opacity(if p.is_dark { 0.11 } else { 0.08 }),
            accent,
        }
    } else {
        ResolvedCanvasColor {
            border: p.border,
            fill: p.surface,
            group_fill: if p.is_dark {
                p.canvas.opacity(0.45)
            } else {
                p.canvas.opacity(0.55)
            },
            accent: p.text_secondary,
        }
    }
}

fn is_safe_web_url(url: &str) -> bool {
    let trimmed = url.trim();
    trimmed.starts_with("https://") || trimmed.starts_with("http://")
}

fn extract_url_host(url: &str) -> String {
    let trimmed = url.trim();
    let rest = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    rest.split('/').next().unwrap_or(trimmed).to_string()
}

impl WeftleafApp {
    /// Creates a blank `.canvas` file in the current vault's **root directory** and opens it.
    pub(crate) fn create_untitled_canvas(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.vault.is_none() {
            return;
        }
        self.flush_active_document_if_dirty(window, cx);
        self.flush_active_canvas_if_dirty(window, cx);
        self.commit_canvas_inline_edit(window, cx);
        self.close_canvas_popovers(cx);

        let Some(vault_id) = self.vault.as_ref().map(|v| v.vault_id) else {
            return;
        };
        self.banner_error = None;
        let client = self.service_client.clone();

        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client
                .create_document(CreateDocumentRequest {
                    vault_id,
                    relative_path: CANVAS_DEFAULT_FILENAME.to_string(),
                    content: CanvasDocument::empty_json(),
                    operation_id: OperationId::new(),
                    auto_rename_on_conflict: true,
                })
                .await;
            let _ = this.update_in(cx, |view, window, cx| {
                match res {
                    Ok(doc) => {
                        let created_path = doc.relative_path.clone();
                        let parsed = CanvasDocument::parse(&doc.content)
                            .unwrap_or_else(|_| CanvasDocument::empty());
                        if view.tabs.active().is_some_and(|t| t.pinned) {
                            view.stash_active_tab();
                            view.tabs.open_new_tab(
                                TabTarget::Canvas {
                                    relative_path: created_path.clone(),
                                },
                                view.view_mode,
                                view.mermaid_preview_mode,
                                true,
                            );
                            view.history.clear();
                            view.graph_open = false;
                            view.graph.interaction.reset();
                        } else if view.graph_open {
                            view.history.push_visit(NavTarget::Graph);
                            view.graph_open = false;
                            view.graph.interaction.reset();
                        } else if let Some(prev) = view.active_path().map(str::to_string) {
                            view.history.push_visit(NavTarget::Note(prev));
                        }
                        view.dismiss_inline_block_edit();
                        view.canvas_ui.dismiss_all();
                        view.reset_outline_for_document_switch(window, cx);
                        view.session = None;
                        view.file_preview = None;
                        view.note_metadata = None;
                        view.preview_loading = false;
                        let canvas_session = CanvasSession::from_opened(doc, parsed);
                        view.sync_active_tab_canvas(&canvas_session);
                        view.canvas_session = Some(canvas_session);
                        view.reveal_in_tree(&created_path, true, window, cx);
                        view.restore_focus(window, cx);
                    }
                    Err(err) => {
                        view.banner_error = Some(err);
                    }
                }
                cx.notify();
            });
        });
        self._doc_task = Some(task);
    }

    pub(crate) fn open_canvas_now(
        &mut self,
        relative_path: String,
        record_history: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(vault_id) = self.vault.as_ref().map(|v| v.vault_id) else {
            return;
        };
        if record_history {
            if self.graph_open {
                self.history.push_visit(NavTarget::Graph);
            } else if let Some(prev) = self.active_path().map(str::to_string)
                && !prev.eq_ignore_ascii_case(&relative_path)
            {
                self.history.push_visit(NavTarget::Note(prev));
            }
        }
        self.dismiss_inline_block_edit();
        self.canvas_ui.dismiss_all();
        self.graph_open = false;
        self.graph.interaction.reset();
        let tab_id = self
            .tabs
            .ensure_active_tab(self.view_mode, self.mermaid_preview_mode);
        if let Some(tab) = self.tabs.get_mut(tab_id)
            && tab.target.is_empty()
        {
            tab.target = TabTarget::Canvas {
                relative_path: relative_path.clone(),
            };
        }

        self.latest_open_seq = self.latest_open_seq.saturating_add(1);
        let seq = self.latest_open_seq;
        self.pending_navigation = None;
        self.banner_error = None;
        self.stale_locate_notice = None;
        self.note_metadata = None;
        self.preview_loading = true;
        self._auto_save_task = None;
        self._recovery_task = None;
        self.canvas_ui._canvas_auto_save_task = None;
        cx.notify();

        let client = self.service_client.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client.open_document(vault_id, relative_path).await;
            let _ = this.update_in(cx, |view, window, cx| {
                if seq != view.latest_open_seq {
                    return;
                }
                view.preview_loading = false;
                match res {
                    Ok(doc) => match CanvasDocument::parse(&doc.content) {
                        Ok(parsed) => {
                            view.session = None;
                            view.file_preview = None;
                            view.reset_outline_for_document_switch(window, cx);
                            let canvas_session = CanvasSession::from_opened(doc, parsed);
                            view.sync_active_tab_canvas(&canvas_session);
                            view.canvas_session = Some(canvas_session);
                            view.load_canvas_file_snippets(window, cx);
                            view.restore_focus(window, cx);
                        }
                        Err(err) => {
                            view.banner_error = Some(err);
                        }
                    },
                    Err(err) => {
                        view.banner_error = Some(err);
                    }
                }
                cx.notify();
            });
        });
        self._doc_task = Some(task);
    }

    /// Lazily loads short text previews for `file` cards inside the active canvas.
    pub(crate) fn load_canvas_file_snippets(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(canvas) = self.canvas_session.as_ref() else {
            return;
        };
        let vault_id = canvas.vault_id;
        let source_id = canvas.source_id;
        let mut needed = Vec::new();
        let mut seen = HashSet::new();
        for node in &canvas.doc.nodes {
            if let CanvasNodeKind::File { file, .. } = &node.kind
                && is_markdown_path(file)
                && !canvas.file_snippets.contains_key(file)
                && seen.insert(file.clone())
            {
                needed.push(file.clone());
                if needed.len() >= MAX_LAZY_FILE_SNIPPETS {
                    break;
                }
            }
        }
        if needed.is_empty() {
            return;
        }
        let client = self.service_client.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let mut loaded = Vec::new();
            for path in needed {
                if let Ok(doc) = client.open_document(vault_id, path.clone()).await {
                    let snippet = extract_card_snippet(&doc.content);
                    loaded.push((path, snippet));
                }
            }
            if loaded.is_empty() {
                return;
            }
            let _ = this.update_in(cx, |view, _, cx| {
                if let Some(canvas) = view.canvas_session.as_mut()
                    && canvas.source_id == source_id
                {
                    for (k, v) in loaded {
                        canvas.file_snippets.insert(k, v);
                    }
                    cx.notify();
                }
            });
        });
        self.canvas_ui._snippet_task = Some(task);
    }

    pub(crate) fn can_auto_save_active_canvas(&self, cx: &App) -> bool {
        if self.canvas_ui.is_composing(cx) {
            return false;
        }
        self.canvas_session.as_ref().is_some_and(|canvas| {
            !canvas.is_readonly()
                && canvas.external_notice.is_none()
                && !matches!(
                    canvas.save_state,
                    SaveState::Conflict { .. }
                        | SaveState::CommittedWithConflict { .. }
                        | SaveState::Error { .. }
                )
        })
    }

    pub(crate) fn schedule_canvas_auto_save(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.user_config.auto_save_file || !self.can_auto_save_active_canvas(cx) {
            return;
        }
        let Some(canvas) = self.canvas_session.as_ref() else {
            return;
        };
        let target_source = canvas.source_id;
        let target_rev = canvas.buffer_revision;
        let delay = Duration::from_millis(self.user_config.auto_save_delay_ms);
        let task = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update_in(cx, |view, window, cx| {
                let still_matching = view.canvas_session.as_ref().is_some_and(|c| {
                    c.source_id == target_source
                        && c.buffer_revision == target_rev
                        && c.dirty
                        && !matches!(c.save_state, SaveState::Saving)
                });
                if still_matching && view.can_auto_save_active_canvas(cx) {
                    view.save_active_canvas(false, window, cx);
                }
            });
        });
        self.canvas_ui._canvas_auto_save_task = Some(task);
    }

    pub(crate) fn flush_active_canvas_if_dirty(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.commit_canvas_inline_edit(window, cx);
        let is_dirty = self
            .canvas_session
            .as_ref()
            .is_some_and(|c| c.dirty && !matches!(c.save_state, SaveState::Saving));
        if is_dirty && self.can_auto_save_active_canvas(cx) {
            self.save_active_canvas(false, window, cx);
        }
    }

    pub(crate) fn save_active_canvas(
        &mut self,
        then_continue_nav: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.canvas_ui.is_composing(cx) {
            return;
        }
        // Sync any in-progress inline edit text into `canvas.doc` without closing the active
        // inline editor so debounced auto-save never interrupts typing.
        self.sync_canvas_inline_edit_to_doc(cx);

        let Some(canvas) = self.canvas_session.as_mut() else {
            return;
        };
        if canvas.is_readonly() {
            return;
        }
        if matches!(canvas.save_state, SaveState::Saving) {
            if then_continue_nav {
                self.save_in_flight_continue_nav = true;
            }
            return;
        }
        if !canvas.dirty {
            if then_continue_nav && let Some(nav) = self.pending_navigation.take() {
                self.execute_pending_navigation(nav, window, cx);
            }
            return;
        }

        let serialized = match canvas.doc.to_json_pretty() {
            Ok(text) => text,
            Err(err) => {
                self.banner_error = Some(err);
                cx.notify();
                return;
            }
        };

        let op_id = canvas.pending_operation_id.unwrap_or_else(OperationId::new);
        canvas.pending_operation_id = Some(op_id);
        canvas.save_state = SaveState::Saving;

        let req = SaveDocumentRequest {
            vault_id: canvas.vault_id,
            source_id: canvas.source_id,
            expected_revision: canvas.base_revision.clone(),
            content: serialized,
            encoding: canvas.encoding,
            operation_id: op_id,
            options: DocumentWriteOptions {
                line_ending_override: None,
                sync_filename_with_title: false,
            },
        };
        let target_source = canvas.source_id;
        let saved_buffer_rev = canvas.buffer_revision;
        let client = self.service_client.clone();
        self.canvas_ui._canvas_auto_save_task = None;
        self.banner_error = None;
        cx.notify();

        let task = cx.spawn_in(window, async move |this, cx| {
            let save_res = client.save_document(req).await;
            let _ = this.update_in(cx, |view, window, cx| {
                let Some(canvas) = view.canvas_session.as_mut() else {
                    return;
                };
                if canvas.source_id != target_source {
                    return;
                }
                let want_continue =
                    then_continue_nav || std::mem::take(&mut view.save_in_flight_continue_nav);
                match save_res {
                    Ok(SaveDocumentOutcome::Saved {
                        new_revision,
                        new_relative_path,
                        ..
                    }) => {
                        canvas.base_revision = new_revision.clone();
                        canvas.pending_operation_id = None;
                        canvas.external_notice = None;
                        if let Some(new_rel) = new_relative_path.as_deref() {
                            canvas.relative_path = new_rel.to_string();
                        }
                        if canvas.buffer_revision == saved_buffer_rev {
                            canvas.dirty = false;
                            canvas.save_state = SaveState::Saved;
                        } else {
                            canvas.dirty = true;
                            canvas.save_state = SaveState::Unsaved;
                        }
                        let still_dirty = canvas.dirty;
                        let synced = canvas.clone();
                        view.sync_saved_source_all_panes(
                            target_source,
                            &new_revision,
                            new_relative_path.as_deref(),
                            cx,
                        );
                        view.sync_active_tab_canvas(&synced);

                        if still_dirty && want_continue {
                            view.save_active_canvas(true, window, cx);
                            return;
                        } else if still_dirty {
                            view.schedule_canvas_auto_save(window, cx);
                        } else if want_continue && let Some(nav) = view.pending_navigation.take() {
                            view.execute_pending_navigation(nav, window, cx);
                        }
                    }
                    Ok(SaveDocumentOutcome::CommittedWithConflict {
                        new_revision,
                        conflicting_backup_ref,
                        ..
                    }) => {
                        canvas.base_revision = new_revision.clone();
                        canvas.pending_operation_id = None;
                        canvas.dirty = false;
                        canvas.save_state = SaveState::CommittedWithConflict {
                            conflicting_backup_ref,
                        };
                        let synced = canvas.clone();
                        view.sync_saved_source_all_panes(target_source, &new_revision, None, cx);
                        view.sync_active_tab_canvas(&synced);
                    }
                    Ok(SaveDocumentOutcome::Conflict {
                        expected_revision,
                        observed_revision,
                        recovery_ref,
                        reason,
                        ..
                    }) => {
                        canvas.pending_operation_id = None;
                        canvas.save_state = SaveState::Conflict {
                            expected_revision,
                            observed_revision,
                            recovery_ref,
                            reason,
                        };
                        view.banner_error = Some(weftleaf_core::CoreError::new(
                            weftleaf_core::ErrorCode::RevisionConflict,
                            "白板在磁盘上已被外部修改，已保留恢复副本；可右键标签页重新加载",
                        ));
                    }
                    Err(err) => {
                        canvas.save_state = SaveState::Error {
                            code: err.code,
                            message: err.message.clone(),
                            operation_id: err.operation_id,
                        };
                        view.banner_error = Some(err);
                    }
                }
                cx.notify();
            });
        });
        self.canvas_ui._canvas_save_task = Some(task);
    }

    pub(crate) fn check_active_canvas_external_state(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(canvas) = self.canvas_session.as_ref() else {
            return;
        };
        if matches!(canvas.save_state, SaveState::Saving) {
            return;
        }
        let vault_id = canvas.vault_id;
        let source_id = canvas.source_id;
        let rel_path = canvas.relative_path.clone();
        let expected_rev = canvas.base_revision.clone();
        let client = self.service_client.clone();

        let task = cx.spawn_in(window, async move |this, cx| {
            let Ok(state) = client
                .check_document_state(vault_id, source_id, expected_rev.clone())
                .await
            else {
                return;
            };
            match state {
                DocumentExternalState::Unchanged { .. } => {}
                DocumentExternalState::ModifiedExternally {
                    observed_revision, ..
                } => {
                    let is_clean = this
                        .read_with(cx, |view, _| {
                            view.canvas_session.as_ref().is_some_and(|c| {
                                c.source_id == source_id
                                    && !c.dirty
                                    && !matches!(c.save_state, SaveState::Saving)
                            })
                        })
                        .unwrap_or(false);
                    if is_clean {
                        if let Ok(reloaded) = client.open_document(vault_id, rel_path).await
                            && let Ok(parsed) = CanvasDocument::parse(&reloaded.content)
                        {
                            let _ = this.update_in(cx, |view, window, cx| {
                                if view.canvas_ui.inline_edit.is_none()
                                    && let Some(canvas) = view.canvas_session.as_mut()
                                    && canvas.source_id == source_id
                                    && reloaded.source_id == source_id
                                    && canvas.base_revision == expected_rev
                                    && !matches!(canvas.save_state, SaveState::Saving)
                                    && !canvas.dirty
                                {
                                    canvas.base_revision = reloaded.revision;
                                    canvas.doc = parsed;
                                    canvas.external_notice = None;
                                    view.load_canvas_file_snippets(window, cx);
                                    cx.notify();
                                }
                            });
                        }
                    } else {
                        let _ = this.update_in(cx, |view, _, cx| {
                            if let Some(canvas) = view.canvas_session.as_mut()
                                && canvas.source_id == source_id
                            {
                                canvas.external_notice =
                                    Some(ExternalChangeNotice::ModifiedExternally {
                                        observed_revision,
                                    });
                                cx.notify();
                            }
                        });
                    }
                }
                DocumentExternalState::DeletedExternally => {
                    let _ = this.update_in(cx, |view, _, cx| {
                        if let Some(canvas) = view.canvas_session.as_mut()
                            && canvas.source_id == source_id
                        {
                            canvas.external_notice = Some(ExternalChangeNotice::DeletedExternally);
                            cx.notify();
                        }
                    });
                }
            }
        });
        self._external_check_task = Some(task);
    }

    fn after_canvas_mutated(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(canvas) = self.canvas_session.clone() {
            self.sync_active_tab_canvas(&canvas);
        }
        self.schedule_canvas_auto_save(window, cx);
        cx.notify();
    }

    // ── Inline editing & creation popovers ─────────────────────────────────────

    pub(crate) fn start_canvas_inline_edit_node(
        &mut self,
        node_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.commit_canvas_inline_edit_without_focus_restore(cx);
        self.close_canvas_popovers(cx);
        let Some(node) = self
            .canvas_session
            .as_ref()
            .and_then(|c| c.doc.node(&node_id).cloned())
        else {
            return;
        };
        if self
            .canvas_session
            .as_ref()
            .is_some_and(CanvasSession::is_readonly)
        {
            return;
        }
        if !matches!(node.kind, CanvasNodeKind::File { .. })
            && let Some(canvas) = self.canvas_session.as_mut()
        {
            canvas.select_single_node(node_id.clone());
        }
        match node.kind {
            CanvasNodeKind::Text { text } => {
                let len = text.len();
                let input = cx.new(|cx| {
                    TextareaState::new(window, cx)
                        .soft_wrap(true)
                        .placeholder("输入文本或 Markdown…")
                        .default_value(text)
                });
                input.update(cx, |state, cx| {
                    state.set_selected_range(len..len, cx);
                    state.focus(window, cx);
                });
                let nid = node_id.clone();
                let sub =
                    cx.subscribe_in(&input, window, move |view, entity, event, window, cx| {
                        match event {
                            InputEvent::Change => {
                                let val = entity.read(cx).value().to_string();
                                if let Some(canvas) = view.canvas_session.as_mut()
                                    && canvas.update_node_text(&nid, val)
                                {
                                    view.after_canvas_mutated(window, cx);
                                }
                            }
                            InputEvent::Blur => {
                                view.commit_canvas_inline_edit(window, cx);
                            }
                            _ => {}
                        }
                    });
                self.canvas_ui.inline_edit = Some(CanvasInlineEdit::TextNode {
                    node_id,
                    input,
                    _subs: vec![sub],
                });
            }
            CanvasNodeKind::Group { label, .. } => {
                let initial = label.unwrap_or_default();
                let input = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder("分组名称")
                        .default_value(initial)
                });
                input.update(cx, |state, cx| {
                    state.focus(window, cx);
                });
                let sub = cx.subscribe_in(&input, window, |view, _, event, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                        view.commit_canvas_inline_edit(window, cx);
                    }
                });
                self.canvas_ui.inline_edit = Some(CanvasInlineEdit::GroupLabel {
                    node_id,
                    input,
                    _subs: vec![sub],
                });
            }
            CanvasNodeKind::Link { url } => {
                let input = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder("https://example.com")
                        .default_value(url)
                });
                input.update(cx, |state, cx| {
                    state.focus(window, cx);
                });
                let sub = cx.subscribe_in(&input, window, |view, _, event, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                        view.commit_canvas_inline_edit(window, cx);
                    }
                });
                self.canvas_ui.inline_edit = Some(CanvasInlineEdit::LinkUrl {
                    node_id,
                    input,
                    _subs: vec![sub],
                });
            }
            CanvasNodeKind::File { file, .. } => {
                // Double-clicking a file card opens that vault note directly.
                self.request_open_path(file, None, true, window, cx);
                return;
            }
        }
        cx.notify();
    }

    pub(crate) fn start_canvas_inline_edit_edge(
        &mut self,
        edge_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.commit_canvas_inline_edit_without_focus_restore(cx);
        self.close_canvas_popovers(cx);
        let Some(edge) = self
            .canvas_session
            .as_ref()
            .and_then(|c| c.doc.edge(&edge_id).cloned())
        else {
            return;
        };
        let initial = edge.label.unwrap_or_default();
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("连线标签…")
                .default_value(initial)
        });
        input.update(cx, |state, cx| {
            state.focus(window, cx);
        });
        let sub = cx.subscribe_in(&input, window, |view, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                view.commit_canvas_inline_edit(window, cx);
            }
        });
        self.canvas_ui.inline_edit = Some(CanvasInlineEdit::EdgeLabel {
            edge_id,
            input,
            _subs: vec![sub],
        });
        cx.notify();
    }

    fn sync_canvas_inline_edit_to_doc(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(edit) = self.canvas_ui.inline_edit.as_ref() else {
            return false;
        };
        let mut mutated = false;
        if let Some(canvas) = self.canvas_session.as_mut() {
            match edit {
                CanvasInlineEdit::TextNode { node_id, input, .. } => {
                    let val = input.read(cx).value().to_string();
                    mutated = canvas.update_node_text(node_id, val);
                }
                CanvasInlineEdit::GroupLabel { node_id, input, .. } => {
                    let val = input.read(cx).value().to_string();
                    mutated = canvas.update_group_label(node_id, val);
                }
                CanvasInlineEdit::LinkUrl { node_id, input, .. } => {
                    let val = input.read(cx).value().to_string();
                    mutated = canvas.update_link_url(node_id, val);
                }
                CanvasInlineEdit::EdgeLabel { edge_id, input, .. } => {
                    let val = input.read(cx).value().to_string();
                    mutated = canvas.update_edge_label(edge_id, val);
                }
            }
        }
        mutated
    }

    fn commit_canvas_inline_edit_without_focus_restore(&mut self, cx: &mut Context<Self>) -> bool {
        let mutated = self.sync_canvas_inline_edit_to_doc(cx);
        self.canvas_ui.inline_edit = None;
        mutated
    }

    pub(crate) fn commit_canvas_inline_edit(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let had = self.canvas_ui.inline_edit.is_some();
        let mutated = self.commit_canvas_inline_edit_without_focus_restore(cx);
        if mutated {
            self.after_canvas_mutated(window, cx);
        }
        if had {
            self.restore_focus(window, cx);
            cx.notify();
        }
    }

    pub(crate) fn close_canvas_popovers(&mut self, cx: &mut Context<Self>) {
        if self.canvas_ui.note_picker_open || self.canvas_ui.link_modal_open {
            self.canvas_ui.note_picker_open = false;
            self.canvas_ui.link_modal_open = false;
            cx.notify();
        }
    }

    pub(crate) fn open_canvas_note_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_canvas_inline_edit_without_focus_restore(cx);
        self.canvas_ui.link_modal_open = false;
        self.canvas_ui.note_picker_open = true;
        self.canvas_ui.note_picker_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
        self.refresh_canvas_note_picker(window, cx);
        cx.notify();
    }

    fn refresh_canvas_note_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(vault_id) = self.vault.as_ref().map(|v| v.vault_id) else {
            return;
        };
        let query = self
            .canvas_ui
            .note_picker_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        self.canvas_ui.note_picker_seq = self.canvas_ui.note_picker_seq.wrapping_add(1);
        let seq = self.canvas_ui.note_picker_seq;
        self.canvas_ui.note_picker_loading = true;
        let client = self.service_client.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client
                .quick_open(QuickOpenRequest {
                    vault_id,
                    query,
                    tag_filter: None,
                    limit: Some(24),
                })
                .await;
            let _ = this.update_in(cx, |view, _, cx| {
                if seq != view.canvas_ui.note_picker_seq {
                    return;
                }
                view.canvas_ui.note_picker_loading = false;
                if let Ok(items) = res {
                    view.canvas_ui.note_picker_items = items;
                }
                cx.notify();
            });
        });
        self.canvas_ui._note_picker_task = Some(task);
    }

    fn add_canvas_file_card_from_picker(
        &mut self,
        relative_path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.canvas_ui.note_picker_open = false;
        if let Some(canvas) = self.canvas_session.as_mut() {
            let cx_w = canvas.camera.center_x;
            let cy_w = canvas.camera.center_y;
            canvas.add_file_card(cx_w, cy_w, relative_path);
        }
        self.load_canvas_file_snippets(window, cx);
        self.after_canvas_mutated(window, cx);
        self.restore_focus(window, cx);
    }

    pub(crate) fn open_canvas_link_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_canvas_inline_edit_without_focus_restore(cx);
        self.canvas_ui.note_picker_open = false;
        self.canvas_ui.link_modal_open = true;
        self.canvas_ui.link_modal_input.update(cx, |input, cx| {
            input.set_value("https://", window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    fn confirm_canvas_link_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self
            .canvas_ui
            .link_modal_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        if raw.is_empty() || raw == "https://" || raw == "http://" {
            self.canvas_ui.link_modal_open = false;
            self.restore_focus(window, cx);
            cx.notify();
            return;
        }
        let url = if raw.starts_with("http://") || raw.starts_with("https://") {
            raw
        } else {
            format!("https://{raw}")
        };
        self.canvas_ui.link_modal_open = false;
        if let Some(canvas) = self.canvas_session.as_mut() {
            let cx_w = canvas.camera.center_x;
            let cy_w = canvas.camera.center_y;
            canvas.add_link_card(cx_w, cy_w, url);
        }
        self.after_canvas_mutated(window, cx);
        self.restore_focus(window, cx);
    }

    pub(crate) fn handle_canvas_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.canvas_session.is_none()
            || self.graph_open
            || self.active_overlay.is_some()
            || self.canvas_ui.has_modal_or_edit()
        {
            return;
        }
        let key = event.keystroke.key.as_str();
        let ctrl = event.keystroke.modifiers.control;
        let shift = event.keystroke.modifiers.shift;
        let shortcuts_enabled = self.user_config.shortcuts.enabled;

        let mut handled = false;
        let mut mutated = false;

        if shortcuts_enabled && ctrl && key.eq_ignore_ascii_case("z") && !shift {
            if let Some(canvas) = self.canvas_session.as_mut() {
                mutated = canvas.undo();
                handled = true;
            }
        } else if shortcuts_enabled
            && ((ctrl && key.eq_ignore_ascii_case("y"))
                || (ctrl && shift && key.eq_ignore_ascii_case("z")))
        {
            if let Some(canvas) = self.canvas_session.as_mut() {
                mutated = canvas.redo();
                handled = true;
            }
        } else if shortcuts_enabled && ctrl && key.eq_ignore_ascii_case("d") {
            if let Some(canvas) = self.canvas_session.as_mut() {
                mutated = canvas.duplicate_selection();
                handled = true;
            }
        } else if shortcuts_enabled && ctrl && key.eq_ignore_ascii_case("a") {
            if let Some(canvas) = self.canvas_session.as_mut() {
                canvas.select_all();
                handled = true;
            }
        } else if shortcuts_enabled && ctrl && key == "0" {
            if let Some(canvas) = self.canvas_session.as_mut() {
                canvas.camera.zoom = 1.0;
                handled = true;
            }
        } else if shortcuts_enabled && (ctrl || shift) && key == "1" {
            let (vw, vh) = self.canvas_ui.viewport_size();
            if let Some(canvas) = self.canvas_session.as_mut() {
                canvas.fit_to_content(vw, vh);
                handled = true;
            }
        } else if matches!(key, "delete" | "backspace") {
            if let Some(canvas) = self.canvas_session.as_mut()
                && !canvas.is_readonly()
            {
                mutated = canvas.delete_selection();
                handled = true;
            }
        } else if key == "enter" {
            if let Some(id) = self
                .canvas_session
                .as_ref()
                .and_then(|c| c.single_selected_node_id().map(str::to_string))
            {
                self.start_canvas_inline_edit_node(id, window, cx);
                cx.stop_propagation();
                return;
            } else if let Some(eid) = self
                .canvas_session
                .as_ref()
                .and_then(|c| c.selected_edge.clone())
            {
                self.start_canvas_inline_edit_edge(eid, window, cx);
                cx.stop_propagation();
                return;
            }
        }

        if mutated {
            self.after_canvas_mutated(window, cx);
        } else if handled {
            cx.notify();
        }
        if handled {
            cx.stop_propagation();
        }
    }

    // ── Main workspace renderer ────────────────────────────────────────────────

    pub(crate) fn render_canvas_workspace(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = self.palette;
        let Some(canvas_state) = self.canvas_session.as_mut() else {
            return div().into_any_element();
        };

        let (vw, vh) = self.canvas_ui.viewport_size();
        if canvas_state.needs_initial_fit && vw > 40.0 && vh > 40.0 {
            canvas_state.fit_to_content(vw, vh);
        }

        let cursor = match &canvas_state.drag {
            CanvasDragMode::Pan { .. } => CursorStyle::ClosedHand,
            CanvasDragMode::MoveNodes { .. } => CursorStyle::ClosedHand,
            CanvasDragMode::ResizeNode { handle, .. } => handle_cursor(*handle),
            CanvasDragMode::ConnectEdge { .. } | CanvasDragMode::ReconnectEdge { .. } => {
                CursorStyle::Crosshair
            }
            CanvasDragMode::Marquee { .. } => CursorStyle::Crosshair,
            CanvasDragMode::None => {
                if let Some(h) = canvas_state.hovered_handle {
                    handle_cursor(h)
                } else if canvas_state.hovered_port.is_some()
                    || canvas_state.hovered_edge_endpoint.is_some()
                {
                    CursorStyle::Crosshair
                } else if canvas_state.hovered_node.is_some() || canvas_state.hovered_edge.is_some()
                {
                    CursorStyle::PointingHand
                } else {
                    CursorStyle::OpenHand
                }
            }
        };

        let editing_node_id = self
            .canvas_ui
            .inline_edit
            .as_ref()
            .and_then(CanvasInlineEdit::editing_node_id)
            .map(str::to_string);

        let snapshot = CanvasPaintSnapshot {
            doc: canvas_state.doc.clone(),
            camera: canvas_state.camera,
            grid_step: canvas_state.grid_step,
            selected_nodes: canvas_state.selected_nodes.clone(),
            selected_edge: canvas_state.selected_edge.clone(),
            hovered_node: canvas_state.hovered_node.clone(),
            hovered_port: canvas_state.hovered_port.clone(),
            hovered_edge: canvas_state.hovered_edge.clone(),
            hovered_edge_endpoint: canvas_state.hovered_edge_endpoint.clone(),
            drag: canvas_state.drag.clone(),
            file_snippets: canvas_state.file_snippets.clone(),
            editing_node_id,
            palette: p,
        };

        let title = strip_canvas_ext(
            canvas_state
                .relative_path
                .rsplit('/')
                .next()
                .unwrap_or(&canvas_state.relative_path),
        )
        .to_string();
        let node_count = canvas_state.doc.nodes.len();
        let edge_count = canvas_state.doc.edges.len();
        let zoom_pct = (canvas_state.camera.zoom * 100.0).round() as i32;
        let can_undo = canvas_state.can_undo();
        let can_redo = canvas_state.can_redo();
        let snap_on = canvas_state.snap_to_grid;
        let dirty = canvas_state.dirty;
        let is_saving = matches!(canvas_state.save_state, SaveState::Saving);
        let is_readonly = canvas_state.is_readonly();
        let has_external_notice = canvas_state.external_notice.is_some();

        let bounds_cell = self.canvas_ui.bounds.clone();
        let selection_bar = self.render_canvas_selection_bar(vw, vh, cx);
        let inline_editor = self.render_canvas_inline_editor(vw, vh, cx);
        let popover = self.render_canvas_creation_popover(cx);
        let bottom_dock = self.render_canvas_bottom_dock(is_readonly, cx);

        div()
            .id("weftleaf-canvas-surface")
            .relative()
            .flex_1()
            .size_full()
            .overflow_hidden()
            .bg(p.panel_bg)
            .cursor(cursor)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, event: &MouseDownEvent, window, cx| {
                    if view.canvas_ui.note_picker_open || view.canvas_ui.link_modal_open {
                        view.close_canvas_popovers(cx);
                    }
                    if view.canvas_ui.inline_edit.is_some() {
                        view.commit_canvas_inline_edit(window, cx);
                    }
                    let (sx, sy) = view.canvas_ui.local_coords(event.position);
                    let (vw, vh) = view.canvas_ui.viewport_size();
                    let now = Instant::now();
                    let is_double = event.click_count == 2
                        || view.canvas_ui.last_click.is_some_and(|(t, lx, ly)| {
                            now.duration_since(t).as_millis() <= DOUBLE_CLICK_MAX_MS
                                && (sx - lx).hypot(sy - ly) <= DOUBLE_CLICK_MAX_DIST
                        });
                    if is_double {
                        view.canvas_ui.last_click = None;
                        let hit = view
                            .canvas_session
                            .as_ref()
                            .map(|c| c.hit_test(sx, sy, vw, vh))
                            .unwrap_or(CanvasHit::Background);
                        match hit {
                            CanvasHit::Background => {
                                if let Some(canvas) = view.canvas_session.as_mut()
                                    && !canvas.is_readonly()
                                {
                                    let (wx, wy) = canvas.camera.screen_to_world(sx, sy, vw, vh);
                                    let new_id = canvas.add_text_card(wx, wy);
                                    view.after_canvas_mutated(window, cx);
                                    view.start_canvas_inline_edit_node(new_id, window, cx);
                                    // Prevent `weftleaf-root`'s `track_focus` mouse-down bubble
                                    // listener from stealing focus back from the new inline editor.
                                    window.prevent_default();
                                    cx.stop_propagation();
                                }
                            }
                            CanvasHit::Node(node_id) => {
                                view.start_canvas_inline_edit_node(node_id, window, cx);
                                window.prevent_default();
                                cx.stop_propagation();
                            }
                            CanvasHit::Edge(edge_id) => {
                                view.start_canvas_inline_edit_edge(edge_id, window, cx);
                                window.prevent_default();
                                cx.stop_propagation();
                            }
                            CanvasHit::ResizeHandle(_, _)
                            | CanvasHit::EdgeEndpoint(_, _)
                            | CanvasHit::Port(_, _) => {}
                        }
                        return;
                    }
                    view.canvas_ui.last_click = Some((now, sx, sy));
                    if let Some(canvas) = view.canvas_session.as_mut() {
                        canvas.on_left_mouse_down(
                            sx,
                            sy,
                            vw,
                            vh,
                            event.modifiers.shift,
                            false,
                        );
                    }
                    view.restore_focus(window, cx);
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(|view, event: &MouseDownEvent, window, cx| {
                    if view.canvas_ui.inline_edit.is_some() {
                        view.commit_canvas_inline_edit(window, cx);
                    }
                    let (sx, sy) = view.canvas_ui.local_coords(event.position);
                    if let Some(canvas) = view.canvas_session.as_mut() {
                        canvas.on_middle_mouse_down(sx, sy);
                    }
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(|view, event: &MouseMoveEvent, _, cx| {
                let (sx, sy) = view.canvas_ui.local_coords(event.position);
                let (vw, vh) = view.canvas_ui.viewport_size();
                if let Some(canvas) = view.canvas_session.as_mut()
                    && canvas.on_mouse_move(sx, sy, vw, vh)
                {
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|view, _: &MouseUpEvent, window, cx| {
                    let mutated = view
                        .canvas_session
                        .as_mut()
                        .is_some_and(CanvasSession::on_mouse_up);
                    if mutated {
                        view.after_canvas_mutated(window, cx);
                    } else {
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Middle,
                cx.listener(|view, _: &MouseUpEvent, _, cx| {
                    if let Some(canvas) = view.canvas_session.as_mut() {
                        canvas.on_mouse_up();
                    }
                    cx.notify();
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|view, _: &MouseUpEvent, window, cx| {
                    let mutated = view
                        .canvas_session
                        .as_mut()
                        .is_some_and(CanvasSession::on_mouse_up);
                    if mutated {
                        view.after_canvas_mutated(window, cx);
                    } else {
                        cx.notify();
                    }
                }),
            )
            .on_scroll(cx.listener(|view, event: &ScrollEvent, _, cx| {
                if view.canvas_ui.has_modal_or_edit() {
                    return;
                }
                let factor = match event.delta {
                    ScrollDelta::Lines(delta) => 1.12_f64.powf(delta.y as f64),
                    ScrollDelta::Pixels(delta) => {
                        let dy: f32 = delta.y.into();
                        (1.0 + (dy as f64) * 0.0025).clamp(0.75, 1.35)
                    }
                };
                let (sx, sy) = view.canvas_ui.local_coords(event.position);
                let (vw, vh) = view.canvas_ui.viewport_size();
                if let Some(canvas) = view.canvas_session.as_mut() {
                    canvas.camera.zoom_at_screen_point(factor, sx, sy, vw, vh);
                    canvas.needs_initial_fit = false;
                }
                cx.notify();
            }))
            .child(
                canvas(
                    move |bounds, _, _| {
                        bounds_cell.set(bounds);
                    },
                    move |bounds, _, window, cx| {
                        paint_canvas_scene(bounds, &snapshot, window, cx);
                    },
                )
                .size_full(),
            )
            // Empty canvas subtle onboarding hint (disappears as soon as a node is added).
            .when(node_count == 0 && !self.canvas_ui.has_modal_or_edit(), |el| {
                el.child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap(px(6.0))
                                .px(px(20.0))
                                .py(px(14.0))
                                .rounded(radius::LG)
                                .bg(p.surface.opacity(0.72))
                                .border_1()
                                .border_color(p.border_subtle)
                                .child(
                                    sized_icon(WeftleafIcon::LayoutDashboard, 26.0)
                                        .text_color(p.text_secondary.opacity(0.75)),
                                )
                                .child(
                                    div()
                                        .text_size(ui_rem(13.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(p.text_secondary)
                                        .child("空白无限白板"),
                                )
                                .child(
                                    div()
                                        .text_size(ui_rem(11.5))
                                        .text_color(p.text_secondary.opacity(0.75))
                                        .child("双击画布新建卡片 · 滚轮缩放 · 拖拽画布平移 · Shift+拖拽框选"),
                                ),
                        ),
                )
            })
            // Top floating bar row (keeps left status pill and right zoom/snap controls
            // from overlapping each other in narrow windowed or split-pane layouts)
            .child(
                div()
                    .absolute()
                    .left(px(14.0))
                    .right(px(14.0))
                    .top(px(12.0))
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_start()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .id("canvas-top-left-bar")
                            .flex()
                            .flex_row()
                            .items_center()
                            .min_w_0()
                            .max_w_full()
                            .overflow_hidden()
                            .gap(px(8.0))
                            .px(px(10.0))
                            .py(px(5.0))
                            .rounded(radius::MD)
                            .bg(p.surface.opacity(0.94))
                            .border_1()
                            .border_color(p.border)
                            .shadow(elevation::hovering(&p))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_mouse_move(|_, _, cx| cx.stop_propagation())
                            .child(
                                div()
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .child(
                                        sized_icon(WeftleafIcon::LayoutDashboard, 15.0)
                                            .text_color(p.accent),
                                    ),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(ui_rem(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.text_primary)
                                    .child(title),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .whitespace_nowrap()
                                    .text_size(ui_rem(11.0))
                                    .text_color(p.text_secondary.opacity(0.75))
                                    .child(format!("{node_count} 节点 · {edge_count} 连线")),
                            )
                            .when(is_saving, |el| {
                                el.child(
                                    div()
                                        .flex_none()
                                        .whitespace_nowrap()
                                        .text_size(ui_rem(11.0))
                                        .text_color(p.accent)
                                        .child("保存中…"),
                                )
                            })
                            .when(!is_saving && dirty, |el| {
                                el.child(
                                    div()
                                        .flex_none()
                                        .size(px(6.0))
                                        .rounded_full()
                                        .bg(p.status_warn),
                                )
                            })
                            .when(has_external_notice, |el| {
                                el.child(
                                    div()
                                        .flex_none()
                                        .whitespace_nowrap()
                                        .text_size(ui_rem(11.0))
                                        .text_color(p.status_warn)
                                        .child("磁盘已变更"),
                                )
                            }),
                    )
                    // Top-right Obsidian-style zoom, snap & undo/redo controls
                    .child(
                        div()
                            .id("canvas-top-right-bar")
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .flex_none()
                            .max_w_full()
                            .items_center()
                            .gap(px(2.0))
                            .px(px(6.0))
                            .py(px(4.0))
                            .rounded(radius::MD)
                            .bg(p.surface.opacity(0.94))
                            .border_1()
                            .border_color(p.border)
                            .shadow(elevation::hovering(&p))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_mouse_move(|_, _, cx| cx.stop_propagation())
                    .child(
                        compact_icon_button("canvas-undo", WeftleafIcon::RotateCcw, "撤销 (Ctrl+Z)")
                            .disabled(!can_undo || is_readonly)
                            .on_click(cx.listener(|view, _, window, cx| {
                                if let Some(canvas) = view.canvas_session.as_mut()
                                    && canvas.undo()
                                {
                                    view.after_canvas_mutated(window, cx);
                                }
                            })),
                    )
                    .child(
                        compact_icon_button("canvas-redo", WeftleafIcon::RotateCw, "重做 (Ctrl+Y)")
                            .disabled(!can_redo || is_readonly)
                            .on_click(cx.listener(|view, _, window, cx| {
                                if let Some(canvas) = view.canvas_session.as_mut()
                                    && canvas.redo()
                                {
                                    view.after_canvas_mutated(window, cx);
                                }
                            })),
                    )
                    .child(div().w(px(1.0)).h(px(16.0)).mx(px(3.0)).bg(p.border))
                    .child(
                        Button::new("canvas-snap-toggle")
                            .ghost()
                            .compact()
                            .h(px(26.0))
                            .px(px(6.0))
                            .selected(snap_on)
                            .tooltip("网格吸附开关 (20px)")
                            .child(
                                div()
                                    .text_size(ui_rem(11.5))
                                    .text_color(if snap_on {
                                        p.accent
                                    } else {
                                        p.text_secondary
                                    })
                                    .child("网格"),
                            )
                            .on_click(cx.listener(|view, _, _, cx| {
                                if let Some(canvas) = view.canvas_session.as_mut() {
                                    canvas.snap_to_grid = !canvas.snap_to_grid;
                                }
                                cx.notify();
                            })),
                    )
                    .child(div().w(px(1.0)).h(px(16.0)).mx(px(3.0)).bg(p.border))
                    .child(
                        compact_icon_button("canvas-zoom-out", WeftleafIcon::ZoomOut, "缩小")
                            .on_click(cx.listener(|view, _, _, cx| {
                                let (vw, vh) = view.canvas_ui.viewport_size();
                                if let Some(canvas) = view.canvas_session.as_mut() {
                                    canvas
                                        .camera
                                        .zoom_at_screen_point(0.82, vw * 0.5, vh * 0.5, vw, vh);
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("canvas-zoom-reset")
                            .ghost()
                            .compact()
                            .h(px(26.0))
                            .px(px(6.0))
                            .tooltip("重置缩放为 100% (Ctrl+0)")
                            .child(
                                div()
                                    .min_w(px(38.0))
                                    .text_center()
                                    .text_size(ui_rem(11.5))
                                    .text_color(p.text_secondary)
                                    .child(format!("{zoom_pct}%")),
                            )
                            .on_click(cx.listener(|view, _, _, cx| {
                                if let Some(canvas) = view.canvas_session.as_mut() {
                                    canvas.camera.zoom = 1.0;
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        compact_icon_button("canvas-zoom-in", WeftleafIcon::ZoomIn, "放大")
                            .on_click(cx.listener(|view, _, _, cx| {
                                let (vw, vh) = view.canvas_ui.viewport_size();
                                if let Some(canvas) = view.canvas_session.as_mut() {
                                    canvas
                                        .camera
                                        .zoom_at_screen_point(1.22, vw * 0.5, vh * 0.5, vw, vh);
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        compact_icon_button(
                            "canvas-zoom-fit",
                            WeftleafIcon::Maximize,
                            "自适应全部内容 (Shift+1)",
                        )
                        .on_click(cx.listener(|view, _, _, cx| {
                            let (vw, vh) = view.canvas_ui.viewport_size();
                            if let Some(canvas) = view.canvas_session.as_mut() {
                                canvas.fit_to_content(vw, vh);
                            }
                            cx.notify();
                        })),
                    ),
                    ),
            )
            .when_some(selection_bar, |el, bar| el.child(bar))
            .when_some(inline_editor, |el, ed| el.child(ed))
            .when_some(popover, |el, pop| el.child(pop))
            .child(bottom_dock)
            .into_any_element()
    }

    fn render_canvas_bottom_dock(&self, is_readonly: bool, cx: &mut Context<Self>) -> AnyElement {
        let p = self.palette;
        div()
            .id("canvas-bottom-dock")
            .absolute()
            .bottom(px(16.0))
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .px(px(14.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .max_w_full()
                    .items_center()
                    .justify_center()
                    .gap(px(4.0))
                    .px(px(8.0))
                    .py(px(5.0))
                    .rounded(radius::LG)
                    .bg(p.surface.opacity(0.96))
                    .border_1()
                    .border_color(p.border)
                    .shadow(elevation::floating(&p))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_move(|_, _, cx| cx.stop_propagation())
                    .child(
                        Button::new("canvas-add-text")
                            .ghost()
                            .compact()
                            .h(px(30.0))
                            .px(px(10.0))
                            .disabled(is_readonly)
                            .tooltip("添加空白文本卡片（或双击画布）")
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.0))
                                    .text_size(ui_rem(12.0))
                                    .child(sized_icon(WeftleafIcon::SquarePen, 15.0))
                                    .child("卡片"),
                            )
                            .on_click(cx.listener(|view, _, window, cx| {
                                let new_id = view.canvas_session.as_mut().map(|c| {
                                    let x = c.camera.center_x;
                                    let y = c.camera.center_y;
                                    c.add_text_card(x, y)
                                });
                                if let Some(id) = new_id {
                                    view.after_canvas_mutated(window, cx);
                                    view.start_canvas_inline_edit_node(id, window, cx);
                                }
                            })),
                    )
                    .child(
                        Button::new("canvas-add-note")
                            .ghost()
                            .compact()
                            .h(px(30.0))
                            .px(px(10.0))
                            .disabled(is_readonly)
                            .selected(self.canvas_ui.note_picker_open)
                            .tooltip("从当前笔记库插入笔记卡片")
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.0))
                                    .text_size(ui_rem(12.0))
                                    .child(sized_icon(WeftleafIcon::FileText, 15.0))
                                    .child("笔记"),
                            )
                            .on_click(cx.listener(|view, _, window, cx| {
                                if view.canvas_ui.note_picker_open {
                                    view.close_canvas_popovers(cx);
                                } else {
                                    view.open_canvas_note_picker(window, cx);
                                }
                            })),
                    )
                    .child(
                        Button::new("canvas-add-link")
                            .ghost()
                            .compact()
                            .h(px(30.0))
                            .px(px(10.0))
                            .disabled(is_readonly)
                            .selected(self.canvas_ui.link_modal_open)
                            .tooltip("添加网页链接卡片")
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.0))
                                    .text_size(ui_rem(12.0))
                                    .child(sized_icon(WeftleafIcon::ExternalLink, 15.0))
                                    .child("链接"),
                            )
                            .on_click(cx.listener(|view, _, window, cx| {
                                if view.canvas_ui.link_modal_open {
                                    view.close_canvas_popovers(cx);
                                } else {
                                    view.open_canvas_link_modal(window, cx);
                                }
                            })),
                    )
                    .child(
                        Button::new("canvas-add-group")
                            .ghost()
                            .compact()
                            .h(px(30.0))
                            .px(px(10.0))
                            .disabled(is_readonly)
                            .tooltip("添加分组框（选中多个节点时自动框住它们）")
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.0))
                                    .text_size(ui_rem(12.0))
                                    .child(sized_icon(WeftleafIcon::LayoutDashboard, 15.0))
                                    .child("分组"),
                            )
                            .on_click(cx.listener(|view, _, window, cx| {
                                if let Some(canvas) = view.canvas_session.as_mut() {
                                    let x = canvas.camera.center_x;
                                    let y = canvas.camera.center_y;
                                    canvas.add_group(x, y);
                                    view.after_canvas_mutated(window, cx);
                                }
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_canvas_selection_bar(
        &self,
        vw: f32,
        vh: f32,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.canvas_ui.inline_edit.is_some() {
            return None;
        }
        let canvas = self.canvas_session.as_ref()?;
        if canvas.is_dragging() {
            return None;
        }
        let (left, top, right, _bottom) = canvas.selection_screen_bounds(vw, vh)?;
        let p = self.palette;
        let is_readonly = canvas.is_readonly();
        let has_nodes = !canvas.selected_nodes.is_empty();
        let single_node = canvas
            .single_selected_node_id()
            .and_then(|id| canvas.doc.node(id))
            .cloned();
        let selected_edge = canvas
            .selected_edge
            .as_ref()
            .and_then(|id| canvas.doc.edge(id))
            .cloned();

        let active_color = single_node
            .as_ref()
            .and_then(|n| n.color.clone())
            .or_else(|| selected_edge.as_ref().and_then(|e| e.color.clone()));

        let bar_w = 340.0_f32;
        let cx_pos =
            ((left + right) * 0.5 - bar_w * 0.5).clamp(14.0, (vw - bar_w - 14.0).max(14.0));
        let top_pos = (top - 48.0).clamp(56.0, (vh - 110.0).max(56.0));

        let mut bar = div()
            .id("canvas-selection-bar")
            .absolute()
            .left(px(cx_pos))
            .top(px(top_pos))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(4.0))
            .px(px(8.0))
            .py(px(4.0))
            .rounded(radius::MD)
            .bg(p.surface.opacity(0.96))
            .border_1()
            .border_color(p.border)
            .shadow(elevation::floating(&p))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_move(|_, _, cx| cx.stop_propagation());

        // Color swatches: Default + 6 Obsidian presets ("1".."6")
        if !is_readonly {
            let is_default = active_color.is_none();
            bar = bar.child(
                div()
                    .id("canvas-color-none")
                    .size(px(16.0))
                    .rounded_full()
                    .cursor_pointer()
                    .bg(p.canvas)
                    .border_1()
                    .border_color(if is_default { p.accent } else { p.border })
                    .on_click(cx.listener(|view, _, window, cx| {
                        if let Some(c) = view.canvas_session.as_mut()
                            && c.set_selection_color(None)
                        {
                            view.after_canvas_mutated(window, cx);
                        }
                    })),
            );
            for preset in CanvasColorPreset::ALL {
                let code = preset.as_code().to_string();
                let is_sel = active_color.as_deref() == Some(preset.as_code());
                let swatch = preset_swatch_color(*preset, p.is_dark);
                bar = bar.child(
                    div()
                        .id(("canvas-color", preset.as_code().as_bytes()[0] as u64))
                        .size(px(16.0))
                        .rounded_full()
                        .cursor_pointer()
                        .bg(swatch)
                        .border_2()
                        .border_color(if is_sel {
                            p.text_primary
                        } else {
                            transparent_black()
                        })
                        .on_click(cx.listener(move |view, _, window, cx| {
                            if let Some(c) = view.canvas_session.as_mut()
                                && c.set_selection_color(Some(code.clone()))
                            {
                                view.after_canvas_mutated(window, cx);
                            }
                        })),
                );
            }
            bar = bar.child(div().w(px(1.0)).h(px(16.0)).mx(px(3.0)).bg(p.border));
        }

        // Single-node specific actions
        if let Some(node) = single_node {
            let node_id = node.id.clone();
            match node.kind {
                CanvasNodeKind::Text { .. }
                | CanvasNodeKind::Group { .. }
                | CanvasNodeKind::Link { .. } => {
                    let is_link_url = match &node.kind {
                        CanvasNodeKind::Link { url } if is_safe_web_url(url) => Some(url.clone()),
                        _ => None,
                    };
                    if !is_readonly {
                        bar = bar.child(
                            compact_icon_button(
                                "canvas-sel-edit",
                                WeftleafIcon::PenLine,
                                "编辑内容 (Enter)",
                            )
                            .on_click(cx.listener(
                                move |view, _, window, cx| {
                                    view.start_canvas_inline_edit_node(node_id.clone(), window, cx);
                                },
                            )),
                        );
                    }
                    if let Some(url) = is_link_url {
                        bar = bar.child(
                            compact_icon_button(
                                "canvas-sel-open-url",
                                WeftleafIcon::ExternalLink,
                                "在浏览器打开链接",
                            )
                            .on_click(move |_, _, cx| {
                                cx.open_url(&url);
                            }),
                        );
                    }
                }
                CanvasNodeKind::File { file, .. } => {
                    bar = bar.child(
                        Button::new("canvas-sel-open-note")
                            .ghost()
                            .compact()
                            .h(px(26.0))
                            .px(px(8.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(4.0))
                                    .text_size(ui_rem(11.5))
                                    .child(sized_icon(WeftleafIcon::ExternalLink, 14.0))
                                    .child("打开笔记"),
                            )
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.request_open_path(file.clone(), None, true, window, cx);
                            })),
                    );
                }
            }
        }

        // Edge-specific actions
        if let Some(edge) = selected_edge {
            let eid = edge.id.clone();
            if !is_readonly {
                bar = bar
                    .child(
                        compact_icon_button(
                            "canvas-edge-label",
                            WeftleafIcon::PenLine,
                            "编辑连线标签 (Enter)",
                        )
                        .on_click(cx.listener(
                            move |view, _, window, cx| {
                                view.start_canvas_inline_edit_edge(eid.clone(), window, cx);
                            },
                        )),
                    )
                    .child(
                        Button::new("canvas-edge-arrows")
                            .ghost()
                            .compact()
                            .h(px(26.0))
                            .px(px(6.0))
                            .tooltip("切换箭头方向")
                            .child(div().text_size(ui_rem(11.5)).child(
                                match (edge.effective_from_end(), edge.effective_to_end()) {
                                    (EdgeEnd::None, EdgeEnd::Arrow) => "→",
                                    (EdgeEnd::Arrow, EdgeEnd::Arrow) => "↔",
                                    (EdgeEnd::None, EdgeEnd::None) => "—",
                                    (EdgeEnd::Arrow, EdgeEnd::None) => "←",
                                },
                            ))
                            .on_click(cx.listener(|view, _, window, cx| {
                                if let Some(c) = view.canvas_session.as_mut()
                                    && c.cycle_selected_edge_arrows()
                                {
                                    view.after_canvas_mutated(window, cx);
                                }
                            })),
                    );
            }
        }

        // Common node/edge actions
        if !is_readonly {
            if has_nodes {
                bar = bar
                    .child(
                        compact_icon_button(
                            "canvas-sel-front",
                            WeftleafIcon::ChevronsUpDown,
                            "置于顶层",
                        )
                        .on_click(cx.listener(|view, _, window, cx| {
                            if let Some(c) = view.canvas_session.as_mut()
                                && c.bring_selection_to_front()
                            {
                                view.after_canvas_mutated(window, cx);
                            }
                        })),
                    )
                    .child(
                        compact_icon_button(
                            "canvas-sel-back",
                            WeftleafIcon::ChevronsDownUp,
                            "置于底层",
                        )
                        .on_click(cx.listener(|view, _, window, cx| {
                            if let Some(c) = view.canvas_session.as_mut()
                                && c.send_selection_to_back()
                            {
                                view.after_canvas_mutated(window, cx);
                            }
                        })),
                    )
                    .child(
                        compact_icon_button(
                            "canvas-sel-dup",
                            WeftleafIcon::Copy,
                            "复制节点 (Ctrl+D)",
                        )
                        .on_click(cx.listener(|view, _, window, cx| {
                            if let Some(c) = view.canvas_session.as_mut()
                                && c.duplicate_selection()
                            {
                                view.after_canvas_mutated(window, cx);
                            }
                        })),
                    );
            }
            bar = bar.child(
                compact_icon_button("canvas-sel-del", WeftleafIcon::Trash2, "删除 (Delete)")
                    .text_color(p.status_err)
                    .on_click(cx.listener(|view, _, window, cx| {
                        if let Some(c) = view.canvas_session.as_mut()
                            && c.delete_selection()
                        {
                            view.after_canvas_mutated(window, cx);
                        }
                    })),
            );
        }

        Some(bar.into_any_element())
    }

    fn render_canvas_inline_editor(
        &self,
        vw: f32,
        vh: f32,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let edit = self.canvas_ui.inline_edit.as_ref()?;
        let canvas = self.canvas_session.as_ref()?;
        let p = self.palette;

        match edit {
            CanvasInlineEdit::TextNode { node_id, input, .. } => {
                let node = canvas.doc.node(node_id)?;
                let (x1, y1) = canvas.camera.world_to_screen(node.x, node.y, vw, vh);
                let (x2, y2) = canvas.camera.world_to_screen(
                    node.x + node.width,
                    node.y + node.height,
                    vw,
                    vh,
                );
                let w = (x2 - x1).clamp(240.0, (vw - 32.0).max(240.0));
                let h = (y2 - y1).clamp(150.0, (vh - 96.0).max(150.0));
                let left = x1.clamp(16.0, (vw - w - 16.0).max(16.0));
                let top = y1.clamp(52.0, (vh - h - 72.0).max(52.0));

                Some(
                    div()
                        .id("canvas-inline-text-editor")
                        .absolute()
                        .left(px(left))
                        .top(px(top))
                        .w(px(w))
                        .h(px(h))
                        .flex()
                        .flex_col()
                        .rounded(radius::MD)
                        .bg(p.surface)
                        .border_2()
                        .border_color(p.accent)
                        .shadow(elevation::floating(&p))
                        .overflow_hidden()
                        .on_mouse_down(MouseButton::Left, |_, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                        })
                        .on_mouse_move(|_, _, cx| cx.stop_propagation())
                        .on_scroll(|_, _, cx| cx.stop_propagation())
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .px(px(10.0))
                                .py(px(4.0))
                                .bg(p.canvas)
                                .border_b_1()
                                .border_color(p.border_subtle)
                                .child(
                                    div()
                                        .text_size(ui_rem(11.0))
                                        .text_color(p.text_secondary)
                                        .child("编辑文本卡片 · Esc 完成"),
                                )
                                .child(
                                    Button::new("canvas-edit-done")
                                        .ghost()
                                        .compact()
                                        .h(px(20.0))
                                        .px(px(6.0))
                                        .child(div().text_size(ui_rem(11.0)).child("完成"))
                                        .on_click(cx.listener(|view, _, window, cx| {
                                            view.commit_canvas_inline_edit(window, cx);
                                        })),
                                ),
                        )
                        .child(
                            div().flex_1().min_h_0().p(px(8.0)).child(
                                Textarea::new(input)
                                    .appearance(false)
                                    .bordered(false)
                                    .size_full()
                                    .text_size(px(13.5))
                                    .line_height(relative(1.5))
                                    .text_color(p.text_primary),
                            ),
                        )
                        .into_any_element(),
                )
            }
            CanvasInlineEdit::GroupLabel { node_id, input, .. } => {
                let node = canvas.doc.node(node_id)?;
                let (x1, y1) = canvas.camera.world_to_screen(node.x, node.y, vw, vh);
                let left = x1.clamp(16.0, (vw - 260.0).max(16.0));
                let top = (y1 - 40.0).clamp(52.0, (vh - 80.0).max(52.0));
                Some(self.render_compact_canvas_input_box(
                    "canvas-group-label-editor",
                    "分组名称",
                    left,
                    top,
                    input,
                    cx,
                ))
            }
            CanvasInlineEdit::LinkUrl { node_id, input, .. } => {
                let node = canvas.doc.node(node_id)?;
                let (x1, y1) = canvas.camera.world_to_screen(node.x, node.y, vw, vh);
                let left = x1.clamp(16.0, (vw - 320.0).max(16.0));
                let top = y1.clamp(52.0, (vh - 90.0).max(52.0));
                Some(self.render_compact_canvas_input_box(
                    "canvas-link-url-editor",
                    "链接 URL",
                    left,
                    top,
                    input,
                    cx,
                ))
            }
            CanvasInlineEdit::EdgeLabel { edge_id, input, .. } => {
                let edge = canvas.doc.edge(edge_id)?;
                let (p0, c1, c2, p3) = resolve_edge_bezier(&canvas.doc, edge)?;
                let mid = eval_cubic_bezier(p0, c1, c2, p3, 0.5);
                let (mx, my) = canvas.camera.world_to_screen(mid.0, mid.1, vw, vh);
                let left = (mx - 120.0).clamp(16.0, (vw - 260.0).max(16.0));
                let top = (my - 26.0).clamp(52.0, (vh - 80.0).max(52.0));
                Some(self.render_compact_canvas_input_box(
                    "canvas-edge-label-editor",
                    "连线标签",
                    left,
                    top,
                    input,
                    cx,
                ))
            }
        }
    }

    fn render_compact_canvas_input_box(
        &self,
        id: &'static str,
        label: &'static str,
        left: f32,
        top: f32,
        input: &Entity<InputState>,
        _cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = self.palette;
        div()
            .id(id)
            .absolute()
            .left(px(left))
            .top(px(top))
            .w(px(260.0))
            .p(px(8.0))
            .flex()
            .flex_col()
            .gap(px(6.0))
            .rounded(radius::MD)
            .bg(p.surface)
            .border_1()
            .border_color(p.accent)
            .shadow(elevation::floating(&p))
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .on_mouse_move(|_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(ui_rem(11.0))
                            .text_color(p.text_secondary)
                            .child(label),
                    )
                    .child(
                        div()
                            .text_size(ui_rem(10.5))
                            .text_color(p.text_secondary.opacity(0.75))
                            .child("Enter 确认"),
                    ),
            )
            .child(Input::new(input).small())
            .into_any_element()
    }

    fn render_canvas_creation_popover(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let p = self.palette;
        if self.canvas_ui.note_picker_open {
            let items = self.canvas_ui.note_picker_items.clone();
            let loading = self.canvas_ui.note_picker_loading;
            let mut list = div().flex().flex_col();
            if loading && items.is_empty() {
                list = list.child(
                    div()
                        .px(px(10.0))
                        .py(px(12.0))
                        .text_size(ui_rem(12.0))
                        .text_color(p.text_secondary.opacity(0.75))
                        .child("正在搜索笔记…"),
                );
            } else if items.is_empty() {
                list = list.child(
                    div()
                        .px(px(10.0))
                        .py(px(12.0))
                        .text_size(ui_rem(12.0))
                        .text_color(p.text_secondary.opacity(0.75))
                        .child("没有匹配的笔记"),
                );
            } else {
                for (ix, item) in items.into_iter().enumerate() {
                    let rel = item.relative_path.clone();
                    let name = if item.title.trim().is_empty() {
                        let fname = rel.rsplit('/').next().unwrap_or(&rel);
                        display_note_name(fname).to_string()
                    } else {
                        item.title.clone()
                    };
                    list = list.child(
                        div()
                            .id(("canvas-pick-note", ix))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .px(px(10.0))
                            .py(px(6.0))
                            .rounded(radius::SM)
                            .cursor_pointer()
                            .hover(|s| s.bg(p.hover_bg))
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.add_canvas_file_card_from_picker(rel.clone(), window, cx);
                            }))
                            .child(sized_icon(WeftleafIcon::FileText, 14.0).text_color(p.icon))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .text_size(ui_rem(12.5))
                                            .text_color(p.text_primary)
                                            .truncate()
                                            .child(name),
                                    )
                                    .child(
                                        div()
                                            .text_size(ui_rem(10.5))
                                            .text_color(p.text_secondary.opacity(0.75))
                                            .truncate()
                                            .child(item.relative_path),
                                    ),
                            ),
                    );
                }
            }
            return Some(
                div()
                    .id("canvas-note-picker-popover")
                    .absolute()
                    .bottom(px(66.0))
                    .left_0()
                    .right_0()
                    .flex()
                    .justify_center()
                    .child(
                        div()
                            .w(px(360.0))
                            .p(px(10.0))
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .rounded(radius::LG)
                            .bg(p.surface)
                            .border_1()
                            .border_color(p.border)
                            .shadow(elevation::floating(&p))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_mouse_move(|_, _, cx| cx.stop_propagation())
                            .on_scroll(|_, _, cx| cx.stop_propagation())
                            .child(Input::new(&self.canvas_ui.note_picker_input).small())
                            .child(div().max_h(px(240.0)).overflow_y_scrollbar().child(list)),
                    )
                    .into_any_element(),
            );
        }

        if self.canvas_ui.link_modal_open {
            return Some(
                div()
                    .id("canvas-link-modal-popover")
                    .absolute()
                    .bottom(px(66.0))
                    .left_0()
                    .right_0()
                    .flex()
                    .justify_center()
                    .child(
                        div()
                            .w(px(360.0))
                            .p(px(12.0))
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .rounded(radius::LG)
                            .bg(p.surface)
                            .border_1()
                            .border_color(p.border)
                            .shadow(elevation::floating(&p))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_mouse_move(|_, _, cx| cx.stop_propagation())
                            .child(
                                div()
                                    .text_size(ui_rem(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.text_primary)
                                    .child("插入网页链接卡片"),
                            )
                            .child(Input::new(&self.canvas_ui.link_modal_input).small())
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .justify_end()
                                    .gap(px(6.0))
                                    .child(
                                        Button::new("canvas-link-cancel")
                                            .ghost()
                                            .compact()
                                            .h(px(26.0))
                                            .px(px(10.0))
                                            .child("取消")
                                            .on_click(cx.listener(|view, _, window, cx| {
                                                view.close_canvas_popovers(cx);
                                                view.restore_focus(window, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("canvas-link-ok")
                                            .primary()
                                            .compact()
                                            .h(px(26.0))
                                            .px(px(12.0))
                                            .child("添加")
                                            .on_click(cx.listener(|view, _, window, cx| {
                                                view.confirm_canvas_link_modal(window, cx);
                                            })),
                                    ),
                            ),
                    )
                    .into_any_element(),
            );
        }

        None
    }
}

fn handle_cursor(handle: ResizeHandle) -> CursorStyle {
    match handle {
        ResizeHandle::NorthWest | ResizeHandle::SouthEast => CursorStyle::ResizeUpLeftDownRight,
        ResizeHandle::NorthEast | ResizeHandle::SouthWest => CursorStyle::ResizeUpRightDownLeft,
        ResizeHandle::East | ResizeHandle::West => CursorStyle::ResizeLeftRight,
        ResizeHandle::North | ResizeHandle::South => CursorStyle::ResizeUpDown,
    }
}

fn extract_card_snippet(markdown: &str) -> String {
    let mut out = String::new();
    let mut in_frontmatter = false;
    for (idx, raw_line) in markdown.lines().enumerate() {
        let trimmed = raw_line.trim();
        if idx == 0 && trimmed == "---" {
            in_frontmatter = true;
            continue;
        }
        if in_frontmatter {
            if trimmed == "---" {
                in_frontmatter = false;
            }
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(raw_line);
        if out.len() >= 480 {
            break;
        }
    }
    out
}

// ── GPU scene painter ──────────────────────────────────────────────────────────

struct CanvasPaintSnapshot {
    doc: CanvasDocument,
    camera: CanvasCamera,
    grid_step: f64,
    selected_nodes: HashSet<String>,
    selected_edge: Option<String>,
    hovered_node: Option<String>,
    hovered_port: Option<(String, EdgeSide)>,
    hovered_edge: Option<String>,
    hovered_edge_endpoint: Option<(String, EdgeEndpointKind)>,
    drag: CanvasDragMode,
    file_snippets: std::collections::HashMap<String, String>,
    editing_node_id: Option<String>,
    palette: WeftleafPalette,
}

fn paint_canvas_scene(
    bounds: Bounds<Pixels>,
    snap: &CanvasPaintSnapshot,
    window: &mut Window,
    cx: &mut App,
) {
    let vw: f32 = bounds.size.width.into();
    let vh: f32 = bounds.size.height.into();
    if vw <= 1.0 || vh <= 1.0 {
        return;
    }
    let ox: f32 = bounds.origin.x.into();
    let oy: f32 = bounds.origin.y.into();
    let p = snap.palette;
    let cam = snap.camera;

    window.with_content_mask(Some(ContentMask { bounds }), |window| {
        // 1. Dynamic Obsidian-style dot grid
        paint_dot_grid(ox, oy, vw, vh, cam, snap.grid_step, p, window);

        // 2. Pass 1: Group containers (always behind edges and cards)
        for node in &snap.doc.nodes {
            if node.is_group() {
                let is_sel = snap.selected_nodes.contains(&node.id);
                let is_hov = snap.hovered_node.as_deref() == Some(node.id.as_str());
                paint_group_node(ox, oy, vw, vh, cam, node, is_sel, is_hov, p, window, cx);
            }
        }

        // 3. Pass 2: Edges (cubic Bézier + arrowheads + centered label pill)
        let reconnecting_edge_id = match &snap.drag {
            CanvasDragMode::ReconnectEdge {
                edge_id,
                moved: true,
                ..
            } => Some(edge_id.as_str()),
            _ => None,
        };
        for edge in &snap.doc.edges {
            if reconnecting_edge_id == Some(edge.id.as_str()) {
                continue;
            }
            let is_sel = snap.selected_edge.as_deref() == Some(edge.id.as_str());
            let is_hov = snap.hovered_edge.as_deref() == Some(edge.id.as_str());
            paint_canvas_edge(
                ox, oy, vw, vh, cam, &snap.doc, edge, is_sel, is_hov, p, window, cx,
            );
        }

        // 4. Pass 3: Cards (`Text`, `File`, `Link`)
        for node in &snap.doc.nodes {
            if !node.is_group() {
                let is_sel = snap.selected_nodes.contains(&node.id);
                let is_hov = snap.hovered_node.as_deref() == Some(node.id.as_str());
                let is_editing = snap.editing_node_id.as_deref() == Some(node.id.as_str());
                paint_card_node(
                    ox,
                    oy,
                    vw,
                    vh,
                    cam,
                    node,
                    is_sel,
                    is_hov,
                    is_editing,
                    &snap.file_snippets,
                    p,
                    window,
                    cx,
                );
            }
        }

        // 5. Pass 4: Connection port handles (on hovered or selected nodes)
        for node in &snap.doc.nodes {
            let show_ports = snap.selected_nodes.contains(&node.id)
                || snap.hovered_node.as_deref() == Some(node.id.as_str());
            if show_ports && snap.editing_node_id.as_deref() != Some(node.id.as_str()) {
                for side in EdgeSide::ALL {
                    let (awx, awy) = node.anchor_point(side);
                    let (asx, asy) = cam.world_to_screen(awx, awy, vw, vh);
                    let (nx, ny) = side.normal();
                    let px_c = ox + asx + (nx as f32) * 10.0;
                    let py_c = oy + asy + (ny as f32) * 10.0;
                    let is_port_hov = snap
                        .hovered_port
                        .as_ref()
                        .is_some_and(|(id, s)| id == &node.id && *s == side);
                    let r = if is_port_hov { 6.0 } else { 4.5 };
                    let dot_bounds = Bounds::new(
                        point(px(px_c - r), px(py_c - r)),
                        size(px(r * 2.0), px(r * 2.0)),
                    );
                    window.paint_quad(quad(
                        dot_bounds,
                        Corners::all(px(r)),
                        if is_port_hov { p.accent } else { p.surface },
                        Edges::all(px(1.6)),
                        p.accent,
                        BorderStyle::Solid,
                    ));
                }
            }
        }

        // 6. Pass 5: Single-selected node 8 resize handles
        if snap.selected_nodes.len() == 1
            && let Some(sel_id) = snap.selected_nodes.iter().next()
            && snap.editing_node_id.as_deref() != Some(sel_id.as_str())
            && let Some(node) = snap.doc.node(sel_id)
        {
            for handle in ResizeHandle::ALL {
                let (hwx, hwy) = handle.world_pos(node);
                let (hsx, hsy) = cam.world_to_screen(hwx, hwy, vw, vh);
                let half = 4.0_f32;
                let hb = Bounds::new(
                    point(px(ox + hsx - half), px(oy + hsy - half)),
                    size(px(half * 2.0), px(half * 2.0)),
                );
                window.paint_quad(quad(
                    hb,
                    Corners::all(px(2.0)),
                    p.surface,
                    Edges::all(px(1.5)),
                    p.accent,
                    BorderStyle::Solid,
                ));
            }
        }

        // 6b. Pass 5b: Selected edge draggable endpoint handles
        if let Some(edge_id) = &snap.selected_edge
            && !matches!(
                snap.drag,
                CanvasDragMode::ConnectEdge { .. }
                    | CanvasDragMode::ReconnectEdge { moved: true, .. }
            )
            && let Some(edge) = snap.doc.edge(edge_id)
            && let Some(ep) = snap.doc.resolve_edge_endpoints(edge)
        {
            for (kind, pos) in [
                (EdgeEndpointKind::From, ep.from_pos),
                (EdgeEndpointKind::To, ep.to_pos),
            ] {
                let (esx, esy) = cam.world_to_screen(pos.0, pos.1, vw, vh);
                let is_ep_hov = snap
                    .hovered_edge_endpoint
                    .as_ref()
                    .is_some_and(|(id, k)| id == &edge.id && *k == kind);
                let r = if is_ep_hov { 6.2 } else { 4.8 };
                let hb = Bounds::new(
                    point(px(ox + esx - r), px(oy + esy - r)),
                    size(px(r * 2.0), px(r * 2.0)),
                );
                window.paint_quad(quad(
                    hb,
                    Corners::all(px(r)),
                    if is_ep_hov { p.accent } else { p.surface },
                    Edges::all(px(1.8)),
                    p.accent,
                    BorderStyle::Solid,
                ));
            }
        }

        // 7. Pass 6: Live edge-wiring & endpoint-reconnecting preview
        if let CanvasDragMode::ConnectEdge {
            from_node,
            from_side,
            cursor_wx,
            cursor_wy,
            snap_target,
            ..
        } = &snap.drag
            && let Some(src) = snap.doc.node(from_node)
        {
            let p0_w = src.anchor_point(*from_side);
            let (p3_w, to_side) = if let Some((tid, tside)) = snap_target
                && let Some(dst) = snap.doc.node(tid)
            {
                (dst.anchor_point(*tside), *tside)
            } else {
                ((*cursor_wx, *cursor_wy), from_side.opposite())
            };
            let (p0, c1, c2, p3) = compute_edge_bezier(p0_w, *from_side, p3_w, to_side);
            let to_px = |pt: (f64, f64)| -> Point<Pixels> {
                let (sx, sy) = cam.world_to_screen(pt.0, pt.1, vw, vh);
                point(px(ox + sx), px(oy + sy))
            };
            let mut pb = PathBuilder::stroke(px(2.2));
            pb.move_to(to_px(p0));
            pb.cubic_bezier_to(to_px(p3), to_px(c1), to_px(c2));
            if let Ok(path) = pb.build() {
                window.paint_path(path, p.accent);
            }
            // Arrowhead at destination
            let (p3x, p3y) = cam.world_to_screen(p3.0, p3.1, vw, vh);
            let (c2x, c2y) = cam.world_to_screen(c2.0, c2.1, vw, vh);
            paint_arrowhead(
                ox + p3x,
                oy + p3y,
                p3x - c2x,
                p3y - c2y,
                9.0,
                p.accent,
                window,
            );

            if snap_target.is_some() {
                let r = 8.0_f32;
                let ring = Bounds::new(
                    point(px(ox + p3x - r), px(oy + p3y - r)),
                    size(px(r * 2.0), px(r * 2.0)),
                );
                window.paint_quad(quad(
                    ring,
                    Corners::all(px(r)),
                    p.accent.opacity(0.22),
                    Edges::all(px(2.0)),
                    p.accent,
                    BorderStyle::Solid,
                ));
            }
        } else if let CanvasDragMode::ReconnectEdge {
            edge_id,
            end,
            cursor_wx,
            cursor_wy,
            snap_target,
            moved: true,
            ..
        } = &snap.drag
            && let Some(orig_edge) = snap.doc.edge(edge_id)
        {
            let mut preview_edge = orig_edge.clone();
            let live_pt = CanvasPoint {
                x: *cursor_wx,
                y: *cursor_wy,
            };
            match (end, snap_target) {
                (EdgeEndpointKind::To, Some((tid, tside))) => {
                    preview_edge.to_node = Some(tid.clone());
                    preview_edge.to_side = Some(*tside);
                    preview_edge.to_point = None;
                }
                (EdgeEndpointKind::To, None) => {
                    preview_edge.to_node = None;
                    preview_edge.to_side = None;
                    preview_edge.to_point = Some(live_pt);
                }
                (EdgeEndpointKind::From, Some((fid, fside))) => {
                    preview_edge.from_node = Some(fid.clone());
                    preview_edge.from_side = Some(*fside);
                    preview_edge.from_point = None;
                }
                (EdgeEndpointKind::From, None) => {
                    preview_edge.from_node = None;
                    preview_edge.from_side = None;
                    preview_edge.from_point = Some(live_pt);
                }
            }
            if let Some((p0, c1, c2, p3)) = resolve_edge_bezier(&snap.doc, &preview_edge) {
                let to_scr =
                    |pt: (f64, f64)| -> (f32, f32) { cam.world_to_screen(pt.0, pt.1, vw, vh) };
                let s0 = to_scr(p0);
                let sc1 = to_scr(c1);
                let sc2 = to_scr(c2);
                let s3 = to_scr(p3);
                let mut pb = PathBuilder::stroke(px(2.4));
                pb.move_to(point(px(ox + s0.0), px(oy + s0.1)));
                pb.cubic_bezier_to(
                    point(px(ox + s3.0), px(oy + s3.1)),
                    point(px(ox + sc1.0), px(oy + sc1.1)),
                    point(px(ox + sc2.0), px(oy + sc2.1)),
                );
                if let Ok(path) = pb.build() {
                    window.paint_path(path, p.accent);
                }
                if preview_edge.effective_to_end() == EdgeEnd::Arrow {
                    paint_arrowhead(
                        ox + s3.0,
                        oy + s3.1,
                        s3.0 - sc2.0,
                        s3.1 - sc2.1,
                        9.5,
                        p.accent,
                        window,
                    );
                }
                if preview_edge.effective_from_end() == EdgeEnd::Arrow {
                    paint_arrowhead(
                        ox + s0.0,
                        oy + s0.1,
                        s0.0 - sc1.0,
                        s0.1 - sc1.1,
                        9.5,
                        p.accent,
                        window,
                    );
                }
                if snap_target.is_some() {
                    let (rx, ry) = match end {
                        EdgeEndpointKind::To => s3,
                        EdgeEndpointKind::From => s0,
                    };
                    let r = 8.0_f32;
                    let ring = Bounds::new(
                        point(px(ox + rx - r), px(oy + ry - r)),
                        size(px(r * 2.0), px(r * 2.0)),
                    );
                    window.paint_quad(quad(
                        ring,
                        Corners::all(px(r)),
                        p.accent.opacity(0.22),
                        Edges::all(px(2.0)),
                        p.accent,
                        BorderStyle::Solid,
                    ));
                }
            }
        }

        // 8. Pass 7: Marquee box selection
        if let CanvasDragMode::Marquee {
            start_sx,
            start_sy,
            cur_sx,
            cur_sy,
            ..
        } = &snap.drag
        {
            let x1 = start_sx.min(*cur_sx);
            let y1 = start_sy.min(*cur_sy);
            let w = (start_sx - *cur_sx).abs();
            let h = (start_sy - *cur_sy).abs();
            if w > 1.0 && h > 1.0 {
                let mb = Bounds::new(point(px(ox + x1), px(oy + y1)), size(px(w), px(h)));
                window.paint_quad(quad(
                    mb,
                    Corners::all(px(3.0)),
                    p.accent.opacity(0.14),
                    Edges::all(px(1.2)),
                    p.accent.opacity(0.75),
                    BorderStyle::Solid,
                ));
            }
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn paint_dot_grid(
    ox: f32,
    oy: f32,
    vw: f32,
    vh: f32,
    cam: CanvasCamera,
    base_step: f64,
    p: WeftleafPalette,
    window: &mut Window,
) {
    let mut step = base_step.max(10.0);
    while step * cam.zoom < 18.0 {
        step *= 2.0;
    }
    let screen_step = (step * cam.zoom) as f32;
    if screen_step < 10.0 {
        return;
    }
    let (w_left, w_top) = cam.screen_to_world(0.0, 0.0, vw, vh);
    let (w_right, w_bottom) = cam.screen_to_world(vw, vh, vw, vh);
    let first_x = (w_left / step).floor() * step;
    let first_y = (w_top / step).floor() * step;

    let dot_r = (1.15 * (cam.zoom as f32).sqrt()).clamp(0.85, 1.8);
    let dot_size = dot_r * 2.0;
    let dot_alpha = if p.is_dark { 0.28 } else { 0.34 } * (screen_step / 24.0).clamp(0.35, 1.0);
    let dot_color = p.border.opacity(dot_alpha);

    let mut wy = first_y;
    let mut count = 0usize;
    while wy <= w_bottom + step && count < 4500 {
        let mut wx = first_x;
        while wx <= w_right + step && count < 4500 {
            let (sx, sy) = cam.world_to_screen(wx, wy, vw, vh);
            if sx >= -4.0 && sx <= vw + 4.0 && sy >= -4.0 && sy <= vh + 4.0 {
                let db = Bounds::new(
                    point(px(ox + sx - dot_r), px(oy + sy - dot_r)),
                    size(px(dot_size), px(dot_size)),
                );
                window.paint_quad(quad(
                    db,
                    Corners::all(px(dot_r)),
                    dot_color,
                    Edges::all(px(0.0)),
                    transparent_black(),
                    BorderStyle::Solid,
                ));
                count += 1;
            }
            wx += step;
        }
        wy += step;
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_group_node(
    ox: f32,
    oy: f32,
    vw: f32,
    vh: f32,
    cam: CanvasCamera,
    node: &CanvasNode,
    is_sel: bool,
    is_hov: bool,
    p: WeftleafPalette,
    window: &mut Window,
    cx: &mut App,
) {
    let (x1, y1) = cam.world_to_screen(node.x, node.y, vw, vh);
    let (x2, y2) = cam.world_to_screen(node.x + node.width, node.y + node.height, vw, vh);
    if x2 < -40.0 || x1 > vw + 40.0 || y2 < -40.0 || y1 > vh + 40.0 {
        return;
    }
    let w = (x2 - x1).max(2.0);
    let h = (y2 - y1).max(2.0);
    let colors = resolve_node_colors(node.color.as_deref(), p);
    let r = (12.0 * (cam.zoom as f32)).clamp(5.0, 16.0);
    let border_color = if is_sel {
        p.accent
    } else if is_hov {
        colors.border
    } else {
        colors.border.opacity(0.65)
    };
    let border_w = if is_sel { 2.0 } else { 1.2 };

    let gb = Bounds::new(point(px(ox + x1), px(oy + y1)), size(px(w), px(h)));
    window.paint_quad(quad(
        gb,
        Corners::all(px(r)),
        colors.group_fill,
        Edges::all(px(border_w)),
        border_color,
        BorderStyle::Solid,
    ));

    // Obsidian-style group title pill perched above the top-left corner.
    let label = match &node.kind {
        CanvasNodeKind::Group { label, .. } => label.as_deref().unwrap_or("分组"),
        _ => "",
    };
    if !label.is_empty() && cam.zoom >= 0.25 {
        let font_px = (12.5 * (cam.zoom as f32)).clamp(9.5, 16.0);
        let base_style = window.text_style();
        let font = Font {
            family: base_style.font_family.clone(),
            features: base_style.font_features.clone(),
            fallbacks: base_style.font_fallbacks.clone(),
            weight: FontWeight::SEMIBOLD,
            style: base_style.font_style,
        };
        let label_shared: SharedString = label.to_string().into();
        let run = TextRun {
            len: label_shared.len(),
            font,
            color: if is_sel { p.accent } else { p.text_primary },
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let shaped = window
            .text_system()
            .shape_line(label_shared, px(font_px), &[run], None);
        let pad_x = 8.0_f32;
        let pad_y = 3.0_f32;
        let pill_w: f32 = f32::from(shaped.width) + pad_x * 2.0;
        let pill_h: f32 = font_px * 1.35 + pad_y * 2.0;
        let pill_b = Bounds::new(
            point(px(ox + x1), px(oy + y1 - pill_h - 4.0)),
            size(px(pill_w), px(pill_h)),
        );
        window.paint_quad(quad(
            pill_b,
            Corners::all(px(5.0)),
            p.surface.opacity(0.92),
            Edges::all(px(1.0)),
            border_color.opacity(0.8),
            BorderStyle::Solid,
        ));
        let _ = shaped.paint(
            point(px(ox + x1 + pad_x), px(oy + y1 - pill_h - 4.0 + pad_y)),
            px(font_px * 1.35),
            TextAlign::Left,
            None,
            window,
            cx,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_card_node(
    ox: f32,
    oy: f32,
    vw: f32,
    vh: f32,
    cam: CanvasCamera,
    node: &CanvasNode,
    is_sel: bool,
    is_hov: bool,
    is_editing: bool,
    file_snippets: &std::collections::HashMap<String, String>,
    p: WeftleafPalette,
    window: &mut Window,
    cx: &mut App,
) {
    let (x1, y1) = cam.world_to_screen(node.x, node.y, vw, vh);
    let (x2, y2) = cam.world_to_screen(node.x + node.width, node.y + node.height, vw, vh);
    if x2 < -32.0 || x1 > vw + 32.0 || y2 < -32.0 || y1 > vh + 32.0 {
        return;
    }
    let w = (x2 - x1).max(2.0);
    let h = (y2 - y1).max(2.0);
    let colors = resolve_node_colors(node.color.as_deref(), p);
    let r = (10.0 * (cam.zoom as f32)).clamp(4.0, 14.0);

    // Subtle elevation shadow behind card
    let shadow_b = Bounds::new(
        point(px(ox + x1 + 1.0), px(oy + y1 + 3.0)),
        size(px(w), px(h)),
    );
    window.paint_quad(quad(
        shadow_b,
        Corners::all(px(r)),
        black().opacity(if is_sel { 0.20 } else { 0.11 }),
        Edges::all(px(0.0)),
        transparent_black(),
        BorderStyle::Solid,
    ));

    // Selection halo
    if is_sel {
        let halo_b = Bounds::new(
            point(px(ox + x1 - 2.5), px(oy + y1 - 2.5)),
            size(px(w + 5.0), px(h + 5.0)),
        );
        window.paint_quad(quad(
            halo_b,
            Corners::all(px(r + 2.5)),
            p.accent.opacity(0.14),
            Edges::all(px(0.0)),
            transparent_black(),
            BorderStyle::Solid,
        ));
    }

    let border_color = if is_sel {
        p.accent
    } else if is_hov {
        colors.border
    } else {
        colors.border.opacity(0.75)
    };
    let border_w = if is_sel { 2.0 } else { 1.1 };

    let card_bounds = Bounds::new(point(px(ox + x1), px(oy + y1)), size(px(w), px(h)));
    window.paint_quad(quad(
        card_bounds,
        Corners::all(px(r)),
        colors.fill,
        Edges::all(px(border_w)),
        border_color,
        BorderStyle::Solid,
    ));

    if is_editing || w < 24.0 || h < 18.0 || cam.zoom < 0.22 {
        return;
    }

    let pad = (12.0 * (cam.zoom as f32)).clamp(5.0, 18.0);
    let inner_bounds = Bounds::new(
        point(px(ox + x1 + pad), px(oy + y1 + pad)),
        size(px((w - pad * 2.0).max(1.0)), px((h - pad * 2.0).max(1.0))),
    );
    let base_font_px = (13.0 * (cam.zoom as f32)).clamp(8.5, 20.0);

    window.with_content_mask(
        Some(ContentMask {
            bounds: inner_bounds,
        }),
        |window| {
            match &node.kind {
                CanvasNodeKind::Text { text } => {
                    if text.trim().is_empty() {
                        paint_wrapped_lines(
                            "双击编辑文本…",
                            inner_bounds,
                            base_font_px,
                            p.text_secondary.opacity(0.75),
                            false,
                            window,
                            cx,
                        );
                    } else {
                        paint_markdown_card_body(text, inner_bounds, base_font_px, p, window, cx);
                    }
                }
                CanvasNodeKind::File { file, subpath } => {
                    let fname = file.rsplit('/').next().unwrap_or(file);
                    let title = if is_markdown_path(file) {
                        display_note_name(fname)
                    } else {
                        fname
                    };
                    let header = match subpath {
                        Some(sp) if !sp.is_empty() => format!("📄 {title} {sp}"),
                        _ => format!("📄 {title}"),
                    };
                    let title_h = paint_single_header_line(
                        &header,
                        inner_bounds,
                        (base_font_px * 1.04).min(21.0),
                        p.text_primary,
                        window,
                        cx,
                    );
                    // Divider line under file title
                    let div_y = f32::from(inner_bounds.origin.y) + title_h + 4.0;
                    let div_b = Bounds::new(
                        point(inner_bounds.origin.x, px(div_y)),
                        size(inner_bounds.size.width, px(1.0)),
                    );
                    window.paint_quad(quad(
                        div_b,
                        Corners::all(px(0.0)),
                        p.border_subtle,
                        Edges::all(px(0.0)),
                        transparent_black(),
                        BorderStyle::Solid,
                    ));
                    let body_y = div_y + 6.0;
                    let body_h = (f32::from(inner_bounds.origin.y)
                        + f32::from(inner_bounds.size.height)
                        - body_y)
                        .max(0.0);
                    if body_h > 8.0 {
                        let body_bounds = Bounds::new(
                            point(inner_bounds.origin.x, px(body_y)),
                            size(inner_bounds.size.width, px(body_h)),
                        );
                        if let Some(snippet) = file_snippets.get(file)
                            && !snippet.trim().is_empty()
                        {
                            paint_markdown_card_body(
                                snippet,
                                body_bounds,
                                (base_font_px * 0.92).max(8.5),
                                p,
                                window,
                                cx,
                            );
                        } else {
                            paint_wrapped_lines(
                                file,
                                body_bounds,
                                (base_font_px * 0.88).max(8.5),
                                p.text_secondary.opacity(0.75),
                                false,
                                window,
                                cx,
                            );
                        }
                    }
                }
                CanvasNodeKind::Link { url } => {
                    let host = extract_url_host(url);
                    let header = format!("🔗 {host}");
                    let title_h = paint_single_header_line(
                        &header,
                        inner_bounds,
                        base_font_px,
                        p.accent,
                        window,
                        cx,
                    );
                    let body_y = f32::from(inner_bounds.origin.y) + title_h + 5.0;
                    let body_h = (f32::from(inner_bounds.origin.y)
                        + f32::from(inner_bounds.size.height)
                        - body_y)
                        .max(0.0);
                    if body_h > 8.0 {
                        let body_bounds = Bounds::new(
                            point(inner_bounds.origin.x, px(body_y)),
                            size(inner_bounds.size.width, px(body_h)),
                        );
                        paint_wrapped_lines(
                            url,
                            body_bounds,
                            (base_font_px * 0.88).max(8.5),
                            p.text_secondary,
                            false,
                            window,
                            cx,
                        );
                    }
                }
                CanvasNodeKind::Group { .. } => {}
            }
        },
    );
}

fn paint_single_header_line(
    text: &str,
    bounds: Bounds<Pixels>,
    font_px: f32,
    color: Hsla,
    window: &mut Window,
    cx: &mut App,
) -> f32 {
    let base_style = window.text_style();
    let font = Font {
        family: base_style.font_family.clone(),
        features: base_style.font_features.clone(),
        fallbacks: base_style.font_fallbacks.clone(),
        weight: FontWeight::SEMIBOLD,
        style: base_style.font_style,
    };
    let shared: SharedString = text.to_string().into();
    let run = TextRun {
        len: shared.len(),
        font,
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let line_h = font_px * 1.38;
    let shaped = window
        .text_system()
        .shape_line(shared, px(font_px), &[run], None);
    let _ = shaped.paint(bounds.origin, px(line_h), TextAlign::Left, None, window, cx);
    line_h
}

fn paint_markdown_card_body(
    text: &str,
    bounds: Bounds<Pixels>,
    base_font_px: f32,
    p: WeftleafPalette,
    window: &mut Window,
    cx: &mut App,
) {
    let mut y = f32::from(bounds.origin.y);
    let max_y = y + f32::from(bounds.size.height);
    let x = f32::from(bounds.origin.x);
    let max_w = f32::from(bounds.size.width).max(20.0);

    for raw_line in text.lines() {
        if y >= max_y {
            break;
        }
        let trimmed = raw_line.trim_start();
        let (display_text, font_px, bold, color) = if let Some(rest) = trimmed.strip_prefix("# ") {
            (rest, (base_font_px * 1.24).min(24.0), true, p.text_primary)
        } else if let Some(rest) = trimmed.strip_prefix("## ") {
            (rest, (base_font_px * 1.12).min(21.0), true, p.text_primary)
        } else if let Some(rest) = trimmed.strip_prefix("### ") {
            (rest, (base_font_px * 1.05).min(19.0), true, p.text_primary)
        } else if let Some(rest) = trimmed.strip_prefix("> ") {
            (rest, base_font_px, false, p.text_secondary)
        } else {
            (raw_line, base_font_px, false, p.text_primary)
        };

        if display_text.is_empty() {
            y += base_font_px * 0.85;
            continue;
        }

        let sub_bounds = Bounds::new(
            point(px(x), px(y)),
            size(px(max_w), px((max_y - y).max(0.0))),
        );
        let used_h =
            paint_wrapped_lines(display_text, sub_bounds, font_px, color, bold, window, cx);
        y += used_h + 2.0;
    }
}

/// Greedily wraps UTF-8 text (CJK + Latin safe) to `bounds.size.width` and paints lines.
fn paint_wrapped_lines(
    text: &str,
    bounds: Bounds<Pixels>,
    font_px: f32,
    color: Hsla,
    bold: bool,
    window: &mut Window,
    cx: &mut App,
) -> f32 {
    let base_style = window.text_style();
    let font = Font {
        family: base_style.font_family.clone(),
        features: base_style.font_features.clone(),
        fallbacks: base_style.font_fallbacks.clone(),
        weight: if bold {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::NORMAL
        },
        style: base_style.font_style,
    };
    let line_h = font_px * 1.42;
    let max_w = f32::from(bounds.size.width).max(20.0);
    let max_h = f32::from(bounds.size.height);
    let start_x = f32::from(bounds.origin.x);
    let start_y = f32::from(bounds.origin.y);

    // Approximate max visual units per line (CJK ≈ 1.0em, ASCII ≈ 0.56em) to avoid expensive per-char shaping.
    let mut y_offset = 0.0_f32;
    for para in text.split('\n') {
        if y_offset >= max_h {
            break;
        }
        if para.is_empty() {
            y_offset += line_h * 0.65;
            continue;
        }
        let mut line_start = 0usize;
        let mut est_w = 0.0_f32;
        let mut last_break: Option<usize> = None;

        for (idx, ch) in para.char_indices() {
            let cw = if ch.is_ascii() {
                font_px * 0.56
            } else {
                font_px * 1.02
            };
            if ch.is_whitespace() || matches!(ch, ',' | '.' | ';' | '，' | '。' | '、' | '/' | '-')
            {
                last_break = Some(idx + ch.len_utf8());
            }
            if est_w + cw > max_w && idx > line_start {
                let split_at = last_break
                    .filter(|&b| b > line_start && b <= idx)
                    .unwrap_or(idx);
                let slice = para[line_start..split_at].trim_end();
                if !slice.is_empty() {
                    paint_shaped_line(
                        slice,
                        start_x,
                        start_y + y_offset,
                        font_px,
                        line_h,
                        &font,
                        color,
                        window,
                        cx,
                    );
                }
                y_offset += line_h;
                if y_offset >= max_h {
                    return y_offset;
                }
                line_start = split_at;
                // Skip leading ASCII space on wrapped line.
                while line_start < para.len() && para.as_bytes()[line_start] == b' ' {
                    line_start += 1;
                }
                est_w = para[line_start..idx + ch.len_utf8()]
                    .chars()
                    .map(|c| {
                        if c.is_ascii() {
                            font_px * 0.56
                        } else {
                            font_px * 1.02
                        }
                    })
                    .sum();
                last_break = None;
            } else {
                est_w += cw;
            }
        }
        if line_start < para.len() && y_offset < max_h {
            let slice = para[line_start..].trim_end();
            if !slice.is_empty() {
                paint_shaped_line(
                    slice,
                    start_x,
                    start_y + y_offset,
                    font_px,
                    line_h,
                    &font,
                    color,
                    window,
                    cx,
                );
            }
            y_offset += line_h;
        }
    }
    y_offset
}

#[allow(clippy::too_many_arguments)]
fn paint_shaped_line(
    slice: &str,
    x: f32,
    y: f32,
    font_px: f32,
    line_h: f32,
    font: &Font,
    color: Hsla,
    window: &mut Window,
    cx: &mut App,
) {
    let shared: SharedString = slice.to_string().into();
    let run = TextRun {
        len: shared.len(),
        font: font.clone(),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let shaped = window
        .text_system()
        .shape_line(shared, px(font_px), &[run], None);
    let _ = shaped.paint(
        point(px(x), px(y)),
        px(line_h),
        TextAlign::Left,
        None,
        window,
        cx,
    );
}

#[allow(clippy::too_many_arguments)]
fn paint_canvas_edge(
    ox: f32,
    oy: f32,
    vw: f32,
    vh: f32,
    cam: CanvasCamera,
    doc: &CanvasDocument,
    edge: &CanvasEdge,
    is_sel: bool,
    is_hov: bool,
    p: WeftleafPalette,
    window: &mut Window,
    cx: &mut App,
) {
    let Some((p0, c1, c2, p3)) = resolve_edge_bezier(doc, edge) else {
        return;
    };

    let to_scr = |pt: (f64, f64)| -> (f32, f32) { cam.world_to_screen(pt.0, pt.1, vw, vh) };
    let s0 = to_scr(p0);
    let sc1 = to_scr(c1);
    let sc2 = to_scr(c2);
    let s3 = to_scr(p3);

    let colors = resolve_node_colors(edge.color.as_deref(), p);
    let stroke_color = if is_sel {
        p.accent
    } else if is_hov {
        colors.accent.opacity(0.95)
    } else if edge.color.is_some() {
        colors.accent.opacity(0.82)
    } else {
        p.text_secondary.opacity(0.75).opacity(0.75)
    };
    let stroke_w = if is_sel {
        2.6
    } else if is_hov {
        2.2
    } else {
        1.75
    } * (cam.zoom as f32).clamp(0.65, 1.35);

    let mut pb = PathBuilder::stroke(px(stroke_w));
    pb.move_to(point(px(ox + s0.0), px(oy + s0.1)));
    pb.cubic_bezier_to(
        point(px(ox + s3.0), px(oy + s3.1)),
        point(px(ox + sc1.0), px(oy + sc1.1)),
        point(px(ox + sc2.0), px(oy + sc2.1)),
    );
    if let Ok(path) = pb.build() {
        window.paint_path(path, stroke_color);
    }

    let arrow_len = (9.5 * (cam.zoom as f32).clamp(0.65, 1.35)).clamp(6.0, 14.0);
    if edge.effective_to_end() == EdgeEnd::Arrow {
        paint_arrowhead(
            ox + s3.0,
            oy + s3.1,
            s3.0 - sc2.0,
            s3.1 - sc2.1,
            arrow_len,
            stroke_color,
            window,
        );
    }
    if edge.effective_from_end() == EdgeEnd::Arrow {
        paint_arrowhead(
            ox + s0.0,
            oy + s0.1,
            s0.0 - sc1.0,
            s0.1 - sc1.1,
            arrow_len,
            stroke_color,
            window,
        );
    }

    if let Some(label) = &edge.label
        && !label.trim().is_empty()
        && cam.zoom >= 0.3
    {
        let mid = eval_cubic_bezier(p0, c1, c2, p3, 0.5);
        let (mx, my) = to_scr(mid);
        let font_px = (11.5 * (cam.zoom as f32)).clamp(9.0, 15.0);
        let base_style = window.text_style();
        let font = Font {
            family: base_style.font_family.clone(),
            features: base_style.font_features.clone(),
            fallbacks: base_style.font_fallbacks.clone(),
            weight: FontWeight::MEDIUM,
            style: base_style.font_style,
        };
        let shared: SharedString = label.clone().into();
        let run = TextRun {
            len: shared.len(),
            font,
            color: if is_sel { p.accent } else { p.text_primary },
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let shaped = window
            .text_system()
            .shape_line(shared, px(font_px), &[run], None);
        let pad_x = 7.0_f32;
        let pad_y = 3.0_f32;
        let pw = f32::from(shaped.width) + pad_x * 2.0;
        let ph = font_px * 1.35 + pad_y * 2.0;
        let pill_b = Bounds::new(
            point(px(ox + mx - pw * 0.5), px(oy + my - ph * 0.5)),
            size(px(pw), px(ph)),
        );
        window.paint_quad(quad(
            pill_b,
            Corners::all(px(5.0)),
            p.surface.opacity(0.95),
            Edges::all(px(1.0)),
            if is_sel { p.accent } else { p.border },
            BorderStyle::Solid,
        ));
        let _ = shaped.paint(
            point(
                px(ox + mx - pw * 0.5 + pad_x),
                px(oy + my - ph * 0.5 + pad_y),
            ),
            px(font_px * 1.35),
            TextAlign::Left,
            None,
            window,
            cx,
        );
    }
}

fn paint_arrowhead(
    tip_x: f32,
    tip_y: f32,
    dx: f32,
    dy: f32,
    len: f32,
    color: Hsla,
    window: &mut Window,
) {
    let mag = dx.hypot(dy);
    if mag < 1e-3 {
        return;
    }
    let ux = dx / mag;
    let uy = dy / mag;
    let half_w = len * 0.48;
    let bx = tip_x - ux * len;
    let by = tip_y - uy * len;
    let px_perp = -uy * half_w;
    let py_perp = ux * half_w;

    let mut fb = PathBuilder::fill();
    fb.move_to(point(px(tip_x), px(tip_y)));
    fb.line_to(point(px(bx + px_perp), px(by + py_perp)));
    fb.line_to(point(px(bx - px_perp), px(by - py_perp)));
    fb.close();
    if let Ok(path) = fb.build() {
        window.paint_path(path, color);
    }
}

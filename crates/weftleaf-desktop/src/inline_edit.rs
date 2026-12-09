//! In-place Markdown block source editing inside the rendered preview pane.
//!
//! Single-clicking any rendered block reveals its raw Markdown source in place using an
//! auto-growing GPUI Kit [`Textarea`]. Edits are surgically synchronized back into the document's
//! single-source-of-truth [`EditorAdapter`] via UTF-8 byte ranges so the rest of the document
//! stays byte-for-byte untouched and native undo/redo + real-time auto-save keep working.
//!
//! For math formulas (`$$...$$`, fenced `math`/`latex`/`katex`, or inline `$...$` under the caret),
//! the source editor and live rendered [`MathView`] appear simultaneously so the user can inspect
//! rendered output in real time while editing.

use std::cell::RefCell;
use std::rc::Rc;

use gpui_kit::component::input::{
    Input, InputEvent, InputHit, InputHitArea, InputState, TextDecoration, Textarea, TextareaState,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FontWeight, HighlightStyle, Hsla,
    InteractiveElement as _, IntoElement, MouseButton, MouseMoveEvent, MouseUpEvent,
    ParentElement as _, Pixels, Point, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Window, canvas, div, px, relative, rgb, rgba,
};
use weftleaf_core::{SourceId, VaultKind, validate_user_file_stem};
use weftleaf_markdown::{
    BlockActivation, CalloutKind, HorizontalScrollBox, LiveMathPreview, MarkdownTheme, MathView,
    SourceSpan, display_math_initial_cursor_offset, extract_live_math_preview,
    find_inline_math_cursor_offset,
};

use crate::image_paste::PasteInsertTarget;
use crate::theme::radius;
use crate::views::WeftleafApp;

/// Maximum wrapped rows before an unusually long inline block scrolls internally.
const INLINE_EDITOR_MAX_ROWS: usize = 28;

/// Tracks a press-and-drag gesture that began on a rendered preview block before its inline
/// `Textarea` was mounted, so the very first click lands at the exact character and dragging
/// immediately selects text without needing a second click.
struct PendingPointerDrag {
    press_pos: Point<Pixels>,
    anchor_offset: Option<usize>,
    dragging: bool,
}

/// Which pane currently hosts an active inline document-title editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InlineTitleSurface {
    Source,
    Preview,
}

/// Active inline editing session for the top-level document filename title (in Preview or Source mode).
pub struct InlineTitleEdit {
    pub source_id: SourceId,
    pub relative_path: String,
    pub original_stem: String,
    pub surface: InlineTitleSurface,
    pub input: Entity<InputState>,
    pub error_hint: Option<String>,
    pub submitting: bool,
    _subscriptions: Vec<Subscription>,
}

impl InlineTitleEdit {
    pub fn is_composing(&self, cx: &App) -> bool {
        self.input.read(cx).is_composing()
    }
}

/// Extracts the editable filename stem of a Markdown note (stripping `.md`/`.markdown`).
pub(crate) fn note_file_stem(relative_path: &str) -> &str {
    let file_name = relative_path.rsplit('/').next().unwrap_or(relative_path);
    let lower = file_name.to_ascii_lowercase();
    if lower.ends_with(".markdown") {
        &file_name[..file_name.len() - ".markdown".len()]
    } else if lower.ends_with(".md") {
        &file_name[..file_name.len() - ".md".len()]
    } else {
        file_name
    }
    .trim()
}

/// Active inline source-editing session for a single top-level Markdown block in the preview pane.
pub struct InlineBlockEdit {
    pub source_id: SourceId,
    /// Current UTF-8 byte range inside the document's main `EditorState` owned by this inline box.
    pub span: SourceSpan,
    /// Total byte length of the main document right after our last sync (guards against drift).
    pub synced_doc_len: usize,
    /// Keeps display-math live preview mounted while the user temporarily clears or edits `$$`.
    pub started_as_display_math: bool,
    /// True when editing a single cell inside a rendered Markdown table.
    pub is_table_cell: bool,
    pub input: Entity<TextareaState>,
    pub live_math: Option<LiveMathPreview>,
    /// True while synchronously forwarding an inline edit into the main `EditorState`.
    pub syncing_to_main: bool,
    pointer_drag: Rc<RefCell<Option<PendingPointerDrag>>>,
    _subscriptions: Vec<Subscription>,
}

impl InlineBlockEdit {
    pub fn is_composing(&self, cx: &App) -> bool {
        self.input.read(cx).is_composing()
    }

    pub fn matches_main_buffer(&self, doc_text: &str, cx: &App) -> bool {
        doc_text.len() == self.synced_doc_len
            && self.span.slice(doc_text) == Some(self.input.read(cx).value().as_ref())
    }
}

/// Computes the new byte span and total document byte length after replacing `old_span` with
/// `new_block_text`.
fn compute_replaced_span(
    old_span: SourceSpan,
    old_doc_len: usize,
    new_block_len: usize,
) -> Option<(SourceSpan, usize)> {
    if old_span.start > old_span.end || old_span.end > old_doc_len {
        return None;
    }
    let old_len = old_span.end - old_span.start;
    let new_end = old_span.start.checked_add(new_block_len)?;
    let new_doc_len = old_doc_len
        .checked_sub(old_len)?
        .checked_add(new_block_len)?;
    Some((SourceSpan::new(old_span.start, new_end), new_doc_len))
}

impl WeftleafApp {
    pub(crate) fn is_inline_edit_composing(&self, cx: &App) -> bool {
        self.inline_edit
            .as_ref()
            .is_some_and(|edit| edit.is_composing(cx))
            || self
                .inline_title_edit
                .as_ref()
                .is_some_and(|edit| edit.is_composing(cx))
    }

    pub(crate) fn is_any_editor_composing(&self, cx: &App) -> bool {
        self.editor.is_composing(cx) || self.is_inline_edit_composing(cx)
    }

    /// Drops any active inline block editor or inline title editor without changing window focus
    /// (used before document switches, overlays, reloads, or when focus moves to the main source editor).
    pub(crate) fn dismiss_inline_block_edit(&mut self) {
        self.inline_edit = None;
        self.inline_title_edit = None;
    }

    /// Activates in-place editing of the big filename title in either Preview or Source mode.
    pub(crate) fn activate_inline_title_edit(
        &mut self,
        surface: InlineTitleSurface,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.view_mode == crate::view_models::ViewMode::Reading {
            return;
        }
        if self
            .vault
            .as_ref()
            .is_some_and(|v| v.kind == VaultKind::Memory)
        {
            return;
        }
        let Some(session) = self.session.as_ref() else {
            return;
        };
        let source_id = session.source_id;
        let relative_path = session.relative_path.clone();
        let stem = note_file_stem(&relative_path).to_string();

        // Already editing this document's title on this surface -> just re-focus.
        if let Some(existing) = self.inline_title_edit.as_ref()
            && existing.source_id == source_id
            && existing.surface == surface
        {
            existing.input.update(cx, |state, cx| {
                state.focus(window, cx);
            });
            return;
        }

        // Exit any active body block edit first.
        self.inline_edit = None;
        self.inline_title_edit = None;

        let initial_len = stem.len();
        let initial_stem = stem.clone();
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("输入笔记标题…")
                .default_value(initial_stem)
        });
        input.update(cx, |state, cx| {
            state.set_selected_range(initial_len..initial_len, cx);
            state.focus(window, cx);
        });

        let sub = cx.subscribe_in(
            &input,
            window,
            move |view, _, event, window, cx| match event {
                InputEvent::Change => {
                    if let Some(edit) = view.inline_title_edit.as_mut()
                        && edit.source_id == source_id
                        && edit.surface == surface
                    {
                        let current = edit.input.read(cx).value().to_string();
                        edit.error_hint = if current.trim().is_empty() {
                            None
                        } else {
                            validate_user_file_stem(&current).err().map(str::to_string)
                        };
                        cx.notify();
                    }
                }
                InputEvent::PressEnter { .. } => {
                    view.commit_inline_title_edit(true, window, cx);
                }
                InputEvent::Blur => {
                    view.commit_inline_title_edit(false, window, cx);
                }
                _ => {}
            },
        );

        self.inline_title_edit = Some(InlineTitleEdit {
            source_id,
            relative_path,
            original_stem: stem,
            surface,
            input,
            error_hint: None,
            submitting: false,
            _subscriptions: vec![sub],
        });
        cx.notify();
    }

    /// Cancels inline title editing without renaming and restores workspace focus.
    pub(crate) fn cancel_inline_title_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(edit) = self.inline_title_edit.take() {
            if edit.surface == InlineTitleSurface::Source {
                self.editor.focus(window, cx);
            } else {
                self.restore_focus(window, cx);
            }
            cx.notify();
        }
    }

    /// Commits an active inline title edit (renaming the note title/filename via daemon IPC
    /// without mutating body Markdown headings).
    pub(crate) fn commit_inline_title_edit(
        &mut self,
        from_enter: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(edit) = self.inline_title_edit.as_mut() else {
            return;
        };
        if edit.submitting || edit.is_composing(cx) {
            return;
        }
        let raw_value = edit.input.read(cx).value().to_string();
        let trimmed = raw_value.trim();
        let surface = edit.surface;

        if trimmed.is_empty() || trimmed == edit.original_stem {
            self.inline_title_edit = None;
            if from_enter {
                if self.view_mode == crate::view_models::ViewMode::Preview
                    && surface == InlineTitleSurface::Preview
                {
                    self.focus_body_after_preview_title_enter(window, cx);
                } else {
                    self.editor.focus(window, cx);
                }
            }
            cx.notify();
            return;
        }

        match validate_user_file_stem(trimmed) {
            Ok(clean_stem) => {
                edit.submitting = true;
                let rel = edit.relative_path.clone();
                self.inline_title_edit = None;
                self.execute_rename_document(rel, clean_stem, from_enter, window, cx);
            }
            Err(msg) => {
                if from_enter {
                    edit.error_hint = Some(msg.to_string());
                    cx.notify();
                } else {
                    self.inline_title_edit = None;
                    cx.notify();
                }
            }
        }
    }

    /// After confirming the top title with Enter in Preview mode, move seamlessly into body line 1
    /// when the body has no blocks yet; otherwise restore workspace focus without disrupting reading.
    pub(crate) fn focus_body_after_preview_title_enter(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let has_no_body_blocks = self
            .current_parsed_markdown(cx)
            .is_some_and(|parsed| parsed.blocks.is_empty());
        if has_no_body_blocks {
            let doc_text = self.editor.current_text(cx);
            let span = if doc_text.trim().is_empty() {
                SourceSpan::new(0, 0)
            } else {
                SourceSpan::new(doc_text.len(), doc_text.len())
            };
            self.activate_inline_block_edit(
                BlockActivation {
                    span,
                    line: 1,
                    is_display_math: false,
                    is_table_cell: false,
                    clicked_inline_math: None,
                    click_position: None,
                },
                window,
                cx,
            );
        } else {
            self.restore_focus(window, cx);
        }
    }

    /// Renders the borderless large-title inline editor when `surface` is currently editing `source_id`.
    pub(crate) fn render_inline_title_editor(
        &self,
        source_id: SourceId,
        surface: InlineTitleSurface,
        font_family: SharedString,
        font_size: f32,
        text_color: Hsla,
        mb_px: f32,
    ) -> Option<AnyElement> {
        let edit = self.inline_title_edit.as_ref()?;
        if edit.source_id != source_id || edit.surface != surface {
            return None;
        }
        let error_hint = edit.error_hint.clone();
        let error_color = self.palette.status_err;
        let line_height_px = (font_size * 1.28).ceil();

        let input_el = Input::new(&edit.input)
            .appearance(false)
            .bordered(false)
            .w_full()
            .px_0()
            .py_0()
            .h(px(line_height_px))
            .font_family(font_family)
            .text_size(px(font_size))
            .font_weight(FontWeight::BOLD)
            .line_height(relative(1.28))
            .text_color(text_color);

        let mut container = div()
            .id(match surface {
                InlineTitleSurface::Source => "weftleaf-source-title-editor",
                InlineTitleSurface::Preview => "weftleaf-preview-title-editor",
            })
            .flex()
            .flex_col()
            .w_full()
            .mb(px(mb_px))
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_click(|_, _, cx| {
                cx.stop_propagation();
            })
            .child(input_el);

        if let Some(err) = error_hint {
            container = container.child(
                div()
                    .mt(px(4.0))
                    .text_size(px(12.0))
                    .text_color(error_color)
                    .child(err),
            );
        }

        Some(container.into_any_element())
    }

    /// Exits inline block editing, restores the rendered preview block, flushes pending real-time
    /// save if dirty, and returns focus cleanly to the host workspace.
    pub(crate) fn close_inline_block_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.inline_edit.take().is_some() {
            self.flush_active_document_if_dirty(window, cx);
            self.restore_focus(window, cx);
            cx.notify();
        }
    }

    /// Called when the main source `EditorState` gains focus so inline preview editing yields
    /// immediately.
    pub(crate) fn on_main_editor_focus(&mut self, _source_id: SourceId, cx: &mut Context<Self>) {
        if self.inline_edit.take().is_some() {
            cx.notify();
        }
    }

    /// Keeps an active inline edit only if it originated this change or still matches the main
    /// document buffer; dismisses it immediately if an independent edit shifted byte offsets.
    pub(crate) fn sync_or_dismiss_inline_edit_after_main_change(&mut self, cx: &App) {
        let should_dismiss = match self.inline_edit.as_ref() {
            Some(edit) if edit.syncing_to_main => false,
            Some(edit) => !edit.matches_main_buffer(&self.editor.current_text(cx), cx),
            None => false,
        };
        if should_dismiss {
            self.inline_edit = None;
        }
    }

    /// Single-click entry point from [`weftleaf_markdown::MarkdownView::on_block_activate`].
    pub(crate) fn activate_inline_block_edit(
        &mut self,
        activation: BlockActivation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.view_mode.is_editable_preview() {
            return;
        }
        let Some((source_id, readonly)) = self
            .session
            .as_ref()
            .map(|s| (s.source_id, s.is_readonly()))
        else {
            return;
        };

        // Commit any in-progress top title rename before moving focus into a body block so
        // clicking body line 1 right after typing a title never discards the title change.
        if self.inline_title_edit.is_some() {
            self.commit_inline_title_edit(false, window, cx);
        }

        let mut doc_text = self.editor.current_text(cx);
        let mut target_span = activation.span;
        if target_span.is_empty() && !doc_text.trim().is_empty() {
            // Starting an empty body block after frontmatter-only content: ensure a blank-line
            // separator at EOF so typing never corrupts the closing `---` fence.
            let sep = empty_body_separator(&doc_text);
            if !sep.is_empty() && !readonly {
                let eof = doc_text.len();
                let _ = self.editor.replace_byte_range(eof..eof, sep, window, cx);
                doc_text = self.editor.current_text(cx);
            }
            target_span = SourceSpan::new(doc_text.len(), doc_text.len());
        }

        let Some(raw_slice) = target_span.slice(&doc_text) else {
            return;
        };

        // Re-clicking the already active span simply focuses (or jumps to the clicked inline math).
        if let Some(existing) = self.inline_edit.as_mut()
            && existing.source_id == source_id
            && existing.span == target_span
        {
            if let Some((latex, occurrence)) = activation.clicked_inline_math.as_ref()
                && let Some(pos) = find_inline_math_cursor_offset(raw_slice, latex, *occurrence)
            {
                existing.input.update(cx, |state, cx| {
                    state.set_selected_range(pos..pos, cx);
                    state.focus(window, cx);
                });
                existing.live_math = extract_live_math_preview(
                    raw_slice,
                    Some(pos),
                    existing.started_as_display_math,
                );
            } else {
                existing.input.update(cx, |state, cx| {
                    state.focus(window, cx);
                });
            }
            cx.notify();
            return;
        }

        // Switching from another block: previous edits are already synced live into `self.editor`.
        self.inline_edit = None;

        let cursor_offset = if let Some((latex, occurrence)) =
            activation.clicked_inline_math.as_ref()
        {
            find_inline_math_cursor_offset(raw_slice, latex, *occurrence).unwrap_or(raw_slice.len())
        } else if activation.is_display_math {
            display_math_initial_cursor_offset(raw_slice)
        } else {
            raw_slice.len()
        };

        let initial = raw_slice.to_string();
        let initial_decorations = build_inline_source_decorations(raw_slice, self.palette.is_dark);
        let input = cx.new(|cx| {
            let mut state = TextareaState::new(window, cx)
                .auto_grow(1, INLINE_EDITOR_MAX_ROWS)
                .soft_wrap(true)
                .default_value(initial);
            state.set_decorations(initial_decorations, cx);
            state
        });
        input.update(cx, |state, cx| {
            state.set_selected_range(cursor_offset..cursor_offset, cx);
            state.focus(window, cx);
        });

        let live_math =
            extract_live_math_preview(raw_slice, Some(cursor_offset), activation.is_display_math);

        let input_sub =
            cx.subscribe_in(
                &input,
                window,
                move |view, _, event, window, cx| match event {
                    InputEvent::Change => view.on_inline_block_change(source_id, window, cx),
                    InputEvent::Blur => view.on_inline_block_blur(source_id, window, cx),
                    _ => {}
                },
            );
        let observe_sub = cx.observe(&input, move |view, entity, cx| {
            view.on_inline_block_observed(source_id, entity, cx);
        });

        let pointer_drag = Rc::new(RefCell::new(if activation.clicked_inline_math.is_none() {
            activation
                .click_position
                .map(|press_pos| PendingPointerDrag {
                    press_pos,
                    anchor_offset: None,
                    dragging: true,
                })
        } else {
            None
        }));

        self.inline_edit = Some(InlineBlockEdit {
            source_id,
            span: target_span,
            synced_doc_len: doc_text.len(),
            started_as_display_math: activation.is_display_math,
            is_table_cell: activation.is_table_cell,
            input,
            live_math,
            syncing_to_main: false,
            pointer_drag,
            _subscriptions: vec![input_sub, observe_sub],
        });
        cx.notify();
    }

    /// Toggles a GFM task list checkbox (`[ ]` <-> `[x]`) directly in the document buffer without
    /// opening raw Markdown source editing.
    pub(crate) fn toggle_task_checkbox(
        &mut self,
        marker_span: SourceSpan,
        next_checked: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.view_mode == crate::view_models::ViewMode::Reading {
            return;
        }
        let Some(session) = self.session.as_ref() else {
            return;
        };
        if session.is_readonly() {
            return;
        }
        let doc_text = self.editor.current_text(cx);
        let Some(current) = marker_span.slice(&doc_text) else {
            return;
        };
        if !matches!(current, "[ ]" | "[x]" | "[X]") {
            return;
        }
        let replacement = if next_checked { "[x]" } else { "[ ]" };
        if current == replacement {
            return;
        }
        self.dismiss_inline_block_edit();
        if self
            .editor
            .replace_byte_range(marker_span.range(), replacement, window, cx)
        {
            self.flush_active_document_if_dirty(window, cx);
            cx.notify();
        }
    }

    fn on_inline_block_observed(
        &mut self,
        source_id: SourceId,
        input: Entity<TextareaState>,
        cx: &mut Context<Self>,
    ) {
        let Some(edit) = self.inline_edit.as_mut() else {
            return;
        };
        if edit.source_id != source_id || edit.input != input {
            return;
        }
        let (text, cursor) = {
            let state = input.read(cx);
            (state.value(), state.selected_range().end)
        };
        let next_math =
            extract_live_math_preview(text.as_ref(), Some(cursor), edit.started_as_display_math);
        if next_math != edit.live_math {
            edit.live_math = next_math;
            cx.notify();
        }
    }

    fn on_inline_block_change(
        &mut self,
        source_id: SourceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.session.as_ref() else {
            self.inline_edit = None;
            return;
        };
        if session.source_id != source_id {
            self.inline_edit = None;
            return;
        }
        let is_readonly = session.is_readonly();

        let Some((
            old_span,
            expected_doc_len,
            raw_block_text,
            selected_range,
            is_composing,
            started_as_display_math,
            is_table_cell,
        )) = self.inline_edit.as_ref().and_then(|edit| {
            if edit.source_id != source_id {
                return None;
            }
            let state = edit.input.read(cx);
            Some((
                edit.span,
                edit.synced_doc_len,
                state.value().to_string(),
                state.selected_range(),
                state.is_composing(),
                edit.started_as_display_math,
                edit.is_table_cell,
            ))
        })
        else {
            return;
        };
        let cursor = selected_range.end;

        let new_block_text = if is_table_cell {
            sanitize_table_cell_text(&raw_block_text)
        } else {
            raw_block_text
        };

        let next_math =
            extract_live_math_preview(&new_block_text, Some(cursor), started_as_display_math);
        let next_decorations =
            build_inline_source_decorations(&new_block_text, self.palette.is_dark);
        if let Some(edit) = self.inline_edit.as_mut() {
            edit.live_math = next_math;
            edit.input.update(cx, |state, cx| {
                state.set_decorations(next_decorations, cx);
            });
        }
        if is_readonly {
            cx.notify();
            return;
        }

        let doc_text = self.editor.current_text(cx);
        if doc_text.len() != expected_doc_len {
            self.inline_edit = None;
            cx.notify();
            return;
        }
        let Some(current_slice) = old_span.slice(&doc_text) else {
            self.inline_edit = None;
            cx.notify();
            return;
        };
        if current_slice == new_block_text {
            cx.notify();
            return;
        }

        let Some((new_span, new_doc_len)) =
            compute_replaced_span(old_span, doc_text.len(), new_block_text.len())
        else {
            self.inline_edit = None;
            cx.notify();
            return;
        };

        if let Some(edit) = self.inline_edit.as_mut() {
            edit.span = new_span;
            edit.synced_doc_len = new_doc_len;
            edit.syncing_to_main = true;
        }

        let replaced =
            self.editor
                .replace_byte_range(old_span.range(), &new_block_text, window, cx);

        if let Some(edit) = self.inline_edit.as_mut() {
            edit.syncing_to_main = false;
        }
        if !replaced {
            self.inline_edit = None;
            cx.notify();
            return;
        }

        // In Preview mode, when the user completes a single-line heading with Enter or finishes a
        // top-level block with a blank line (outside open fences/math/frontmatter), immediately
        // release the completed prefix so MarkdownView renders it live while the caret continues
        // seamlessly on the new line.
        if !is_table_cell
            && !is_composing
            && selected_range.start == selected_range.end
            && let Some(split_at) =
                compute_inline_block_split(&new_block_text, cursor, new_span.start)
        {
            let remaining = new_block_text[split_at..].to_string();
            let remaining_span = SourceSpan::new(new_span.start + split_at, new_span.end);
            let next_cursor = cursor.saturating_sub(split_at).min(remaining.len());
            let next_live_math = extract_live_math_preview(&remaining, Some(next_cursor), false);
            let remaining_decorations =
                build_inline_source_decorations(&remaining, self.palette.is_dark);

            if let Some(edit) = self.inline_edit.as_mut() {
                edit.span = remaining_span;
                edit.started_as_display_math = false;
                edit.live_math = next_live_math;
                edit.input.update(cx, |state, cx| {
                    state.set_value(remaining, window, cx);
                    state.set_selected_range(next_cursor..next_cursor, cx);
                    state.set_decorations(remaining_decorations, cx);
                });
            }
        }
        cx.notify();
    }

    fn on_inline_block_blur(
        &mut self,
        source_id: SourceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .session
            .as_ref()
            .is_none_or(|s| s.source_id != source_id)
        {
            return;
        }
        self.flush_active_document_if_dirty(window, cx);
    }

    pub(crate) fn refresh_inline_edit_decorations(&self, cx: &mut App) {
        let Some(edit) = self.inline_edit.as_ref() else {
            return;
        };
        let is_dark = self.palette.is_dark;
        let text = edit.input.read(cx).value().to_string();
        let decorations = build_inline_source_decorations(&text, is_dark);
        edit.input.update(cx, |state, cx| {
            state.set_decorations(decorations, cx);
        });
    }

    /// Renders the frameless inline source editor (and simultaneous live math preview when editing
    /// a display or inline math formula) to be spliced into [`weftleaf_markdown::MarkdownView`].
    ///
    /// Returns `(span, is_table_cell, element)`.
    pub(crate) fn render_inline_block_editor(
        &self,
        source_id: SourceId,
        md_theme: &MarkdownTheme,
        readonly: bool,
        cx: &Context<Self>,
    ) -> Option<(SourceSpan, bool, AnyElement)> {
        let edit = self.inline_edit.as_ref()?;
        if edit.source_id != source_id {
            return None;
        }

        let current_text = edit.input.read(cx).value();
        let typo = if edit.is_table_cell {
            InlineBlockTypography {
                font_family: md_theme.body_font_family.clone(),
                font_size: (md_theme.base_font_size - 1.5).max(11.0),
                font_weight: FontWeight::NORMAL,
                line_height: 1.48,
                text_color: md_theme.text_primary,
                margin_top: 0.0,
                margin_bottom: 0.0,
                surface: InlineSurface::Plain,
            }
        } else {
            detect_block_typography(current_text.as_ref(), md_theme)
        };
        let live_math = edit.live_math.clone();

        let weak_for_paste = cx.entity().downgrade();
        let input_for_paste = edit.input.clone();
        let textarea = Textarea::new(&edit.input)
            .appearance(false)
            .bordered(false)
            .readonly(readonly)
            .w_full()
            .font_family(typo.font_family)
            .text_size(px(typo.font_size))
            .font_weight(typo.font_weight)
            .line_height(relative(typo.line_height))
            .text_color(typo.text_color)
            .on_paste(move |clipboard, window, cx| {
                weak_for_paste
                    .update(cx, |view, cx| {
                        view.handle_editor_paste(
                            clipboard,
                            PasteInsertTarget::InlineBlock(input_for_paste.clone()),
                            window,
                            cx,
                        )
                    })
                    .unwrap_or(false)
            });

        // Paddings/borders mirror `MarkdownView`'s rendered cards so toggling into source keeps the box.
        let editor_row = div().flex().flex_col().w_full().child(textarea);
        let editor_row = match typo.surface {
            InlineSurface::Plain => editor_row,
            InlineSurface::Quote => editor_row
                .py(px(10.0))
                .px(px(14.0))
                .rounded_r(radius::LG)
                .bg(md_theme.blockquote_bg)
                .border_l_4()
                .border_color(md_theme.blockquote_bar),
            InlineSurface::Callout(kind) => {
                let colors = md_theme.callout_colors(kind);
                editor_row
                    .px(px(18.0))
                    .py(px(12.0))
                    .rounded(radius::LG)
                    .bg(colors.bg)
                    .border_1()
                    .border_color(colors.border)
            }
            InlineSurface::Code => editor_row
                .px(px(12.0))
                .py(px(10.0))
                .rounded(radius::LG)
                .bg(md_theme.code_bg)
                .border_1()
                .border_color(md_theme.code_border),
        };

        let mut container = div()
            .id("md-inline-block-editor")
            .flex()
            .flex_col()
            .w_full()
            .mt(px(typo.margin_top))
            .mb(px(typo.margin_bottom))
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_click(|_, _, cx| {
                cx.stop_propagation();
            })
            .child(editor_row);

        if edit.pointer_drag.borrow().is_some() {
            let drag_state = Rc::clone(&edit.pointer_drag);
            let input_for_drag = edit.input.clone();
            container = container.child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, cx| {
                        let bottom_y = bounds.origin.y;
                        let need_anchor = drag_state
                            .borrow()
                            .as_ref()
                            .is_some_and(|d| d.anchor_offset.is_none());
                        if need_anchor {
                            let (press_pos, dragging) = {
                                let guard = drag_state.borrow();
                                match guard.as_ref() {
                                    Some(d) => (d.press_pos, d.dragging),
                                    None => return,
                                }
                            };
                            let anchor = resolve_pointer_offset(
                                input_for_drag.read(cx),
                                press_pos,
                                bottom_y,
                            );
                            if let Some(d) = drag_state.borrow_mut().as_mut() {
                                d.anchor_offset = Some(anchor);
                            }
                            let head = if dragging {
                                resolve_pointer_offset(
                                    input_for_drag.read(cx),
                                    window.mouse_position(),
                                    bottom_y,
                                )
                            } else {
                                anchor
                            };
                            let (range, reversed) = ordered_selection(anchor, head);
                            let input_deferred = input_for_drag.clone();
                            window.defer(cx, move |_window, cx| {
                                input_deferred.update(cx, |state, cx| {
                                    state.set_selected_range_with_direction(range, reversed, cx);
                                });
                            });
                        }

                        if drag_state.borrow().as_ref().is_some_and(|d| d.dragging) {
                            let drag_move = Rc::clone(&drag_state);
                            let input_move = input_for_drag.clone();
                            window.on_mouse_event(
                                move |event: &MouseMoveEvent, _phase, _window, cx| {
                                    let anchor = {
                                        let mut guard = drag_move.borrow_mut();
                                        let Some(d) = guard.as_mut() else {
                                            return;
                                        };
                                        if !d.dragging {
                                            return;
                                        }
                                        if event.pressed_button != Some(MouseButton::Left) {
                                            *guard = None;
                                            return;
                                        }
                                        d.anchor_offset
                                    };
                                    let head = resolve_pointer_offset(
                                        input_move.read(cx),
                                        event.position,
                                        bottom_y,
                                    );
                                    let anchor = anchor.unwrap_or(head);
                                    let (range, reversed) = ordered_selection(anchor, head);
                                    input_move.update(cx, |state, cx| {
                                        state
                                            .set_selected_range_with_direction(range, reversed, cx);
                                    });
                                },
                            );

                            let drag_up = Rc::clone(&drag_state);
                            window.on_mouse_event(
                                move |_event: &MouseUpEvent, _phase, _window, _cx| {
                                    *drag_up.borrow_mut() = None;
                                },
                            );
                        }
                    },
                )
                .size_0(),
            );
        }

        if let Some(preview) = live_math {
            let input_for_refocus = edit.input.clone();
            let math_panel = match preview {
                LiveMathPreview::Display(latex) => {
                    let body = if latex.trim().is_empty() {
                        div()
                            .text_size(px(12.5))
                            .text_color(md_theme.text_muted)
                            .child("输入 LaTeX 公式，此处将实时渲染…")
                            .into_any_element()
                    } else {
                        MathView::display(&latex, md_theme.math.clone()).into_any_element()
                    };
                    HorizontalScrollBox::new("md-inline-math-live-display", body, md_theme.is_dark)
                        .center_when_fits(true)
                        .pad_x(px(12.0))
                        .pad_top(px(10.0))
                        .pad_bottom(px(14.0))
                        .rounded(radius::MD)
                        .on_mouse_down(Rc::new(move |_, window, cx| {
                            input_for_refocus.update(cx, |state, cx| {
                                state.focus(window, cx);
                            });
                        }))
                        .into_any_element()
                }
                LiveMathPreview::Inline(latex) => {
                    let body = if latex.trim().is_empty() {
                        div()
                            .text_size(px(12.0))
                            .text_color(md_theme.text_muted)
                            .child("输入行内 LaTeX 公式…")
                            .into_any_element()
                    } else {
                        MathView::inline(
                            &latex,
                            md_theme.base_font_size * 1.08,
                            md_theme.math.clone(),
                        )
                        .into_any_element()
                    };
                    let row = div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(10.0))
                        .child(
                            div()
                                .flex_none()
                                .px(px(6.0))
                                .py(px(1.5))
                                .rounded(radius::XS)
                                .bg(md_theme.bg)
                                .text_size(px(10.5))
                                .text_color(md_theme.text_muted)
                                .child("公式预览"),
                        )
                        .child(div().flex_shrink_0().child(body));
                    HorizontalScrollBox::new("md-inline-math-live-inline", row, md_theme.is_dark)
                        .pad_x(px(10.0))
                        .pad_top(px(6.0))
                        .pad_bottom(px(12.0))
                        .rounded(radius::SM)
                        .bg(md_theme.surface_subtle)
                        .on_mouse_down(Rc::new(move |_, window, cx| {
                            input_for_refocus.update(cx, |state, cx| {
                                state.focus(window, cx);
                            });
                        }))
                        .into_any_element()
                }
            };
            container = container.child(div().w_full().mt(px(6.0)).child(math_panel));
        }

        Some((edit.span, edit.is_table_cell, container.into_any_element()))
    }
}

/// Determines whether the leading completed block(s) inside an inline preview `Textarea` should be
/// released back to `MarkdownView` for immediate live rendering while keeping the caret active on
/// the trailing line.
///
/// Iteratively releases all completed leading blocks before `cursor` (e.g. a pasted heading plus
/// paragraph), returning the total relative UTF-8 byte offset `split_at`
/// (`0 < split_at <= cursor <= text.len()`).
fn compute_inline_block_split(
    text: &str,
    cursor: usize,
    block_start_in_doc: usize,
) -> Option<usize> {
    if cursor == 0 || cursor > text.len() || !text.is_char_boundary(cursor) {
        return None;
    }
    let mut total = 0usize;
    while let Some(step) =
        compute_inline_block_split_once(&text[total..], cursor - total, block_start_in_doc + total)
    {
        if step == 0 || total + step > cursor {
            break;
        }
        total += step;
    }
    (total > 0).then_some(total)
}

fn compute_inline_block_split_once(
    text: &str,
    cursor: usize,
    block_start_in_doc: usize,
) -> Option<usize> {
    if cursor == 0 || cursor > text.len() || !text.is_char_boundary(cursor) {
        return None;
    }

    let first_nl = text.find('\n')?;
    let first_after_nl = first_nl + 1;
    if cursor < first_after_nl {
        return None;
    }

    let first_line = text[..first_nl]
        .strip_suffix('\r')
        .unwrap_or(&text[..first_nl]);
    let first_trimmed = first_line.trim_start_matches([' ', '\t']);

    // 1. Leading blank line before the caret: advance span past it so the new line never inherits
    //    stale leading newlines that break heading/block typography.
    if first_trimmed.is_empty() {
        return Some(first_after_nl);
    }

    // 2. Single-line ATX heading (`#`..`######`): pressing Enter always terminates an ATX heading
    //    in CommonMark, so release it immediately to render as a real heading.
    if leading_indent_columns(first_line) < 4 && parse_atx_heading_level(first_trimmed).is_some() {
        return Some(first_after_nl);
    }

    // 3. Blank-line termination (`\n\n` / `\r\n\r\n`) outside open fenced code blocks, display
    //    math blocks, or YAML frontmatter.
    let mut pos = 0usize;
    let mut line_idx = 0usize;
    let mut saw_non_empty = false;
    let mut in_code_fence: Option<(u8, usize)> = None;
    let mut in_display_math = false;
    let mut in_frontmatter = false;
    let mut split_candidate: Option<usize> = None;

    while pos < text.len() {
        let rest = &text[pos..];
        let Some(rel_nl) = rest.find('\n') else {
            break;
        };
        let line_end = pos + rel_nl;
        let after_nl = line_end + 1;
        if after_nl > cursor {
            break;
        }
        let line = text[pos..line_end]
            .strip_suffix('\r')
            .unwrap_or(&text[pos..line_end]);
        let trimmed = line.trim();

        if line_idx == 0 && block_start_in_doc == 0 && trimmed == "---" {
            in_frontmatter = true;
            saw_non_empty = true;
        } else if in_frontmatter {
            if trimmed == "---" || trimmed == "..." {
                in_frontmatter = false;
            }
        } else if let Some((fence_ch, fence_len)) = in_code_fence {
            if is_closing_code_fence(line, fence_ch, fence_len) {
                in_code_fence = None;
            }
        } else if in_display_math {
            if trimmed == "$$" {
                in_display_math = false;
            }
        } else if trimmed.is_empty() {
            if saw_non_empty {
                split_candidate = Some(after_nl);
            }
        } else {
            saw_non_empty = true;
            if let Some((fence_ch, fence_len, _)) = parse_opening_code_fence(line) {
                in_code_fence = Some((fence_ch, fence_len));
            } else if trimmed == "$$" {
                in_display_math = true;
            }
        }

        pos = after_nl;
        line_idx += 1;
    }

    split_candidate
}

fn empty_body_separator(doc_text: &str) -> &'static str {
    if doc_text.trim().is_empty() || doc_text.ends_with("\r\n\r\n") || doc_text.ends_with("\n\n") {
        ""
    } else if doc_text.ends_with("\r\n") {
        "\r\n"
    } else if doc_text.ends_with('\n') {
        "\n"
    } else if doc_text.contains("\r\n") {
        "\r\n\r\n"
    } else {
        "\n\n"
    }
}

fn sanitize_table_cell_text(raw: &str) -> String {
    if !raw.contains(['\n', '\r']) {
        return raw.to_string();
    }
    raw.replace("\r\n", " ").replace(['\n', '\r'], " ")
}

fn resolve_pointer_offset(
    state: &TextareaState,
    position: Point<Pixels>,
    editor_bottom_y: Pixels,
) -> usize {
    if let Some(InputHit {
        area: InputHitArea::Text { offset, .. },
        ..
    }) = state.hit_test(position)
    {
        return offset;
    }
    if position.y >= editor_bottom_y {
        state.value().len()
    } else {
        0
    }
}

fn ordered_selection(anchor: usize, head: usize) -> (std::ops::Range<usize>, bool) {
    if head < anchor {
        (head..anchor, true)
    } else {
        (anchor..head, false)
    }
}

struct InlineBlockTypography {
    font_family: SharedString,
    font_size: f32,
    font_weight: FontWeight,
    line_height: f32,
    text_color: Hsla,
    margin_top: f32,
    margin_bottom: f32,
    surface: InlineSurface,
}

/// Visual container the inline editor wears so it keeps the rendered block's shape while editing.
#[derive(Debug, Clone, Copy, PartialEq)]
enum InlineSurface {
    Plain,
    Quote,
    Callout(CalloutKind),
    Code,
}

fn leading_indent_columns(line: &str) -> usize {
    let mut cols = 0usize;
    for b in line.bytes() {
        match b {
            b' ' => cols += 1,
            b'\t' => cols += 4 - (cols % 4),
            _ => break,
        }
    }
    cols
}

fn detect_block_typography(text: &str, md_theme: &MarkdownTheme) -> InlineBlockTypography {
    let trimmed_start = text.trim_start_matches([' ', '\t']);
    let is_indented_code = !trimmed_start.is_empty() && leading_indent_columns(text) >= 4;

    // Single-line ATX heading matches the rendered heading's typography seamlessly.
    // CommonMark only allows 0-3 leading spaces before `#`; >=4 columns is an indented code block.
    if !is_indented_code
        && !text.contains('\n')
        && let Some(level) = parse_atx_heading_level(trimmed_start)
    {
        let (font_size, mt, mb, weight, color) = md_theme.heading_metrics(level, false);
        return InlineBlockTypography {
            font_family: md_theme.body_font_family.clone(),
            font_size,
            font_weight: weight,
            line_height: 1.38,
            text_color: color,
            margin_top: mt,
            margin_bottom: mb,
            surface: InlineSurface::Plain,
        };
    }

    // Fenced/indented code blocks, display math, frontmatter, and Markdown tables use monospace.
    let is_mono_block = is_indented_code
        || trimmed_start.starts_with("```")
        || trimmed_start.starts_with("~~~")
        || trimmed_start.starts_with("$$")
        || trimmed_start.starts_with('|')
        || (text.contains('\n') && trimmed_start.starts_with("---"));

    let is_fenced_code = trimmed_start.starts_with("```") || trimmed_start.starts_with("~~~");
    if is_fenced_code {
        // Same metrics as `CodeBlockView` rows.
        return InlineBlockTypography {
            font_family: md_theme.mono_font_family.clone(),
            font_size: (md_theme.base_font_size - 2.0).max(12.5),
            font_weight: FontWeight::NORMAL,
            line_height: 1.58,
            text_color: md_theme.syntax.plain,
            margin_top: 8.0,
            margin_bottom: 8.0,
            surface: InlineSurface::Code,
        };
    }

    if is_mono_block {
        return InlineBlockTypography {
            font_family: md_theme.mono_font_family.clone(),
            font_size: (md_theme.base_font_size * 0.92).clamp(11.0, 28.0),
            font_weight: FontWeight::NORMAL,
            line_height: 1.55,
            text_color: md_theme.text_primary,
            margin_top: 4.0,
            margin_bottom: 4.0,
            surface: InlineSurface::Plain,
        };
    }

    let surface = match trimmed_start.strip_prefix('>') {
        None => InlineSurface::Plain,
        Some(rest) => match rest.trim_start().strip_prefix("[!") {
            Some(kw) => InlineSurface::Callout(CalloutKind::from_keyword(
                kw.split(']').next().unwrap_or_default(),
            )),
            None => InlineSurface::Quote,
        },
    };
    let quoted = surface != InlineSurface::Plain;
    InlineBlockTypography {
        font_family: md_theme.body_font_family.clone(),
        font_size: md_theme.base_font_size,
        font_weight: FontWeight::NORMAL,
        line_height: md_theme.line_height_ratio.clamp(1.35, 1.95),
        text_color: md_theme.text_primary,
        margin_top: if quoted { 8.0 } else { 4.0 },
        margin_bottom: if quoted { 8.0 } else { 4.0 },
        surface,
    }
}

fn parse_atx_heading_level(line: &str) -> Option<u8> {
    let bytes = line.as_bytes();
    let mut hashes = 0usize;
    while hashes < bytes.len() && hashes < 6 && bytes[hashes] == b'#' {
        hashes += 1;
    }
    if hashes == 0 {
        return None;
    }
    match bytes.get(hashes) {
        None | Some(b' ' | b'\t') => Some(hashes as u8),
        _ => None,
    }
}

#[derive(Clone, Copy)]
struct InlineSyntaxColors {
    md_syntax: Hsla,
    latex_bg: Hsla,
    latex_delim: Hsla,
    latex_cmd: Hsla,
    latex_script_op: Hsla,
    latex_ident: Hsla,
    latex_number: Hsla,
    latex_brace: Hsla,
    latex_operator: Hsla,
    latex_comment: Hsla,
}

impl InlineSyntaxColors {
    fn for_theme(is_dark: bool) -> Self {
        if is_dark {
            Self {
                md_syntax: rgb(0x6B7280).into(),
                latex_bg: rgba(0xA78BFA22).into(),
                latex_delim: rgb(0xC4B5FD).into(),
                latex_cmd: rgb(0xF472B6).into(),
                latex_script_op: rgb(0xFB7185).into(),
                latex_ident: rgb(0x2DD4BF).into(),
                latex_number: rgb(0xFB923C).into(),
                latex_brace: rgb(0x94A3B8).into(),
                latex_operator: rgb(0xCBD5E1).into(),
                latex_comment: rgb(0x64748B).into(),
            }
        } else {
            Self {
                md_syntax: rgb(0x9CA3AF).into(),
                latex_bg: rgba(0x7C3AED16).into(),
                latex_delim: rgb(0x7C3AED).into(),
                latex_cmd: rgb(0xD62865).into(),
                latex_script_op: rgb(0xD62865).into(),
                latex_ident: rgb(0x0D9488).into(),
                latex_number: rgb(0xC2410C).into(),
                latex_brace: rgb(0x64748B).into(),
                latex_operator: rgb(0x475569).into(),
                latex_comment: rgb(0x94A3B8).into(),
            }
        }
    }
}

fn fg_style(color: Hsla) -> HighlightStyle {
    HighlightStyle {
        color: Some(color),
        ..HighlightStyle::default()
    }
}

fn bg_style(color: Hsla) -> HighlightStyle {
    HighlightStyle {
        background_color: Some(color),
        ..HighlightStyle::default()
    }
}

/// Computes Markdown (muted gray syntax markers) and LaTeX (colorful math tokens) decorations for
/// the frameless inline preview source editor.
fn build_inline_source_decorations(text: &str, is_dark: bool) -> Vec<TextDecoration> {
    let colors = InlineSyntaxColors::for_theme(is_dark);
    let mut out = Vec::new();
    let bytes = text.as_bytes();

    // (fence_char, fence_len, is_math_fence)
    let mut code_fence: Option<(u8, usize, bool)> = None;
    let mut in_display_math = false;

    let mut pos = 0usize;
    while pos < bytes.len() {
        let line_start = pos;
        let line_end = bytes[pos..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(bytes.len(), |rel| pos + rel);
        let content_end = if line_end > line_start && bytes[line_end - 1] == b'\r' {
            line_end - 1
        } else {
            line_end
        };
        let line = &text[line_start..content_end];

        if let Some((fence_ch, fence_len, is_math_fence)) = code_fence {
            if is_closing_code_fence(line, fence_ch, fence_len) {
                push_decoration(
                    &mut out,
                    line_start..content_end,
                    fg_style(colors.md_syntax),
                );
                code_fence = None;
            } else if is_math_fence {
                highlight_latex_body(text, line_start, content_end, &colors, &mut out);
            }
        } else if in_display_math {
            let trimmed = line.trim();
            if trimmed == "$$" {
                if let Some(rel) = line.find("$$") {
                    let s = line_start + rel;
                    push_decoration(&mut out, s..s + 2, fg_style(colors.latex_delim));
                }
                in_display_math = false;
            } else {
                highlight_latex_body(text, line_start, content_end, &colors, &mut out);
            }
        } else if let Some((fence_ch, fence_len, is_math_fence)) = parse_opening_code_fence(line) {
            push_decoration(
                &mut out,
                line_start..content_end,
                fg_style(colors.md_syntax),
            );
            code_fence = Some((fence_ch, fence_len, is_math_fence));
        } else if line.trim() == "$$" {
            if let Some(rel) = line.find("$$") {
                let s = line_start + rel;
                push_decoration(&mut out, s..s + 2, fg_style(colors.latex_delim));
            }
            in_display_math = true;
        } else if is_horizontal_rule(line) || is_table_separator_row(line) {
            push_decoration(
                &mut out,
                line_start..content_end,
                fg_style(colors.md_syntax),
            );
        } else {
            let inline_start =
                highlight_line_prefixes(text, line_start, content_end, &colors, &mut out);
            let is_table_row = line.trim_start().starts_with('|');
            highlight_inline_markdown_and_latex(
                text,
                inline_start,
                content_end,
                is_table_row,
                &colors,
                &mut out,
            );
        }

        pos = if line_end < bytes.len() {
            line_end + 1
        } else {
            bytes.len()
        };
    }

    out
}

fn push_decoration(
    out: &mut Vec<TextDecoration>,
    range: std::ops::Range<usize>,
    style: HighlightStyle,
) {
    if range.start < range.end {
        out.push(TextDecoration::new(range, style));
    }
}

fn parse_opening_code_fence(line: &str) -> Option<(u8, usize, bool)> {
    let trimmed = line.trim_start_matches(' ');
    let indent = line.len() - trimmed.len();
    if indent > 3 {
        return None;
    }
    let bytes = trimmed.as_bytes();
    let ch = *bytes.first()?;
    if ch != b'`' && ch != b'~' {
        return None;
    }
    let len = bytes.iter().take_while(|&&b| b == ch).count();
    if len < 3 {
        return None;
    }
    let info = trimmed[len..].trim();
    if ch == b'`' && info.contains('`') {
        return None;
    }
    let lang = info.split_whitespace().next().unwrap_or("");
    let is_math = matches!(
        lang.to_ascii_lowercase().as_str(),
        "math" | "latex" | "katex"
    );
    Some((ch, len, is_math))
}

fn is_closing_code_fence(line: &str, fence_ch: u8, min_len: usize) -> bool {
    let trimmed = line.trim_start_matches(' ');
    let indent = line.len() - trimmed.len();
    if indent > 3 {
        return false;
    }
    let bytes = trimmed.as_bytes();
    let len = bytes.iter().take_while(|&&b| b == fence_ch).count();
    len >= min_len && trimmed[len..].trim().is_empty()
}

fn is_horizontal_rule(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.len() < 3 {
        return false;
    }
    let first = match trimmed.as_bytes().first().copied() {
        Some(ch @ (b'-' | b'*' | b'_')) => ch,
        _ => return false,
    };
    let mut count = 0usize;
    for &b in trimmed.as_bytes() {
        if b == first {
            count += 1;
        } else if b != b' ' && b != b'\t' {
            return false;
        }
    }
    count >= 3
}

fn is_table_separator_row(line: &str) -> bool {
    let trimmed = line.trim();
    if !trimmed.contains('|') || !trimmed.contains('-') {
        return false;
    }
    trimmed
        .bytes()
        .all(|b| matches!(b, b'|' | b'-' | b':' | b' ' | b'\t'))
}

/// Highlights leading Markdown block markers (`>`, `##`, `-`, `1.`, `[x]`, `[^id]:`) in muted gray
/// and returns the byte offset where inline scanning should begin.
fn highlight_line_prefixes(
    text: &str,
    line_start: usize,
    line_end: usize,
    colors: &InlineSyntaxColors,
    out: &mut Vec<TextDecoration>,
) -> usize {
    let bytes = text.as_bytes();
    let mut i = line_start;

    // 1. Blockquote markers (`>`) — may be nested (`> > `)
    loop {
        let mut j = i;
        while j < line_end && matches!(bytes[j], b' ' | b'\t') {
            j += 1;
        }
        if j < line_end && bytes[j] == b'>' {
            push_decoration(out, j..j + 1, fg_style(colors.md_syntax));
            i = j + 1;
            if i < line_end && bytes[i] == b' ' {
                i += 1;
            }
        } else {
            break;
        }
    }

    // Skip leading indentation before heading/list/footnote markers
    let mut cur = i;
    while cur < line_end && matches!(bytes[cur], b' ' | b'\t') {
        cur += 1;
    }

    // 2. ATX heading (`#`..`######` + space/end)
    if let Some(level) = parse_atx_heading_level(&text[cur..line_end]) {
        let hash_end = cur + usize::from(level);
        push_decoration(out, cur..hash_end, fg_style(colors.md_syntax));

        // Optional closing ATX hashes (` ##`)
        let trimmed_end = text[hash_end..line_end].trim_end_matches([' ', '\t']).len() + hash_end;
        let mut back = trimmed_end;
        while back > hash_end && bytes[back - 1] == b'#' {
            back -= 1;
        }
        if back < trimmed_end && back > hash_end && matches!(bytes[back - 1], b' ' | b'\t') {
            push_decoration(out, back..trimmed_end, fg_style(colors.md_syntax));
        }
        return hash_end;
    }

    // 3. Footnote definition `[^id]:`
    if cur + 3 < line_end
        && bytes[cur] == b'['
        && bytes[cur + 1] == b'^'
        && let Some(rel) = text[cur + 2..line_end].find("]:")
    {
        let close = cur + 2 + rel;
        push_decoration(out, cur..cur + 2, fg_style(colors.md_syntax));
        push_decoration(out, close..close + 2, fg_style(colors.md_syntax));
        return close + 2;
    }

    // 4. Unordered list marker (`- `, `* `, `+ `)
    if cur + 1 < line_end
        && matches!(bytes[cur], b'-' | b'*' | b'+')
        && matches!(bytes[cur + 1], b' ' | b'\t')
    {
        push_decoration(out, cur..cur + 1, fg_style(colors.md_syntax));
        cur += 2;
        cur = highlight_task_checkbox(bytes, cur, line_end, colors, out);
        return cur;
    }

    // 5. Ordered list marker (`1. `, `2) `)
    let digit_start = cur;
    while cur < line_end && bytes[cur].is_ascii_digit() {
        cur += 1;
    }
    if cur > digit_start
        && cur + 1 < line_end
        && matches!(bytes[cur], b'.' | b')')
        && matches!(bytes[cur + 1], b' ' | b'\t')
    {
        push_decoration(out, digit_start..cur + 1, fg_style(colors.md_syntax));
        cur += 2;
        cur = highlight_task_checkbox(bytes, cur, line_end, colors, out);
        return cur;
    }

    i
}

fn highlight_task_checkbox(
    bytes: &[u8],
    mut cur: usize,
    line_end: usize,
    colors: &InlineSyntaxColors,
    out: &mut Vec<TextDecoration>,
) -> usize {
    while cur < line_end && bytes[cur] == b' ' {
        cur += 1;
    }
    if cur + 3 <= line_end
        && bytes[cur] == b'['
        && matches!(bytes[cur + 1], b' ' | b'x' | b'X')
        && bytes[cur + 2] == b']'
        && (cur + 3 == line_end || matches!(bytes[cur + 3], b' ' | b'\t'))
    {
        push_decoration(out, cur..cur + 3, fg_style(colors.md_syntax));
        return cur + 3;
    }
    cur
}

fn highlight_inline_markdown_and_latex(
    text: &str,
    start: usize,
    end: usize,
    is_table_row: bool,
    colors: &InlineSyntaxColors,
    out: &mut Vec<TextDecoration>,
) {
    let bytes = text.as_bytes();
    let mut i = start;

    while i < end {
        let b = bytes[i];

        // 1. Backslash escape (`\*`, `\$`, `\[`, etc.)
        if b == b'\\' && i + 1 < end && bytes[i + 1].is_ascii_punctuation() {
            push_decoration(out, i..i + 1, fg_style(colors.md_syntax));
            i += 2;
            continue;
        }

        // 2. Inline code (`` `...` ``)
        if b == b'`' {
            let tick_len = bytes[i..end].iter().take_while(|&&c| c == b'`').count();
            let content_start = i + tick_len;
            if let Some(close_start) = find_matching_backticks(bytes, content_start, end, tick_len)
            {
                push_decoration(out, i..content_start, fg_style(colors.md_syntax));
                push_decoration(
                    out,
                    close_start..close_start + tick_len,
                    fg_style(colors.md_syntax),
                );
                i = close_start + tick_len;
                continue;
            }
            i = content_start;
            continue;
        }

        // 3. Single-line display math (`$$...$$`) or inline math (`$...$`)
        if b == b'$' {
            if i + 1 < end && bytes[i + 1] == b'$' {
                if let Some(close_start) = find_closing_double_dollar(bytes, i + 2, end) {
                    push_decoration(out, i..i + 2, fg_style(colors.latex_delim));
                    push_decoration(out, i + 2..close_start, bg_style(colors.latex_bg));
                    highlight_latex_body(text, i + 2, close_start, colors, out);
                    push_decoration(
                        out,
                        close_start..close_start + 2,
                        fg_style(colors.latex_delim),
                    );
                    i = close_start + 2;
                    continue;
                }
            } else if i + 1 < end
                && !matches!(bytes[i + 1], b' ' | b'\t')
                && let Some(close_pos) = find_closing_single_dollar(bytes, i + 1, end)
            {
                push_decoration(out, i..i + 1, fg_style(colors.latex_delim));
                push_decoration(out, i + 1..close_pos, bg_style(colors.latex_bg));
                highlight_latex_body(text, i + 1, close_pos, colors, out);
                push_decoration(out, close_pos..close_pos + 1, fg_style(colors.latex_delim));
                i = close_pos + 1;
                continue;
            }
            i += 1;
            continue;
        }

        // 4. Wikilink `[[target|alias]]` or embed `![[target]]`
        if (b == b'!' && i + 2 < end && bytes[i + 1] == b'[' && bytes[i + 2] == b'[')
            || (b == b'[' && i + 1 < end && bytes[i + 1] == b'[')
        {
            let open_len = if b == b'!' { 3 } else { 2 };
            if let Some(rel_close) = text[i + open_len..end].find("]]") {
                let close = i + open_len + rel_close;
                push_decoration(out, i..i + open_len, fg_style(colors.md_syntax));
                if let Some(pipe_rel) = text[i + open_len..close].find('|') {
                    let pipe = i + open_len + pipe_rel;
                    push_decoration(out, pipe..pipe + 1, fg_style(colors.md_syntax));
                }
                push_decoration(out, close..close + 2, fg_style(colors.md_syntax));
                i = close + 2;
                continue;
            }
        }

        // 5. Markdown image/link `![alt](url)` or `[text](url)`
        if (b == b'!' && i + 1 < end && bytes[i + 1] == b'[') || b == b'[' {
            let open_len = if b == b'!' { 2 } else { 1 };
            if let Some((close_bracket, close_paren)) =
                find_markdown_link_bounds(bytes, i + open_len, end)
            {
                push_decoration(out, i..i + open_len, fg_style(colors.md_syntax));
                // Recursively highlight inline syntax inside link label
                highlight_inline_markdown_and_latex(
                    text,
                    i + open_len,
                    close_bracket,
                    false,
                    colors,
                    out,
                );
                // Gray out `](url)`
                push_decoration(
                    out,
                    close_bracket..close_paren + 1,
                    fg_style(colors.md_syntax),
                );
                i = close_paren + 1;
                continue;
            }
        }

        // 6. Table pipe `|`
        if is_table_row && b == b'|' {
            push_decoration(out, i..i + 1, fg_style(colors.md_syntax));
            i += 1;
            continue;
        }

        // 7. Paired inline delimiters (`***`, `___`, `**`, `__`, `~~`, `==`, `*`, `_`)
        if matches!(b, b'*' | b'_' | b'~' | b'=') {
            let run_len = bytes[i..end].iter().take_while(|&&c| c == b).count();
            let valid_delim = match b {
                b'*' => run_len <= 3,
                b'_' => {
                    let prev_alnum = i > start && bytes[i - 1].is_ascii_alphanumeric();
                    let next_alnum =
                        i + run_len < end && bytes[i + run_len].is_ascii_alphanumeric();
                    run_len <= 3 && !(prev_alnum && next_alnum)
                }
                b'~' | b'=' => run_len == 2,
                _ => false,
            };
            if valid_delim
                && i + run_len < end
                && !matches!(bytes[i + run_len], b' ' | b'\t')
                && let Some(close_pos) =
                    find_closing_inline_delim(bytes, i + run_len, end, b, run_len)
            {
                push_decoration(out, i..i + run_len, fg_style(colors.md_syntax));
                highlight_inline_markdown_and_latex(
                    text,
                    i + run_len,
                    close_pos,
                    is_table_row,
                    colors,
                    out,
                );
                push_decoration(
                    out,
                    close_pos..close_pos + run_len,
                    fg_style(colors.md_syntax),
                );
                i = close_pos + run_len;
                continue;
            }
            i += run_len;
            continue;
        }

        // Advance safely by one UTF-8 character
        let ch_len = text[i..end].chars().next().map_or(1, char::len_utf8);
        i += ch_len;
    }
}

fn find_matching_backticks(
    bytes: &[u8],
    mut i: usize,
    end: usize,
    tick_len: usize,
) -> Option<usize> {
    while i < end {
        if bytes[i] == b'`' {
            let run = bytes[i..end].iter().take_while(|&&c| c == b'`').count();
            if run == tick_len {
                return Some(i);
            }
            i += run;
        } else {
            i += 1;
        }
    }
    None
}

fn find_closing_double_dollar(bytes: &[u8], mut i: usize, end: usize) -> Option<usize> {
    while i + 1 < end {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == b'$' && bytes[i + 1] == b'$' {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn find_closing_single_dollar(bytes: &[u8], mut i: usize, end: usize) -> Option<usize> {
    let start = i;
    while i < end {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == b'$' {
            if i > start
                && !matches!(bytes[i - 1], b' ' | b'\t')
                && (i + 1 >= end || bytes[i + 1] != b'$')
            {
                return Some(i);
            }
            return None;
        }
        i += 1;
    }
    None
}

fn find_markdown_link_bounds(bytes: &[u8], mut i: usize, end: usize) -> Option<(usize, usize)> {
    let mut bracket_depth = 1usize;
    let mut close_bracket = None;
    while i < end {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == b'[' {
            bracket_depth += 1;
        } else if bytes[i] == b']' {
            bracket_depth -= 1;
            if bracket_depth == 0 {
                close_bracket = Some(i);
                break;
            }
        }
        i += 1;
    }
    let close_bracket = close_bracket?;
    if close_bracket + 1 >= end || bytes[close_bracket + 1] != b'(' {
        return None;
    }
    let mut paren_depth = 1usize;
    let mut j = close_bracket + 2;
    while j < end {
        if bytes[j] == b'\\' {
            j += 2;
            continue;
        }
        if bytes[j] == b'(' {
            paren_depth += 1;
        } else if bytes[j] == b')' {
            paren_depth -= 1;
            if paren_depth == 0 {
                return Some((close_bracket, j));
            }
        }
        j += 1;
    }
    None
}

fn find_closing_inline_delim(
    bytes: &[u8],
    mut i: usize,
    end: usize,
    delim: u8,
    run_len: usize,
) -> Option<usize> {
    let start = i;
    while i < end {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        // Skip inline code & inline math while searching for closing emphasis marker
        if bytes[i] == b'`' {
            let ticks = bytes[i..end].iter().take_while(|&&c| c == b'`').count();
            if let Some(close) = find_matching_backticks(bytes, i + ticks, end, ticks) {
                i = close + ticks;
                continue;
            }
        }
        if bytes[i] == b'$'
            && let Some(close) = find_closing_single_dollar(bytes, i + 1, end)
        {
            i = close + 1;
            continue;
        }
        if bytes[i] == delim {
            let count = bytes[i..end].iter().take_while(|&&c| c == delim).count();
            if count == run_len && i > start && !matches!(bytes[i - 1], b' ' | b'\t') {
                if delim == b'_' && i + count < end && bytes[i + count].is_ascii_alphanumeric() {
                    i += count;
                    continue;
                }
                return Some(i);
            }
            i += count;
            continue;
        }
        i += 1;
    }
    None
}

/// Highlights LaTeX source tokens in distinct colors:
/// - `\command` / `\_` / `\ ` in rose/magenta
/// - `_` / `^` in rose/magenta
/// - identifiers (`f`, `c`, `meas`, `Hz`) in teal
/// - numbers in amber/orange
/// - braces / brackets `{ } [ ] ( )` in slate gray
/// - operators `= + - , ; & ...` in dark slate
/// - `%` comments in muted gray
fn highlight_latex_body(
    text: &str,
    start: usize,
    end: usize,
    colors: &InlineSyntaxColors,
    out: &mut Vec<TextDecoration>,
) {
    let bytes = text.as_bytes();
    let mut i = start;

    while i < end {
        let b = bytes[i];

        // Comment `% ...`
        if b == b'%' {
            push_decoration(out, i..end, fg_style(colors.latex_comment));
            break;
        }

        // Control sequence `\command` or escaped symbol `\ `, `\\`, `\{`
        if b == b'\\' {
            let cmd_start = i;
            i += 1;
            if i < end {
                if bytes[i].is_ascii_alphabetic() {
                    while i < end && bytes[i].is_ascii_alphabetic() {
                        i += 1;
                    }
                    if i < end && bytes[i] == b'*' {
                        i += 1;
                    }
                } else {
                    let ch_len = text[i..end].chars().next().map_or(1, char::len_utf8);
                    i += ch_len;
                }
            }
            push_decoration(out, cmd_start..i, fg_style(colors.latex_cmd));
            continue;
        }

        // Subscript / superscript operators
        if b == b'_' || b == b'^' {
            push_decoration(out, i..i + 1, fg_style(colors.latex_script_op));
            i += 1;
            continue;
        }

        // Braces and grouping delimiters
        if matches!(b, b'{' | b'}' | b'[' | b']' | b'(' | b')') {
            push_decoration(out, i..i + 1, fg_style(colors.latex_brace));
            i += 1;
            continue;
        }

        // Numbers (including decimal point between digits)
        if b.is_ascii_digit() {
            let num_start = i;
            i += 1;
            while i < end
                && (bytes[i].is_ascii_digit()
                    || (bytes[i] == b'.' && i + 1 < end && bytes[i + 1].is_ascii_digit()))
            {
                i += 1;
            }
            push_decoration(out, num_start..i, fg_style(colors.latex_number));
            continue;
        }

        // Variables / identifiers
        if b.is_ascii_alphabetic() {
            let id_start = i;
            i += 1;
            while i < end && bytes[i].is_ascii_alphabetic() {
                i += 1;
            }
            push_decoration(out, id_start..i, fg_style(colors.latex_ident));
            continue;
        }

        // Operators & punctuation
        if matches!(
            b,
            b'=' | b'+'
                | b'-'
                | b'*'
                | b'/'
                | b'<'
                | b'>'
                | b','
                | b';'
                | b'&'
                | b'!'
                | b'|'
                | b':'
                | b'\''
                | b'~'
        ) {
            push_decoration(out, i..i + 1, fg_style(colors.latex_operator));
            i += 1;
            continue;
        }

        let ch_len = text[i..end].chars().next().map_or(1, char::len_utf8);
        i += ch_len;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaced_span_updates_bounds_and_total_length_accurately() {
        // Original: "# 标题\n\n$$\nx=1\n$$\n\n尾段" (24 bytes)
        let original = "# 标题\n\n$$\nx=1\n$$\n\n尾段";
        let start = original.find("$$").unwrap();
        let end = start + "$$\nx=1\n$$".len();
        let old_span = SourceSpan::new(start, end);

        let replacement = "$$\np(01\\mid x_2)=P(1-P).\n$$";
        let (new_span, new_len) =
            compute_replaced_span(old_span, original.len(), replacement.len()).unwrap();
        assert_eq!(new_span.start, start);
        assert_eq!(new_span.end, start + replacement.len());

        let mut updated = original.to_string();
        updated.replace_range(old_span.range(), replacement);
        assert_eq!(updated.len(), new_len);
        assert_eq!(new_span.slice(&updated), Some(replacement));
    }

    #[test]
    fn replaced_span_handles_emptying_and_expanding_block() {
        let (empty_span, empty_len) =
            compute_replaced_span(SourceSpan::new(10, 22), 40, 0).unwrap();
        assert_eq!(empty_span, SourceSpan::new(10, 10));
        assert_eq!(empty_len, 28);

        let (grown_span, grown_len) = compute_replaced_span(empty_span, empty_len, 15).unwrap();
        assert_eq!(grown_span, SourceSpan::new(10, 25));
        assert_eq!(grown_len, 43);

        // Out-of-bounds span is safely rejected
        assert_eq!(compute_replaced_span(SourceSpan::new(10, 50), 40, 5), None);
    }

    #[test]
    fn highlights_markdown_heading_and_inline_markers_in_gray() {
        let colors = InlineSyntaxColors::for_theme(false);
        let text = "## 一、元器件清单 **3 dB** 与 `RC` 选型";
        let decs = build_inline_source_decorations(text, false);

        let gray_slices: Vec<&str> = decs
            .iter()
            .filter(|d| d.style.color == Some(colors.md_syntax))
            .map(|d| &text[d.range.clone()])
            .collect();

        assert!(gray_slices.contains(&"##"), "heading hashes should be gray");
        assert_eq!(
            gray_slices.iter().filter(|&&s| s == "**").count(),
            2,
            "both bold markers should be gray"
        );
        assert_eq!(
            gray_slices.iter().filter(|&&s| s == "`").count(),
            2,
            "both inline code backticks should be gray"
        );
    }

    #[test]
    fn highlights_inline_latex_with_colorful_tokens_and_soft_bg() {
        let colors = InlineSyntaxColors::for_theme(false);
        let text = r"> 录 $f_{c,\text{meas}}=\underline{\qquad}\ \text{Hz}$。";
        let decs = build_inline_source_decorations(text, false);

        // Blockquote marker `>` is gray
        assert!(
            decs.iter().any(|d| {
                &text[d.range.clone()] == ">" && d.style.color == Some(colors.md_syntax)
            })
        );
        // Both `$` delimiters are purple
        assert_eq!(
            decs.iter()
                .filter(|d| {
                    &text[d.range.clone()] == "$" && d.style.color == Some(colors.latex_delim)
                })
                .count(),
            2
        );
        // Commands `\text`, `\underline`, `\qquad` are highlighted in command color
        for cmd in [r"\text", r"\underline", r"\qquad", r"\ "] {
            assert!(
                decs.iter().any(|d| {
                    &text[d.range.clone()] == cmd && d.style.color == Some(colors.latex_cmd)
                }),
                "expected LaTeX command {cmd} to be highlighted"
            );
        }
        // Identifiers `f`, `c`, `meas`, `Hz` are highlighted in ident color
        for ident in ["f", "c", "meas", "Hz"] {
            assert!(
                decs.iter().any(|d| {
                    &text[d.range.clone()] == ident && d.style.color == Some(colors.latex_ident)
                }),
                "expected LaTeX identifier {ident} to be highlighted"
            );
        }
        // Soft background tint covers the inline formula body
        assert!(
            decs.iter()
                .any(|d| d.style.background_color == Some(colors.latex_bg))
        );
    }

    #[test]
    fn highlights_display_math_and_respects_utf8_boundaries() {
        let colors = InlineSyntaxColors::for_theme(true);
        let text = "$$\nf_c = \\frac{1}{2\\pi R C} % 截止频率\n$$";
        let decs = build_inline_source_decorations(text, true);

        for d in &decs {
            assert!(d.range.start < d.range.end);
            assert!(d.range.end <= text.len());
            assert!(text.is_char_boundary(d.range.start));
            assert!(text.is_char_boundary(d.range.end));
        }
        assert_eq!(
            decs.iter()
                .filter(|d| {
                    &text[d.range.clone()] == "$$" && d.style.color == Some(colors.latex_delim)
                })
                .count(),
            2
        );
        assert!(decs.iter().any(|d| {
            &text[d.range.clone()] == "\\frac" && d.style.color == Some(colors.latex_cmd)
        }));
        assert!(decs.iter().any(|d| {
            &text[d.range.clone()] == "% 截止频率" && d.style.color == Some(colors.latex_comment)
        }));
    }

    #[test]
    fn detects_heading_and_blockquote_typography() {
        let theme = MarkdownTheme::light();
        let h2 = detect_block_typography("## 链接与歧义解析", &theme);
        assert!((h2.font_size - theme.base_font_size * 1.28).abs() < 0.01);
        assert_eq!(h2.font_weight, FontWeight::BOLD);
        assert_eq!(h2.surface, InlineSurface::Plain);
        let h1 = detect_block_typography("# 标题", &theme);
        assert_eq!(h1.font_size, theme.heading_metrics(1, false).0);

        let quote = detect_block_typography("> 引用段落 $x=1$", &theme);
        assert_eq!(quote.surface, InlineSurface::Quote);
        let callout = detect_block_typography(
            "> [!warning] 注意
> 内容",
            &theme,
        );
        assert_eq!(
            callout.surface,
            InlineSurface::Callout(CalloutKind::Warning)
        );
        let code = detect_block_typography(
            "```rust
fn a() {}
```",
            &theme,
        );
        assert_eq!(code.surface, InlineSurface::Code);
        assert_eq!(quote.font_family, theme.body_font_family);

        let math = detect_block_typography("$$\nx = 1\n$$", &theme);
        assert_eq!(math.font_family, theme.mono_font_family);

        let indented_spaces = detect_block_typography("    # 任务三（实验 10）", &theme);
        assert_eq!(indented_spaces.font_family, theme.mono_font_family);
        assert_eq!(indented_spaces.font_weight, FontWeight::NORMAL);

        let indented_tab = detect_block_typography("\t# 任务三（实验 10）", &theme);
        assert_eq!(indented_tab.font_family, theme.mono_font_family);
        assert_eq!(indented_tab.font_weight, FontWeight::NORMAL);
    }

    #[test]
    fn empty_body_separator_preserves_frontmatter_and_eol() {
        assert_eq!(empty_body_separator(""), "");
        assert_eq!(empty_body_separator("   \n"), "");
        assert_eq!(empty_body_separator("---\ntags: [a]\n---\n\n"), "");
        assert_eq!(empty_body_separator("---\ntags: [a]\n---\n"), "\n");
        assert_eq!(empty_body_separator("---\ntags: [a]\n---"), "\n\n");
        assert_eq!(empty_body_separator("---\r\ntags: [a]\r\n---\r\n\r\n"), "");
        assert_eq!(empty_body_separator("---\r\ntags: [a]\r\n---\r\n"), "\r\n");
        assert_eq!(empty_body_separator("---\r\ntags: [a]\r\n---"), "\r\n\r\n");
    }

    #[test]
    fn inline_block_split_releases_completed_atx_heading_on_enter() {
        let text = "# 数字信号\n";
        assert_eq!(
            compute_inline_block_split(text, text.len(), 0),
            Some(text.len())
        );

        // Splitting mid-heading keeps trailing text in the active inline editor.
        let mid = "# 数字\n信号";
        let after_nl = mid.find('\n').unwrap() + 1;
        assert_eq!(compute_inline_block_split(mid, after_nl, 0), Some(after_nl));

        // Caret still on line 1 does not split while user edits the heading itself.
        assert_eq!(compute_inline_block_split(text, 2, 0), None);
    }

    #[test]
    fn inline_block_split_advances_past_leading_blank_lines() {
        assert_eq!(compute_inline_block_split("\n", 1, 15), Some(1));
        assert_eq!(compute_inline_block_split("\r\n", 2, 15), Some(2));
        assert_eq!(compute_inline_block_split("\n正文", 1, 15), Some(1));
    }

    #[test]
    fn inline_block_split_respects_paragraphs_code_fences_math_and_frontmatter() {
        // Single Enter inside a paragraph does not split.
        let para_single = "第一行\n";
        assert_eq!(
            compute_inline_block_split(para_single, para_single.len(), 0),
            None
        );

        // Blank line finishes a paragraph and splits immediately.
        let para_blank = "第一行\n\n";
        assert_eq!(
            compute_inline_block_split(para_blank, para_blank.len(), 0),
            Some(para_blank.len())
        );

        // Blank line inside an open code fence must NOT split.
        let open_code = "```rust\nfn main() {\n\n";
        assert_eq!(
            compute_inline_block_split(open_code, open_code.len(), 0),
            None
        );

        // Blank line AFTER closing code fence DOES split.
        let closed_code = "```rust\nfn main() {}\n```\n\n";
        assert_eq!(
            compute_inline_block_split(closed_code, closed_code.len(), 0),
            Some(closed_code.len())
        );

        // Blank line inside display math must NOT split; after closing `$$` DOES split.
        let open_math = "$$\nx = 1\n\n";
        assert_eq!(
            compute_inline_block_split(open_math, open_math.len(), 0),
            None
        );
        let closed_math = "$$\nx = 1\n$$\n\n";
        assert_eq!(
            compute_inline_block_split(closed_math, closed_math.len(), 0),
            Some(closed_math.len())
        );

        // Blank line inside YAML frontmatter at doc start must NOT split; after `---` DOES split.
        let open_fm = "---\ntags:\n\n";
        assert_eq!(compute_inline_block_split(open_fm, open_fm.len(), 0), None);
        let closed_fm = "---\ntags: [a]\n---\n\n";
        assert_eq!(
            compute_inline_block_split(closed_fm, closed_fm.len(), 0),
            Some(closed_fm.len())
        );

        // Multi-block paste releases all completed leading blocks in one pass.
        let pasted = "# 标题一\n\n第一段\n\n正在输入";
        let expected = "# 标题一\n\n第一段\n\n".len();
        assert_eq!(
            compute_inline_block_split(pasted, pasted.len(), 0),
            Some(expected)
        );
    }
}

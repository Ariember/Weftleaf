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

use gpui_kit::component::input::{InputEvent, Textarea, TextareaState};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    MouseButton, ParentElement as _, StatefulInteractiveElement as _, Styled as _, Subscription,
    Window, div, px, relative,
};
use weftleaf_core::SourceId;
use weftleaf_markdown::{
    BlockActivation, LiveMathPreview, MarkdownTheme, MathView, SourceSpan,
    display_math_initial_cursor_offset, extract_live_math_preview, find_inline_math_cursor_offset,
};

use crate::image_paste::PasteInsertTarget;
use crate::theme::radius;
use crate::views::WeftleafApp;

/// Maximum wrapped rows before an unusually long inline block scrolls internally.
const INLINE_EDITOR_MAX_ROWS: usize = 28;

/// Active inline source-editing session for a single top-level Markdown block in the preview pane.
pub struct InlineBlockEdit {
    pub source_id: SourceId,
    /// Current UTF-8 byte range inside the document's main `EditorState` owned by this inline box.
    pub span: SourceSpan,
    /// Total byte length of the main document right after our last sync (guards against drift).
    pub synced_doc_len: usize,
    /// Keeps display-math live preview mounted while the user temporarily clears or edits `$$`.
    pub started_as_display_math: bool,
    pub input: Entity<TextareaState>,
    pub live_math: Option<LiveMathPreview>,
    /// True while synchronously forwarding an inline edit into the main `EditorState`.
    pub syncing_to_main: bool,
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
    }

    pub(crate) fn is_any_editor_composing(&self, cx: &App) -> bool {
        self.editor.is_composing(cx) || self.is_inline_edit_composing(cx)
    }

    /// Drops any active inline block editor without changing window focus (used before document
    /// switches, overlays, reloads, or when focus moves to the main source editor).
    pub(crate) fn dismiss_inline_block_edit(&mut self) {
        self.inline_edit = None;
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

    /// Called when the main source `EditorState` gains focus (e.g. clicking the left pane in Split
    /// mode) so inline preview editing yields immediately.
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
        let Some(source_id) = self.session.as_ref().map(|s| s.source_id) else {
            return;
        };
        let doc_text = self.editor.current_text(cx);
        let Some(raw_slice) = activation.span.slice(&doc_text) else {
            return;
        };

        // Re-clicking the already active span simply focuses (or jumps to the clicked inline math).
        if let Some(existing) = self.inline_edit.as_mut()
            && existing.source_id == source_id
            && existing.span == activation.span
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
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, INLINE_EDITOR_MAX_ROWS)
                .soft_wrap(true)
                .default_value(initial)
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

        self.inline_edit = Some(InlineBlockEdit {
            source_id,
            span: activation.span,
            synced_doc_len: doc_text.len(),
            started_as_display_math: activation.is_display_math,
            input,
            live_math,
            syncing_to_main: false,
            _subscriptions: vec![input_sub, observe_sub],
        });
        cx.notify();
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

        let Some((old_span, expected_doc_len, new_block_text, cursor, started_as_display_math)) =
            self.inline_edit.as_ref().and_then(|edit| {
                if edit.source_id != source_id {
                    return None;
                }
                let state = edit.input.read(cx);
                Some((
                    edit.span,
                    edit.synced_doc_len,
                    state.value().to_string(),
                    state.selected_range().end,
                    edit.started_as_display_math,
                ))
            })
        else {
            return;
        };

        let next_math =
            extract_live_math_preview(&new_block_text, Some(cursor), started_as_display_math);
        if let Some(edit) = self.inline_edit.as_mut() {
            edit.live_math = next_math;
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

    /// Renders the inline source editor card (and simultaneous live math preview when editing a
    /// display or inline math formula) to be spliced into [`weftleaf_markdown::MarkdownView`].
    pub(crate) fn render_inline_block_editor(
        &self,
        source_id: SourceId,
        md_theme: &MarkdownTheme,
        readonly: bool,
        cx: &Context<Self>,
    ) -> Option<(SourceSpan, AnyElement)> {
        let edit = self.inline_edit.as_ref()?;
        if edit.source_id != source_id {
            return None;
        }

        let p = self.palette;
        let source_bg = p.accent_soft.opacity(if p.is_dark { 0.44 } else { 0.56 });
        let outer_border = p.accent.opacity(if p.is_dark { 0.36 } else { 0.26 });
        let zoom = self.user_config.ui_zoom;
        let source_font_size = (self.user_config.editor_font_size * zoom).clamp(11.0, 32.0);
        let source_line_height = self.user_config.editor_line_height.clamp(1.35, 1.85);
        let live_math = edit.live_math.clone();

        let status_label = if readonly {
            "只读源码"
        } else if live_math.as_ref().is_some_and(LiveMathPreview::is_display) {
            "数学公式源码 · 下方实时渲染"
        } else if live_math.is_some() {
            "源码编辑 · 行内公式实时预览"
        } else {
            "源码编辑"
        };

        let weak_for_paste = cx.entity().downgrade();
        let input_for_paste = edit.input.clone();
        let textarea = Textarea::new(&edit.input)
            .appearance(false)
            .bordered(false)
            .readonly(readonly)
            .w_full()
            .font_family(md_theme.mono_font_family.clone())
            .text_size(px(source_font_size))
            .line_height(relative(source_line_height))
            .text_color(p.text_primary)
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

        let source_section = div()
            .flex()
            .flex_col()
            .w_full()
            .bg(source_bg)
            .border_l_2()
            .border_color(p.accent)
            .px(px(6.0))
            .pt(px(4.0))
            .pb(px(2.0))
            .child(textarea)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .px(px(8.0))
                    .pt(px(2.0))
                    .pb(px(3.0))
                    .text_size(px(10.5))
                    .text_color(md_theme.text_muted)
                    .child(status_label)
                    .child("Esc 或点击空白处恢复"),
            );

        let mut card = div()
            .id("md-inline-block-editor")
            .flex()
            .flex_col()
            .w_full()
            .my(px(6.0))
            .rounded(radius::MD)
            .border_1()
            .border_color(outer_border)
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_click(|_, _, cx| {
                cx.stop_propagation();
            })
            .child(source_section);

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
                    div()
                        .id("md-inline-math-live-display")
                        .w_full()
                        .bg(md_theme.bg)
                        .border_t_1()
                        .border_color(md_theme.border_subtle)
                        .py(px(12.0))
                        .overflow_x_scroll()
                        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                            cx.stop_propagation();
                            input_for_refocus.update(cx, |state, cx| {
                                state.focus(window, cx);
                            });
                        })
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .justify_center()
                                .min_w_full()
                                .px(px(12.0))
                                .child(body),
                        )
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
                    div()
                        .id("md-inline-math-live-inline")
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(10.0))
                        .w_full()
                        .bg(md_theme.bg)
                        .border_t_1()
                        .border_color(md_theme.border_subtle)
                        .px(px(12.0))
                        .py(px(8.0))
                        .overflow_x_scroll()
                        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                            cx.stop_propagation();
                            input_for_refocus.update(cx, |state, cx| {
                                state.focus(window, cx);
                            });
                        })
                        .child(
                            div()
                                .flex_none()
                                .px(px(6.0))
                                .py(px(1.5))
                                .rounded(radius::XS)
                                .bg(md_theme.surface_subtle)
                                .border_1()
                                .border_color(md_theme.border_subtle)
                                .text_size(px(10.5))
                                .text_color(md_theme.text_muted)
                                .child("公式预览"),
                        )
                        .child(body)
                }
            };
            card = card.child(math_panel);
        }

        Some((edit.span, card.into_any_element()))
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
}

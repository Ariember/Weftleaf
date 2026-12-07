use std::collections::HashMap;
use std::rc::Rc;

use gpui_kit::component::input::{Editor, EditorState, InputEvent, Position, TabSize};
use gpui_kit::{
    App, AppContext as _, Context, Entity, Focusable as _, SharedString, Styled as _, Subscription,
    Window, px, relative,
};
use weftleaf_core::{
    BufferRevision, EDITOR_TAB_SIZE_MAX, EDITOR_TAB_SIZE_MIN, SourceId, SourceRevision,
};

use crate::theme::WeftleafPalette;

/// Bounded per-session editor cache so switching between notes preserves each document's
/// native undo/redo stack, cursor position, and scroll position until the app exits.
const MAX_CACHED_DOCUMENTS: usize = 32;

/// Metrics exposed by the editor adapter without leaking GPUI Kit internals into domain state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EditorMetrics {
    pub buffer_revision: BufferRevision,
    pub line: u32,
    pub column: u32,
    pub line_count: usize,
    pub char_count: usize,
    pub is_composing: bool,
}

struct CachedEditorDoc {
    state: Entity<EditorState>,
    last_known_revision: SourceRevision,
    buffer_revision: BufferRevision,
    last_access: u64,
    _subscription: Subscription,
}

#[derive(Clone, Copy)]
struct EditorPrefs {
    line_numbers: bool,
    soft_wrap: bool,
    tab_size: usize,
}

impl Default for EditorPrefs {
    fn default() -> Self {
        Self {
            line_numbers: true,
            soft_wrap: true,
            tab_size: 4,
        }
    }
}

type ChangeCallback<V> = Rc<dyn Fn(&mut V, SourceId, &mut Window, &mut Context<V>)>;
type FocusCallback<V> = Rc<dyn Fn(&mut V, SourceId, &mut Window, &mut Context<V>)>;
type BlurCallback<V> = Rc<dyn Fn(&mut V, SourceId, &mut Window, &mut Context<V>)>;

/// Thin adapter isolating GPUI Kit's `EditorState` / `Editor` API from Weftleaf's views and file model.
///
/// Maintains a bounded LRU cache of per-`SourceId` `EditorState` entities so real-time saves and
/// file switches never discard a note's in-session undo/redo history before the app exits.
pub struct EditorAdapter<V: 'static> {
    empty_state: Entity<EditorState>,
    docs: HashMap<SourceId, CachedEditorDoc>,
    active_source: Option<SourceId>,
    access_counter: u64,
    placeholder: String,
    prefs: EditorPrefs,
    on_change: ChangeCallback<V>,
    on_focus: FocusCallback<V>,
    on_blur: BlurCallback<V>,
}

impl<V: 'static> EditorAdapter<V> {
    pub fn new(
        initial_text: &str,
        placeholder: &str,
        window: &mut Window,
        cx: &mut Context<V>,
        on_change: impl Fn(&mut V, SourceId, &mut Window, &mut Context<V>) + 'static,
        on_focus: impl Fn(&mut V, SourceId, &mut Window, &mut Context<V>) + 'static,
        on_blur: impl Fn(&mut V, SourceId, &mut Window, &mut Context<V>) + 'static,
    ) -> Self {
        let prefs = EditorPrefs::default();
        let placeholder_str = placeholder.to_string();
        let initial = initial_text.to_string();
        let empty_state = Self::build_editor_state(&initial, &placeholder_str, prefs, window, cx);

        Self {
            empty_state,
            docs: HashMap::new(),
            active_source: None,
            access_counter: 0,
            placeholder: placeholder_str,
            prefs,
            on_change: Rc::new(on_change),
            on_focus: Rc::new(on_focus),
            on_blur: Rc::new(on_blur),
        }
    }

    fn build_editor_state(
        initial_text: &str,
        placeholder: &str,
        prefs: EditorPrefs,
        window: &mut Window,
        cx: &mut Context<V>,
    ) -> Entity<EditorState> {
        let initial = initial_text.to_string();
        let placeholder_str = placeholder.to_string();
        cx.new(|cx| {
            EditorState::new(window, cx)
                .line_number(prefs.line_numbers)
                .soft_wrap(prefs.soft_wrap)
                .tab_size(TabSize {
                    tab_size: prefs.tab_size,
                    hard_tabs: false,
                })
                .searchable(true)
                .placeholder(placeholder_str)
                .default_value(initial)
        })
    }

    fn active_state(&self) -> &Entity<EditorState> {
        self.active_source
            .and_then(|id| self.docs.get(&id))
            .map(|doc| &doc.state)
            .unwrap_or(&self.empty_state)
    }

    /// Opens or switches to `source_id` at `revision`.
    ///
    /// If the document is already cached in this session at the same `SourceRevision`, its
    /// existing `EditorState` (including full undo/redo stack and cursor position) is reused
    /// without calling `set_value`.
    pub fn open_document(
        &mut self,
        source_id: SourceId,
        revision: SourceRevision,
        text: &str,
        window: &mut Window,
        cx: &mut Context<V>,
    ) -> BufferRevision {
        self.access_counter = self.access_counter.saturating_add(1);
        let stamp = self.access_counter;

        if let Some(entry) = self.docs.get_mut(&source_id) {
            entry.last_access = stamp;
            if entry.last_known_revision != revision {
                entry.last_known_revision = revision;
                entry.buffer_revision = BufferRevision::new(1);
                let owned = text.to_string();
                entry.state.update(cx, |state, cx| {
                    state.set_value(owned, window, cx);
                });
            }
            self.active_source = Some(source_id);
            return entry.buffer_revision;
        }

        if self.docs.len() >= MAX_CACHED_DOCUMENTS
            && let Some(evict_id) = self
                .docs
                .iter()
                .filter(|(id, _)| Some(**id) != self.active_source)
                .min_by_key(|(_, doc)| doc.last_access)
                .map(|(id, _)| *id)
        {
            self.docs.remove(&evict_id);
        }

        let state = Self::build_editor_state(text, &self.placeholder, self.prefs, window, cx);
        let on_change = Rc::clone(&self.on_change);
        let on_focus = Rc::clone(&self.on_focus);
        let on_blur = Rc::clone(&self.on_blur);
        let subscription =
            cx.subscribe_in(
                &state,
                window,
                move |view, _, event, window, cx| match event {
                    InputEvent::Change => on_change(view, source_id, window, cx),
                    InputEvent::Focus => on_focus(view, source_id, window, cx),
                    InputEvent::Blur => on_blur(view, source_id, window, cx),
                    _ => {}
                },
            );

        let initial_rev = BufferRevision::new(1);
        self.docs.insert(
            source_id,
            CachedEditorDoc {
                state,
                last_known_revision: revision,
                buffer_revision: initial_rev,
                last_access: stamp,
                _subscription: subscription,
            },
        );
        self.active_source = Some(source_id);
        initial_rev
    }

    /// Returns whether `source_id` already has a live cached `EditorState` in this session.
    pub fn has_cached_document(&self, source_id: SourceId) -> bool {
        self.docs.contains_key(&source_id)
    }

    /// Switches the active editor directly to a cached document without touching disk or
    /// resetting its undo/redo stack, returning its current buffer revision.
    pub fn activate_cached_document(&mut self, source_id: SourceId) -> Option<BufferRevision> {
        self.access_counter = self.access_counter.saturating_add(1);
        let stamp = self.access_counter;
        let entry = self.docs.get_mut(&source_id)?;
        entry.last_access = stamp;
        self.active_source = Some(source_id);
        Some(entry.buffer_revision)
    }

    /// Drops one cached document (e.g. after explicitly discarding unsaveable edits).
    pub fn evict_document(&mut self, source_id: SourceId) {
        self.docs.remove(&source_id);
        if self.active_source == Some(source_id) {
            self.active_source = None;
        }
    }

    /// Updates the cached disk revision after a successful save so returning to this document
    /// later in the session preserves its undo/redo stack.
    pub fn update_cached_revision(&mut self, source_id: SourceId, new_revision: SourceRevision) {
        if let Some(entry) = self.docs.get_mut(&source_id) {
            entry.last_known_revision = new_revision;
        }
    }

    /// Drops all cached document editors (e.g. when switching vaults) and resets to an empty buffer.
    pub fn clear_document_cache(&mut self, window: &mut Window, cx: &mut App) {
        self.docs.clear();
        self.active_source = None;
        self.empty_state.update(cx, |state, cx| {
            state.set_value("", window, cx);
        });
    }

    /// Moves the editor cursor to a 1-based line number and focuses the editor (for outline/search/link jumps).
    pub fn jump_to_line(&self, line_1based: u32, window: &mut Window, cx: &mut App) {
        let target = Position::new(line_1based.saturating_sub(1), 0);
        self.active_state().update(cx, |state, cx| {
            state.set_cursor_position(target, window, cx);
        });
    }

    /// Returns the editor's current 1-based cursor line number.
    pub fn cursor_line(&self, cx: &App) -> u32 {
        self.active_state().read(cx).cursor_position().line + 1
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.active_state().update(cx, |state, cx| {
            state.focus(window, cx);
        });
    }

    /// Opens the editor's built-in Find (`replace_mode = false`) or Find & Replace
    /// (`replace_mode = true`) bar and focuses the active editor.
    pub fn open_search(&self, replace_mode: bool, window: &mut Window, cx: &mut App) {
        self.active_state().update(cx, |state, cx| {
            state.focus(window, cx);
            state.open_search(replace_mode, cx);
        });
    }

    /// Returns true iff the active editor text area itself (not a nested search input) has focus.
    pub fn is_focused(&self, window: &Window, cx: &App) -> bool {
        self.active_state()
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)
    }

    /// Replaces the current selection (or inserts at cursor) as one atomic undo step.
    pub fn replace_selection(&self, text: &str, window: &mut Window, cx: &mut App) {
        let owned = text.to_string();
        self.active_state().update(cx, |state, cx| {
            state.replace(owned, window, cx);
        });
    }

    pub fn apply_preferences(
        &mut self,
        line_numbers: bool,
        soft_wrap: bool,
        tab_size: u8,
        window: &mut Window,
        cx: &mut App,
    ) {
        let spaces = usize::from(tab_size.clamp(EDITOR_TAB_SIZE_MIN, EDITOR_TAB_SIZE_MAX));
        self.prefs = EditorPrefs {
            line_numbers,
            soft_wrap,
            tab_size: spaces,
        };
        let apply = |entity: &Entity<EditorState>, window: &mut Window, cx: &mut App| {
            entity.update(cx, |state, cx| {
                state.set_line_number(line_numbers, window, cx);
                state.set_soft_wrap(soft_wrap, window, cx);
                state.set_tab_size(
                    TabSize {
                        tab_size: spaces,
                        hard_tabs: false,
                    },
                    cx,
                );
            });
        };
        apply(&self.empty_state, window, cx);
        for doc in self.docs.values() {
            apply(&doc.state, window, cx);
        }
    }

    /// Replaces editor text on a clean external reload while attempting to keep the cursor near
    /// its previous line/column.
    pub fn reload_preserving_cursor(
        &mut self,
        source_id: SourceId,
        new_revision: SourceRevision,
        text: &str,
        window: &mut Window,
        cx: &mut App,
    ) {
        let owned = text.to_string();
        let max_line = owned.lines().count().saturating_sub(1) as u32;
        if let Some(entry) = self.docs.get_mut(&source_id) {
            let prev_pos: Position = entry.state.read(cx).cursor_position();
            let clamped_pos = Position::new(prev_pos.line.min(max_line), prev_pos.character);
            entry.last_known_revision = new_revision;
            entry.buffer_revision = BufferRevision::new(1);
            entry.state.update(cx, |state, cx| {
                state.set_value(owned, window, cx);
                state.set_cursor_position(clamped_pos, window, cx);
            });
        }
    }

    pub fn current_text(&self, cx: &App) -> String {
        self.active_state().read(cx).value().to_string()
    }

    pub fn text_for_source(&self, source_id: SourceId, cx: &App) -> Option<String> {
        self.docs
            .get(&source_id)
            .map(|entry| entry.state.read(cx).value().to_string())
    }

    pub fn buffer_revision_for_source(&self, source_id: SourceId) -> Option<BufferRevision> {
        self.docs.get(&source_id).map(|entry| entry.buffer_revision)
    }

    /// Surgically replaces a UTF-8 byte range in the active document while preserving its native
    /// undo/redo history and without stealing focus from an inline preview editor.
    ///
    /// Returns `false` if `range` is out of bounds or does not land on UTF-8 character boundaries.
    pub fn replace_byte_range(
        &self,
        range: std::ops::Range<usize>,
        replacement: &str,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let state_entity = self.active_state();
        let valid = {
            let text = state_entity.read(cx).value();
            range.start <= range.end
                && range.end <= text.len()
                && text.is_char_boundary(range.start)
                && text.is_char_boundary(range.end)
        };
        if !valid {
            return false;
        }
        let owned = replacement.to_string();
        state_entity.update(cx, |state, cx| {
            state.set_selected_range(range, cx);
            state.replace(owned, window, cx);
        });
        true
    }

    /// Wraps the current selection with `prefix`/`suffix` (or unwraps if already wrapped),
    /// or inserts `prefix + placeholder + suffix` at the caret and selects `placeholder`.
    pub fn wrap_selection_or_insert(
        &self,
        prefix: &str,
        suffix: &str,
        placeholder: &str,
        window: &mut Window,
        cx: &mut App,
    ) {
        let state_entity = self.active_state();
        let (replace_range, replacement, next_selection) = {
            let state = state_entity.read(cx);
            let text = state.value();
            let range = state.selected_range();
            compute_wrap_edit(&text, range, prefix, suffix, placeholder)
        };
        state_entity.update(cx, |state, cx| {
            state.set_selected_range(replace_range, cx);
            state.replace(replacement, window, cx);
            state.set_selected_range(next_selection, cx);
            state.focus(window, cx);
        });
    }

    /// Toggles `prefix` at the beginning of the current line (e.g. `# `, `- [ ] `, `> `).
    pub fn toggle_line_prefix(&self, prefix: &str, window: &mut Window, cx: &mut App) {
        let state_entity = self.active_state();
        let (replace_range, replacement, next_selection) = {
            let state = state_entity.read(cx);
            let text = state.value();
            let range = state.selected_range();
            compute_line_prefix_edit(&text, range, prefix)
        };
        state_entity.update(cx, |state, cx| {
            state.set_selected_range(replace_range, cx);
            state.replace(replacement, window, cx);
            state.set_selected_range(next_selection, cx);
            state.focus(window, cx);
        });
    }

    /// Inserts a Markdown snippet at the active selection and positions the caret cleanly.
    pub fn insert_markdown_snippet(
        &self,
        snippet: &str,
        select_subrange: Option<std::ops::Range<usize>>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let state_entity = self.active_state();
        let start = {
            let state = state_entity.read(cx);
            let text = state.value();
            clamp_to_char_boundary(&text, state.selected_range().start)
        };
        let owned = snippet.to_string();
        let next_sel = match select_subrange {
            Some(rel) if rel.start <= rel.end && rel.end <= owned.len() => {
                (start + rel.start)..(start + rel.end)
            }
            _ => (start + owned.len())..(start + owned.len()),
        };
        state_entity.update(cx, |state, cx| {
            state.replace(owned, window, cx);
            state.set_selected_range(next_sel, cx);
            state.focus(window, cx);
        });
    }

    pub fn is_composing(&self, cx: &App) -> bool {
        self.active_state().read(cx).is_composing()
    }

    pub fn bump_revision(&mut self, source_id: SourceId) -> BufferRevision {
        if let Some(entry) = self.docs.get_mut(&source_id) {
            entry.buffer_revision = entry.buffer_revision.next();
            return entry.buffer_revision;
        }
        BufferRevision::new(1)
    }

    pub fn metrics(&self, cx: &App) -> EditorMetrics {
        let state_entity = self.active_state();
        let state = state_entity.read(cx);
        let pos = state.cursor_position();
        let text_str = state.text().to_string();
        let line_count = text_str.lines().count().max(1);
        let char_count = text_str.chars().count();
        let buffer_revision = self
            .active_source
            .and_then(|id| self.docs.get(&id))
            .map(|doc| doc.buffer_revision)
            .unwrap_or_else(|| BufferRevision::new(1));
        EditorMetrics {
            buffer_revision,
            line: pos.line + 1,
            column: pos.character + 1,
            line_count,
            char_count,
            is_composing: state.is_composing(),
        }
    }

    pub fn render_editor(
        &self,
        palette: &WeftleafPalette,
        readonly: bool,
        font_family: SharedString,
        font_size: f32,
        line_height: f32,
    ) -> Editor {
        Editor::new(self.active_state())
            .size_full()
            .readonly(readonly)
            .bordered(false)
            .appearance(false)
            .bg(palette.panel_bg)
            .font_family(font_family)
            .text_color(palette.text_primary)
            .text_size(px(font_size))
            .line_height(relative(line_height))
    }
}

fn clamp_to_char_boundary(text: &str, mut offset: usize) -> usize {
    offset = offset.min(text.len());
    while offset > 0 && !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

fn compute_wrap_edit(
    text: &str,
    raw_range: std::ops::Range<usize>,
    prefix: &str,
    suffix: &str,
    placeholder: &str,
) -> (std::ops::Range<usize>, String, std::ops::Range<usize>) {
    let start = clamp_to_char_boundary(text, raw_range.start);
    let end = clamp_to_char_boundary(text, raw_range.end).max(start);
    let selected = &text[start..end];

    if !selected.is_empty() {
        // Case 1: selection itself includes prefix & suffix -> unwrap.
        if selected.len() >= prefix.len() + suffix.len()
            && selected.starts_with(prefix)
            && selected.ends_with(suffix)
        {
            let inner = &selected[prefix.len()..selected.len() - suffix.len()];
            let next = start..(start + inner.len());
            return (start..end, inner.to_string(), next);
        }
        // Case 2: surrounding text immediately outside selection matches prefix & suffix -> unwrap.
        if start >= prefix.len()
            && end + suffix.len() <= text.len()
            && text.is_char_boundary(start - prefix.len())
            && text.is_char_boundary(end + suffix.len())
            && &text[start - prefix.len()..start] == prefix
            && &text[end..end + suffix.len()] == suffix
        {
            let outer_start = start - prefix.len();
            let outer_end = end + suffix.len();
            let next = outer_start..(outer_start + selected.len());
            return (outer_start..outer_end, selected.to_string(), next);
        }
        let wrapped = format!("{prefix}{selected}{suffix}");
        let next = (start + prefix.len())..(start + prefix.len() + selected.len());
        (start..end, wrapped, next)
    } else {
        let inserted = format!("{prefix}{placeholder}{suffix}");
        let next = (start + prefix.len())..(start + prefix.len() + placeholder.len());
        (start..end, inserted, next)
    }
}

fn compute_line_prefix_edit(
    text: &str,
    raw_range: std::ops::Range<usize>,
    prefix: &str,
) -> (std::ops::Range<usize>, String, std::ops::Range<usize>) {
    let start = clamp_to_char_boundary(text, raw_range.start);
    let end = clamp_to_char_boundary(text, raw_range.end).max(start);
    let line_start = text[..start].rfind('\n').map_or(0, |idx| idx + 1);
    let rest = &text[line_start..];
    if rest.starts_with(prefix) {
        let remove_end = line_start + prefix.len();
        let next_pos = end.saturating_sub(prefix.len()).max(line_start);
        (line_start..remove_end, String::new(), next_pos..next_pos)
    } else {
        let next_pos = end + prefix.len();
        (
            line_start..line_start,
            prefix.to_string(),
            next_pos..next_pos,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrap_edit_handles_cjk_toggle_and_placeholder() {
        let text = "你好世界";
        // Wrap "世界"
        let start = "你好".len();
        let end = text.len();
        let (r, rep, sel) = compute_wrap_edit(text, start..end, "**", "**", "粗体");
        assert_eq!(r, start..end);
        assert_eq!(rep, "**世界**");
        assert_eq!(sel, (start + 2)..(start + 2 + "世界".len()));

        // Unwrap when surrounding already has ** **
        let wrapped_doc = "你好**世界**";
        let inner_start = "你好**".len();
        let inner_end = inner_start + "世界".len();
        let (r2, rep2, sel2) =
            compute_wrap_edit(wrapped_doc, inner_start..inner_end, "**", "**", "粗体");
        assert_eq!(r2, "你好".len()..wrapped_doc.len());
        assert_eq!(rep2, "世界");
        assert_eq!(sel2, "你好".len()..("你好".len() + "世界".len()));

        // Empty selection inserts placeholder selected
        let (r3, rep3, sel3) = compute_wrap_edit("abc", 1..1, "`", "`", "code");
        assert_eq!(r3, 1..1);
        assert_eq!(rep3, "`code`");
        assert_eq!(sel3, 2..6);
    }

    #[test]
    fn line_prefix_edit_toggles_prefix_at_line_start() {
        let text = "第一行\n第二行";
        let cursor = text.len();
        let (r, rep, sel) = compute_line_prefix_edit(text, cursor..cursor, "## ");
        assert_eq!(r, "第一行\n".len().."第一行\n".len());
        assert_eq!(rep, "## ");
        assert_eq!(sel, (cursor + 3)..(cursor + 3));

        let prefixed = "第一行\n## 第二行";
        let (r2, rep2, sel2) =
            compute_line_prefix_edit(prefixed, prefixed.len()..prefixed.len(), "## ");
        let line_start = "第一行\n".len();
        assert_eq!(r2, line_start..(line_start + 3));
        assert_eq!(rep2, "");
        assert_eq!(sel2, (prefixed.len() - 3)..(prefixed.len() - 3));
    }
}

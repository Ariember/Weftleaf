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

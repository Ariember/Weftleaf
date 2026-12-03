use gpui_kit::component::input::{Editor, EditorState, InputEvent, Position, TabSize};
use gpui_kit::{
    App, AppContext as _, Context, Entity, Styled as _, Subscription, Window, px, relative,
};
use weftleaf_core::BufferRevision;

use crate::theme::WeftleafPalette;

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

/// Thin adapter isolating GPUI Kit's `EditorState` / `Editor` API from Weftleaf's views and file model.
pub struct EditorAdapter {
    state: Entity<EditorState>,
    buffer_revision: BufferRevision,
    _subscription: Subscription,
}

impl EditorAdapter {
    pub fn new<V: 'static>(
        initial_text: &str,
        placeholder: &str,
        window: &mut Window,
        cx: &mut Context<V>,
        on_change: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
    ) -> Self {
        let initial = initial_text.to_string();
        let placeholder_str = placeholder.to_string();
        let state = cx.new(|cx| {
            EditorState::new(window, cx)
                .line_number(true)
                .soft_wrap(true)
                .tab_size(TabSize {
                    tab_size: 4,
                    hard_tabs: false,
                })
                .searchable(true)
                .placeholder(placeholder_str)
                .default_value(initial)
        });

        let subscription = cx.subscribe_in(&state, window, move |view, _, event, window, cx| {
            if matches!(event, InputEvent::Change) {
                on_change(view, window, cx);
            }
        });

        Self {
            state,
            buffer_revision: BufferRevision::new(1),
            _subscription: subscription,
        }
    }

    pub fn load_document_text(&mut self, text: &str, window: &mut Window, cx: &mut App) {
        self.buffer_revision = BufferRevision::new(1);
        let owned = text.to_string();
        self.state.update(cx, |state, cx| {
            state.set_value(owned, window, cx);
        });
    }

    /// Moves the editor cursor to a 1-based line number and focuses the editor (for outline/search/link jumps).
    pub fn jump_to_line(&self, line_1based: u32, window: &mut Window, cx: &mut App) {
        let target = Position::new(line_1based.saturating_sub(1), 0);
        self.state.update(cx, |state, cx| {
            state.set_cursor_position(target, window, cx);
        });
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.state.update(cx, |state, cx| {
            state.focus(window, cx);
        });
    }

    pub fn apply_preferences(
        &self,
        line_numbers: bool,
        soft_wrap: bool,
        tab_size: u8,
        window: &mut Window,
        cx: &mut App,
    ) {
        let spaces = usize::from(if tab_size <= 2 { 2u8 } else { 4u8 });
        self.state.update(cx, |state, cx| {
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
    }

    /// Replaces editor text on a clean external reload while attempting to keep the cursor near
    /// its previous line/column.
    pub fn reload_preserving_cursor(&mut self, text: &str, window: &mut Window, cx: &mut App) {
        let prev_pos: Position = self.state.read(cx).cursor_position();
        self.buffer_revision = BufferRevision::new(1);
        let owned = text.to_string();
        let max_line = owned.lines().count().saturating_sub(1) as u32;
        let clamped_pos = Position::new(prev_pos.line.min(max_line), prev_pos.character);
        self.state.update(cx, |state, cx| {
            state.set_value(owned, window, cx);
            state.set_cursor_position(clamped_pos, window, cx);
        });
    }

    pub fn current_text(&self, cx: &App) -> String {
        self.state.read(cx).value().to_string()
    }

    pub fn is_composing(&self, cx: &App) -> bool {
        self.state.read(cx).is_composing()
    }

    pub fn bump_revision(&mut self) -> BufferRevision {
        self.buffer_revision = self.buffer_revision.next();
        self.buffer_revision
    }

    pub fn metrics(&self, cx: &App) -> EditorMetrics {
        let state = self.state.read(cx);
        let pos = state.cursor_position();
        let text_str = state.text().to_string();
        let line_count = text_str.lines().count().max(1);
        let char_count = text_str.chars().count();
        EditorMetrics {
            buffer_revision: self.buffer_revision,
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
        font_size: f32,
        line_height: f32,
    ) -> Editor {
        Editor::new(&self.state)
            .size_full()
            .readonly(readonly)
            .bordered(false)
            .appearance(false)
            .bg(palette.panel_bg)
            .text_color(palette.text_primary)
            .text_size(px(font_size))
            .line_height(relative(line_height))
    }
}

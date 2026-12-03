use gpui_kit::component::input::{Editor, EditorState, InputEvent};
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

    pub fn bump_revision(&mut self) -> BufferRevision {
        self.buffer_revision = self.buffer_revision.next();
        self.buffer_revision
    }

    pub fn metrics(&self, cx: &App) -> EditorMetrics {
        let state = self.state.read(cx);
        let pos = state.cursor_position();
        let rope = state.text();
        let text_str = rope.to_string();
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

    pub fn render_editor(&self, palette: &WeftleafPalette) -> Editor {
        Editor::new(&self.state)
            .size_full()
            .bordered(false)
            .appearance(false)
            .bg(palette.panel_bg)
            .text_color(palette.text_primary)
            .text_size(px(16.0))
            .line_height(relative(1.6))
    }
}

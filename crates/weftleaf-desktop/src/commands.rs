use gpui_kit::{App, KeyBinding, actions};

actions!(
    weftleaf,
    [SaveDocument, NewDocument, OpenVaultDialog, ToggleSidebar]
);

/// Registers Weftleaf S1 application-level keyboard shortcuts (spec section 18.4).
/// `Ctrl+F` (find in document) and `Ctrl+Z` / `Ctrl+Y` (undo/redo) are handled natively by Kit's `EditorState`.
pub fn register_keybindings(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-s", SaveDocument, None),
        KeyBinding::new("ctrl-n", NewDocument, None),
        KeyBinding::new("ctrl-o", OpenVaultDialog, None),
    ]);
}

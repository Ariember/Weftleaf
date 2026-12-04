use gpui_kit::component::input::Redo;
use gpui_kit::{App, KeyBinding, actions};

actions!(
    weftleaf,
    [
        SaveDocument,
        NewDocument,
        NewTab,
        CloseTab,
        NextTab,
        PrevTab,
        OpenVaultDialog,
        ToggleSidebar,
        QuickOpen,
        GlobalSearch,
        CommandPalette,
        TogglePreviewMode,
        ToggleInspector,
        ToggleGraph,
        NavigateBack,
        NavigateForward,
        OpenSettings,
        CloseOverlay
    ]
);

/// Registers Weftleaf S1 + S2 keyboard shortcuts (spec section 18.4).
/// Verified against `gpui-base 0.12.0`: `EditorState` does NOT bind `ctrl-b`, `ctrl-g`, `ctrl-k`,
/// `ctrl-p`, `ctrl-,`, `ctrl-shift-f`, `ctrl-shift-p`, `ctrl-shift-v`, `ctrl-shift-o`, `alt-left`,
/// or `alt-right`.
/// `Ctrl+F` (in-document find) and `Ctrl+Z` / `Ctrl+Y` (undo/redo) remain native to `EditorState`.
pub fn register_keybindings(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-s", SaveDocument, None),
        KeyBinding::new("ctrl-n", NewDocument, None),
        KeyBinding::new("ctrl-t", NewTab, None),
        KeyBinding::new("ctrl-w", CloseTab, None),
        KeyBinding::new("ctrl-tab", NextTab, None),
        KeyBinding::new("ctrl-shift-tab", PrevTab, None),
        KeyBinding::new("ctrl-o", OpenVaultDialog, None),
        KeyBinding::new("ctrl-b", ToggleSidebar, None),
        KeyBinding::new("ctrl-g", ToggleGraph, None),
        KeyBinding::new("ctrl-p", QuickOpen, None),
        KeyBinding::new("ctrl-k", QuickOpen, None),
        KeyBinding::new("ctrl-shift-f", GlobalSearch, None),
        KeyBinding::new("ctrl-shift-p", CommandPalette, None),
        KeyBinding::new("ctrl-shift-v", TogglePreviewMode, None),
        KeyBinding::new("ctrl-shift-o", ToggleInspector, None),
        KeyBinding::new("alt-left", NavigateBack, None),
        KeyBinding::new("alt-right", NavigateForward, None),
        KeyBinding::new("ctrl-,", OpenSettings, None),
        KeyBinding::new("escape", CloseOverlay, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-shift-z", Redo, None),
    ]);
}

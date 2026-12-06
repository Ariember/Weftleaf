use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use gpui_kit::base::transition;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Escape as InputEscape, Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Disableable as _, Selectable as _, Side, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    Anchor, AnyElement, AppContext as _, Context, DispatchPhase, Div, DragMoveEvent, Entity,
    ExternalPaths, FocusHandle, FontWeight, Image, ImageFormat, InteractiveElement as _,
    IntoElement, KeyDownEvent, MouseButton, ParentElement as _, PathPromptOptions, PinchEvent,
    Pixels, Point, Render, ScrollDelta, ScrollEvent, ScrollHandle, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, WindowControlArea,
    canvas, div, img, px, relative, rgb,
};
use weftleaf_core::{
    CoreError, CreateDocumentRequest, DaemonStatus, DirectoryEntryKind, DocumentExternalState,
    DocumentReadMode, EDITOR_FONT_SIZE_MAX, EDITOR_FONT_SIZE_MIN, FavoriteToggleOutcome,
    FilePreviewCategory, IndexGeneration, IndexState, IndexStatus, LineEnding, LinkKind,
    LinkResolutionStatus, LocateSourceRequest, LocateSourceResponse, NoteMetadata, OperationId,
    PREVIEW_FONT_SIZE_MAX, PREVIEW_FONT_SIZE_MIN, QuickOpenItem, QuickOpenRequest,
    RecoveryDraftRequest, ResolveLinkRequest, SaveDocumentOutcome, SearchHit, SearchNotesRequest,
    SourceId, SourceRange, SourceRevision, TagSummary, UI_ZOOM_MAX, UI_ZOOM_MIN, UserConfig,
    VaultId, VaultKind, VaultSummary, generate_memory_slug, is_canvas_path, is_markdown_path,
    render_memory_markdown, strip_canvas_ext,
};
use weftleaf_markdown::{MarkdownScrollController, MarkdownTheme, MermaidDisplayMode};

use crate::ai_bindings_ui::AiBindingsState;
use crate::canvas_state::CanvasSession;
use crate::canvas_view::CanvasUiState;
use crate::commands::{
    CheckForUpdates, CloseAllTabs, CloseOtherTabs, CloseOverlay, CloseTab, CloseTabsToRight,
    CommandPalette, CopyRelativePath, CopyWikilink, CycleTheme, DecreaseFontSize,
    DuplicateActiveNote, DuplicateTab, ExportPdf, FocusSidebarFilter, GlobalSearch,
    IncreaseFontSize, InsertBlockquote, InsertBold, InsertBulletList, InsertCodeBlock,
    InsertHeading1, InsertHeading2, InsertHeading3, InsertHorizontalRule, InsertInlineCode,
    InsertItalic, InsertLink, InsertOrderedList, InsertStrikethrough, InsertTaskItem,
    InsertWikilink, InspectorTabBacklinks, InspectorTabOutgoingLinks, InspectorTabOutline,
    InspectorTabProperties, InspectorTabTags, LocateActiveHeading, ManageVaults, ModePreview,
    ModeSource, ModeSplit, NavigateBack, NavigateForward, NewCanvas, NewDocument, NewTab, NextTab,
    OpenAiMemoryBindings, OpenSettings, OpenShortcutsSettings, OpenVaultDialog, OpenWithSystem,
    PrevTab, QuickOpen, QuitAll, RebuildIndex, RefreshDaemon, RefreshFileTree, ReloadActiveTab,
    ResetFontSize, RevealInExplorer, RevealInSidebar, SaveDocument, SidebarTabFavorites,
    SidebarTabFiles, SwitchDomainMemory, SwitchDomainNotes, SwitchFirstTab, SwitchLastTab,
    ThemeDark, ThemeLight, ThemeSystem, ToggleGraph, ToggleInspector, ToggleLineNumbers,
    ToggleMermaidMode, ToggleOutlineSearch, TogglePinTab, TogglePreviewMode, ToggleSidebar,
    ToggleSoftWrap, ToggleVaultSwitcher, TriggerIndexScan, ZoomInUi, ZoomOutUi, ZoomResetUi,
    apply_keybindings, effective_shortcut_label_display,
};
use crate::editor_adapter::EditorAdapter;
use crate::file_preview_view::{category_icon, file_preview_status_summary};
use crate::graph_view::GraphViewState;
use crate::icons::{
    WeftleafIcon, compact_icon_button, icon_size, labeled_icon_button, ribbon_icon_button,
    sized_icon, status_bar_icon_button, toolbar_icon_button,
};
use crate::image_paste::PasteInsertTarget;
use crate::inline_edit::{InlineBlockEdit, InlineTitleEdit, InlineTitleSurface, note_file_stem};
use crate::memory_ui::{MemoryGovernanceState, MemorySidebarView, WorkspaceDomain};
use crate::outline::{
    RIGHT_SIDEBAR_WIDTH, ancestor_indices_of, build_outline_tree, first_matching_heading,
};
use crate::overlays::{filter_palette_commands_with_shortcuts, should_open_selected_search_hit};
use crate::pdf_export::PdfExportPrefs;
use crate::preview::{ImageCache, PreviewCache, is_image_double_click};
use crate::remote_image::RemoteImageFetcher;
use crate::service_client::{DaemonSnapshot, ServiceClientHandle, missing_desktop_capabilities};
use crate::settings_panel::SettingsViewState;
use crate::sidebar_import::SidebarDropHover;
use crate::tabs::{DefaultNavPlan, TabManager, TabTarget};
use crate::tabs_ui::{build_note_copy_path, build_wikilink_text};
use crate::theme::{
    ThemePreference, ThemePreset, WeftleafPalette, apply_theme, radius, resolve_text_font, ui_rem,
};
use crate::ui::{HoverFill, mix, motion};
use crate::updater::UpdateState;
use crate::vault_manager::{VaultManagerPage, VaultManagerState};
use crate::view_models::{
    ActiveOverlay, EditorSession, ExternalChangeNotice, FilePreviewSession, FileSortOrder,
    FileTree, ImageLightboxState, InspectorTab, NavTarget, NavigationHistory, PendingNavigation,
    SaveState, SettingsSection, SidebarTab, StaleLocateNotice, ViewMode, ancestor_dirs,
    filter_favorite_paths, parent_dir,
};

const RECOVERY_DEBOUNCE: Duration = Duration::from_millis(1500);
const EXTERNAL_CHECK_INTERVAL: Duration = Duration::from_secs(3);
const SEARCH_DEBOUNCE: Duration = Duration::from_millis(120);
/// Guard against pathological nesting when rendering expanded folders.
const MAX_TREE_DEPTH: usize = 32;
/// Upper bound on directories expanded in a single "expand all" pass so very
/// large vaults cannot flood the daemon with unbounded directory listings.
const MAX_EXPAND_ALL_DIRS: usize = 256;

#[derive(Debug, Clone, Default)]
pub struct StartupOptions {
    pub vault: Option<String>,
    pub files: Vec<String>,
    pub mode: Option<ViewMode>,
    pub open_graph: bool,
    pub theme_override: Option<ThemePreference>,
    pub inspector_open: bool,
    pub mermaid_mode: Option<MermaidDisplayMode>,
    pub open_settings: bool,
    pub no_tray: bool,
}

pub struct WeftleafApp {
    pub(crate) focus_handle: FocusHandle,
    pub(crate) service_client: ServiceClientHandle,
    pub(crate) user_config: UserConfig,
    pub(crate) config_warnings: Vec<String>,
    pub(crate) theme_pref: ThemePreference,
    pub(crate) theme_preset: ThemePreset,
    pub(crate) theme_override: Option<ThemePreference>,
    startup_mode_override: bool,
    startup_inspector_override: bool,
    no_tray: bool,
    pub(crate) palette: WeftleafPalette,
    pub(crate) sidebar_open: bool,
    pub(crate) sidebar_tab: SidebarTab,
    pub(crate) view_mode: ViewMode,
    pub(crate) graph_open: bool,
    pub(crate) graph: GraphViewState,
    pub(crate) inspector_open: bool,
    pub(crate) inspector_tab: InspectorTab,
    pub(crate) inspector_scroll: ScrollHandle,
    pub(crate) inspector_search_open: bool,
    pub(crate) inspector_filter_input: Entity<InputState>,
    pub(crate) inspector_tag_sort_by_count: bool,
    pub(crate) outline_scroll: ScrollHandle,
    pub(crate) outline_scroll_to_active_pending: Rc<Cell<bool>>,
    pub(crate) outline_collapsed: HashSet<usize>,
    pub(crate) outline_search_open: bool,
    pub(crate) outline_filter_input: Entity<InputState>,

    // Multi-tab workspace state
    pub(crate) tabs: TabManager,
    pub(crate) tab_bar_scroll: ScrollHandle,

    // Vault & directory navigation state
    pub(crate) workspace_domain: WorkspaceDomain,
    pub(crate) memory_gov: MemoryGovernanceState,
    pub(crate) ai_bindings: AiBindingsState,
    pub(crate) vault: Option<VaultSummary>,
    pub(crate) known_vaults: Vec<VaultSummary>,
    pub(crate) known_vaults_loading: bool,
    pub(crate) vault_switcher_open: bool,
    pub(crate) vault_manager: VaultManagerState,
    pending_startup_files: Vec<String>,
    /// Folder new notes are created in: the last folder clicked in the tree,
    /// or the folder of the last file opened from it.
    pub(crate) current_dir: String,
    pub(crate) file_tree: FileTree,
    sort_order: FileSortOrder,
    pub(crate) vault_tags: Vec<TagSummary>,
    pub(crate) unresolved_recoveries: usize,
    nav_loading: bool,
    pub(crate) history: NavigationHistory,

    // Sidebar file-name filter (vault-wide, served by the daemon's index)
    pub(crate) sidebar_filter_input: Entity<InputState>,
    sidebar_filter_items: Vec<QuickOpenItem>,
    sidebar_filter_loading: bool,
    pub(crate) sidebar_drop_hover: Option<SidebarDropHover>,

    // Active editing session & preview/metadata state
    pub(crate) editor: EditorAdapter<Self>,
    pub(crate) inline_edit: Option<InlineBlockEdit>,
    pub(crate) inline_title_edit: Option<InlineTitleEdit>,
    pub(crate) session: Option<EditorSession>,
    pub(crate) canvas_session: Option<CanvasSession>,
    pub(crate) canvas_ui: CanvasUiState,
    pub(crate) file_preview: Option<FilePreviewSession>,
    pub(crate) preview_loading: bool,
    pub(crate) preview_scroll: MarkdownScrollController,
    pub(crate) preview_cache: PreviewCache,
    pub(crate) image_cache: ImageCache,
    pub(crate) remote_images: RemoteImageFetcher,
    pub(crate) mermaid_preview_mode: MermaidDisplayMode,
    pub(crate) mermaid_mode_generation: u64,
    pub(crate) note_metadata: Option<NoteMetadata>,
    pub(crate) pending_navigation: Option<PendingNavigation>,
    pub(crate) save_in_flight_continue_nav: bool,

    // S2 overlays (Quick Open / Global Search / Command Palette / Settings / Link Chooser)
    pub(crate) active_overlay: Option<ActiveOverlay>,
    pub(crate) last_image_click: Option<(Instant, (f32, f32), u64)>,
    pub(crate) settings_section: SettingsSection,
    pub(crate) settings: SettingsViewState,
    pub(crate) settings_reset_confirm: bool,
    pub(crate) quick_open_input: Entity<InputState>,
    pub(crate) quick_open_items: Vec<QuickOpenItem>,
    pub(crate) quick_open_selected: usize,
    pub(crate) quick_open_loading: bool,
    pub(crate) search_input: Entity<InputState>,
    pub(crate) search_tag_filter: Option<String>,
    pub(crate) search_hits: Vec<SearchHit>,
    pub(crate) search_selected: usize,
    search_last_query: String,
    search_last_tag_filter: Option<String>,
    pub(crate) search_total_hits: u64,
    pub(crate) search_next_cursor: Option<String>,
    pub(crate) search_generation: Option<IndexGeneration>,
    pub(crate) search_freshness: Option<IndexState>,
    pub(crate) search_loading: bool,
    pub(crate) command_input: Entity<InputState>,
    pub(crate) command_selected: usize,
    pub(crate) rename_modal_input: Entity<InputState>,
    pub(crate) pdf_export_prefs: PdfExportPrefs,
    pub(crate) pdf_last_export_dir: Option<std::path::PathBuf>,
    pub(crate) pdf_export_seq: u64,
    pub(crate) pdf_export_cancel: Option<Arc<std::sync::atomic::AtomicBool>>,

    // Feedback, stale-locate banner, index & daemon status
    pub(crate) stale_locate_notice: Option<StaleLocateNotice>,
    pub(crate) banner_error: Option<CoreError>,
    pub(crate) info_notice: Option<String>,
    pub(crate) daemon_loading: bool,
    pub(crate) daemon_capabilities: Vec<String>,
    pub(crate) daemon_status: Option<DaemonStatus>,
    pub(crate) daemon_error: Option<CoreError>,
    pub(crate) index_status: Option<IndexStatus>,
    pub(crate) index_rebuilding: bool,
    pub(crate) active_image_pastes: usize,
    pub(crate) active_file_imports: usize,

    // Software updater state
    pub(crate) update_state: UpdateState,
    pub(crate) update_request_seq: u64,
    pub(crate) pending_update_relaunch: bool,
    pub(crate) update_installer_launched: bool,
    pub(crate) verified_update_installer: Option<crate::updater::VerifiedInstaller>,

    // Async request sequence guards (drop stale responses)
    latest_status_seq: u64,
    pub(crate) latest_open_seq: u64,
    latest_sidebar_filter_seq: u64,
    latest_quick_open_seq: u64,
    latest_search_seq: u64,
    latest_metadata_seq: u64,
    pub(crate) latest_memory_seq: u64,
    pub(crate) latest_ai_bindings_seq: u64,

    // Owned async task handles (auto-cancelled on replacement/drop)
    pub(crate) _graph_task: Option<Task<()>>,
    _status_task: Option<Task<()>>,
    _startup_task: Option<Task<()>>,
    _vault_task: Option<Task<()>>,
    pub(crate) _vault_list_task: Option<Task<()>>,
    pub(crate) _vault_manage_task: Option<Task<()>>,
    /// One in-flight listing per directory; a newer request for the same
    /// directory replaces (and thereby cancels) the older one.
    _tree_tasks: HashMap<String, Task<()>>,
    _sidebar_filter_task: Option<Task<()>>,
    _tags_task: Option<Task<()>>,
    pub(crate) _doc_task: Option<Task<()>>,
    pub(crate) _file_op_task: Option<Task<()>>,
    _save_task: Option<Task<()>>,
    pub(crate) _auto_save_task: Option<Task<()>>,
    pub(crate) _recovery_task: Option<Task<()>>,
    pub(crate) _external_check_task: Option<Task<()>>,
    _external_poll_task: Option<Task<()>>,
    pub(crate) _picker_task: Option<Task<()>>,
    _config_save_task: Option<Task<()>>,
    _tray_sync_task: Option<Task<()>>,
    _full_quit_task: Option<Task<()>>,
    _quick_open_task: Option<Task<()>>,
    _search_task: Option<Task<()>>,
    _metadata_task: Option<Task<()>>,
    pub(crate) _memory_task: Option<Task<()>>,
    pub(crate) _ai_bindings_task: Option<Task<()>>,
    _index_task: Option<Task<()>>,
    _link_task: Option<Task<()>>,
    _locate_task: Option<Task<()>>,
    pub(crate) _update_check_task: Option<Task<()>>,
    pub(crate) _update_download_task: Option<Task<()>>,
    pub(crate) _update_scheduler_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl WeftleafApp {
    pub fn new(
        service_client: ServiceClientHandle,
        startup: StartupOptions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let defaults = UserConfig::default();
        let theme_pref = startup.theme_override.unwrap_or(ThemePreference::System);
        let theme_preset = ThemePreset::from_config_str(&defaults.theme_preset);
        let palette = apply_theme(theme_pref, theme_preset, window.appearance(), &defaults, cx);

        let focus_handle = cx.focus_handle();
        let editor = EditorAdapter::new(
            "",
            "请从左侧选择一个 Markdown 笔记，按 Ctrl+P / Ctrl+K 快速打开，或点击「新建笔记」开始编辑…",
            window,
            cx,
            |view, source_id, window, cx| {
                view.on_editor_text_changed(source_id, window, cx);
            },
            |view, source_id, _window, cx| {
                view.on_main_editor_focus(source_id, cx);
            },
            |view, source_id, window, cx| {
                view.on_editor_blur(source_id, window, cx);
            },
        );

        let sidebar_filter_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("输入并开始搜索…"));
        let outline_filter_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("筛选标题…"));
        let inspector_filter_input = cx.new(|cx| InputState::new(window, cx).placeholder("筛选…"));
        let quick_open_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("输入文件名、路径、标题或标签…"));
        let search_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("输入中文词、英文词、代码符号（如 SourceRevision）或 \"精确短语\"…")
        });
        let command_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("输入命令名称或快捷键筛选…"));
        let rename_modal_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("输入新的名称…"));

        let sidebar_filter_sub = cx.subscribe_in(
            &sidebar_filter_input,
            window,
            |view, _, event, window, cx| match event {
                InputEvent::Change => view.run_sidebar_filter(window, cx),
                InputEvent::PressEnter { .. } => {
                    if let Some(first) = view.sidebar_filter_items.first().cloned() {
                        view.request_open_document_at_line(
                            first.relative_path,
                            None,
                            true,
                            window,
                            cx,
                        );
                    }
                }
                _ => {}
            },
        );

        let outline_filter_sub = cx.subscribe_in(
            &outline_filter_input,
            window,
            |view, _, event, window, cx| match event {
                InputEvent::Change => {
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    let query = view.outline_filter_input.read(cx).value().to_string();
                    let headings = view
                        .current_parsed_markdown(cx)
                        .map(|parsed| parsed.headings.clone())
                        .unwrap_or_default();
                    let tree = build_outline_tree(&headings);
                    if let Some((idx, line)) = first_matching_heading(&tree, &query) {
                        view.jump_to_outline_heading(idx, line, window, cx);
                    }
                }
                _ => {}
            },
        );

        let inspector_filter_sub =
            cx.subscribe_in(&inspector_filter_input, window, |_, _, event, _, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            });

        let quick_open_sub = cx.subscribe_in(
            &quick_open_input,
            window,
            |view, _, event, window, cx| match event {
                InputEvent::Change => {
                    view.quick_open_selected = 0;
                    view.run_quick_open(window, cx);
                }
                InputEvent::PressEnter { .. } => {
                    if let Some(selected) = view
                        .quick_open_items
                        .get(view.quick_open_selected)
                        .or_else(|| view.quick_open_items.first())
                        .cloned()
                    {
                        view.active_overlay = None;
                        view.request_open_document_at_line(
                            selected.relative_path,
                            selected.matched_line,
                            true,
                            window,
                            cx,
                        );
                    }
                }
                _ => {}
            },
        );

        let search_sub =
            cx.subscribe_in(
                &search_input,
                window,
                |view, _, event, window, cx| match event {
                    InputEvent::Change => {
                        view.search_selected = 0;
                        view.schedule_global_search(window, cx);
                    }
                    InputEvent::PressEnter { .. } => {
                        let current_query = view.search_input.read(cx).value().to_string();
                        let open_selected = should_open_selected_search_hit(
                            &current_query,
                            view.search_tag_filter.as_deref(),
                            &view.search_last_query,
                            view.search_last_tag_filter.as_deref(),
                            view.search_loading,
                            !view.search_hits.is_empty(),
                        );
                        if open_selected
                            && let Some(hit) = view
                                .search_hits
                                .get(view.search_selected)
                                .or_else(|| view.search_hits.first())
                                .cloned()
                        {
                            view.active_overlay = None;
                            view.verify_and_open_indexed_location(
                                hit.source_id,
                                hit.revision,
                                hit.range,
                                hit.heading_path.last().cloned(),
                                window,
                                cx,
                            );
                        } else {
                            view.run_global_search(None, window, cx);
                        }
                    }
                    _ => {}
                },
            );

        let command_sub =
            cx.subscribe_in(
                &command_input,
                window,
                |view, _, event, window, cx| match event {
                    InputEvent::Change => {
                        view.command_selected = 0;
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => {
                        let q = view.command_input.read(cx).value().to_string();
                        let filtered =
                            filter_palette_commands_with_shortcuts(&q, &view.user_config.shortcuts);
                        if let Some(selected) = filtered
                            .get(view.command_selected)
                            .or_else(|| filtered.first())
                        {
                            view.execute_palette_command(selected.id, window, cx);
                        }
                    }
                    _ => {}
                },
            );

        let rename_modal_sub = cx.subscribe_in(
            &rename_modal_input,
            window,
            |view, _, event, window, cx| match event {
                InputEvent::Change => {
                    if let Some(ActiveOverlay::RenameDocument { error, .. }) =
                        view.active_overlay.as_mut()
                    {
                        *error = None;
                        cx.notify();
                    }
                }
                InputEvent::PressEnter { .. } => {
                    if matches!(
                        view.active_overlay,
                        Some(ActiveOverlay::RenameDocument { .. })
                    ) {
                        view.confirm_rename_dialog(window, cx);
                    }
                }
                _ => {}
            },
        );

        let appearance_sub = cx.observe_window_appearance(window, |view, window, cx| {
            view.palette = apply_theme(
                view.theme_pref,
                view.theme_preset,
                window.appearance(),
                &view.user_config,
                cx,
            );
            cx.notify();
        });

        let activation_sub = cx.observe_window_activation(window, |view, window, cx| {
            if window.is_window_active() {
                if window.focused(cx).is_none() {
                    view.restore_focus(window, cx);
                }
                view.check_active_document_external_state(window, cx);
                view.check_active_canvas_external_state(window, cx);
                view.refresh_index_status(window, cx);
            } else {
                view.flush_active_document_if_dirty(window, cx);
                view.flush_active_canvas_if_dirty(window, cx);
            }
        });

        let weak_for_close = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            weak_for_close
                .update(cx, |view, cx| view.handle_window_should_close(window, cx))
                .unwrap_or(true)
        });

        let bounds_sub = cx.observe_window_bounds(window, |view, window, cx| {
            let bounds = window.bounds();
            let w: f32 = bounds.size.width.into();
            let h: f32 = bounds.size.height.into();
            if w > 300.0 && h > 200.0 {
                view.user_config.window_width = Some(w);
                view.user_config.window_height = Some(h);
                view.persist_user_config(cx);
            }
        });

        let weak_for_shortcuts = cx.entity().downgrade();
        let shortcut_intercept_sub = cx.intercept_keystrokes(move |event, window, cx| {
            let mut consumed = false;
            let _ = weak_for_shortcuts.update(cx, |view, cx| {
                consumed = view.handle_shortcut_keystroke_intercept(&event.keystroke, window, cx);
            });
            if consumed {
                cx.stop_propagation();
            }
        });

        let graph = GraphViewState::new(&defaults.graph, window, cx);
        let canvas_ui = CanvasUiState::new(window, cx);
        let settings = SettingsViewState::new(&defaults, window, cx);
        let vault_manager = VaultManagerState::new(window, cx);
        let memory_gov = MemoryGovernanceState::new(window, cx);
        let ai_bindings = AiBindingsState::new(window, cx);
        let open_settings_on_start = startup.open_settings;
        let initial_view_mode = startup.mode.unwrap_or(ViewMode::Source);
        let initial_mermaid = startup.mermaid_mode.unwrap_or(MermaidDisplayMode::Diagram);
        let mut initial_tabs = TabManager::new();
        if startup.open_graph {
            initial_tabs.open_new_tab(TabTarget::Graph, initial_view_mode, initial_mermaid, true);
        }
        let mut app = Self {
            focus_handle,
            service_client,
            user_config: defaults,
            config_warnings: Vec::new(),
            theme_pref,
            theme_preset,
            theme_override: startup.theme_override,
            startup_mode_override: startup.mode.is_some() || startup.open_graph,
            startup_inspector_override: startup.inspector_open,
            no_tray: startup.no_tray,
            palette,
            sidebar_open: true,
            sidebar_tab: SidebarTab::Files,
            view_mode: initial_view_mode,
            graph_open: startup.open_graph,
            graph,
            inspector_open: startup.inspector_open,
            inspector_tab: InspectorTab::Outline,
            inspector_scroll: ScrollHandle::new(),
            inspector_search_open: false,
            inspector_filter_input,
            inspector_tag_sort_by_count: true,
            outline_scroll: ScrollHandle::new(),
            outline_scroll_to_active_pending: Rc::new(Cell::new(false)),
            outline_collapsed: HashSet::new(),
            outline_search_open: false,
            outline_filter_input,
            tabs: initial_tabs,
            tab_bar_scroll: ScrollHandle::new(),
            vault: None,
            workspace_domain: WorkspaceDomain::Notes,
            memory_gov,
            ai_bindings,
            known_vaults: Vec::new(),
            known_vaults_loading: false,
            vault_switcher_open: false,
            vault_manager,
            pending_startup_files: startup.files,
            current_dir: String::new(),
            file_tree: FileTree::default(),
            sort_order: FileSortOrder::default(),
            vault_tags: Vec::new(),
            unresolved_recoveries: 0,
            nav_loading: false,
            history: NavigationHistory::default(),
            sidebar_filter_input,
            sidebar_filter_items: Vec::new(),
            sidebar_filter_loading: false,
            sidebar_drop_hover: None,
            editor,
            inline_edit: None,
            inline_title_edit: None,
            session: None,
            canvas_session: None,
            canvas_ui,
            file_preview: None,
            preview_loading: false,
            preview_scroll: MarkdownScrollController::new(),
            preview_cache: PreviewCache::default(),
            image_cache: ImageCache::default(),
            remote_images: RemoteImageFetcher::default(),
            mermaid_preview_mode: initial_mermaid,
            mermaid_mode_generation: 0,
            note_metadata: None,
            pending_navigation: None,
            save_in_flight_continue_nav: false,
            active_overlay: open_settings_on_start.then_some(ActiveOverlay::Settings),
            last_image_click: None,
            settings_section: SettingsSection::default(),
            settings,
            settings_reset_confirm: false,
            quick_open_input,
            quick_open_items: Vec::new(),
            quick_open_selected: 0,
            quick_open_loading: false,
            search_input,
            search_tag_filter: None,
            search_hits: Vec::new(),
            search_selected: 0,
            search_last_query: String::new(),
            search_last_tag_filter: None,
            search_total_hits: 0,
            search_next_cursor: None,
            search_generation: None,
            search_freshness: None,
            search_loading: false,
            command_input,
            command_selected: 0,
            rename_modal_input,
            pdf_export_prefs: PdfExportPrefs::default(),
            pdf_last_export_dir: None,
            pdf_export_seq: 0,
            pdf_export_cancel: None,
            stale_locate_notice: None,
            banner_error: None,
            info_notice: None,
            daemon_loading: true,
            daemon_capabilities: Vec::new(),
            daemon_status: None,
            daemon_error: None,
            index_status: None,
            index_rebuilding: false,
            active_image_pastes: 0,
            active_file_imports: 0,
            update_state: UpdateState::Idle,
            update_request_seq: 0,
            pending_update_relaunch: false,
            update_installer_launched: false,
            verified_update_installer: None,
            latest_status_seq: 0,
            latest_open_seq: 0,
            latest_sidebar_filter_seq: 0,
            latest_quick_open_seq: 0,
            latest_search_seq: 0,
            latest_metadata_seq: 0,
            latest_memory_seq: 0,
            latest_ai_bindings_seq: 0,
            _graph_task: None,
            _status_task: None,
            _startup_task: None,
            _vault_task: None,
            _vault_list_task: None,
            _vault_manage_task: None,
            _tree_tasks: HashMap::new(),
            _sidebar_filter_task: None,
            _tags_task: None,
            _doc_task: None,
            _file_op_task: None,
            _save_task: None,
            _auto_save_task: None,
            _recovery_task: None,
            _external_check_task: None,
            _external_poll_task: None,
            _picker_task: None,
            _config_save_task: None,
            _tray_sync_task: None,
            _full_quit_task: None,
            _quick_open_task: None,
            _search_task: None,
            _metadata_task: None,
            _memory_task: None,
            _ai_bindings_task: None,
            _index_task: None,
            _link_task: None,
            _locate_task: None,
            _update_check_task: None,
            _update_download_task: None,
            _update_scheduler_task: None,
            _subscriptions: vec![
                sidebar_filter_sub,
                outline_filter_sub,
                inspector_filter_sub,
                quick_open_sub,
                search_sub,
                command_sub,
                rename_modal_sub,
                appearance_sub,
                activation_sub,
                bounds_sub,
                shortcut_intercept_sub,
            ],
        };

        app.refresh_daemon_status(cx);
        app.bootstrap_config_and_vault(startup.vault, window, cx);
        app.start_gentle_external_watcher(window, cx);
        window.focus(&app.focus_handle, cx);
        app
    }

    fn bootstrap_config_and_vault(
        &mut self,
        cli_vault: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let client = self.service_client.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let cfg_res = client.load_user_config().await;
            let _ = this.update_in(cx, |view, window, cx| {
                let mut vault_to_open = cli_vault;
                match cfg_res {
                    Ok(mut loaded) => {
                        loaded.config.sanitize();
                        view.theme_pref = view.theme_override.unwrap_or_else(|| {
                            ThemePreference::from_config_str(&loaded.config.theme)
                        });
                        view.theme_preset =
                            ThemePreset::from_config_str(&loaded.config.theme_preset);
                        view.palette = apply_theme(
                            view.theme_pref,
                            view.theme_preset,
                            window.appearance(),
                            &loaded.config,
                            cx,
                        );
                        view.editor.apply_preferences(
                            loaded.config.editor_line_numbers,
                            loaded.config.editor_soft_wrap,
                            loaded.config.editor_tab_size,
                            window,
                            cx,
                        );
                        view.sidebar_open = loaded.config.sidebar_open;
                        if !view.startup_mode_override {
                            view.view_mode =
                                ViewMode::from_config_str(&loaded.config.default_view_mode);
                            if let Some(tab) = view.tabs.active_mut() {
                                tab.view_mode = view.view_mode;
                            }
                        }
                        if !view.startup_inspector_override {
                            view.inspector_open = loaded.config.inspector_open;
                        }
                        if loaded.unknown_keys.is_empty() {
                            view.config_warnings.clear();
                        } else {
                            view.config_warnings = vec![format!(
                                "config.toml 包含未识别配置项（未生效）: {}",
                                loaded.unknown_keys.join(", ")
                            )];
                        }
                        if vault_to_open.is_none() {
                            vault_to_open = loaded.config.last_vault_path.clone();
                        }
                        view.user_config = loaded.config;
                        apply_keybindings(&view.user_config.shortcuts, cx);
                        view.settings
                            .sync_from_config(&view.user_config, window, cx);
                        view.sync_graph_controls_from_config(window, cx);
                    }
                    Err(err) => {
                        view.config_warnings
                            .push(format!("未能读取用户配置，已使用默认值: {err}"));
                    }
                }

                view.sync_daemon_tray_mode(cx);
                if let Some(path) = vault_to_open {
                    view.open_vault_path(path, window, cx);
                }
                view.refresh_known_vaults(window, cx);
                view.start_update_scheduler(window, cx);
                cx.notify();
            });
        });
        self._startup_task = Some(task);
    }

    fn start_gentle_external_watcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let task = cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(EXTERNAL_CHECK_INTERVAL)
                    .await;
                let keep_going = this
                    .update_in(cx, |view, window, cx| {
                        if window.is_window_active() {
                            if view.session.is_some() {
                                view.check_active_document_external_state(window, cx);
                            }
                            if view.canvas_session.is_some() {
                                view.check_active_canvas_external_state(window, cx);
                            }
                            let needs_index_poll = view.index_status.as_ref().is_none_or(|st| {
                                matches!(st.state, IndexState::Indexing | IndexState::Stale)
                                    || (view.graph_open
                                        && view.graph.sim.nodes.is_empty()
                                        && !view.graph.loading)
                            });
                            if view.vault.is_some() && needs_index_poll {
                                view.refresh_index_status(window, cx);
                            }
                        }
                    })
                    .is_ok();
                if !keep_going {
                    break;
                }
            }
        });
        self._external_poll_task = Some(task);
    }

    pub(crate) fn sync_daemon_tray_mode(&mut self, cx: &mut Context<Self>) {
        if self.no_tray {
            return;
        }
        let enabled = self.user_config.close_to_tray;
        let client = self.service_client.clone();
        let task = cx.spawn(
            async move |this, cx| match client.set_tray_mode(enabled).await {
                Ok(_) => {
                    let _ = this.update(cx, |view, cx| {
                        view.refresh_daemon_status(cx);
                    });
                }
                Err(err) => {
                    if err.code != weftleaf_core::ErrorCode::ProtocolMismatch {
                        tracing::warn!(error = %err, enabled, "failed to sync daemon tray mode");
                    }
                }
            },
        );
        self._tray_sync_task = Some(task);
    }

    pub(crate) fn request_full_quit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.flush_or_confirm_navigation(PendingNavigation::FullQuit, window, cx);
    }

    pub(crate) fn finish_full_quit_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let client = self.service_client.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let _ = client.shutdown_daemon().await;
            let _ = this.update_in(cx, |view, window, cx| {
                let note_needs_flush = view
                    .session
                    .as_ref()
                    .is_some_and(EditorSession::needs_flush);
                let canvas_needs_flush = view
                    .canvas_session
                    .as_ref()
                    .is_some_and(|c| c.dirty || matches!(c.save_state, SaveState::Saving));
                if note_needs_flush || canvas_needs_flush {
                    view.request_full_quit(window, cx);
                    return;
                }
                view.service_client.shutdown();
                let _ = view.maybe_launch_exit_update_installer(cx);
                window.remove_window();
            });
        });
        self._full_quit_task = Some(task);
    }

    pub(crate) fn persist_user_config(&mut self, cx: &mut Context<Self>) {
        self.user_config.sanitize();
        let client = self.service_client.clone();
        let cfg = self.user_config.clone();
        let task = cx.spawn(async move |this, cx| {
            if let Err(err) = client.save_user_config(cfg).await {
                let _ = this.update(cx, |view, cx| {
                    view.banner_error = Some(err);
                    cx.notify();
                });
            }
        });
        self._config_save_task = Some(task);
    }

    /// Keeps focus inside `WeftleafApp` so global shortcuts (`Ctrl+P`, `Ctrl+K`,
    /// `Ctrl+Shift+F`, `Esc`, etc.) continue to dispatch even when no text editor
    /// is mounted (empty state, preview-only mode, graph view, or file preview).
    pub(crate) fn restore_focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.graph_open
            && self.active_overlay.is_none()
            && self.session.is_some()
            && let Some(inline) = &self.inline_edit
        {
            inline.input.update(cx, |state, cx| {
                state.focus(window, cx);
            });
            return;
        }
        if !self.graph_open
            && self.active_overlay.is_none()
            && self.canvas_session.is_some()
            && let Some(canvas_edit) = &self.canvas_ui.inline_edit
        {
            canvas_edit.focus(window, cx);
            return;
        }
        let editor_mounted = !self.graph_open
            && self.active_overlay.is_none()
            && self.session.is_some()
            && matches!(self.view_mode, ViewMode::Source | ViewMode::Split);
        if editor_mounted {
            self.editor.focus(window, cx);
        } else {
            window.focus(&self.focus_handle, cx);
        }
    }

    pub(crate) fn open_settings_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.active_overlay, Some(ActiveOverlay::Settings)) {
            self.close_active_overlay(window, cx);
            return;
        }
        self.dismiss_inline_block_edit();
        self.active_overlay = Some(ActiveOverlay::Settings);
        self.settings.active_font_picker = None;
        self.settings.active_release_notes = false;
        self.settings.cancel_shortcut_listening();
        self.settings
            .sync_from_config(&self.user_config, window, cx);
        self.settings_reset_confirm = false;
        window.focus(&self.focus_handle, cx);
        self.refresh_daemon_status(cx);
        if self.vault.is_some() {
            self.refresh_index_status(window, cx);
        }
        cx.notify();
    }

    pub(crate) fn close_active_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings.active_font_picker = None;
        self.settings.active_release_notes = false;
        self.settings.cancel_shortcut_listening();
        self.settings_reset_confirm = false;
        self.vault_manager.page = VaultManagerPage::Home;
        self.vault_manager.error_message = None;
        self.vault_manager.menu_vault_id = None;
        if matches!(self.active_overlay, Some(ActiveOverlay::ExportPdf(_))) {
            self.cancel_active_pdf_export();
        }
        if self.active_overlay.take().is_some() {
            self.restore_focus(window, cx);
            cx.notify();
        }
    }

    pub(crate) fn open_image_lightbox(
        &mut self,
        lightbox: ImageLightboxState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dismiss_inline_block_edit();
        self.inline_title_edit = None;
        self.vault_switcher_open = false;
        self.last_image_click = None;
        self.active_overlay = Some(ActiveOverlay::ImageLightbox(lightbox));
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    pub(crate) fn handle_image_mouse_down(
        &mut self,
        image_id: u64,
        click_count: usize,
        position: Point<Pixels>,
        lightbox: ImageLightboxState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let now = Instant::now();
        let pos = (f32::from(position.x), f32::from(position.y));
        if is_image_double_click(click_count, image_id, pos, now, self.last_image_click) {
            self.open_image_lightbox(lightbox, window, cx);
        } else {
            self.last_image_click = Some((now, pos, image_id));
        }
    }

    pub(crate) fn set_theme_preference(
        &mut self,
        pref: ThemePreference,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.theme_override = None;
        self.theme_pref = pref;
        self.user_config.theme = pref.as_config_str().to_string();
        self.palette = apply_theme(
            self.theme_pref,
            self.theme_preset,
            window.appearance(),
            &self.user_config,
            cx,
        );
        self.refresh_inline_edit_decorations(cx);
        self.persist_user_config(cx);
        cx.notify();
    }

    pub(crate) fn set_theme_preset(
        &mut self,
        preset: ThemePreset,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.theme_preset = preset;
        self.user_config.theme_preset = preset.as_config_str().to_string();
        self.palette = apply_theme(
            self.theme_pref,
            self.theme_preset,
            window.appearance(),
            &self.user_config,
            cx,
        );
        self.refresh_inline_edit_decorations(cx);
        self.persist_user_config(cx);
        cx.notify();
    }

    pub(crate) fn apply_runtime_preferences_with_persist(
        &mut self,
        persist: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.user_config.sanitize();
        self.theme_preset = ThemePreset::from_config_str(&self.user_config.theme_preset);
        self.palette = apply_theme(
            self.theme_pref,
            self.theme_preset,
            window.appearance(),
            &self.user_config,
            cx,
        );
        self.refresh_inline_edit_decorations(cx);
        self.editor.apply_preferences(
            self.user_config.editor_line_numbers,
            self.user_config.editor_soft_wrap,
            self.user_config.editor_tab_size,
            window,
            cx,
        );
        if !self.user_config.recovery_drafts_enabled {
            self._recovery_task = None;
        }
        apply_keybindings(&self.user_config.shortcuts, cx);
        if persist {
            self.persist_user_config(cx);
        }
        cx.notify();
    }

    pub(crate) fn apply_runtime_preferences(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.apply_runtime_preferences_with_persist(true, window, cx);
    }

    pub(crate) fn adjust_note_font_size(
        &mut self,
        delta_px: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let next = (self.user_config.editor_font_size + delta_px)
            .round()
            .clamp(EDITOR_FONT_SIZE_MIN, EDITOR_FONT_SIZE_MAX);
        if (next - self.user_config.editor_font_size).abs() < 0.05
            && (next - self.user_config.preview_font_size).abs() < 0.05
        {
            return;
        }
        self.user_config.editor_font_size = next;
        self.user_config.preview_font_size =
            next.clamp(PREVIEW_FONT_SIZE_MIN, PREVIEW_FONT_SIZE_MAX);
        self.settings
            .sync_from_config(&self.user_config, window, cx);
        self.apply_runtime_preferences(window, cx);
    }

    pub(crate) fn reset_note_font_size(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let defaults = UserConfig::default();
        self.user_config.editor_font_size = defaults.editor_font_size;
        self.user_config.preview_font_size = defaults.preview_font_size;
        self.settings
            .sync_from_config(&self.user_config, window, cx);
        self.apply_runtime_preferences(window, cx);
    }

    pub(crate) fn adjust_ui_zoom(
        &mut self,
        delta: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let next = ((self.user_config.ui_zoom + delta) * 20.0).round() / 20.0;
        let clamped = next.clamp(UI_ZOOM_MIN, UI_ZOOM_MAX);
        if (clamped - self.user_config.ui_zoom).abs() < 0.005 {
            return;
        }
        self.user_config.ui_zoom = clamped;
        self.settings
            .sync_from_config(&self.user_config, window, cx);
        self.apply_runtime_preferences(window, cx);
    }

    pub(crate) fn reset_ui_zoom(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.user_config.ui_zoom = UserConfig::default().ui_zoom;
        self.settings
            .sync_from_config(&self.user_config, window, cx);
        self.apply_runtime_preferences(window, cx);
    }

    pub(crate) fn toggle_editor_line_numbers(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.user_config.editor_line_numbers = !self.user_config.editor_line_numbers;
        self.apply_runtime_preferences(window, cx);
    }

    pub(crate) fn toggle_editor_soft_wrap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.user_config.editor_soft_wrap = !self.user_config.editor_soft_wrap;
        self.apply_runtime_preferences(window, cx);
    }

    pub(crate) fn open_settings_shortcuts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_inline_block_edit();
        self.settings.active_font_picker = None;
        self.settings.active_release_notes = false;
        self.settings.cancel_shortcut_listening();
        self.settings_reset_confirm = false;
        self.settings_section = SettingsSection::Shortcuts;
        self.active_overlay = Some(ActiveOverlay::Settings);
        self.settings
            .sync_from_config(&self.user_config, window, cx);
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    pub(crate) fn switch_tab_edge(
        &mut self,
        first: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target_id = if first {
            self.tabs.tabs().first().map(|t| t.id)
        } else {
            self.tabs.tabs().last().map(|t| t.id)
        };
        if let Some(id) = target_id {
            self.request_switch_tab(id, window, cx);
        }
    }

    pub(crate) fn focus_sidebar_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.sidebar_open {
            self.sidebar_open = true;
            self.user_config.sidebar_open = true;
            self.persist_user_config(cx);
        }
        self.sidebar_tab = SidebarTab::Files;
        self.sidebar_filter_input.update(cx, |state, cx| {
            state.focus(window, cx);
        });
        cx.notify();
    }

    pub(crate) fn select_sidebar_tab(&mut self, tab: SidebarTab, cx: &mut Context<Self>) {
        if !self.sidebar_open {
            self.sidebar_open = true;
            self.user_config.sidebar_open = true;
            self.persist_user_config(cx);
        }
        self.sidebar_tab = tab;
        cx.notify();
    }

    pub(crate) fn open_inspector_tab(
        &mut self,
        tab: InspectorTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.inspector_open {
            self.inspector_open = true;
            self.user_config.inspector_open = true;
            self.persist_user_config(cx);
        }
        self.set_inspector_tab(tab, window, cx);
    }

    fn can_edit_markdown_now(&self) -> bool {
        !self.graph_open
            && self.active_overlay.is_none()
            && matches!(self.view_mode, ViewMode::Source | ViewMode::Split)
            && self.session.as_ref().is_some_and(|s| !s.is_readonly())
    }

    pub(crate) fn apply_editor_wrap(
        &mut self,
        prefix: &str,
        suffix: &str,
        placeholder: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_edit_markdown_now() {
            return;
        }
        self.editor
            .wrap_selection_or_insert(prefix, suffix, placeholder, window, cx);
    }

    pub(crate) fn apply_editor_line_prefix(
        &mut self,
        prefix: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_edit_markdown_now() {
            return;
        }
        self.editor.toggle_line_prefix(prefix, window, cx);
    }

    pub(crate) fn apply_editor_snippet(
        &mut self,
        snippet: &str,
        select_subrange: Option<std::ops::Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_edit_markdown_now() {
            return;
        }
        self.editor
            .insert_markdown_snippet(snippet, select_subrange, window, cx);
    }

    pub(crate) fn reset_settings_to_defaults(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.user_config.reset_preferences();
        self.theme_override = None;
        self.theme_pref = ThemePreference::from_config_str(&self.user_config.theme);
        self.theme_preset = ThemePreset::from_config_str(&self.user_config.theme_preset);
        self.sidebar_open = self.user_config.sidebar_open;
        self.inspector_open = self.user_config.inspector_open;
        self.settings.active_font_picker = None;
        self.settings.cancel_shortcut_listening();
        self.settings_reset_confirm = false;
        self.settings
            .sync_from_config(&self.user_config, window, cx);
        self.sync_graph_controls_from_config(window, cx);
        self.apply_runtime_preferences(window, cx);
        self.sync_daemon_tray_mode(cx);
        self.refresh_daemon_status(cx);
        self.info_notice = Some("已恢复默认软件设置".to_string());
        cx.notify();
    }

    pub(crate) fn refresh_daemon_status(&mut self, cx: &mut Context<Self>) {
        self.latest_status_seq = self.latest_status_seq.saturating_add(1);
        let seq = self.latest_status_seq;
        self.daemon_loading = true;
        cx.notify();

        let rx = self.service_client.request_status(seq);
        let task = cx.spawn(async move |this, cx| {
            let result = rx.await;
            let _ = this.update(cx, |view, cx| {
                if seq != view.latest_status_seq {
                    return;
                }
                view.daemon_loading = false;
                match result {
                    Ok(DaemonSnapshot {
                        request_seq,
                        handshake,
                        status,
                        error,
                    }) if request_seq == view.latest_status_seq => {
                        view.daemon_capabilities =
                            handshake.map(|h| h.capabilities).unwrap_or_default();
                        view.daemon_status = status;
                        view.daemon_error = error;
                    }
                    Ok(_) => return,
                    Err(_) => {
                        view.daemon_status = None;
                        view.daemon_error = Some(CoreError::new(
                            weftleaf_core::ErrorCode::TransportDisconnected,
                            "background IPC channel closed before responding",
                        ));
                    }
                }
                cx.notify();
            });
        });
        self._status_task = Some(task);
    }

    pub(crate) fn refresh_index_status(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let vault_id = self.vault.as_ref().map(|v| v.vault_id);
        let client = self.service_client.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            if let Ok(st) = client.get_index_status(vault_id).await {
                let _ = this.update_in(cx, |view, window, cx| {
                    let prev_gen = view.index_status.as_ref().map(|s| s.generation);
                    view.index_status = Some(st.clone());
                    if prev_gen != Some(st.generation) {
                        if let Some(vid) = vault_id {
                            view.load_vault_tags(vid, window, cx);
                        }
                        view.refresh_active_note_metadata(window, cx);
                    }
                    if view.graph_open
                        && (prev_gen != Some(st.generation)
                            || view.graph.sim.index_generation != Some(st.generation)
                            || (view.graph.sim.nodes.is_empty() && st.indexed_sources > 0))
                    {
                        view.refresh_vault_graph(true, window, cx);
                    }
                    cx.notify();
                });
            }
        });
        self._index_task = Some(task);
    }

    pub(crate) fn trigger_active_vault_scan(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(vault_id) = self.vault.as_ref().map(|v| v.vault_id) else {
            self.info_notice = Some("请先打开一个笔记库目录".to_string());
            cx.notify();
            return;
        };
        let client = self.service_client.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client.trigger_index_scan(vault_id).await;
            let _ = this.update_in(cx, |view, window, cx| {
                match res {
                    Ok(_) => {
                        view.info_notice = Some("已触发后台增量索引扫描".to_string());
                        view.refresh_index_status(window, cx);
                    }
                    Err(err) => view.banner_error = Some(err),
                }
                cx.notify();
            });
        });
        self._index_task = Some(task);
    }

    pub(crate) fn rebuild_active_vault_index(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(vault_id) = self.vault.as_ref().map(|v| v.vault_id) else {
            self.info_notice = Some("请先打开一个笔记库目录".to_string());
            cx.notify();
            return;
        };
        self.index_rebuilding = true;
        self.banner_error = None;
        self.info_notice =
            Some("正在后台重建派生索引（state.sqlite 持久状态与恢复记录不受影响）…".to_string());
        cx.notify();

        let client = self.service_client.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client.rebuild_index(vault_id).await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.index_rebuilding = false;
                match res {
                    Ok(report) => {
                        view.info_notice = Some(format!(
                            "派生索引重建完成：{} 篇笔记、{} 块、{} 条链接、{} 个标签（{} ms，gen {}）",
                            report.indexed_files,
                            report.total_chunks,
                            report.total_links,
                            report.total_tags,
                            report.elapsed_ms,
                            report.generation
                        ));
                        view.refresh_index_status(window, cx);
                        view.load_vault_tags(vault_id, window, cx);
                        view.refresh_active_note_metadata(window, cx);
                        if view.graph_open {
                            view.refresh_vault_graph(true, window, cx);
                        }
                    }
                    Err(err) => {
                        view.banner_error = Some(err);
                    }
                }
                cx.notify();
            });
        });
        self._index_task = Some(task);
    }

    pub(crate) fn prompt_open_vault(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("选择本地 Markdown 笔记库目录".into()),
        });

        let task = cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = receiver.await
                && let Some(dir) = paths.into_iter().next()
            {
                let dir_str = dir.to_string_lossy().into_owned();
                let _ = this.update_in(cx, |view, window, cx| {
                    view.request_open_vault(dir_str, window, cx);
                });
            }
        });
        self._picker_task = Some(task);
    }

    pub(crate) fn request_open_vault(
        &mut self,
        path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.flush_or_confirm_navigation(PendingNavigation::OpenVault(path), window, cx);
    }

    pub(crate) fn clear_active_vault_state(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.vault = None;
        self.current_dir.clear();
        self.file_tree.reset();
        self._tree_tasks.clear();
        self.sidebar_drop_hover = None;
        self.sidebar_filter_items.clear();
        self.sidebar_filter_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
        });
        self.dismiss_inline_block_edit();
        self.reset_outline_for_document_switch(window, cx);
        self.tabs.clear();
        self.graph_open = false;
        self.session = None;
        self.file_preview = None;
        self.preview_loading = false;
        self.note_metadata = None;
        self.vault_tags.clear();
        self.unresolved_recoveries = 0;
        self.history.clear();
        self.graph.reset_for_vault_switch();
        self.preview_cache.clear();
        self.image_cache.clear();
        self.index_status = None;
        self.editor.clear_document_cache(window, cx);
    }

    fn open_vault_path(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        self.nav_loading = true;
        self.banner_error = None;
        self.pending_navigation = None;
        self.vault_switcher_open = false;
        if !matches!(self.active_overlay, Some(ActiveOverlay::Settings)) {
            self.active_overlay = None;
        }
        self.stale_locate_notice = None;
        cx.notify();

        let client = self.service_client.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client.open_vault(path).await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.nav_loading = false;
                match res {
                    Ok(vault) => {
                        let vault_id = vault.vault_id;
                        view.workspace_domain = match vault.kind {
                            VaultKind::Notes => WorkspaceDomain::Notes,
                            VaultKind::Memory => WorkspaceDomain::Memory,
                        };
                        view.memory_gov.clear();
                        view.user_config.last_vault_path = Some(vault.root_path.clone());
                        view.persist_user_config(cx);
                        view.vault = Some(vault);
                        view.current_dir.clear();
                        view.file_tree.reset();
                        view._tree_tasks.clear();
                        view.sidebar_drop_hover = None;
                        view.sidebar_filter_items.clear();
                        view.sidebar_filter_input.update(cx, |input, cx| {
                            input.set_value("", window, cx);
                        });
                        view.dismiss_inline_block_edit();
                        view.canvas_session = None;
                        view.canvas_ui.dismiss_all();
                        view.reset_outline_for_document_switch(window, cx);
                        view.tabs.clear();
                        if view.graph_open {
                            view.tabs.open_new_tab(
                                TabTarget::Graph,
                                view.view_mode,
                                view.mermaid_preview_mode,
                                true,
                            );
                        }
                        view.session = None;
                        view.canvas_session = None;
                        view.canvas_ui.dismiss_all();
                        view.file_preview = None;
                        view.preview_loading = false;
                        view.note_metadata = None;
                        view.vault_tags.clear();
                        view.history.clear();
                        view.graph.reset_for_vault_switch();
                        view.preview_cache.clear();
                        view.image_cache.clear();
                        view.index_status = None;
                        view.editor.clear_document_cache(window, cx);
                        view.info_notice = None;
                        view.load_directory_listing(vault_id, String::new(), window, cx);
                        view.load_vault_tags(vault_id, window, cx);
                        view.refresh_index_status(window, cx);
                        view.refresh_known_vaults(window, cx);
                        if view.graph_open {
                            view.refresh_vault_graph(false, window, cx);
                        }
                    }
                    Err(err) => {
                        view.banner_error = Some(err);
                    }
                }
                cx.notify();
            });
        });
        self._vault_task = Some(task);
    }

    /// Loads (or reloads) one directory level of the sidebar tree.
    fn load_directory_listing(
        &mut self,
        vault_id: VaultId,
        relative_dir: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.load_directory_page(vault_id, relative_dir, 0, window, cx);
    }

    fn load_directory_page(
        &mut self,
        vault_id: VaultId,
        relative_dir: String,
        offset: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let generation = self.file_tree.generation();
        self.file_tree.mark_loading(&relative_dir);
        cx.notify();

        let client = self.service_client.clone();
        let dir_key = relative_dir.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let list_res = client
                .list_directory(vault_id, relative_dir.clone(), offset)
                .await;
            let rec_res = if offset == 0 {
                client.list_recoveries(vault_id).await.ok()
            } else {
                None
            };
            let _ = this.update_in(cx, |view, window, cx| {
                if view.file_tree.generation() != generation
                    || view.vault.as_ref().map(|v| v.vault_id) != Some(vault_id)
                {
                    return;
                }
                view.file_tree.finish_loading(&relative_dir);
                if let Some(recs) = rec_res {
                    view.unresolved_recoveries = recs.len();
                }
                match list_res {
                    Ok(listing) => {
                        let from_startup = offset == 0
                            && view.session.is_none()
                            && view.file_preview.is_none()
                            && relative_dir.is_empty()
                            && !view.pending_startup_files.is_empty();
                        let startup_files: Vec<String> = if offset == 0
                            && view.session.is_none()
                            && view.file_preview.is_none()
                            && relative_dir.is_empty()
                        {
                            let explicit = std::mem::take(&mut view.pending_startup_files);
                            if !explicit.is_empty() {
                                explicit
                            } else if view.graph_open {
                                Vec::new()
                            } else {
                                listing
                                    .entries
                                    .iter()
                                    .find(|e| e.kind == DirectoryEntryKind::MarkdownFile)
                                    .map(|e| vec![e.relative_path.clone()])
                                    .unwrap_or_default()
                            }
                        } else {
                            Vec::new()
                        };
                        view.file_tree
                            .insert_listing(listing, offset, view.sort_order);
                        let next_dirs = view
                            .file_tree
                            .continue_expand_all_for(&relative_dir, MAX_TREE_DEPTH);
                        for next_dir in next_dirs {
                            view.load_directory_listing(vault_id, next_dir, window, cx);
                        }
                        if let Some((first_path, extra_paths)) = startup_files.split_first() {
                            // A file named explicitly at startup is revealed in the tree.
                            if from_startup {
                                view.current_dir = parent_dir(first_path).to_string();
                                view.reveal_in_tree(first_path, false, window, cx);
                            }
                            view.open_path_now(first_path.clone(), None, false, window, cx);
                            for extra in extra_paths {
                                view.tabs.open_new_tab(
                                    TabTarget::from_relative_path(extra.clone()),
                                    view.view_mode,
                                    view.mermaid_preview_mode,
                                    false,
                                );
                            }
                        }
                    }
                    Err(err) => {
                        // A folder that vanished should not stay expanded forever.
                        if offset == 0 {
                            view.file_tree.set_expanded(&relative_dir, false);
                        }
                        view.banner_error = Some(err);
                    }
                }
                view.file_tree.settle_expand_all_if_idle();
                cx.notify();
            });
        });
        self._tree_tasks.insert(dir_key, task);
    }

    /// Reloads the root and every expanded folder, keeping expansion state.
    pub(crate) fn refresh_file_tree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(vault_id) = self.vault.as_ref().map(|v| v.vault_id) else {
            return;
        };
        for dir in self.file_tree.refresh_targets() {
            self.load_directory_listing(vault_id, dir, window, cx);
        }
    }

    pub(crate) fn refresh_browsed_directory(
        &mut self,
        vault_id: VaultId,
        dir: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.vault.as_ref().is_some_and(|v| v.vault_id == vault_id)
            && (dir.is_empty() || self.file_tree.is_loaded(dir) || self.file_tree.is_expanded(dir))
        {
            self.load_directory_listing(vault_id, dir.to_string(), window, cx);
        }
    }

    pub(crate) fn toggle_tree_folder(
        &mut self,
        dir: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(vault_id) = self.vault.as_ref().map(|v| v.vault_id) else {
            return;
        };
        let expand = !self.file_tree.is_expanded(&dir);
        self.file_tree.cancel_expand_all();
        self.file_tree.set_expanded(&dir, expand);
        self.current_dir = dir.clone();
        if expand && !self.file_tree.is_loaded(&dir) && !self.file_tree.is_loading(&dir) {
            self.load_directory_listing(vault_id, dir, window, cx);
        }
        cx.notify();
    }

    /// Expands every ancestor folder of `relative_path` (loading listings that
    /// are missing) and optionally re-lists its own folder, e.g. after a create.
    pub(crate) fn reveal_in_tree(
        &mut self,
        relative_path: &str,
        reload_parent: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(vault_id) = self.vault.as_ref().map(|v| v.vault_id) else {
            return;
        };
        for dir in ancestor_dirs(relative_path) {
            self.file_tree.set_expanded(&dir, true);
            if !self.file_tree.is_loaded(&dir) && !self.file_tree.is_loading(&dir) {
                self.load_directory_listing(vault_id, dir, window, cx);
            }
        }
        if reload_parent {
            self.load_directory_listing(
                vault_id,
                parent_dir(relative_path).to_string(),
                window,
                cx,
            );
        }
        cx.notify();
    }

    fn reveal_active_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.active_path().map(str::to_string) else {
            return;
        };
        self.sidebar_tab = SidebarTab::Files;
        self.current_dir = parent_dir(&path).to_string();
        self.reveal_in_tree(&path, false, window, cx);
    }

    pub(crate) fn current_vault_favorites(&self) -> &[String] {
        let Some(vault) = self.vault.as_ref() else {
            return &[];
        };
        self.user_config.favorites_for_vault(&vault.root_path)
    }

    pub(crate) fn is_path_favorited(&self, relative_path: &str) -> bool {
        let Some(vault) = self.vault.as_ref() else {
            return false;
        };
        self.user_config
            .is_favorite(&vault.root_path, relative_path)
    }

    pub(crate) fn toggle_favorite_note(&mut self, relative_path: String, cx: &mut Context<Self>) {
        let Some(vault_root) = self.vault.as_ref().map(|v| v.root_path.clone()) else {
            return;
        };
        let label = favorite_entry_label(&relative_path);
        match self
            .user_config
            .toggle_favorite(&vault_root, &relative_path)
        {
            FavoriteToggleOutcome::Added => {
                self.persist_user_config(cx);
                self.info_notice = Some(format!("已加入收藏：{label}"));
            }
            FavoriteToggleOutcome::Removed => {
                self.persist_user_config(cx);
                self.info_notice = Some(format!("已取消收藏：{label}"));
            }
            FavoriteToggleOutcome::LimitReached => {
                self.info_notice = Some("收藏列表已达上限，无法继续添加".to_string());
            }
            FavoriteToggleOutcome::InvalidPath => {}
        }
        cx.notify();
    }

    pub(crate) fn rename_favorite_note(
        &mut self,
        old_rel: &str,
        new_rel: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(vault_root) = self.vault.as_ref().map(|v| v.root_path.clone()) else {
            return;
        };
        if self
            .user_config
            .rename_favorite(&vault_root, old_rel, new_rel)
        {
            self.persist_user_config(cx);
        }
    }

    pub(crate) fn remove_favorite_note(&mut self, rel: &str, cx: &mut Context<Self>) {
        let Some(vault_root) = self.vault.as_ref().map(|v| v.root_path.clone()) else {
            return;
        };
        if self.user_config.remove_favorite(&vault_root, rel) {
            self.persist_user_config(cx);
        }
    }

    /// Renders the Obsidian-style large filename title at the top of the Source editor pane,
    /// matching Preview mode's big bold heading typography and supporting single-click inline rename.
    fn render_source_document_title(
        &self,
        session: &EditorSession,
        p: &WeftleafPalette,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let zoom = self.user_config.ui_zoom;
        let title_scale = if compact { 1.56 } else { 1.72 };
        let title_font_size = self.user_config.preview_font_size * zoom * title_scale;
        let title_font_family = resolve_text_font(&self.user_config, cx);
        let title_color = MarkdownTheme::for_dark(p.is_dark).text_heading;
        let is_memory_vault = self
            .vault
            .as_ref()
            .is_some_and(|v| v.kind == VaultKind::Memory);

        let content: gpui_kit::AnyElement = if let Some(editor_el) = self
            .render_inline_title_editor(
                session.source_id,
                InlineTitleSurface::Source,
                title_font_family.clone(),
                title_font_size,
                title_color,
                0.0,
            ) {
            editor_el
        } else {
            let stem = note_file_stem(&session.relative_path).to_string();
            let mut title_div = div()
                .id("weftleaf-source-document-title")
                .w_full()
                .font_family(title_font_family)
                .text_size(px(title_font_size))
                .line_height(relative(1.28))
                .font_weight(FontWeight::BOLD)
                .text_color(title_color)
                .child(SharedString::from(stem));
            if !is_memory_vault {
                title_div = title_div.cursor_text().on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|view, _, window, cx| {
                        cx.stop_propagation();
                        view.activate_inline_title_edit(InlineTitleSurface::Source, window, cx);
                    }),
                );
            }
            title_div.into_any_element()
        };

        div()
            .flex_none()
            .w_full()
            .px(px(14.0))
            .pt(px(8.0))
            .pb(px(10.0))
            .child(content)
            .into_any_element()
    }

    fn set_sort_order(&mut self, order: FileSortOrder, cx: &mut Context<Self>) {
        if self.sort_order == order {
            return;
        }
        self.sort_order = order;
        self.file_tree.resort(self.sort_order);
        cx.notify();
    }

    fn toggle_collapse_or_expand_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.file_tree.has_expanded() {
            self.file_tree.collapse_all();
        } else if let Some(vault_id) = self.vault.as_ref().map(|v| v.vault_id) {
            let to_load = self
                .file_tree
                .begin_expand_all(MAX_EXPAND_ALL_DIRS, MAX_TREE_DEPTH);
            for dir in to_load {
                self.load_directory_listing(vault_id, dir, window, cx);
            }
            self.file_tree.settle_expand_all_if_idle();
        }
        cx.notify();
    }

    pub(crate) fn run_sidebar_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.latest_sidebar_filter_seq = self.latest_sidebar_filter_seq.saturating_add(1);
        let seq = self.latest_sidebar_filter_seq;
        let query = self
            .sidebar_filter_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        let Some(vault_id) = self.vault.as_ref().map(|v| v.vault_id) else {
            self.sidebar_filter_items.clear();
            self.sidebar_filter_loading = false;
            cx.notify();
            return;
        };
        if query.is_empty() {
            self.sidebar_filter_items.clear();
            self.sidebar_filter_loading = false;
            self._sidebar_filter_task = None;
            cx.notify();
            return;
        }
        self.sidebar_filter_loading = true;
        cx.notify();

        let client = self.service_client.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(SEARCH_DEBOUNCE).await;
            let res = client
                .quick_open(QuickOpenRequest {
                    vault_id,
                    query,
                    tag_filter: None,
                    limit: Some(50),
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                if seq != view.latest_sidebar_filter_seq
                    || view.vault.as_ref().map(|v| v.vault_id) != Some(vault_id)
                {
                    return;
                }
                view.sidebar_filter_loading = false;
                match res {
                    Ok(items) => view.sidebar_filter_items = items,
                    Err(err) => {
                        view.sidebar_filter_items.clear();
                        view.banner_error = Some(err);
                    }
                }
                cx.notify();
            });
        });
        self._sidebar_filter_task = Some(task);
    }

    pub(crate) fn load_vault_tags(
        &mut self,
        vault_id: VaultId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let client = self.service_client.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            if let Ok(tags) = client.list_tags(vault_id).await {
                let _ = this.update(cx, |view, cx| {
                    if view.vault.as_ref().is_some_and(|v| v.vault_id == vault_id) {
                        view.vault_tags = tags;
                        cx.notify();
                    }
                });
            }
        });
        self._tags_task = Some(task);
    }

    pub(crate) fn refresh_active_note_metadata(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = &self.session else {
            self.note_metadata = None;
            self.memory_gov.clear();
            return;
        };
        let vault_id = session.vault_id;
        let source_id = session.source_id;
        self.refresh_active_memory_detail(vault_id, source_id, window, cx);
        self.latest_metadata_seq = self.latest_metadata_seq.saturating_add(1);
        let seq = self.latest_metadata_seq;
        let client = self.service_client.clone();

        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client.get_note_metadata(vault_id, source_id).await;
            let _ = this.update(cx, |view, cx| {
                if seq != view.latest_metadata_seq {
                    return;
                }
                if view
                    .session
                    .as_ref()
                    .is_some_and(|s| s.source_id == source_id)
                {
                    view.note_metadata = res.ok();
                }
                cx.notify();
            });
        });
        self._metadata_task = Some(task);
    }

    pub(crate) fn active_path(&self) -> Option<&str> {
        self.session
            .as_ref()
            .map(|s| s.relative_path.as_str())
            .or_else(|| {
                self.canvas_session
                    .as_ref()
                    .map(|c| c.relative_path.as_str())
            })
            .or_else(|| {
                self.file_preview
                    .as_ref()
                    .map(|f| f.preview.relative_path.as_str())
            })
    }

    pub(crate) fn request_open_path(
        &mut self,
        relative_path: String,
        target_line: Option<u32>,
        record_history: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A pinned active tab stays locked on its own file; clicking another note opens or
        // switches in an unpinned tab instead of overwriting the pinned tab.
        match self.tabs.plan_default_navigation(&relative_path) {
            DefaultNavPlan::ReuseActive => {}
            DefaultNavPlan::SwitchExisting(existing) => {
                self.request_switch_tab(existing, window, cx);
                if let Some(line) = target_line
                    && self.tabs.active_id() == Some(existing)
                    && self.session.is_some()
                {
                    self.jump_editor_to_line(line, window, cx);
                }
                return;
            }
            DefaultNavPlan::OpenNewTab => {
                self.request_open_path_in_new_tab(relative_path, target_line, true, window, cx);
                return;
            }
        }
        if is_markdown_path(&relative_path) {
            self.request_open_document_at_line(
                relative_path,
                target_line,
                record_history,
                window,
                cx,
            );
            return;
        }
        if is_canvas_path(&relative_path) {
            if self
                .canvas_session
                .as_ref()
                .is_some_and(|c| c.relative_path.eq_ignore_ascii_case(&relative_path))
            {
                if self.graph_open {
                    if record_history {
                        self.history.push_visit(NavTarget::Graph);
                    }
                    self.graph_open = false;
                    self.graph.interaction.reset();
                    cx.notify();
                }
                return;
            }
            self.graph_open = false;
            self.flush_or_confirm_navigation(
                PendingNavigation::OpenCanvas {
                    relative_path,
                    record_history,
                },
                window,
                cx,
            );
            return;
        }
        if self.file_preview.as_ref().is_some_and(|fp| {
            fp.preview
                .relative_path
                .eq_ignore_ascii_case(&relative_path)
        }) {
            if self.graph_open {
                if record_history {
                    self.history.push_visit(NavTarget::Graph);
                }
                self.graph_open = false;
                self.graph.interaction.reset();
                cx.notify();
            }
            return;
        }
        self.graph_open = false;
        self.flush_or_confirm_navigation(
            PendingNavigation::OpenFilePreview {
                relative_path,
                record_history,
            },
            window,
            cx,
        );
    }

    pub(crate) fn open_path_now(
        &mut self,
        relative_path: String,
        target_line: Option<u32>,
        record_history: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if is_markdown_path(&relative_path) {
            self.open_document_now(relative_path, target_line, record_history, window, cx);
        } else if is_canvas_path(&relative_path) {
            self.open_canvas_now(relative_path, record_history, window, cx);
        } else {
            self.open_file_preview_now(relative_path, record_history, window, cx);
        }
    }

    pub(crate) fn request_open_document_at_line(
        &mut self,
        relative_path: String,
        target_line: Option<u32>,
        record_history: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.tabs.plan_default_navigation(&relative_path) {
            DefaultNavPlan::ReuseActive => {}
            DefaultNavPlan::SwitchExisting(existing) => {
                self.request_switch_tab(existing, window, cx);
                if let Some(line) = target_line
                    && self.tabs.active_id() == Some(existing)
                    && self.session.is_some()
                {
                    self.jump_editor_to_line(line, window, cx);
                }
                return;
            }
            DefaultNavPlan::OpenNewTab => {
                self.request_open_path_in_new_tab(relative_path, target_line, true, window, cx);
                return;
            }
        }
        if let Some(session) = &self.session {
            if session.relative_path.eq_ignore_ascii_case(&relative_path) {
                if self.graph_open {
                    if record_history {
                        self.history.push_visit(NavTarget::Graph);
                    }
                    self.graph_open = false;
                    self.graph.interaction.reset();
                }
                if let Some(line) = target_line {
                    self.jump_editor_to_line(line, window, cx);
                }
                cx.notify();
                return;
            }
            if session.dirty || matches!(session.save_state, SaveState::Saving) {
                self.graph_open = false;
                self.flush_or_confirm_navigation(
                    PendingNavigation::OpenDocument {
                        relative_path,
                        target_line,
                        record_history,
                    },
                    window,
                    cx,
                );
                return;
            }
        }
        if self
            .canvas_session
            .as_ref()
            .is_some_and(|c| c.dirty || matches!(c.save_state, SaveState::Saving))
        {
            self.graph_open = false;
            self.flush_or_confirm_navigation(
                PendingNavigation::OpenDocument {
                    relative_path,
                    target_line,
                    record_history,
                },
                window,
                cx,
            );
            return;
        }
        self.open_document_now(relative_path, target_line, record_history, window, cx);
    }

    pub(crate) fn open_document_now(
        &mut self,
        relative_path: String,
        target_line: Option<u32>,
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
        self.graph_open = false;
        self.graph.interaction.reset();
        let tab_id = self
            .tabs
            .ensure_active_tab(self.view_mode, self.mermaid_preview_mode);
        if let Some(tab) = self.tabs.get_mut(tab_id)
            && tab.target.is_empty()
        {
            tab.target = TabTarget::Note {
                relative_path: relative_path.clone(),
            };
        }

        self.latest_open_seq = self.latest_open_seq.saturating_add(1);
        let seq = self.latest_open_seq;
        self.pending_navigation = None;
        self.banner_error = None;
        self.info_notice = None;
        self.stale_locate_notice = None;
        self.note_metadata = None;
        self.preview_loading = false;
        self._auto_save_task = None;
        self._recovery_task = None;

        let client = self.service_client.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client.open_document(vault_id, relative_path).await;
            let _ = this.update_in(cx, |view, window, cx| {
                if seq != view.latest_open_seq {
                    return;
                }
                match res {
                    Ok(doc) => {
                        let text = doc.content.clone();
                        let source_id = doc.source_id;
                        let revision = doc.revision.clone();
                        let buf_rev = view
                            .editor
                            .open_document(source_id, revision, &text, window, cx);
                        view.canvas_session = None;
                        view.canvas_ui.dismiss_all();
                        view.file_preview = None;
                        view.reset_outline_for_document_switch(window, cx);
                        let mut session = EditorSession::from_opened(doc);
                        session.buffer_revision = buf_rev;
                        view.sync_active_tab_document(&session);
                        view.session = Some(session);
                        if let Some(line) = target_line {
                            view.jump_editor_to_line(line, window, cx);
                        }
                        view.refresh_active_note_metadata(window, cx);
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

    pub(crate) fn open_file_preview_now(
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
        self.graph_open = false;
        self.graph.interaction.reset();
        let tab_id = self
            .tabs
            .ensure_active_tab(self.view_mode, self.mermaid_preview_mode);
        if let Some(tab) = self.tabs.get_mut(tab_id)
            && tab.target.is_empty()
        {
            tab.target = TabTarget::FilePreview {
                relative_path: relative_path.clone(),
            };
        }

        self.latest_open_seq = self.latest_open_seq.saturating_add(1);
        let seq = self.latest_open_seq;
        self.pending_navigation = None;
        self.banner_error = None;
        self.info_notice = None;
        self.stale_locate_notice = None;
        self.note_metadata = None;
        self._auto_save_task = None;
        self._recovery_task = None;
        self.preview_loading = true;
        cx.notify();

        let client = self.service_client.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client.open_file_preview(vault_id, relative_path).await;
            let _ = this.update_in(cx, |view, window, cx| {
                if seq != view.latest_open_seq {
                    return;
                }
                view.preview_loading = false;
                match res {
                    Ok(preview) => {
                        let preview_rel = preview.relative_path.clone();
                        view.session = None;
                        view.canvas_session = None;
                        view.canvas_ui.dismiss_all();
                        view.file_preview = Some(FilePreviewSession::from_opened(preview));
                        view.sync_active_tab_file_preview(&preview_rel);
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

    pub(crate) fn reset_outline_for_document_switch(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.preview_scroll.reset();
        self.outline_scroll.set_offset(Point::default());
        self.outline_scroll_to_active_pending.set(false);
        self.outline_collapsed.clear();
        self.outline_search_open = false;
        self.outline_filter_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
        });
    }

    pub(crate) fn toggle_outline_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.outline_search_open = !self.outline_search_open;
        if self.outline_search_open {
            self.outline_filter_input.update(cx, |input, cx| {
                input.focus(window, cx);
            });
        } else {
            self.outline_filter_input.update(cx, |input, cx| {
                input.set_value("", window, cx);
            });
            self.restore_focus(window, cx);
        }
        cx.notify();
    }

    pub(crate) fn locate_active_outline_heading(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let headings = self
            .current_parsed_markdown(cx)
            .map(|parsed| parsed.headings.clone())
            .unwrap_or_default();
        let Some(active_idx) = self.current_active_outline_heading(&headings, cx) else {
            return;
        };
        let tree = build_outline_tree(&headings);
        for ancestor in ancestor_indices_of(&tree, active_idx) {
            self.outline_collapsed.remove(&ancestor);
        }
        if !self.outline_filter_input.read(cx).value().trim().is_empty() {
            self.outline_filter_input.update(cx, |input, cx| {
                input.set_value("", window, cx);
            });
        }
        self.outline_scroll_to_active_pending.set(true);
        if let Some(heading) = headings.get(active_idx) {
            self.jump_to_outline_heading(active_idx, heading.range.start_line, window, cx);
        } else {
            cx.notify();
        }
    }

    pub(crate) fn jump_to_outline_heading(
        &mut self,
        heading_index: usize,
        line_1based: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let had_inline_edit = self.inline_edit.is_some();
        self.dismiss_inline_block_edit();
        let line = line_1based.max(1);
        match self.view_mode {
            ViewMode::Preview => {
                self.preview_scroll
                    .scroll_to_heading(heading_index, had_inline_edit);
            }
            ViewMode::Split => {
                self.editor.jump_to_line(line, window, cx);
                self.preview_scroll
                    .scroll_to_heading(heading_index, had_inline_edit);
            }
            ViewMode::Source => {
                self.editor.jump_to_line(line, window, cx);
            }
        }
        cx.notify();
    }

    pub(crate) fn jump_editor_to_line(
        &mut self,
        line_1based: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let had_inline_edit = self.inline_edit.is_some();
        self.dismiss_inline_block_edit();
        let line = line_1based.max(1);
        match self.view_mode {
            ViewMode::Preview => {
                self.preview_scroll.scroll_to_line(line, had_inline_edit);
            }
            ViewMode::Split => {
                self.editor.jump_to_line(line, window, cx);
                self.preview_scroll.scroll_to_line(line, had_inline_edit);
            }
            ViewMode::Source => {
                self.editor.jump_to_line(line, window, cx);
            }
        }
        cx.notify();
    }

    fn current_nav_target(&self) -> Option<NavTarget> {
        if self.graph_open {
            Some(NavTarget::Graph)
        } else {
            self.active_path().map(|p| NavTarget::Note(p.to_string()))
        }
    }

    fn navigate_to_history_target(
        &mut self,
        target: NavTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match target {
            NavTarget::Graph => {
                self.open_graph_view(false, window, cx);
            }
            NavTarget::Note(path) => {
                let already_open = self
                    .active_path()
                    .is_some_and(|p| p.eq_ignore_ascii_case(&path));
                if already_open {
                    self.graph_open = false;
                    self.graph.interaction.reset();
                    cx.notify();
                } else {
                    self.open_path_now(path, None, false, window, cx);
                }
            }
        }
    }

    pub(crate) fn navigate_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.graph_open
            && self
                .session
                .as_ref()
                .is_some_and(EditorSession::needs_flush)
        {
            self.flush_or_confirm_navigation(PendingNavigation::HistoryBack, window, cx);
            return;
        }
        let cur = self.current_nav_target();
        if let Some(target) = self.history.go_back(cur) {
            self.navigate_to_history_target(target, window, cx);
        }
    }

    pub(crate) fn navigate_forward(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.graph_open
            && self
                .session
                .as_ref()
                .is_some_and(EditorSession::needs_flush)
        {
            self.flush_or_confirm_navigation(PendingNavigation::HistoryForward, window, cx);
            return;
        }
        let cur = self.current_nav_target();
        if let Some(target) = self.history.go_forward(cur) {
            self.navigate_to_history_target(target, window, cx);
        }
    }

    pub(crate) fn open_quick_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.active_overlay, Some(ActiveOverlay::QuickOpen)) {
            self.close_active_overlay(window, cx);
            return;
        }
        if self.vault.is_none() {
            self.info_notice = Some("请先打开一个本地 Markdown 目录，再使用快速打开".to_string());
            cx.notify();
            return;
        }
        self.dismiss_inline_block_edit();
        self.quick_open_selected = 0;
        self.active_overlay = Some(ActiveOverlay::QuickOpen);
        self.quick_open_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
        self.run_quick_open(window, cx);
        cx.notify();
    }

    fn run_quick_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(vault_id) = self.vault.as_ref().map(|v| v.vault_id) else {
            return;
        };
        let query = self.quick_open_input.read(cx).value().to_string();
        self.latest_quick_open_seq = self.latest_quick_open_seq.saturating_add(1);
        let seq = self.latest_quick_open_seq;
        self.quick_open_loading = true;
        let client = self.service_client.clone();

        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client
                .quick_open(QuickOpenRequest {
                    vault_id,
                    query,
                    tag_filter: None,
                    limit: Some(30),
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                if seq != view.latest_quick_open_seq {
                    return;
                }
                view.quick_open_loading = false;
                match res {
                    Ok(items) => {
                        view.quick_open_items = items;
                        view.quick_open_selected = 0;
                    }
                    Err(err) => view.banner_error = Some(err),
                }
                cx.notify();
            });
        });
        self._quick_open_task = Some(task);
    }

    pub(crate) fn open_global_search(
        &mut self,
        tag_filter: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if tag_filter.is_none() && matches!(self.active_overlay, Some(ActiveOverlay::GlobalSearch))
        {
            self.close_active_overlay(window, cx);
            return;
        }
        if self.vault.is_none() {
            self.info_notice = Some("请先打开一个本地 Markdown 目录，再执行全库搜索".to_string());
            cx.notify();
            return;
        }
        self.dismiss_inline_block_edit();
        self.search_tag_filter = tag_filter;
        self.search_selected = 0;
        self.active_overlay = Some(ActiveOverlay::GlobalSearch);
        self.search_input.update(cx, |input, cx| {
            input.focus(window, cx);
        });
        self.run_global_search(None, window, cx);
        cx.notify();
    }

    pub(crate) fn open_search_with_tag(
        &mut self,
        tag: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.search_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
        });
        self.open_global_search(Some(tag), window, cx);
    }

    fn schedule_global_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let task = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(SEARCH_DEBOUNCE).await;
            let _ = this.update_in(cx, |view, window, cx| {
                if matches!(view.active_overlay, Some(ActiveOverlay::GlobalSearch)) {
                    view.run_global_search(None, window, cx);
                }
            });
        });
        self._search_task = Some(task);
    }

    pub(crate) fn run_global_search(
        &mut self,
        cursor: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(vault_id) = self.vault.as_ref().map(|v| v.vault_id) else {
            return;
        };
        let query = self.search_input.read(cx).value().to_string();
        let tag_filter = self.search_tag_filter.clone();
        let query_for_state = query.clone();
        let tag_for_state = tag_filter.clone();
        let is_append = cursor.is_some();

        self.latest_search_seq = self.latest_search_seq.saturating_add(1);
        let seq = self.latest_search_seq;
        self.search_loading = true;
        cx.notify();

        let client = self.service_client.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client
                .search_notes(SearchNotesRequest {
                    vault_id,
                    query,
                    tag_filter,
                    limit: Some(20),
                    cursor,
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                if seq != view.latest_search_seq {
                    return;
                }
                view.search_loading = false;
                match res {
                    Ok(resp) => {
                        view.search_last_query = query_for_state;
                        view.search_last_tag_filter = tag_for_state;
                        view.search_total_hits = resp.total_hits;
                        view.search_next_cursor = resp.next_cursor;
                        view.search_generation = Some(resp.index_generation);
                        view.search_freshness = Some(resp.freshness);
                        if is_append {
                            view.search_hits.extend(resp.hits);
                        } else {
                            view.search_hits = resp.hits;
                            view.search_selected = 0;
                        }
                    }
                    Err(err) => {
                        view.banner_error = Some(err);
                    }
                }
                cx.notify();
            });
        });
        self._search_task = Some(task);
    }

    fn open_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.active_overlay, Some(ActiveOverlay::CommandPalette)) {
            self.close_active_overlay(window, cx);
            return;
        }
        self.dismiss_inline_block_edit();
        self.command_selected = 0;
        self.active_overlay = Some(ActiveOverlay::CommandPalette);
        self.command_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    pub(crate) fn activate_link(
        &mut self,
        kind: LinkKind,
        raw_target: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = &self.session else {
            return;
        };
        let vault_id = session.vault_id;
        let from_relative_path = session.relative_path.clone();
        let client = self.service_client.clone();
        let req = ResolveLinkRequest {
            vault_id,
            from_relative_path,
            kind,
            raw_target: raw_target.clone(),
        };

        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client.resolve_link(req).await;
            let _ = this.update_in(cx, |view, window, cx| {
                match res {
                    Ok(resolved) => match resolved.status {
                        LinkResolutionStatus::External => {
                            cx.open_url(&raw_target);
                        }
                        LinkResolutionStatus::Resolved => {
                            if let Some(target) = resolved.resolved {
                                if target.source_id.is_some()
                                    || target.relative_path.to_ascii_lowercase().ends_with(".md")
                                    || target
                                        .relative_path
                                        .to_ascii_lowercase()
                                        .ends_with(".markdown")
                                {
                                    view.request_open_document_at_line(
                                        target.relative_path,
                                        target.heading_line,
                                        true,
                                        window,
                                        cx,
                                    );
                                    if target.heading_matched == Some(false) {
                                        view.info_notice = Some(
                                            "目标笔记已打开，但指定标题锚点在当前版本中未找到"
                                                .to_string(),
                                        );
                                    }
                                } else {
                                    view.request_open_path(
                                        target.relative_path,
                                        None,
                                        true,
                                        window,
                                        cx,
                                    );
                                }
                            }
                        }
                        LinkResolutionStatus::Ambiguous => {
                            view.active_overlay = Some(ActiveOverlay::AmbiguousLink {
                                raw_target,
                                candidates: resolved.candidates,
                            });
                            window.focus(&view.focus_handle, cx);
                        }
                        LinkResolutionStatus::Unresolved => {
                            let clean = resolved.link.target_path.trim().replace('\\', "/");
                            let suggested = if clean.is_empty() {
                                "未命名笔记.md".to_string()
                            } else if clean.to_ascii_lowercase().ends_with(".md")
                                || clean.to_ascii_lowercase().ends_with(".markdown")
                            {
                                clean
                            } else {
                                format!("{clean}.md")
                            };
                            view.active_overlay = Some(ActiveOverlay::UnresolvedLink {
                                raw_target,
                                suggested_path: suggested,
                            });
                            window.focus(&view.focus_handle, cx);
                        }
                        LinkResolutionStatus::Blocked => {
                            view.banner_error = Some(CoreError::new(
                                weftleaf_core::ErrorCode::PermissionDenied,
                                resolved
                                    .reason
                                    .unwrap_or_else(|| "链接目标越出已授权笔记库范围".to_string()),
                            ));
                        }
                    },
                    Err(err) => {
                        view.banner_error = Some(err);
                    }
                }
                cx.notify();
            });
        });
        self._link_task = Some(task);
    }

    pub(crate) fn verify_and_open_indexed_location(
        &mut self,
        source_id: SourceId,
        expected_revision: SourceRevision,
        range: SourceRange,
        expected_heading: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(vault_id) = self.vault.as_ref().map(|v| v.vault_id) else {
            return;
        };
        let client = self.service_client.clone();
        let req = LocateSourceRequest {
            vault_id,
            source_id,
            expected_revision,
            range,
            expected_heading,
        };

        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client.locate_source(req).await;
            let _ = this.update_in(cx, |view, window, cx| {
                match res {
                    Ok(LocateSourceResponse::Current {
                        relative_path,
                        range,
                        ..
                    }) => {
                        view.stale_locate_notice = None;
                        view.request_open_document_at_line(
                            relative_path,
                            Some(range.start_line),
                            true,
                            window,
                            cx,
                        );
                    }
                    Ok(LocateSourceResponse::StaleRevision {
                        relative_path,
                        expected_revision,
                        current_revision,
                        deleted,
                        relocated_range,
                        reason,
                        ..
                    }) => {
                        view.stale_locate_notice = Some(StaleLocateNotice {
                            relative_path,
                            expected_revision,
                            current_revision,
                            deleted,
                            relocated_line: relocated_range.map(|r| r.start_line),
                            reason,
                        });
                    }
                    Err(err) => {
                        view.banner_error = Some(err);
                    }
                }
                cx.notify();
            });
        });
        self._locate_task = Some(task);
    }

    pub(crate) fn create_and_open_note_at_path(
        &mut self,
        relative_path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.create_and_open_note_impl(relative_path, false, window, cx);
    }

    pub(crate) fn create_untitled_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.vault.is_none() {
            self.info_notice = Some("请先打开一个本地 Markdown 目录，再新建笔记".to_string());
            cx.notify();
            return;
        }
        self.flush_active_document_if_dirty(window, cx);
        let is_memory_vault = self
            .vault
            .as_ref()
            .is_some_and(|v| v.kind == VaultKind::Memory);
        let relative_path = if is_memory_vault {
            let slug = generate_memory_slug("新记忆条目");
            if self.current_dir.is_empty() {
                slug
            } else {
                format!("{}/{slug}", self.current_dir)
            }
        } else if self.current_dir.is_empty() {
            "未命名.md".to_string()
        } else {
            format!("{}/未命名.md", self.current_dir)
        };
        self.banner_error = None;
        self.info_notice = None;
        self.create_and_open_note_impl(relative_path, true, window, cx);
    }

    fn create_and_open_note_impl(
        &mut self,
        relative_path: String,
        auto_rename_on_conflict: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(vault_id) = self.vault.as_ref().map(|v| v.vault_id) else {
            return;
        };
        let stem = relative_path
            .rsplit('/')
            .next()
            .unwrap_or(&relative_path)
            .trim_end_matches(".md")
            .trim_end_matches(".markdown");
        let is_memory_vault = self
            .vault
            .as_ref()
            .is_some_and(|v| v.kind == VaultKind::Memory);
        let initial_content = if is_memory_vault {
            render_memory_markdown(
                "新记忆条目",
                "一句话说明这条记忆何时生效",
                "记录事实、原因及后续应用方式。\n",
            )
        } else {
            format!("# {stem}\n\n")
        };
        let client = self.service_client.clone();

        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client
                .create_document(CreateDocumentRequest {
                    vault_id,
                    relative_path: relative_path.clone(),
                    content: initial_content,
                    operation_id: OperationId::new(),
                    auto_rename_on_conflict,
                })
                .await;
            let _ = this.update_in(cx, |view, window, cx| {
                match res {
                    Ok(doc) => {
                        if view.vault.as_ref().map(|v| v.vault_id) != Some(vault_id) {
                            return;
                        }
                        if view
                            .session
                            .as_ref()
                            .is_some_and(EditorSession::needs_flush)
                        {
                            view.reveal_in_tree(&doc.relative_path, true, window, cx);
                            view.request_open_path(doc.relative_path, None, true, window, cx);
                            return;
                        }
                        let text = doc.content.clone();
                        let source_id = doc.source_id;
                        let revision = doc.revision.clone();
                        let created_path = doc.relative_path.clone();
                        if view.tabs.active().is_some_and(|t| t.pinned) {
                            view.stash_active_tab();
                            view.tabs.open_new_tab(
                                TabTarget::Note {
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
                        view.canvas_session = None;
                        view.canvas_ui.dismiss_all();
                        view.reset_outline_for_document_switch(window, cx);
                        view.file_preview = None;
                        view.preview_loading = false;
                        let buf_rev = view
                            .editor
                            .open_document(source_id, revision, &text, window, cx);
                        view.editor.focus(window, cx);
                        let mut session = EditorSession::from_opened(doc);
                        session.buffer_revision = buf_rev;
                        view.sync_active_tab_document(&session);
                        view.session = Some(session);
                        view.reveal_in_tree(&created_path, true, window, cx);
                        view.refresh_index_status(window, cx);
                    }
                    Err(err) => {
                        if err.code == weftleaf_core::ErrorCode::TransportDisconnected {
                            view.refresh_browsed_directory(
                                vault_id,
                                parent_dir(&relative_path),
                                window,
                                cx,
                            );
                        }
                        view.banner_error = Some(err);
                    }
                }
                cx.notify();
            });
        });
        self._doc_task = Some(task);
    }

    fn can_auto_save_active_session(&self, cx: &gpui_kit::App) -> bool {
        !self.is_any_editor_composing(cx)
            && self
                .session
                .as_ref()
                .is_some_and(EditorSession::can_auto_save)
    }

    pub(crate) fn flush_active_document_if_dirty(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_dirty = self
            .session
            .as_ref()
            .is_some_and(|s| s.dirty && !matches!(s.save_state, SaveState::Saving));
        if is_dirty && self.can_auto_save_active_session(cx) {
            self.save_active_document(false, window, cx);
        }
    }

    pub(crate) fn flush_or_confirm_navigation(
        &mut self,
        nav: PendingNavigation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.prepare_exit_update(&nav, window, cx) {
            return;
        }
        let note_needs_flush = self
            .session
            .as_ref()
            .is_some_and(EditorSession::needs_flush);
        let canvas_needs_flush = self
            .canvas_session
            .as_ref()
            .is_some_and(|c| c.dirty || matches!(c.save_state, SaveState::Saving));
        if !note_needs_flush && !canvas_needs_flush {
            self.execute_pending_navigation(nav, window, cx);
            return;
        }
        self.pending_navigation = Some(nav);
        if note_needs_flush {
            if self.can_auto_save_active_session(cx) {
                self.save_active_document(true, window, cx);
            } else {
                cx.notify();
            }
        } else if self.can_auto_save_active_canvas(cx) {
            self.save_active_canvas(true, window, cx);
        } else {
            cx.notify();
        }
    }

    fn handle_window_should_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let note_needs_flush = self
            .session
            .as_ref()
            .is_some_and(EditorSession::needs_flush);
        let canvas_needs_flush = self
            .canvas_session
            .as_ref()
            .is_some_and(|c| c.dirty || matches!(c.save_state, SaveState::Saving));
        if note_needs_flush || canvas_needs_flush {
            self.flush_or_confirm_navigation(PendingNavigation::CloseWindow, window, cx);
            return false;
        }
        self.prepare_exit_update(&PendingNavigation::CloseWindow, window, cx)
            && self.maybe_launch_exit_update_installer(cx)
    }

    fn on_editor_blur(&mut self, source_id: SourceId, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .session
            .as_ref()
            .is_none_or(|s| s.source_id != source_id)
        {
            return;
        }
        self.flush_active_document_if_dirty(window, cx);
    }

    fn on_editor_text_changed(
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
        self.sync_or_dismiss_inline_edit_after_main_change(cx);
        let new_rev = self.editor.bump_revision(source_id);
        let is_composing = self.is_any_editor_composing(cx);

        if let Some(session) = self.session.as_mut() {
            session.buffer_revision = new_rev;
            session.dirty = true;
            if !matches!(
                session.save_state,
                SaveState::Conflict { .. } | SaveState::Saving
            ) {
                session.save_state = SaveState::Unsaved;
            }
        }

        if !is_composing {
            if self.user_config.recovery_drafts_enabled
                && self
                    .session
                    .as_ref()
                    .is_some_and(|s| s.external_notice.is_some())
            {
                self.schedule_recovery_draft(new_rev, window, cx);
            } else {
                self.schedule_auto_save(new_rev, window, cx);
            }
        }
        cx.notify();
    }

    fn schedule_auto_save(
        &mut self,
        target_buffer_rev: weftleaf_core::BufferRevision,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = &self.session else {
            return;
        };
        if !session.dirty
            || session.is_readonly()
            || session.external_notice.is_some()
            || matches!(
                session.save_state,
                SaveState::Saving
                    | SaveState::Conflict { .. }
                    | SaveState::CommittedWithConflict { .. }
            )
        {
            return;
        }
        let expected_source = session.source_id;
        let delay = Duration::from_millis(self.user_config.auto_save_delay_ms);

        let task = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(delay).await;

            let _ = this.update_in(cx, |view, window, cx| {
                if view.is_any_editor_composing(cx) {
                    return;
                }
                let should_save = view.session.as_ref().is_some_and(|session| {
                    session.dirty
                        && !session.is_readonly()
                        && session.external_notice.is_none()
                        && session.source_id == expected_source
                        && session.buffer_revision == target_buffer_rev
                        && !matches!(
                            session.save_state,
                            SaveState::Saving
                                | SaveState::Conflict { .. }
                                | SaveState::CommittedWithConflict { .. }
                        )
                });
                if should_save {
                    view.save_active_document(false, window, cx);
                }
            });
        });
        self._auto_save_task = Some(task);
    }

    pub(crate) fn dismiss_recoveries(
        &mut self,
        recovery_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(session) = self.session.as_mut() {
            let matches_current = recovery_id.as_deref().is_none_or(|id| {
                session
                    .pending_recovery
                    .as_ref()
                    .is_some_and(|rec| rec.recovery_id == id)
            });
            if matches_current {
                session.pending_recovery = None;
            }
        }
        if recovery_id.is_none() {
            self.unresolved_recoveries = 0;
        } else {
            self.unresolved_recoveries = self.unresolved_recoveries.saturating_sub(1);
        }
        cx.notify();

        let Some(vault_id) = self.vault.as_ref().map(|v| v.vault_id) else {
            return;
        };
        let client = self.service_client.clone();
        let task = cx.spawn_in(window, async move |this, cx| {
            let _ = client.resolve_recoveries(vault_id, recovery_id).await;
            let count = client.list_recoveries(vault_id).await.map(|r| r.len()).ok();
            let _ = this.update(cx, |view, cx| {
                if let Some(c) = count {
                    view.unresolved_recoveries = c;
                }
                cx.notify();
            });
        });
        self._recovery_task = Some(task);
    }

    fn schedule_recovery_draft(
        &mut self,
        target_buffer_rev: weftleaf_core::BufferRevision,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = &self.session else {
            return;
        };
        if !session.dirty || session.is_readonly() {
            return;
        }
        let expected_source = session.source_id;
        let client = self.service_client.clone();

        let task = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(RECOVERY_DEBOUNCE).await;

            let maybe_req = this
                .update(cx, |view, cx| {
                    if view.is_any_editor_composing(cx) {
                        return None;
                    }
                    let session = view.session.as_ref()?;
                    if !session.dirty
                        || session.source_id != expected_source
                        || session.buffer_revision != target_buffer_rev
                        || session.last_recovery_saved_rev == Some(target_buffer_rev)
                    {
                        return None;
                    }
                    Some(RecoveryDraftRequest {
                        vault_id: session.vault_id,
                        source_id: session.source_id,
                        relative_path: session.relative_path.clone(),
                        base_revision: session.base_revision.clone(),
                        buffer_revision: target_buffer_rev,
                        content: view.editor.current_text(cx),
                    })
                })
                .ok()
                .flatten();

            let Some(req) = maybe_req else {
                return;
            };

            if let Ok(summary) = client.save_recovery_draft(req).await {
                let _ = this.update(cx, |view, cx| {
                    if let Some(session) = view.session.as_mut()
                        && session.source_id == summary.source_id
                    {
                        session.last_recovery_saved_rev = Some(summary.buffer_revision);
                        session.pending_recovery = Some(summary);
                    }
                    cx.notify();
                });
            }
        });
        self._recovery_task = Some(task);
    }

    pub(crate) fn save_active_document(
        &mut self,
        then_continue_nav: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.session.is_none() && self.canvas_session.is_some() {
            self.save_active_canvas(then_continue_nav, window, cx);
            return;
        }
        if self.is_any_editor_composing(cx) {
            self.info_notice = Some("输入法正在组合中，请先提交候选词再保存".to_string());
            cx.notify();
            return;
        }

        let Some(session) = self.session.as_mut() else {
            return;
        };
        if session.is_readonly() {
            self.info_notice = Some(
                "当前文件处于只读保护模式；若为混合换行文件，请先在上方提示栏选择显式转换"
                    .to_string(),
            );
            cx.notify();
            return;
        }
        // Never overlap or cancel an in-flight save; doing so would drop its new_revision update
        // and cause the next save to hit a false RevisionConflict.
        if matches!(session.save_state, SaveState::Saving) {
            if then_continue_nav {
                self.save_in_flight_continue_nav = true;
            }
            return;
        }
        if !session.dirty {
            if then_continue_nav && let Some(nav) = self.pending_navigation.take() {
                self.execute_pending_navigation(nav, window, cx);
            }
            return;
        }

        let (saved_buffer_rev, req) = session.begin_save(
            || self.editor.current_text(cx),
            self.user_config.sync_filename_with_title,
        );
        let target_source = session.source_id;
        let saved_eol = req.options.line_ending_override;
        let operation_id = req.operation_id;
        let target_vault = session.vault_id;
        let client = self.service_client.clone();
        self._auto_save_task = None;
        self.banner_error = None;
        self.info_notice = None;
        cx.notify();

        let task = cx.spawn_in(window, async move |this, cx| {
            let save_res = client.save_document((*req).clone()).await;
            let rec_count = client
                .list_recoveries(target_vault)
                .await
                .map(|r| r.len())
                .ok();

            let _ = this.update_in(cx, |view, window, cx| {
                if let Some(count) = rec_count {
                    view.unresolved_recoveries = count;
                }
                let Some(session) = view.session.as_mut() else {
                    return;
                };
                if session.source_id != target_source
                    || session.pending_save_id() != Some(operation_id)
                {
                    return;
                }

                match save_res {
                    Ok(SaveDocumentOutcome::Saved {
                        new_revision,
                        new_relative_path,
                        ..
                    }) => {
                        let renamed_paths = new_relative_path.map(|new_rel| {
                            let old_rel =
                                std::mem::replace(&mut session.relative_path, new_rel.clone());
                            (old_rel, new_rel)
                        });
                        session.acknowledge_save(new_revision.clone(), saved_buffer_rev, saved_eol);
                        session.external_notice = None;
                        session.pending_recovery = None;

                        let is_clean = !session.dirty;
                        let next_rev = session.buffer_revision;
                        let want_continue_nav =
                            std::mem::take(&mut view.save_in_flight_continue_nav)
                                || then_continue_nav;

                        view.editor
                            .update_cached_revision(target_source, new_revision.clone());
                        view.tabs.sync_saved_source(
                            target_source,
                            &new_revision,
                            renamed_paths.as_ref().map(|(_, n)| n.as_str()),
                        );
                        if let Some((old_rel, new_rel)) = renamed_paths {
                            view.current_dir = parent_dir(&new_rel).to_string();
                            view.history.rename_note(&old_rel, &new_rel);
                            view.tabs.rename_note(&old_rel, &new_rel);
                            view.rename_favorite_note(&old_rel, &new_rel, cx);
                            view.reveal_in_tree(&new_rel, true, window, cx);
                        }
                        if let Some(active_session) = view.session.clone() {
                            view.sync_active_tab_document(&active_session);
                        }
                        // Refresh derived metadata, tags, and index status shortly after commit.
                        view.schedule_post_save_index_refresh(target_vault, window, cx);
                        if view
                            .vault
                            .as_ref()
                            .is_some_and(|v| v.kind == VaultKind::Memory)
                        {
                            view.refresh_active_memory_detail(
                                target_vault,
                                target_source,
                                window,
                                cx,
                            );
                        }

                        if !is_clean {
                            if want_continue_nav && !view.is_any_editor_composing(cx) {
                                view.save_active_document(want_continue_nav, window, cx);
                            } else if !view.is_any_editor_composing(cx) {
                                view.schedule_auto_save(next_rev, window, cx);
                            }
                        } else if want_continue_nav
                            && let Some(nav) = view.pending_navigation.take()
                        {
                            view.execute_pending_navigation(nav, window, cx);
                        }
                    }
                    Ok(SaveDocumentOutcome::Conflict {
                        expected_revision,
                        observed_revision,
                        recovery_ref,
                        reason,
                        ..
                    }) => {
                        session.dirty = true;
                        session.clear_pending_save();
                        session.save_state = SaveState::Conflict {
                            expected_revision,
                            observed_revision,
                            recovery_ref,
                            reason,
                        };
                        view.save_in_flight_continue_nav = false;
                    }
                    Ok(SaveDocumentOutcome::CommittedWithConflict {
                        new_revision,
                        conflicting_backup_ref,
                        ..
                    }) => {
                        session.acknowledge_save(new_revision.clone(), saved_buffer_rev, saved_eol);
                        session.save_state = SaveState::CommittedWithConflict {
                            conflicting_backup_ref,
                        };
                        view.save_in_flight_continue_nav = false;
                        view.editor
                            .update_cached_revision(target_source, new_revision);
                        view.schedule_post_save_index_refresh(target_vault, window, cx);
                    }
                    Err(err) => {
                        session.dirty = true;
                        if matches!(
                            err.code,
                            weftleaf_core::ErrorCode::UnsupportedEncoding
                                | weftleaf_core::ErrorCode::TooLarge
                                | weftleaf_core::ErrorCode::PermissionDenied
                        ) {
                            session.clear_pending_save();
                        }
                        session.save_state = SaveState::Error {
                            code: err.code,
                            message: err.message.clone(),
                            operation_id: err.operation_id,
                        };
                        view.save_in_flight_continue_nav = false;
                        view.banner_error = Some(err);
                    }
                }
                cx.notify();
            });
        });
        self._save_task = Some(task);
    }

    pub(crate) fn schedule_post_save_index_refresh(
        &mut self,
        vault_id: VaultId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let task = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(300))
                .await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.refresh_index_status(window, cx);
                view.load_vault_tags(vault_id, window, cx);
                view.refresh_active_note_metadata(window, cx);
            });
        });
        self._index_task = Some(task);
    }

    fn save_conflict_as_copy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = &self.session else {
            return;
        };
        let vault_id = session.vault_id;
        let original_source = session.source_id;
        let copied_revision = session.buffer_revision;
        let orig = session.relative_path.clone();
        let copy_path = build_conflict_copy_path(&orig);
        let content = self.editor.current_text(cx);
        let client = self.service_client.clone();

        let task = cx.spawn_in(window, async move |this, cx| {
            let res = client
                .create_document(CreateDocumentRequest {
                    vault_id,
                    relative_path: copy_path.clone(),
                    content,
                    operation_id: OperationId::new(),
                    auto_rename_on_conflict: true,
                })
                .await;
            let _ = this.update_in(cx, |view, window, cx| {
                match res {
                    Ok(doc) => {
                        if view.vault.as_ref().map(|v| v.vault_id) != Some(vault_id) {
                            return;
                        }
                        if !view.session.as_ref().is_some_and(|s| {
                            s.source_id == original_source && s.buffer_revision == copied_revision
                        }) {
                            view.refresh_browsed_directory(
                                vault_id,
                                parent_dir(&doc.relative_path),
                                window,
                                cx,
                            );
                            view.info_notice =
                                Some(format!("已将当时的编辑内容另存为 `{}`", doc.relative_path));
                            cx.notify();
                            return;
                        }
                        view.pending_navigation = None;
                        let text = doc.content.clone();
                        let source_id = doc.source_id;
                        let revision = doc.revision.clone();
                        let created_path = doc.relative_path.clone();
                        view.dismiss_inline_block_edit();
                        view.canvas_session = None;
                        view.canvas_ui.dismiss_all();
                        view.reset_outline_for_document_switch(window, cx);
                        view.info_notice =
                            Some(format!("已另存为独立副本：`{}`", doc.relative_path));
                        let buf_rev = view
                            .editor
                            .open_document(source_id, revision, &text, window, cx);
                        let mut session = EditorSession::from_opened(doc);
                        session.buffer_revision = buf_rev;
                        view.sync_active_tab_document(&session);
                        view.session = Some(session);
                        view.reveal_in_tree(&created_path, true, window, cx);
                        view.refresh_active_note_metadata(window, cx);
                    }
                    Err(err) => {
                        if err.code == weftleaf_core::ErrorCode::TransportDisconnected {
                            view.refresh_browsed_directory(
                                vault_id,
                                parent_dir(&copy_path),
                                window,
                                cx,
                            );
                        }
                        view.banner_error = Some(err);
                    }
                }
                cx.notify();
            });
        });
        self._save_task = Some(task);
    }

    fn reload_active_document_discarding_changes(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(rel_path) = self.session.as_ref().map(|s| s.relative_path.clone()) else {
            return;
        };
        self.open_document_now(rel_path, None, false, window, cx);
    }

    pub(crate) fn check_active_document_external_state(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = &self.session else {
            return;
        };
        if matches!(session.save_state, SaveState::Saving) {
            return;
        }
        let vault_id = session.vault_id;
        let source_id = session.source_id;
        let rel_path = session.relative_path.clone();
        let known_rev = session.base_revision.clone();
        let client = self.service_client.clone();

        let task = cx.spawn_in(window, async move |this, cx| {
            let Ok(ext_state) = client
                .check_document_state(vault_id, source_id, known_rev.clone())
                .await
            else {
                return;
            };

            match ext_state {
                DocumentExternalState::Unchanged { .. } => {}
                DocumentExternalState::ModifiedExternally {
                    observed_revision, ..
                } => {
                    let is_dirty = this
                        .update(cx, |view, _| {
                            view.session
                                .as_ref()
                                .filter(|s| {
                                    s.source_id == source_id
                                        && s.base_revision == known_rev
                                        && s.base_revision != observed_revision
                                        && !matches!(s.save_state, SaveState::Saving)
                                })
                                .map(|s| s.dirty)
                        })
                        .ok()
                        .flatten();

                    match is_dirty {
                        Some(false) => {
                            if let Ok(reloaded) = client.open_document(vault_id, rel_path).await {
                                let _ = this.update_in(cx, |view, window, cx| {
                                    if let Some(current) = &view.session
                                        && current.source_id == source_id
                                        && current.base_revision == known_rev
                                        && !current.dirty
                                        && !matches!(current.save_state, SaveState::Saving)
                                    {
                                        let text = reloaded.content.clone();
                                        let new_rev = reloaded.revision.clone();
                                        view.dismiss_inline_block_edit();
                                        let reloaded_session = EditorSession::from_opened(reloaded);
                                        view.sync_active_tab_document(&reloaded_session);
                                        view.tabs.sync_saved_source(source_id, &new_rev, None);
                                        view.session = Some(reloaded_session);
                                        view.editor.reload_preserving_cursor(
                                            source_id, new_rev, &text, window, cx,
                                        );
                                        view.info_notice = Some(
                                            "检测到外部修改（当前无未保存改动），已自动重新载入最新版本"
                                                .to_string(),
                                        );
                                        view.refresh_active_note_metadata(window, cx);
                                        cx.notify();
                                    }
                                });
                            }
                        }
                        Some(true) => {
                            let _ = this.update_in(cx, |view, window, cx| {
                                if let Some(session) = view.session.as_mut()
                                    && session.source_id == source_id
                                    && session.base_revision == known_rev
                                    && session.base_revision != observed_revision
                                    && !matches!(session.save_state, SaveState::Saving)
                                {
                                    session.external_notice = Some(
                                        ExternalChangeNotice::ModifiedExternally {
                                            observed_revision,
                                        },
                                    );
                                    if session.dirty && view.user_config.recovery_drafts_enabled {
                                        let rev = session.buffer_revision;
                                        view.schedule_recovery_draft(rev, window, cx);
                                    }
                                    cx.notify();
                                }
                            });
                        }
                        None => {}
                    }
                }
                DocumentExternalState::DeletedExternally => {
                    let _ = this.update_in(cx, |view, window, cx| {
                        if let Some(session) = view.session.as_mut()
                            && session.source_id == source_id
                        {
                            session.external_notice = Some(ExternalChangeNotice::DeletedExternally);
                            let rev = session.buffer_revision;
                            if session.dirty && view.user_config.recovery_drafts_enabled {
                                view.schedule_recovery_draft(rev, window, cx);
                            }
                            cx.notify();
                        }
                    });
                }
            }
        });
        self._external_check_task = Some(task);
    }

    pub(crate) fn execute_pending_navigation(
        &mut self,
        nav: PendingNavigation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match nav {
            PendingNavigation::OpenDocument {
                relative_path,
                target_line,
                record_history,
            } => self.open_document_now(relative_path, target_line, record_history, window, cx),
            PendingNavigation::OpenCanvas {
                relative_path,
                record_history,
            } => self.open_canvas_now(relative_path, record_history, window, cx),
            PendingNavigation::OpenFilePreview {
                relative_path,
                record_history,
            } => self.open_file_preview_now(relative_path, record_history, window, cx),
            PendingNavigation::OpenPathInNewTab {
                relative_path,
                target_line,
            } => self.open_path_in_new_tab_now(relative_path, target_line, window, cx),
            PendingNavigation::SwitchTab(tab_id) => self.switch_to_tab_now(tab_id, window, cx),
            PendingNavigation::NewEmptyTab => self.new_empty_tab_now(window, cx),
            PendingNavigation::CloseTab(tab_id) => self.close_tab_now(tab_id, window, cx),
            PendingNavigation::CloseOtherTabs(keep_id) => {
                self.close_other_tabs_now(keep_id, window, cx)
            }
            PendingNavigation::CloseTabsToRight(anchor_id) => {
                self.close_tabs_to_right_now(anchor_id, window, cx)
            }
            PendingNavigation::CloseAllTabs => self.close_all_tabs_now(window, cx),
            PendingNavigation::CloseWindow | PendingNavigation::RestartAndInstall => {
                self.pending_update_relaunch = matches!(nav, PendingNavigation::RestartAndInstall);
                if self.maybe_launch_exit_update_installer(cx) {
                    window.remove_window();
                }
            }
            PendingNavigation::FullQuit => self.finish_full_quit_now(window, cx),
            PendingNavigation::OpenGraph => self.open_graph_view(true, window, cx),
            PendingNavigation::OpenVault(path) => self.open_vault_path(path, window, cx),
            PendingNavigation::HistoryBack => {
                let cur = self.current_nav_target();
                if let Some(target) = self.history.go_back(cur) {
                    self.navigate_to_history_target(target, window, cx);
                }
            }
            PendingNavigation::HistoryForward => {
                let cur = self.current_nav_target();
                if let Some(target) = self.history.go_forward(cur) {
                    self.navigate_to_history_target(target, window, cx);
                }
            }
        }
    }

    fn enable_explicit_eol_conversion(&mut self, target: LineEnding, cx: &mut Context<Self>) {
        if let Some(session) = self.session.as_mut() {
            session.buffer_revision = self.editor.bump_revision(session.source_id);
            session.explicit_eol_override = Some(target);
            session.dirty = true;
            if !matches!(session.save_state, SaveState::Saving) {
                session.save_state = SaveState::Unsaved;
            }
            self.info_notice = Some(format!(
                "已解锁编辑：下次保存时将显式转换为 {} 换行符",
                target.label()
            ));
            cx.notify();
        }
    }

    pub(crate) fn cycle_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next = self.theme_pref.cycle_for(window.appearance());
        self.set_theme_preference(next, window, cx);
    }

    pub(crate) fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.sidebar_open = !self.sidebar_open;
        self.user_config.sidebar_open = self.sidebar_open;
        self.persist_user_config(cx);
        cx.notify();
    }

    pub(crate) fn is_inspector_visible(&self) -> bool {
        !self.graph_open && self.inspector_open && (self.session.is_some() || self.vault.is_some())
    }

    pub(crate) fn toggle_inspector(&mut self, cx: &mut Context<Self>) {
        self.inspector_open = !self.inspector_open;
        if self.inspector_open {
            // Always open on Outline by default, matching user expectation.
            self.inspector_tab = InspectorTab::Outline;
            self.inspector_search_open = false;
        }
        self.user_config.inspector_open = self.inspector_open;
        self.persist_user_config(cx);
        cx.notify();
    }

    pub(crate) fn set_inspector_tab(
        &mut self,
        tab: InspectorTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.inspector_tab != tab {
            self.inspector_tab = tab;
            self.inspector_search_open = false;
            self.inspector_scroll.set_offset(Point::default());
            self.inspector_filter_input.update(cx, |input, cx| {
                input.set_value("", window, cx);
            });
        }
        if tab == InspectorTab::Tags
            && let Some(vid) = self.vault.as_ref().map(|v| v.vault_id)
        {
            self.load_vault_tags(vid, window, cx);
        }
        cx.notify();
    }

    pub(crate) fn toggle_inspector_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.inspector_search_open = !self.inspector_search_open;
        if self.inspector_search_open {
            self.inspector_filter_input.update(cx, |input, cx| {
                input.focus(window, cx);
            });
        } else {
            self.inspector_filter_input.update(cx, |input, cx| {
                input.set_value("", window, cx);
            });
            self.restore_focus(window, cx);
        }
        cx.notify();
    }

    pub(crate) fn set_view_mode(
        &mut self,
        mode: ViewMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.graph_open {
            self.history.push_visit(NavTarget::Graph);
            self.graph_open = false;
            self.graph.interaction.reset();
        }
        self.dismiss_inline_block_edit();
        self.view_mode = mode;
        if let Some(tab) = self.tabs.active_mut() {
            tab.view_mode = mode;
        }
        self.restore_focus(window, cx);
        cx.notify();
    }

    fn render_top_bar(
        &self,
        left_sidebar_progress: f32,
        right_sidebar_progress: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = self.palette;
        let has_vault = self.vault.is_some();
        let on_favorites = self.sidebar_tab == SidebarTab::Favorites;
        let fav_count = self.current_vault_favorites().len();
        let favorites_tip = if fav_count == 0 {
            "收藏".to_string()
        } else {
            format!("收藏（{fav_count}）")
        };

        // ── Header segment above the ribbon + sidebar: toggle and sidebar tabs ──
        let left_sidebar_width = SIDEBAR_WIDTH * left_sidebar_progress;
        let left_sidebar_visible = left_sidebar_width >= 0.5;
        let header_width = RIBBON_WIDTH + left_sidebar_width;
        let header_tabs_opacity = ((left_sidebar_progress - 0.25) / 0.75).clamp(0.0, 1.0);
        let sidebar_header = div()
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .h_full()
            .w(px(header_width))
            .overflow_hidden()
            .bg(p.sidebar_bg)
            .border_r_1()
            .border_b_1()
            .border_color(p.border)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .justify_center()
                    .w(px(RIBBON_WIDTH))
                    .child(
                        ribbon_icon_button(
                            "toggle-sidebar",
                            if self.sidebar_open {
                                WeftleafIcon::PanelLeftClose
                            } else {
                                WeftleafIcon::PanelLeftOpen
                            },
                            "切换侧栏 (Ctrl+B)",
                        )
                        .on_click(cx.listener(|view, _, _, cx| view.toggle_sidebar(cx))),
                    ),
            )
            .when(left_sidebar_visible, |el| {
                el.child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_none()
                        .items_center()
                        .w(px(SIDEBAR_WIDTH))
                        .h_full()
                        .opacity(header_tabs_opacity)
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(4.0))
                                .pl(px(8.0))
                                .child(
                                    toolbar_icon_button(
                                        "sb-tab-files",
                                        WeftleafIcon::Folder,
                                        "文件",
                                    )
                                    .selected(!on_favorites)
                                    .when(!on_favorites, |b| b.text_color(p.icon_active))
                                    .on_click(cx.listener(
                                        |view, _, _, cx| {
                                            view.sidebar_tab = SidebarTab::Files;
                                            cx.notify();
                                        },
                                    )),
                                )
                                .child(
                                    toolbar_icon_button(
                                        "sb-tab-search",
                                        WeftleafIcon::Search,
                                        "全库搜索 (Ctrl+Shift+F)",
                                    )
                                    .disabled(!has_vault)
                                    .on_click(cx.listener(
                                        |view, _, window, cx| {
                                            view.open_global_search(None, window, cx);
                                        },
                                    )),
                                )
                                .child(
                                    toolbar_icon_button(
                                        "sb-tab-favorites",
                                        WeftleafIcon::Bookmark,
                                        favorites_tip,
                                    )
                                    .selected(on_favorites)
                                    .when(on_favorites, |b| b.text_color(p.icon_active))
                                    .disabled(!has_vault)
                                    .on_click(cx.listener(
                                        |view, _, _, cx| {
                                            view.sidebar_tab = SidebarTab::Favorites;
                                            cx.notify();
                                        },
                                    )),
                                ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .h_full()
                                .window_control_area(WindowControlArea::Drag),
                        ),
                )
            });

        let controls_width = Self::window_controls_width(window);
        let right_sidebar_width = RIGHT_SIDEBAR_WIDTH * right_sidebar_progress;
        let inspector_header_full_width = (RIGHT_SIDEBAR_WIDTH - controls_width).max(0.0);
        let inspector_header_width = (right_sidebar_width - controls_width).max(0.0);
        let inspector_header_visible = inspector_header_width >= 0.5;
        let inspector_tabs_opacity = if inspector_header_full_width > 0.0 {
            ((inspector_header_width / inspector_header_full_width - 0.15) / 0.85).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let inspector_header = inspector_header_visible.then(|| {
            let mut tab_strip = div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(2.0))
                .pl(px(8.0))
                .opacity(inspector_tabs_opacity);

            for &tab in InspectorTab::ALL {
                let is_active = self.inspector_tab == tab;
                let tooltip = match tab {
                    InspectorTab::Backlinks => {
                        let count = self.note_metadata.as_ref().map_or(0, |m| m.backlinks.len());
                        if count > 0 {
                            format!("{}（{}）", tab.label(), count)
                        } else {
                            tab.label().to_string()
                        }
                    }
                    InspectorTab::OutgoingLinks => {
                        let count = self
                            .note_metadata
                            .as_ref()
                            .map_or(0, |m| m.outgoing_links.len());
                        if count > 0 {
                            format!("{}（{}）", tab.label(), count)
                        } else {
                            tab.label().to_string()
                        }
                    }
                    InspectorTab::Tags => {
                        if self.vault_tags.is_empty() {
                            tab.label().to_string()
                        } else {
                            format!("{}（{}）", tab.label(), self.vault_tags.len())
                        }
                    }
                    InspectorTab::Properties | InspectorTab::Outline => tab.label().to_string(),
                };

                tab_strip = tab_strip.child(
                    compact_icon_button(tab.id(), tab.icon(), tooltip)
                        .selected(is_active)
                        .when(is_active, |b| b.text_color(p.icon_active))
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.set_inspector_tab(tab, window, cx);
                        })),
                );
            }

            div()
                .flex()
                .flex_row()
                .flex_none()
                .items_center()
                .h_full()
                .w(px(inspector_header_width))
                .overflow_hidden()
                .bg(p.sidebar_bg)
                .border_l_1()
                .border_b_1()
                .border_color(p.border)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_none()
                        .items_center()
                        .h_full()
                        .w(px(inspector_header_full_width))
                        .child(tab_strip)
                        .child(
                            div()
                                .flex_1()
                                .h_full()
                                .window_control_area(WindowControlArea::Drag),
                        ),
                )
        });

        let controls_bg = mix(p.tab_bar_bg(), p.sidebar_bg, right_sidebar_progress);
        let window_controls_slot = (controls_width > 0.0).then(|| {
            div()
                .flex()
                .flex_row()
                .flex_none()
                .items_center()
                .h_full()
                .bg(controls_bg)
                .border_b_1()
                .border_color(p.border)
                .child(self.render_window_controls(window))
        });

        div()
            .flex()
            .flex_row()
            .items_center()
            .h(px(42.0))
            .bg(p.tab_bar_bg())
            .child(sidebar_header)
            .child(self.render_workspace_tab_bar(window, cx))
            .when_some(inspector_header, |el, header| el.child(header))
            .when_some(window_controls_slot, |el, controls| el.child(controls))
    }

    /// Leftmost vertical icon column (ribbon) with global actions.
    fn render_ribbon(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.palette;
        let has_vault = self.vault.is_some();
        // Each preference has its own glyph, so "follow system" is never
        // mistaken for an explicit light or dark choice.
        let theme_icon = match self.theme_pref {
            ThemePreference::System => WeftleafIcon::SunMoon,
            ThemePreference::Light => WeftleafIcon::Sun,
            ThemePreference::Dark => WeftleafIcon::Moon,
        };
        let current = if self.theme_pref == ThemePreference::System {
            format!(
                "跟随系统（当前{}）",
                if p.is_dark { "深色" } else { "浅色" }
            )
        } else {
            self.theme_pref.label().to_string()
        };
        let next = self.theme_pref.cycle_for(window.appearance());
        let theme_tip = format!("主题：{current} · 点击切换为{}", next.label());

        div()
            .flex()
            .flex_col()
            .flex_none()
            .items_center()
            .w(px(RIBBON_WIDTH))
            .h_full()
            .pt(px(10.0))
            .pb(px(10.0))
            .gap(px(6.0))
            .bg(p.sidebar_bg)
            .border_r_1()
            .border_color(p.border)
            .child(
                ribbon_icon_button(
                    "rb-domain-notes",
                    WeftleafIcon::BookOpen,
                    "笔记域（个人笔记）",
                )
                .selected(self.workspace_domain == WorkspaceDomain::Notes)
                .when(self.workspace_domain == WorkspaceDomain::Notes, |b| {
                    b.text_color(p.icon_active)
                })
                .on_click(cx.listener(|view, _, window, cx| {
                    view.switch_workspace_domain(WorkspaceDomain::Notes, window, cx);
                })),
            )
            .child(
                ribbon_icon_button(
                    "rb-domain-memory",
                    WeftleafIcon::Database,
                    "记忆库域（AI 记忆与开发规范）",
                )
                .selected(self.workspace_domain == WorkspaceDomain::Memory)
                .when(self.workspace_domain == WorkspaceDomain::Memory, |b| {
                    b.text_color(p.icon_active)
                })
                .on_click(cx.listener(|view, _, window, cx| {
                    view.switch_workspace_domain(WorkspaceDomain::Memory, window, cx);
                })),
            )
            .child(div().w(px(22.0)).h(px(1.0)).my(px(2.0)).bg(p.border))
            .child(
                ribbon_icon_button(
                    "rb-new-note",
                    WeftleafIcon::FilePlus,
                    if self.workspace_domain == WorkspaceDomain::Memory {
                        "新建记忆条目 (Ctrl+N)"
                    } else {
                        "新建笔记 (Ctrl+N)"
                    },
                )
                .disabled(!has_vault)
                .on_click(cx.listener(|view, _, window, cx| {
                    view.create_untitled_note(window, cx);
                })),
            )
            .child(
                ribbon_icon_button(
                    "rb-quick-open",
                    WeftleafIcon::FileSearch,
                    "快速打开 (Ctrl+P / Ctrl+K)",
                )
                .disabled(!has_vault)
                .on_click(cx.listener(|view, _, window, cx| {
                    view.open_quick_open(window, cx);
                })),
            )
            .child(
                ribbon_icon_button("toggle-graph", WeftleafIcon::GitFork, "关系图谱 (Ctrl+G)")
                    .disabled(!has_vault)
                    .selected(self.graph_open)
                    .when(self.graph_open, |b| b.text_color(p.icon_active))
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.toggle_graph_view(window, cx);
                    })),
            )
            .when(self.workspace_domain == WorkspaceDomain::Notes, |el| {
                el.child(
                    ribbon_icon_button("rb-new-canvas", WeftleafIcon::LayoutDashboard, "新建白板")
                        .disabled(!has_vault)
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.create_untitled_canvas(window, cx);
                        })),
                )
            })
            .child(
                ribbon_icon_button(
                    "cmd-palette-btn",
                    WeftleafIcon::SquareTerminal,
                    "命令面板 (Ctrl+Shift+P)",
                )
                .on_click(cx.listener(|view, _, window, cx| {
                    view.open_command_palette(window, cx);
                })),
            )
            .child(div().flex_1())
            .child(
                ribbon_icon_button("open-vault", WeftleafIcon::Folders, "管理笔记库 / 切换仓库")
                    .selected(matches!(
                        self.active_overlay,
                        Some(ActiveOverlay::VaultManager)
                    ))
                    .when(
                        matches!(self.active_overlay, Some(ActiveOverlay::VaultManager)),
                        |b| b.text_color(p.icon_active),
                    )
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.open_vault_manager(VaultManagerPage::Home, window, cx);
                    })),
            )
            .child(
                ribbon_icon_button("cycle-theme", theme_icon, theme_tip).on_click(cx.listener(
                    |view, _, window, cx| {
                        view.cycle_theme(window, cx);
                    },
                )),
            )
            .child(
                div()
                    .relative()
                    .child(
                        ribbon_icon_button(
                            "open-settings",
                            WeftleafIcon::Settings,
                            if self.update_state.has_actionable_update() {
                                "管理面板与设置 (Ctrl+,) · 有可用更新"
                            } else {
                                "管理面板与设置 (Ctrl+,)"
                            },
                        )
                        .selected(matches!(self.active_overlay, Some(ActiveOverlay::Settings)))
                        .when(
                            matches!(self.active_overlay, Some(ActiveOverlay::Settings)),
                            |b| b.text_color(p.icon_active),
                        )
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.open_settings_panel(window, cx);
                        })),
                    )
                    .when(self.update_state.has_actionable_update(), |el| {
                        el.child(
                            div()
                                .absolute()
                                .top(px(5.0))
                                .right(px(5.0))
                                .size(px(7.0))
                                .rounded_full()
                                .bg(p.accent)
                                .border_1()
                                .border_color(p.sidebar_bg),
                        )
                    }),
            )
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.palette;
        let has_vault = self.vault.is_some();
        let has_active_file = self.active_path().is_some();
        let on_favorites = self.sidebar_tab == SidebarTab::Favorites;
        let filter_query = self
            .sidebar_filter_input
            .read(cx)
            .value()
            .trim()
            .to_string();

        // ── Toolbar: compact icon row, centred like a native file explorer ──
        let sort_icon = if self.sort_order.is_descending() {
            WeftleafIcon::ArrowDownWideNarrow
        } else {
            WeftleafIcon::ArrowUpNarrowWide
        };
        let fallback_sort = self.sort_order;
        let sort_btn = toolbar_icon_button(
            "sb-sort",
            sort_icon,
            format!("排序方式：{}", fallback_sort.label()),
        );
        let sort_control: AnyElement = if has_vault {
            let app_for_sort = cx.entity().downgrade();
            sort_btn
                .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _window, cx| {
                    let active_order = app_for_sort
                        .upgrade()
                        .map(|e| e.read(cx).sort_order)
                        .unwrap_or(fallback_sort);
                    menu = menu.min_w(px(200.0)).check_side(Side::Right);
                    for (group_idx, group) in FileSortOrder::GROUPS.iter().enumerate() {
                        if group_idx > 0 {
                            menu = menu.separator();
                        }
                        for &order in *group {
                            let app = app_for_sort.clone();
                            menu = menu.item(
                                PopupMenuItem::new(order.label())
                                    .checked(order == active_order)
                                    .on_click(move |_, _, cx| {
                                        let _ = app.update(cx, |view, cx| {
                                            view.set_sort_order(order, cx);
                                        });
                                    }),
                            );
                        }
                    }
                    menu
                })
                .into_any_element()
        } else {
            sort_btn.disabled(true).into_any_element()
        };
        let has_folders = has_vault && self.file_tree.has_directories();
        let all_collapsed = !self.file_tree.has_expanded();
        let toolbar = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_center()
            .gap(px(8.0))
            .child(
                toolbar_icon_button("sb-new-note", WeftleafIcon::SquarePen, "新建笔记 (Ctrl+N)")
                    .disabled(!has_vault)
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.create_untitled_note(window, cx);
                    })),
            )
            .child(
                // The daemon has no create-directory operation yet; keep the
                // affordance visible but explicitly unavailable.
                toolbar_icon_button(
                    "sb-new-folder",
                    WeftleafIcon::FolderPlus,
                    "新建文件夹（暂未支持）",
                )
                .disabled(true),
            )
            .child(sort_control)
            .child(
                toolbar_icon_button(
                    "sb-reveal",
                    WeftleafIcon::LocateFixed,
                    "在文件树中定位当前文件",
                )
                .disabled(!has_active_file)
                .on_click(cx.listener(|view, _, window, cx| {
                    view.reveal_active_file(window, cx);
                })),
            )
            .child(
                toolbar_icon_button(
                    "sb-collapse",
                    if all_collapsed {
                        WeftleafIcon::ChevronsUpDown
                    } else {
                        WeftleafIcon::ChevronsDownUp
                    },
                    if all_collapsed {
                        "全部展开"
                    } else {
                        "全部折叠"
                    },
                )
                .disabled(!has_folders)
                .on_click(cx.listener(|view, _, window, cx| {
                    view.toggle_collapse_or_expand_all(window, cx);
                })),
            );

        let search = div().child(
            Input::new(&self.sidebar_filter_input)
                .cleanable(true)
                .disabled(!has_vault)
                .prefix(sized_icon(WeftleafIcon::Search, icon_size::INLINE).text_color(p.icon)),
        );

        let active_drop = if !on_favorites && cx.has_active_drag() {
            self.sidebar_drop_hover.clone()
        } else {
            None
        };
        let is_empty_tree = has_vault && self.file_tree.children("").is_some_and(|c| c.is_empty());

        // ── Body ──
        let mut list_body = div()
            .id("vault-sidebar-scroll")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(px(1.0))
            .overflow_y_scroll();

        if !has_vault {
            list_body = list_body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .px(px(4.0))
                    .pt(px(8.0))
                    .child(
                        div()
                            .text_size(ui_rem(12.0))
                            .text_color(p.text_secondary)
                            .child("尚未打开笔记目录"),
                    )
                    .child(
                        labeled_icon_button(
                            "sidebar-open-vault",
                            WeftleafIcon::FolderOpen,
                            "选择笔记目录…",
                            icon_size::BUTTON_LABEL,
                            self.nav_loading,
                        )
                        .primary()
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.prompt_open_vault(window, cx);
                        })),
                    ),
            );
        } else if on_favorites {
            let favorites = self.current_vault_favorites();
            if favorites.is_empty() {
                list_body =
                    list_body.child(tree_hint("暂无收藏，在笔记列表右键点击「收藏」即可添加", p));
            } else {
                let matched = filter_favorite_paths(favorites, &filter_query);
                if matched.is_empty() {
                    list_body = list_body.child(tree_hint("没有匹配的收藏", p));
                } else {
                    let active_path = self.active_path();
                    for (idx, fav_rel) in matched.into_iter().enumerate() {
                        let rel = fav_rel.clone();
                        let rel_mid = rel.clone();
                        let rel_ctx = rel.clone();
                        let is_selected = active_path == Some(rel.as_str());
                        let label = favorite_entry_label(&rel);
                        let folder = parent_dir(&rel).to_string();
                        let row = row_fill(
                            ("sb-fav-fill", idx),
                            div()
                                .id(("sb-fav-item", idx))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .px(px(8.0))
                                .py(px(6.0))
                                .rounded(radius::SM)
                                .cursor_pointer()
                                .on_mouse_down(
                                    MouseButton::Middle,
                                    cx.listener(move |view, _, window, cx| {
                                        cx.stop_propagation();
                                        view.current_dir = parent_dir(&rel_mid).to_string();
                                        view.request_open_path_in_new_tab(
                                            rel_mid.clone(),
                                            None,
                                            true,
                                            window,
                                            cx,
                                        );
                                    }),
                                )
                                .on_click(cx.listener(
                                    move |view, event: &gpui_kit::ClickEvent, window, cx| {
                                        view.current_dir = parent_dir(&rel).to_string();
                                        if event.modifiers().control {
                                            view.request_open_path_in_new_tab(
                                                rel.clone(),
                                                None,
                                                true,
                                                window,
                                                cx,
                                            );
                                        } else {
                                            view.request_open_path(
                                                rel.clone(),
                                                None,
                                                true,
                                                window,
                                                cx,
                                            );
                                        }
                                    },
                                ))
                                .child(
                                    div().flex().flex_none().w(px(18.0)).justify_center().child(
                                        sized_icon(WeftleafIcon::Bookmark, icon_size::LIST)
                                            .text_color(if is_selected {
                                                p.accent
                                            } else {
                                                p.icon
                                            }),
                                    ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .flex_1()
                                        .min_w_0()
                                        .gap(px(1.0))
                                        .child(
                                            div()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(ui_rem(13.5))
                                                .text_color(if is_selected {
                                                    p.accent
                                                } else {
                                                    p.text_primary
                                                })
                                                .child(label),
                                        )
                                        .when(!folder.is_empty(), |el| {
                                            el.child(
                                                div()
                                                    .min_w_0()
                                                    .truncate()
                                                    .text_size(ui_rem(11.5))
                                                    .text_color(p.text_secondary)
                                                    .child(folder),
                                            )
                                        }),
                                ),
                            p,
                            is_selected,
                        );
                        list_body = list_body.child(self.wrap_sidebar_file_row(
                            SharedString::from(format!("sb-fav-ctx:{idx}:{rel_ctx}")),
                            rel_ctx,
                            row,
                            cx,
                        ));
                    }
                }
            }
        } else if !filter_query.is_empty() {
            if self.sidebar_filter_items.is_empty() {
                list_body = list_body.child(tree_hint(
                    if self.sidebar_filter_loading {
                        "正在搜索…"
                    } else {
                        "没有匹配的笔记"
                    },
                    p,
                ));
            }
            let active_path = self.active_path();
            for (idx, item) in self.sidebar_filter_items.iter().enumerate() {
                let rel = item.relative_path.clone();
                let rel_mid = rel.clone();
                let rel_ctx = rel.clone();
                let is_selected = active_path == Some(rel.as_str());
                let file_name = rel.rsplit('/').next().unwrap_or(&rel);
                let label = display_note_name(file_name).to_string();
                let folder = parent_dir(&rel).to_string();
                let row = row_fill(
                    ("sb-filter-hit-fill", idx),
                    div()
                        .id(("sb-filter-hit", idx))
                        .flex()
                        .flex_col()
                        .gap(px(1.0))
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(radius::SM)
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Middle,
                            cx.listener(move |view, _, window, cx| {
                                cx.stop_propagation();
                                view.current_dir = parent_dir(&rel_mid).to_string();
                                view.request_open_path_in_new_tab(
                                    rel_mid.clone(),
                                    None,
                                    true,
                                    window,
                                    cx,
                                );
                            }),
                        )
                        .on_click(cx.listener(
                            move |view, event: &gpui_kit::ClickEvent, window, cx| {
                                view.current_dir = parent_dir(&rel).to_string();
                                if event.modifiers().control {
                                    view.request_open_path_in_new_tab(
                                        rel.clone(),
                                        None,
                                        true,
                                        window,
                                        cx,
                                    );
                                } else {
                                    view.request_open_path(rel.clone(), None, true, window, cx);
                                }
                            },
                        ))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(ui_rem(13.5))
                                .text_color(p.text_primary)
                                .child(label),
                        )
                        .when(!folder.is_empty(), |el| {
                            el.child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(ui_rem(11.5))
                                    .text_color(p.text_secondary)
                                    .child(folder),
                            )
                        }),
                    p,
                    is_selected,
                );
                list_body = list_body.child(self.wrap_sidebar_file_row(
                    SharedString::from(format!("sb-filter-ctx:{idx}:{rel_ctx}")),
                    rel_ctx,
                    row,
                    cx,
                ));
            }
        } else if !self.file_tree.is_loaded("") {
            list_body = list_body.child(tree_hint("正在读取目录…", p));
        } else if self.file_tree.children("").is_some_and(|c| c.is_empty()) {
            list_body = list_body.child(tree_hint("这里还没有笔记，点击上方按钮新建或拖入文件", p));
        } else {
            list_body = list_body.child(self.render_tree_level("", 0, active_drop.as_ref(), cx));
        }

        let mut list_drop_container = div()
            .id("sidebar-file-drop-zone")
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .rounded(radius::MD)
            .child(list_body);

        if !on_favorites {
            list_drop_container = list_drop_container
                .on_drag_move::<ExternalPaths>(cx.listener(
                    |view, event: &DragMoveEvent<ExternalPaths>, _, cx| {
                        let inside = event.bounds.contains(&event.event.position);
                        let item_count = event.drag(cx).paths().len();
                        let next = if inside && item_count > 0 {
                            Some(SidebarDropHover {
                                target_dir: String::new(),
                                item_count,
                            })
                        } else {
                            None
                        };
                        view.update_sidebar_drop_hover(next, cx);
                    },
                ))
                .on_file_drop_exit(cx.listener(|view, _, _, cx| {
                    view.clear_sidebar_drop_hover(cx);
                }))
                .on_drop::<ExternalPaths>(cx.listener(|view, paths: &ExternalPaths, window, cx| {
                    view.handle_sidebar_external_drop(paths, String::new(), window, cx);
                }))
                .when_some(active_drop.as_ref(), |el, hover| {
                    el.child(self.render_sidebar_drop_overlay(hover, is_empty_tree))
                });
        }

        // Only surface background-service state when the user must act on it;
        // diagnostics (PID, profile, pipe) live in the status-bar tooltip.
        let show_alerts = self.daemon_error.is_some();

        div()
            .flex()
            .flex_col()
            .w(px(SIDEBAR_WIDTH))
            .flex_none()
            .h_full()
            .bg(p.sidebar_bg)
            .border_r_1()
            .border_color(p.border)
            .px(px(8.0))
            .pt(px(8.0))
            .pb(px(8.0))
            .gap(px(8.0))
            .child(toolbar)
            .when(self.workspace_domain == WorkspaceDomain::Memory, |el| {
                el.child(self.render_memory_sidebar_tabs(cx))
            })
            .when(
                self.workspace_domain != WorkspaceDomain::Memory
                    || self.memory_gov.sidebar_view == MemorySidebarView::Entries,
                |el| el.child(search),
            )
            .child(
                if self.workspace_domain == WorkspaceDomain::Memory
                    && self.memory_gov.sidebar_view != MemorySidebarView::Entries
                {
                    self.render_memory_sidebar_panel(cx)
                } else {
                    list_drop_container.into_any_element()
                },
            )
            .when(show_alerts, |el| {
                el.child(
                    div()
                        .pt(px(8.0))
                        .border_t_1()
                        .border_color(p.border)
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .when(self.daemon_error.is_some(), |el| {
                            el.child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .text_size(ui_rem(11.5))
                                    .text_color(p.status_err)
                                    .child("后台服务已断开")
                                    .child(
                                        labeled_icon_button(
                                            "sidebar-refresh-daemon",
                                            WeftleafIcon::RefreshCw,
                                            "重连",
                                            icon_size::BADGE,
                                            self.daemon_loading,
                                        )
                                        .ghost()
                                        .small()
                                        .h(px(24.0))
                                        .on_click(
                                            cx.listener(|view, _, _, cx| {
                                                view.refresh_daemon_status(cx);
                                            }),
                                        ),
                                    ),
                            )
                        }),
                )
            })
            .child(self.render_sidebar_vault_footer(cx))
    }

    /// One level of the collapsible file tree. Expanded folders nest their
    /// children inside a container whose left border acts as the indent guide.
    fn render_tree_level(
        &self,
        dir: &str,
        depth: usize,
        active_drop: Option<&SidebarDropHover>,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette;
        let active_path = self.active_path();
        let mut level = div().flex().flex_col().gap(px(1.0));

        let Some(entries) = self.file_tree.children(dir) else {
            if self.file_tree.is_loading(dir) {
                level = level.child(tree_hint("正在读取…", p));
            }
            return level;
        };
        if entries.is_empty() {
            return level.child(tree_hint("空文件夹", p));
        }

        for entry in entries {
            let rel = entry.relative_path.clone();
            let row_id = SharedString::from(format!("tree:{rel}"));
            match entry.kind {
                DirectoryEntryKind::Directory => {
                    let expanded = self.file_tree.is_expanded(&rel);
                    let is_drop_target = active_drop.is_some_and(|hover| hover.target_dir == rel);
                    let click_rel = rel.clone();
                    let folder_inner =
                        tree_row(row_id.clone(), p, is_drop_target)
                            .when(is_drop_target, |el| {
                                el.border_1().border_color(p.accent).text_color(p.accent)
                            })
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.toggle_tree_folder(click_rel.clone(), window, cx);
                            }))
                            .child(
                                div().flex().flex_none().w(px(20.0)).justify_center().child(
                                    sized_icon(
                                        if expanded {
                                            WeftleafIcon::ChevronDown
                                        } else {
                                            WeftleafIcon::ChevronRight
                                        },
                                        icon_size::LIST,
                                    )
                                    .text_color(if is_drop_target { p.accent } else { p.icon }),
                                ),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .truncate()
                                    .child(entry.name.clone()),
                            )
                            .when(is_drop_target, |el| {
                                el.child(
                                    div()
                                        .flex_none()
                                        .px(px(6.0))
                                        .py(px(1.0))
                                        .rounded(radius::XS)
                                        .bg(p.accent)
                                        .text_size(ui_rem(10.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(if p.is_dark {
                                            p.window_bg
                                        } else {
                                            rgb(0xFFFFFF).into()
                                        })
                                        .child("导入"),
                                )
                            });
                    let folder_row = if is_drop_target {
                        HoverFill::new(row_id, folder_inner, p.accent_soft, p.accent_soft)
                    } else {
                        row_fill(row_id, folder_inner, p, false)
                    };
                    let move_rel = rel.clone();
                    let drop_rel = rel.clone();
                    let mut folder_group = div()
                        .id(SharedString::from(format!("tree-dir-drop:{rel}")))
                        .flex()
                        .flex_col()
                        .gap(px(1.0))
                        .on_drag_move::<ExternalPaths>(cx.listener(
                            move |view, event: &DragMoveEvent<ExternalPaths>, _, cx| {
                                if view.vault.is_some()
                                    && view.sidebar_drop_hover.is_some()
                                    && event.bounds.contains(&event.event.position)
                                {
                                    let item_count = event.drag(cx).paths().len();
                                    view.update_sidebar_drop_hover(
                                        Some(SidebarDropHover {
                                            target_dir: move_rel.clone(),
                                            item_count,
                                        }),
                                        cx,
                                    );
                                }
                            },
                        ))
                        .on_drop::<ExternalPaths>(cx.listener(
                            move |view, paths: &ExternalPaths, window, cx| {
                                view.handle_sidebar_external_drop(
                                    paths,
                                    drop_rel.clone(),
                                    window,
                                    cx,
                                );
                            },
                        ))
                        .child(self.wrap_sidebar_folder_row(
                            SharedString::from(format!("tree-dir-ctx:{rel}")),
                            rel.clone(),
                            expanded,
                            folder_row,
                            cx,
                        ));
                    if expanded && depth < MAX_TREE_DEPTH {
                        folder_group = folder_group.child(
                            div()
                                .ml(px(16.0))
                                .pl(px(4.0))
                                .when(is_drop_target, |el| {
                                    el.border_l_2()
                                        .border_color(p.accent)
                                        .bg(p.accent_soft.opacity(if p.is_dark {
                                            0.24
                                        } else {
                                            0.28
                                        }))
                                        .rounded(radius::SM)
                                })
                                .when(!is_drop_target, |el| el.border_l_1().border_color(p.border))
                                .child(self.render_tree_level(&rel, depth + 1, active_drop, cx)),
                        );
                    }
                    level = level.child(folder_group);
                }
                DirectoryEntryKind::MarkdownFile | DirectoryEntryKind::OtherFile => {
                    let is_selected = active_path == Some(rel.as_str());
                    let is_markdown = entry.kind == DirectoryEntryKind::MarkdownFile;
                    let is_canvas = !is_markdown && is_canvas_path(&rel);
                    let label = if is_markdown {
                        entry
                            .display_title
                            .clone()
                            .unwrap_or_else(|| display_note_name(&entry.name).to_string())
                    } else if is_canvas {
                        strip_canvas_ext(&entry.name).to_string()
                    } else {
                        entry.name.clone()
                    };
                    let leading = if is_markdown {
                        div().flex_none().w(px(20.0))
                    } else if is_canvas {
                        div().flex().flex_none().w(px(20.0)).justify_center().child(
                            sized_icon(WeftleafIcon::LayoutDashboard, icon_size::LIST)
                                .text_color(if is_selected { p.accent } else { p.icon }),
                        )
                    } else {
                        let cat = FilePreviewCategory::from_path(&rel);
                        let (cat_icon, cat_color) = category_icon(cat, p);
                        div().flex().flex_none().w(px(20.0)).justify_center().child(
                            sized_icon(cat_icon, icon_size::LIST).text_color(if is_selected {
                                p.accent
                            } else {
                                cat_color
                            }),
                        )
                    };
                    let rel_mid = rel.clone();
                    let rel_ctx = rel.clone();
                    let file_row = row_fill(
                        row_id.clone(),
                        tree_row(row_id, p, is_selected)
                            .when(!is_markdown && !is_canvas && !is_selected, |el| {
                                el.text_color(p.text_secondary)
                            })
                            .on_mouse_down(
                                MouseButton::Middle,
                                cx.listener(move |view, _, window, cx| {
                                    cx.stop_propagation();
                                    view.current_dir = parent_dir(&rel_mid).to_string();
                                    view.request_open_path_in_new_tab(
                                        rel_mid.clone(),
                                        None,
                                        true,
                                        window,
                                        cx,
                                    );
                                }),
                            )
                            .on_click(cx.listener(
                                move |view, event: &gpui_kit::ClickEvent, window, cx| {
                                    view.current_dir = parent_dir(&rel).to_string();
                                    if event.modifiers().control {
                                        view.request_open_path_in_new_tab(
                                            rel.clone(),
                                            None,
                                            true,
                                            window,
                                            cx,
                                        );
                                    } else {
                                        view.request_open_path(rel.clone(), None, true, window, cx);
                                    }
                                },
                            ))
                            .child(leading)
                            .child(div().min_w_0().truncate().child(label)),
                        p,
                        is_selected,
                    );
                    level = level.child(self.wrap_sidebar_file_row(
                        SharedString::from(format!("tree-file-ctx:{rel_ctx}")),
                        rel_ctx,
                        file_row,
                        cx,
                    ));
                }
            }
        }
        if let Some(offset) = self.file_tree.next_offset(dir) {
            let dir = dir.to_string();
            let loading = self.file_tree.is_loading(&dir);
            level = level.child(
                Button::new(SharedString::from(format!("tree-more:{dir}")))
                    .ghost()
                    .compact()
                    .disabled(loading)
                    .label(if loading {
                        "正在读取…"
                    } else {
                        "加载更多"
                    })
                    .on_click(cx.listener(move |view, _, window, cx| {
                        if let Some(vault) = &view.vault
                            && !view.file_tree.is_loading(&dir)
                            && view.file_tree.next_offset(&dir) == Some(offset)
                        {
                            view.load_directory_page(
                                vault.vault_id,
                                dir.clone(),
                                offset,
                                window,
                                cx,
                            );
                        }
                    })),
            );
        }
        level
    }

    pub(crate) fn missing_daemon_capabilities(&self) -> Vec<&'static str> {
        if self.daemon_status.is_none() {
            return Vec::new();
        }
        missing_desktop_capabilities(&self.daemon_capabilities)
    }

    fn render_banners(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.palette;
        let mut stack = div().flex().flex_col().w_full().min_w_0().gap(px(6.0));

        let missing_caps = self.missing_daemon_capabilities();
        if !missing_caps.is_empty() {
            stack = stack.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .w_full()
                    .min_w_0()
                    .gap(px(8.0))
                    .px(px(12.0))
                    .py(px(7.0))
                    .rounded(radius::MD)
                    .bg(p.status_warn_bg)
                    .border_1()
                    .border_color(p.status_warn_border)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(ui_rem(12.0))
                            .text_color(p.text_primary)
                            .child(format!(
                                "后台服务 weftleafd 版本过旧，缺少能力：{}（关系图谱或文件预览将不可用）。请结束旧 weftleafd.exe 并重新构建 weftleaf-daemon 后点击重新连接。",
                                missing_caps.join("、")
                            )),
                    )
                    .child(
                        div().flex_none().child(
                            Button::new("reconnect-outdated-daemon")
                                .outline()
                                .compact()
                                .label("重新连接")
                                .loading(self.daemon_loading)
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.refresh_daemon_status(cx);
                                })),
                        ),
                    ),
            );
        }

        if let Some(stale) = self.stale_locate_notice.clone() {
            let rel_for_open = stale.relative_path.clone();
            let relocated = stale.relocated_line;
            let deleted = stale.deleted;
            stack = stack.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(radius::MD)
                    .bg(p.status_warn_bg)
                    .border_1()
                    .border_color(p.status_warn_border)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(ui_rem(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.status_warn)
                                    .child(format!(
                                        "索引来源已过期（{}）：{}",
                                        stale.relative_path, stale.reason
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(ui_rem(11.0))
                                    .text_color(p.text_secondary)
                                    .child(format!(
                                        "期望版本 {} → 当前磁盘 {}",
                                        &stale.expected_revision.as_str()
                                            [..stale.expected_revision.as_str().len().min(13)],
                                        stale
                                            .current_revision
                                            .as_ref()
                                            .map(|r| &r.as_str()[..r.as_str().len().min(13)])
                                            .unwrap_or("已删除")
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(6.0))
                            .when(!deleted, |el| {
                                let label = match relocated {
                                    Some(line) => format!("打开最新版并定位 L{line}"),
                                    None => "打开最新磁盘版本".to_string(),
                                };
                                el.child(
                                    Button::new("stale-open-latest")
                                        .primary()
                                        .compact()
                                        .label(label)
                                        .on_click(cx.listener(move |view, _, window, cx| {
                                            view.stale_locate_notice = None;
                                            view.request_open_document_at_line(
                                                rel_for_open.clone(),
                                                relocated,
                                                true,
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                            })
                            .child(
                                Button::new("stale-dismiss")
                                    .ghost()
                                    .compact()
                                    .label("关闭")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.stale_locate_notice = None;
                                        cx.notify();
                                    })),
                            ),
                    ),
            );
        }

        let is_saving_now = self
            .session
            .as_ref()
            .is_some_and(|s| matches!(s.save_state, SaveState::Saving))
            || self
                .canvas_session
                .as_ref()
                .is_some_and(|c| matches!(c.save_state, SaveState::Saving));
        if !is_saving_now && let Some(pending) = self.pending_navigation.clone() {
            let target_desc = match &pending {
                PendingNavigation::OpenDocument { relative_path, .. } => {
                    format!("切换到笔记 `{relative_path}`")
                }
                PendingNavigation::OpenCanvas { relative_path, .. } => {
                    format!("切换到白板 `{relative_path}`")
                }
                PendingNavigation::OpenFilePreview { relative_path, .. } => {
                    format!("预览文件 `{relative_path}`")
                }
                PendingNavigation::OpenPathInNewTab { relative_path, .. } => {
                    format!("在新标签页打开 `{relative_path}`")
                }
                PendingNavigation::SwitchTab(_) => "切换到另一个标签页".to_string(),
                PendingNavigation::NewEmptyTab => "打开新标签页".to_string(),
                PendingNavigation::CloseTab(_) => "关闭当前标签页".to_string(),
                PendingNavigation::CloseOtherTabs(_) => "关闭其他标签页".to_string(),
                PendingNavigation::CloseTabsToRight(_) => "关闭右侧标签页".to_string(),
                PendingNavigation::CloseAllTabs => "关闭全部标签页".to_string(),
                PendingNavigation::CloseWindow => "关闭窗口".to_string(),
                PendingNavigation::FullQuit => "完全退出笺织".to_string(),
                PendingNavigation::OpenGraph => "打开关系图谱".to_string(),
                PendingNavigation::RestartAndInstall => "重启并安装更新".to_string(),
                PendingNavigation::OpenVault(p) => format!("切换到目录 `{p}`"),
                PendingNavigation::HistoryBack => "返回上一条历史记录".to_string(),
                PendingNavigation::HistoryForward => "前往下一条历史记录".to_string(),
            };
            stack = stack.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(radius::MD)
                    .bg(p.status_warn_bg)
                    .border_1()
                    .border_color(p.status_warn_border)
                    .child(
                        div()
                            .text_size(ui_rem(12.0))
                            .text_color(p.text_primary)
                            .child(format!("当前笔记有未保存修改，确定要{target_desc}？")),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(6.0))
                            .child(
                                Button::new("nav-save-continue")
                                    .primary()
                                    .compact()
                                    .label("保存并继续")
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.save_active_document(true, window, cx);
                                    })),
                            )
                            .child(
                                Button::new("nav-discard-continue")
                                    .outline()
                                    .compact()
                                    .label("放弃修改")
                                    .on_click(cx.listener(move |view, _, window, cx| {
                                        view.pending_navigation = None;
                                        view.discard_active_dirty_session();
                                        view.execute_pending_navigation(
                                            pending.clone(),
                                            window,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new("nav-cancel")
                                    .ghost()
                                    .compact()
                                    .label("取消")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.pending_navigation = None;
                                        cx.notify();
                                    })),
                            ),
                    ),
            );
        }

        if let Some(session) = &self.session {
            match &session.save_state {
                SaveState::Conflict {
                    recovery_ref,
                    reason,
                    ..
                } => {
                    stack = stack.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .px(px(12.0))
                            .py(px(8.0))
                            .rounded(radius::MD)
                            .bg(p.status_err_bg)
                            .border_1()
                            .border_color(p.status_err_border)
                            .child(
                                div()
                                    .text_size(ui_rem(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.status_err)
                                    .child(format!("保存冲突：{reason}")),
                            )
                            .child(
                                div()
                                    .text_size(ui_rem(11.0))
                                    .text_color(p.text_primary)
                                    .child(format!("已自动保留恢复副本：{recovery_ref}")),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap(px(8.0))
                                    .child(
                                        Button::new("conflict-save-copy")
                                            .primary()
                                            .compact()
                                            .label("另存为副本")
                                            .on_click(cx.listener(|view, _, window, cx| {
                                                view.save_conflict_as_copy(window, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new("conflict-reload")
                                            .outline()
                                            .compact()
                                            .label("放弃修改并重新载入磁盘版本")
                                            .on_click(cx.listener(|view, _, window, cx| {
                                                view.reload_active_document_discarding_changes(
                                                    window, cx,
                                                );
                                            })),
                                    ),
                            ),
                    );
                }
                SaveState::CommittedWithConflict {
                    conflicting_backup_ref,
                } => {
                    stack = stack.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .px(px(12.0))
                            .py(px(8.0))
                            .rounded(radius::MD)
                            .bg(p.status_warn_bg)
                            .border_1()
                            .border_color(p.status_warn_border)
                            .child(
                                div()
                                    .text_size(ui_rem(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.status_warn)
                                    .child("提交窗口检测到外部并发修改（已保存当前版本，同时保留外部冲突备份）"),
                            )
                            .child(
                                div()
                                    .text_size(ui_rem(11.0))
                                    .text_color(p.text_primary)
                                    .child(format!("外部版本备份路径：{conflicting_backup_ref}")),
                            ),
                    );
                }
                _ => {}
            }

            if let Some(ext) = &session.external_notice {
                let msg = match ext {
                    ExternalChangeNotice::ModifiedExternally { .. } => {
                        "检测到文件已在外部被修改；当前未保存内容已保留，不会被覆盖"
                    }
                    ExternalChangeNotice::DeletedExternally => {
                        "检测到磁盘上的原文件已被外部删除；当前内容与恢复草稿已保留"
                    }
                };
                stack = stack.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .px(px(12.0))
                        .py(px(7.0))
                        .rounded(radius::MD)
                        .bg(p.status_warn_bg)
                        .border_1()
                        .border_color(p.status_warn_border)
                        .child(
                            div()
                                .text_size(ui_rem(12.0))
                                .text_color(p.text_primary)
                                .child(msg),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap(px(6.0))
                                .child(
                                    Button::new("ext-save-copy")
                                        .outline()
                                        .compact()
                                        .label("另存副本")
                                        .on_click(cx.listener(|view, _, window, cx| {
                                            view.save_conflict_as_copy(window, cx);
                                        })),
                                )
                                .when(
                                    matches!(ext, ExternalChangeNotice::ModifiedExternally { .. }),
                                    |el| {
                                        el.child(
                                            Button::new("ext-reload")
                                                .outline()
                                                .compact()
                                                .label("重新载入（放弃修改）")
                                                .on_click(cx.listener(|view, _, window, cx| {
                                                    view.reload_active_document_discarding_changes(
                                                        window, cx,
                                                    );
                                                })),
                                        )
                                    },
                                ),
                        ),
                );
            }

            if let DocumentReadMode::ReadOnlyMixedLineEndings { reason } = &session.read_mode
                && session.explicit_eol_override.is_none()
            {
                stack = stack.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .w_full()
                        .min_w_0()
                        .gap(px(8.0))
                        .px(px(12.0))
                        .py(px(7.0))
                        .rounded(radius::MD)
                        .bg(p.status_warn_bg)
                        .border_1()
                        .border_color(p.status_warn_border)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(ui_rem(12.0))
                                .text_color(p.text_primary)
                                .child(reason.clone()),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_none()
                                .gap(px(6.0))
                                .child(
                                    Button::new("eol-to-lf")
                                        .outline()
                                        .compact()
                                        .label("转为 LF 并编辑")
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.enable_explicit_eol_conversion(LineEnding::Lf, cx);
                                        })),
                                )
                                .child(
                                    Button::new("eol-to-crlf")
                                        .outline()
                                        .compact()
                                        .label("转为 CRLF 并编辑")
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.enable_explicit_eol_conversion(
                                                LineEnding::Crlf,
                                                cx,
                                            );
                                        })),
                                ),
                        ),
                );
            }

            if let Some(notice) = &session.degraded_notice {
                stack = stack.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .w_full()
                        .min_w_0()
                        .gap(px(8.0))
                        .px(px(12.0))
                        .py(px(6.0))
                        .rounded(radius::MD)
                        .bg(p.status_warn_bg)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(ui_rem(12.0))
                                .text_color(p.status_warn)
                                .child(notice.clone()),
                        )
                        .child(
                            div().flex_none().child(
                                Button::new("dismiss-degraded-notice")
                                    .ghost()
                                    .compact()
                                    .label("关闭")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        if let Some(s) = view.session.as_mut() {
                                            s.degraded_notice = None;
                                        }
                                        cx.notify();
                                    })),
                            ),
                        ),
                );
            }
        }

        if let Some(err) = &self.banner_error {
            let op_suffix = err
                .operation_id
                .map(|id| format!(" · op={id}"))
                .unwrap_or_default();
            stack = stack.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .w_full()
                    .min_w_0()
                    .gap(px(8.0))
                    .px(px(12.0))
                    .py(px(7.0))
                    .rounded(radius::MD)
                    .bg(p.status_err_bg)
                    .border_1()
                    .border_color(p.status_err_border)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(ui_rem(12.0))
                            .text_color(p.status_err)
                            .child(format!("[{}] {}{op_suffix}", err.code, err.message)),
                    )
                    .child(
                        div().flex_none().child(
                            Button::new("dismiss-err")
                                .ghost()
                                .compact()
                                .label("关闭")
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.banner_error = None;
                                    cx.notify();
                                })),
                        ),
                    ),
            );
        }

        if let Some(info) = &self.info_notice {
            stack = stack.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .w_full()
                    .min_w_0()
                    .gap(px(8.0))
                    .px(px(12.0))
                    .py(px(6.0))
                    .rounded(radius::MD)
                    .bg(p.accent_soft)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(ui_rem(12.0))
                            .text_color(p.accent)
                            .child(info.clone()),
                    )
                    .child(
                        div().flex_none().child(
                            Button::new("dismiss-info")
                                .ghost()
                                .compact()
                                .label("知道了")
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.info_notice = None;
                                    cx.notify();
                                })),
                        ),
                    ),
            );
        }

        for (idx, warning) in self.config_warnings.iter().enumerate() {
            stack = stack.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .w_full()
                    .min_w_0()
                    .gap(px(8.0))
                    .px(px(12.0))
                    .py(px(6.0))
                    .rounded(radius::MD)
                    .bg(p.status_warn_bg)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(ui_rem(11.0))
                            .text_color(p.status_warn)
                            .child(warning.clone()),
                    )
                    .child(
                        div().flex_none().child(
                            Button::new(("dismiss-config-warning", idx))
                                .ghost()
                                .compact()
                                .label("关闭")
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    if idx < view.config_warnings.len() {
                                        view.config_warnings.remove(idx);
                                        cx.notify();
                                    }
                                })),
                        ),
                    ),
            );
        }

        stack
    }

    fn render_status_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.palette;
        let metrics = self.editor.metrics(cx);

        let index_state = self
            .index_status
            .as_ref()
            .map(|st| (st.state, st.generation.to_string(), st.indexed_sources))
            .or_else(|| {
                self.daemon_status.as_ref().map(|s| {
                    (
                        s.index_state,
                        s.index_generation.to_string(),
                        s.indexed_sources,
                    )
                })
            });

        let status_text: String = if self.daemon_error.is_some() {
            "后台服务已断开".to_string()
        } else if self.daemon_status.is_none() {
            "正在连接后台服务…".to_string()
        } else if self.index_rebuilding {
            "正在重建索引…".to_string()
        } else {
            match index_state {
                Some((IndexState::Ready, _, n)) => format!("已索引 {n} 篇笔记"),
                Some((IndexState::Indexing, _, _)) => "正在索引…".to_string(),
                Some((IndexState::Stale, _, _)) => "索引待更新".to_string(),
                Some((IndexState::Unavailable, _, _)) => "索引不可用".to_string(),
                None => "已连接".to_string(),
            }
        };

        let missing_caps = self.missing_daemon_capabilities();

        // Diagnostics stay reachable on hover instead of cluttering the chrome.
        let mut diag = Vec::new();
        if let Some(status) = &self.daemon_status {
            diag.push(format!(
                "weftleafd PID {} · {} 个客户端",
                status.pid, status.active_clients
            ));
        }
        if !missing_caps.is_empty() {
            diag.push(format!(
                "后台版本过旧，缺少能力: {}",
                missing_caps.join(", ")
            ));
        }
        if let Some(err) = &self.daemon_error {
            diag.push(format!("错误: {}", err.code));
        }
        if let Some((state, generation, n)) = &index_state {
            diag.push(format!("索引 {state} · gen {generation} · {n} 篇"));
        }
        diag.push(format!(
            "Profile: {}",
            self.service_client.profile_display()
        ));
        diag.push(format!("Pipe: {}", self.service_client.pipe_name()));
        let diag_text: SharedString = diag.join("\n").into();

        let dot_color = if self.daemon_error.is_some() {
            p.status_err
        } else if self.daemon_status.is_none() || self.index_rebuilding || !missing_caps.is_empty()
        {
            p.status_warn
        } else {
            p.status_ok
        };

        let encoding_text: SharedString = self
            .session
            .as_ref()
            .map(|s| s.encoding_badge().into())
            .unwrap_or_else(|| "UTF-8".into());

        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .h(px(28.0))
            .px(px(12.0))
            .bg(p.window_bg)
            .border_t_1()
            .border_color(p.border)
            .text_size(ui_rem(11.5))
            .text_color(p.text_secondary)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .id("status-service")
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(7.0))
                            .tooltip(move |window, cx| {
                                Tooltip::new(diag_text.clone()).build(window, cx)
                            })
                            .child(div().size(px(7.0)).rounded_full().bg(dot_color))
                            .child(status_text),
                    )
                    .when(self.vault.is_some() && !self.index_rebuilding, |el| {
                        el.child(
                            status_bar_icon_button(
                                "status-rebuild-idx",
                                WeftleafIcon::RotateCw,
                                "重建索引",
                            )
                            .on_click(cx.listener(
                                |view, _, window, cx| {
                                    view.rebuild_active_vault_index(window, cx);
                                },
                            )),
                        )
                    })
                    .when(self.daemon_error.is_some(), |el| {
                        el.child(
                            Button::new("status-reconnect")
                                .ghost()
                                .xsmall()
                                .label("重连")
                                .loading(self.daemon_loading)
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.refresh_daemon_status(cx);
                                })),
                        )
                    })
                    .when_some(self.status_bar_update_badge_label(), |el, label| {
                        el.child(
                            div()
                                .id("status-update-pill")
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(5.0))
                                .px(px(7.0))
                                .py(px(1.5))
                                .rounded_full()
                                .bg(p.accent_soft)
                                .text_size(ui_rem(11.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.accent)
                                .cursor_pointer()
                                .on_click(cx.listener(|view, _, window, cx| {
                                    view.open_settings_about_updates(window, cx);
                                }))
                                .child(div().size(px(5.0)).rounded_full().bg(p.accent))
                                .child(label),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(16.0))
                    .when(
                        metrics.is_composing || self.is_inline_edit_composing(cx),
                        |el| {
                            el.child(
                                div()
                                    .text_color(p.accent)
                                    .font_weight(FontWeight::MEDIUM)
                                    .child("输入法组合中"),
                            )
                        },
                    )
                    .when(self.session.is_some(), |el| {
                        let backlink_badge = self
                            .note_metadata
                            .as_ref()
                            .map(|meta| format!("{} 条反向链接", meta.backlinks.len()));
                        el.when_some(backlink_badge, |el, badge| el.child(badge))
                            .child(format!("行 {}，列 {}", metrics.line, metrics.column))
                            .child(format!("{} 字", metrics.char_count))
                            .child(encoding_text)
                    })
                    .when_some(
                        self.session
                            .is_none()
                            .then(|| {
                                self.canvas_session.as_ref().map(|c| {
                                    let zoom = (c.camera.zoom * 100.0).round() as i32;
                                    let state = if matches!(c.save_state, SaveState::Saving) {
                                        "保存中…"
                                    } else if c.dirty {
                                        "未保存"
                                    } else {
                                        "已保存"
                                    };
                                    SharedString::from(format!(
                                        "白板 · {} 节点 · {} 连线 · {}% · {}",
                                        c.doc.nodes.len(),
                                        c.doc.edges.len(),
                                        zoom,
                                        state
                                    ))
                                })
                            })
                            .flatten(),
                        |el, summary| el.child(summary),
                    )
                    .when_some(
                        self.session
                            .is_none()
                            .then(|| self.file_preview.as_ref().map(file_preview_status_summary))
                            .flatten(),
                        |el, summary| el.child(summary),
                    ),
            )
    }
}

fn build_conflict_copy_path(original: &str) -> String {
    let short = &uuid::Uuid::new_v4().to_string()[..6];
    if let Some(stem) = original.strip_suffix(".md") {
        format!("{stem}.conflict-{short}.md")
    } else if let Some(stem) = original.strip_suffix(".markdown") {
        format!("{stem}.conflict-{short}.markdown")
    } else {
        format!("{original}.conflict-{short}.md")
    }
}

static APP_LOGO: LazyLock<Arc<Image>> = LazyLock::new(|| {
    Arc::new(Image::from_bytes(
        ImageFormat::Png,
        include_bytes!("../assets/weftleaf-256.png").to_vec(),
    ))
});

/// Full-colour app mark (the same artwork as the executable icon).
pub(crate) fn app_logo(size: f32) -> impl IntoElement {
    img(APP_LOGO.clone()).size(px(size)).flex_none()
}

pub(crate) fn kbd_hint(keys: impl Into<SharedString>, p: WeftleafPalette) -> impl IntoElement {
    div()
        .flex_none()
        .px(px(6.0))
        .rounded(radius::XS)
        .border_1()
        .border_color(p.border_subtle)
        .bg(p.surface)
        .text_size(ui_rem(10.5))
        .text_color(p.text_secondary)
        .child(keys.into())
}

fn shortcut_hint(
    keys: impl Into<SharedString>,
    label: &'static str,
    p: WeftleafPalette,
) -> impl IntoElement {
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .child(kbd_hint(keys, p))
        .child(label)
}

/// Note names are shown without their Markdown extension; other files keep theirs.
pub(crate) fn display_note_name(name: &str) -> &str {
    name.strip_suffix(".md")
        .or_else(|| name.strip_suffix(".markdown"))
        .filter(|stem| !stem.is_empty())
        .unwrap_or(name)
}

pub(crate) fn favorite_entry_label(relative_path: &str) -> String {
    let file_name = relative_path.rsplit('/').next().unwrap_or(relative_path);
    if is_markdown_path(relative_path) {
        display_note_name(file_name).to_string()
    } else if is_canvas_path(relative_path) {
        strip_canvas_ext(file_name).to_string()
    } else {
        file_name.to_string()
    }
}

/// Shared row chrome for the sidebar file tree (folders and files). The fill is
/// owned by [`row_fill`], which fades hover in and out.
fn tree_row(id: SharedString, p: WeftleafPalette, selected: bool) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .h(px(30.0))
        .pl(px(4.0))
        .pr(px(8.0))
        .rounded(radius::SM)
        .text_size(ui_rem(13.5))
        .text_color(p.text_primary)
        .cursor_pointer()
        .when(selected, |el| el.font_weight(FontWeight::MEDIUM))
}

/// Smooth hover / selection fill for sidebar list rows.
fn row_fill(
    key: impl Into<gpui_kit::ElementId>,
    row: Stateful<Div>,
    p: WeftleafPalette,
    selected: bool,
) -> HoverFill {
    if selected {
        HoverFill::new(key, row, p.selected_bg, p.selected_bg)
    } else {
        HoverFill::new(key, row, p.hover_bg.opacity(0.0), p.hover_bg)
    }
}

fn tree_hint(text: &'static str, p: WeftleafPalette) -> Div {
    div()
        .px(px(8.0))
        .py(px(6.0))
        .text_size(ui_rem(12.0))
        .text_color(p.text_secondary)
        .child(text)
}

impl Drop for WeftleafApp {
    fn drop(&mut self) {
        self.service_client.shutdown();
    }
}

/// Width of the leftmost icon ribbon.
pub(crate) const RIBBON_WIDTH: f32 = 48.0;
/// Width of the file/tag sidebar panel.
pub(crate) const SIDEBAR_WIDTH: f32 = 256.0;

impl Render for WeftleafApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.palette;
        let readonly = self.session.as_ref().is_none_or(EditorSession::is_readonly);
        let show_preview = !self.graph_open
            && self.session.is_some()
            && matches!(self.view_mode, ViewMode::Split | ViewMode::Preview);
        let show_editor = !self.graph_open
            && self.session.is_some()
            && matches!(self.view_mode, ViewMode::Source | ViewMode::Split);
        let show_inspector = self.is_inspector_visible();
        let left_sidebar_progress = transition(
            "left-sidebar-open",
            if self.sidebar_open { 1.0_f32 } else { 0.0_f32 },
            motion::panel(),
            window,
            cx,
        );
        let right_sidebar_progress = transition(
            "right-sidebar-open",
            if show_inspector { 1.0_f32 } else { 0.0_f32 },
            motion::panel(),
            window,
            cx,
        );
        let left_sidebar_width = SIDEBAR_WIDTH * left_sidebar_progress;
        let left_sidebar_visible = left_sidebar_width >= 0.5;
        let right_sidebar_width = RIGHT_SIDEBAR_WIDTH * right_sidebar_progress;
        let right_sidebar_visible = right_sidebar_width >= 0.5;

        let graph_pane = if self.graph_open {
            Some(self.render_graph_workspace(window, cx))
        } else {
            None
        };
        let doc_has_mermaid = show_preview && self.active_doc_has_mermaid(cx);
        let mermaid_mode = self.mermaid_preview_mode;
        let preview_pane = if show_preview {
            Some(self.render_preview_pane(window, cx))
        } else {
            None
        };
        let inspector_pane = if right_sidebar_visible {
            Some(
                div()
                    .flex()
                    .flex_row()
                    .flex_none()
                    .justify_start()
                    .w(px(right_sidebar_width))
                    .h_full()
                    .overflow_hidden()
                    .child(self.render_right_sidebar(cx)),
            )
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
        let vault_switcher = self.render_vault_switcher_popover(cx);
        let overlay = self.render_active_overlay(window, cx);

        div()
            .id("weftleaf-root")
            .track_focus(&self.focus_handle)
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .bg(p.window_bg)
            .text_color(p.text_primary)
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                view.handle_canvas_key_down(event, window, cx);
            }))
            .on_action(cx.listener(|view, _: &SaveDocument, window, cx| {
                view.save_active_document(false, window, cx);
            }))
            .on_action(cx.listener(|view, _: &NewDocument, window, cx| {
                view.create_untitled_note(window, cx);
            }))
            .on_action(cx.listener(|view, _: &NewTab, window, cx| {
                view.request_new_empty_tab(window, cx);
            }))
            .on_action(cx.listener(|view, _: &CloseTab, window, cx| {
                view.request_close_active_tab(window, cx);
            }))
            .on_action(cx.listener(|view, _: &NextTab, window, cx| {
                view.cycle_tab(1, window, cx);
            }))
            .on_action(cx.listener(|view, _: &PrevTab, window, cx| {
                view.cycle_tab(-1, window, cx);
            }))
            .on_action(cx.listener(|view, _: &OpenVaultDialog, window, cx| {
                view.prompt_open_vault(window, cx);
            }))
            .on_action(cx.listener(|view, _: &ToggleSidebar, _, cx| {
                view.toggle_sidebar(cx);
            }))
            .on_action(cx.listener(|view, _: &QuickOpen, window, cx| {
                view.open_quick_open(window, cx);
            }))
            .on_action(cx.listener(|view, _: &GlobalSearch, window, cx| {
                view.open_global_search(None, window, cx);
            }))
            .on_action(cx.listener(|view, _: &CommandPalette, window, cx| {
                view.open_command_palette(window, cx);
            }))
            .on_action(cx.listener(|view, _: &TogglePreviewMode, window, cx| {
                view.set_view_mode(view.view_mode.cycle(), window, cx);
            }))
            .on_action(cx.listener(|view, _: &ToggleInspector, _, cx| {
                view.toggle_inspector(cx);
            }))
            .on_action(cx.listener(|view, _: &ToggleGraph, window, cx| {
                view.toggle_graph_view(window, cx);
            }))
            .on_action(cx.listener(|view, _: &NavigateBack, window, cx| {
                view.navigate_back(window, cx);
            }))
            .on_action(cx.listener(|view, _: &NavigateForward, window, cx| {
                view.navigate_forward(window, cx);
            }))
            .on_action(cx.listener(|view, _: &OpenSettings, window, cx| {
                view.open_settings_panel(window, cx);
            }))
            // ── Notes & Files ──
            .on_action(cx.listener(|view, _: &NewCanvas, window, cx| {
                view.create_untitled_canvas(window, cx);
            }))
            .on_action(cx.listener(|view, _: &ExportPdf, window, cx| {
                view.open_export_pdf_for_active_note(window, cx);
            }))
            .on_action(cx.listener(|view, _: &DuplicateActiveNote, window, cx| {
                if let Some(path) = view.active_path().map(str::to_string) {
                    view.duplicate_note_file(path, window, cx);
                }
            }))
            .on_action(cx.listener(|view, _: &ReloadActiveTab, window, cx| {
                if let Some(id) = view.tabs.active_id() {
                    view.reload_tab_from_disk(id, window, cx);
                }
            }))
            .on_action(cx.listener(|view, _: &RevealInSidebar, window, cx| {
                if let Some(path) = view.active_path().map(str::to_string) {
                    view.reveal_path_in_sidebar(path, window, cx);
                }
            }))
            .on_action(cx.listener(|view, _: &RevealInExplorer, _, cx| {
                if let Some(path) = view.active_path().map(str::to_string) {
                    view.reveal_vault_path_in_os(&path, cx);
                }
            }))
            .on_action(cx.listener(|view, _: &OpenWithSystem, _, cx| {
                if let Some(path) = view.active_path().map(str::to_string) {
                    view.open_vault_path_with_system(&path, cx);
                }
            }))
            .on_action(cx.listener(|view, _: &CopyRelativePath, _, cx| {
                if let Some(path) = view.active_path().map(str::to_string) {
                    let formatted = build_note_copy_path(&path);
                    view.copy_text_with_notice(formatted, "已复制相对路径", cx);
                }
            }))
            .on_action(cx.listener(|view, _: &CopyWikilink, _, cx| {
                if let Some(path) = view.active_path().map(str::to_string) {
                    let link = build_wikilink_text(&path);
                    view.copy_text_with_notice(link, "已复制双链", cx);
                }
            }))
            .on_action(cx.listener(|view, _: &RefreshFileTree, window, cx| {
                view.refresh_file_tree(window, cx);
            }))
            // ── Tabs ──
            .on_action(cx.listener(|view, _: &CloseOtherTabs, window, cx| {
                if let Some(id) = view.tabs.active_id() {
                    view.request_close_other_tabs(id, window, cx);
                }
            }))
            .on_action(cx.listener(|view, _: &CloseTabsToRight, window, cx| {
                if let Some(id) = view.tabs.active_id() {
                    view.request_close_tabs_to_right(id, window, cx);
                }
            }))
            .on_action(cx.listener(|view, _: &CloseAllTabs, window, cx| {
                view.request_close_all_tabs(window, cx);
            }))
            .on_action(cx.listener(|view, _: &TogglePinTab, _, cx| {
                if let Some(id) = view.tabs.active_id() {
                    view.toggle_pin_tab(id, cx);
                }
            }))
            .on_action(cx.listener(|view, _: &DuplicateTab, window, cx| {
                if let Some(id) = view.tabs.active_id() {
                    view.duplicate_tab_action(id, window, cx);
                }
            }))
            .on_action(cx.listener(|view, _: &SwitchFirstTab, window, cx| {
                view.switch_tab_edge(true, window, cx);
            }))
            .on_action(cx.listener(|view, _: &SwitchLastTab, window, cx| {
                view.switch_tab_edge(false, window, cx);
            }))
            // ── View & Layout ──
            .on_action(cx.listener(|view, _: &ModeSource, window, cx| {
                view.set_view_mode(ViewMode::Source, window, cx);
            }))
            .on_action(cx.listener(|view, _: &ModeSplit, window, cx| {
                view.set_view_mode(ViewMode::Split, window, cx);
            }))
            .on_action(cx.listener(|view, _: &ModePreview, window, cx| {
                view.set_view_mode(ViewMode::Preview, window, cx);
            }))
            .on_action(cx.listener(|view, _: &ToggleMermaidMode, _, cx| {
                view.set_mermaid_preview_mode(view.mermaid_preview_mode.toggle(), cx);
            }))
            .on_action(cx.listener(|view, _: &ToggleOutlineSearch, window, cx| {
                view.toggle_outline_search(window, cx);
            }))
            .on_action(cx.listener(|view, _: &LocateActiveHeading, window, cx| {
                view.locate_active_outline_heading(window, cx);
            }))
            .on_action(cx.listener(|view, _: &FocusSidebarFilter, window, cx| {
                view.focus_sidebar_filter(window, cx);
            }))
            .on_action(cx.listener(|view, _: &SidebarTabFiles, _, cx| {
                view.select_sidebar_tab(SidebarTab::Files, cx);
            }))
            .on_action(cx.listener(|view, _: &SidebarTabFavorites, _, cx| {
                view.select_sidebar_tab(SidebarTab::Favorites, cx);
            }))
            .on_action(cx.listener(|view, _: &InspectorTabOutline, window, cx| {
                view.open_inspector_tab(InspectorTab::Outline, window, cx);
            }))
            .on_action(cx.listener(|view, _: &InspectorTabBacklinks, window, cx| {
                view.open_inspector_tab(InspectorTab::Backlinks, window, cx);
            }))
            .on_action(cx.listener(|view, _: &InspectorTabOutgoingLinks, window, cx| {
                view.open_inspector_tab(InspectorTab::OutgoingLinks, window, cx);
            }))
            .on_action(cx.listener(|view, _: &InspectorTabTags, window, cx| {
                view.open_inspector_tab(InspectorTab::Tags, window, cx);
            }))
            .on_action(cx.listener(|view, _: &InspectorTabProperties, window, cx| {
                view.open_inspector_tab(InspectorTab::Properties, window, cx);
            }))
            .on_action(cx.listener(|view, _: &ToggleLineNumbers, window, cx| {
                view.toggle_editor_line_numbers(window, cx);
            }))
            .on_action(cx.listener(|view, _: &ToggleSoftWrap, window, cx| {
                view.toggle_editor_soft_wrap(window, cx);
            }))
            // ── Editor Markdown Formatting ──
            .on_action(cx.listener(|view, _: &InsertBold, window, cx| {
                view.apply_editor_wrap("**", "**", "粗体文本", window, cx);
            }))
            .on_action(cx.listener(|view, _: &InsertItalic, window, cx| {
                view.apply_editor_wrap("*", "*", "斜体文本", window, cx);
            }))
            .on_action(cx.listener(|view, _: &InsertStrikethrough, window, cx| {
                view.apply_editor_wrap("~~", "~~", "删除线", window, cx);
            }))
            .on_action(cx.listener(|view, _: &InsertInlineCode, window, cx| {
                view.apply_editor_wrap("`", "`", "code", window, cx);
            }))
            .on_action(cx.listener(|view, _: &InsertCodeBlock, window, cx| {
                view.apply_editor_snippet("```\n\n```", Some(4..4), window, cx);
            }))
            .on_action(cx.listener(|view, _: &InsertWikilink, window, cx| {
                view.apply_editor_wrap("[[", "]]", "笔记名", window, cx);
            }))
            .on_action(cx.listener(|view, _: &InsertLink, window, cx| {
                view.apply_editor_wrap("[", "](https://)", "链接文本", window, cx);
            }))
            .on_action(cx.listener(|view, _: &InsertHeading1, window, cx| {
                view.apply_editor_line_prefix("# ", window, cx);
            }))
            .on_action(cx.listener(|view, _: &InsertHeading2, window, cx| {
                view.apply_editor_line_prefix("## ", window, cx);
            }))
            .on_action(cx.listener(|view, _: &InsertHeading3, window, cx| {
                view.apply_editor_line_prefix("### ", window, cx);
            }))
            .on_action(cx.listener(|view, _: &InsertBulletList, window, cx| {
                view.apply_editor_line_prefix("- ", window, cx);
            }))
            .on_action(cx.listener(|view, _: &InsertOrderedList, window, cx| {
                view.apply_editor_line_prefix("1. ", window, cx);
            }))
            .on_action(cx.listener(|view, _: &InsertTaskItem, window, cx| {
                view.apply_editor_line_prefix("- [ ] ", window, cx);
            }))
            .on_action(cx.listener(|view, _: &InsertBlockquote, window, cx| {
                view.apply_editor_line_prefix("> ", window, cx);
            }))
            .on_action(cx.listener(|view, _: &InsertHorizontalRule, window, cx| {
                view.apply_editor_snippet("\n---\n", None, window, cx);
            }))
            // ── Appearance & Zoom ──
            .on_action(cx.listener(|view, _: &CycleTheme, window, cx| {
                view.cycle_theme(window, cx);
            }))
            .on_action(cx.listener(|view, _: &ThemeLight, window, cx| {
                view.set_theme_preference(ThemePreference::Light, window, cx);
            }))
            .on_action(cx.listener(|view, _: &ThemeDark, window, cx| {
                view.set_theme_preference(ThemePreference::Dark, window, cx);
            }))
            .on_action(cx.listener(|view, _: &ThemeSystem, window, cx| {
                view.set_theme_preference(ThemePreference::System, window, cx);
            }))
            .on_action(cx.listener(|view, _: &IncreaseFontSize, window, cx| {
                view.adjust_note_font_size(1.0, window, cx);
            }))
            .on_action(cx.listener(|view, _: &DecreaseFontSize, window, cx| {
                view.adjust_note_font_size(-1.0, window, cx);
            }))
            .on_action(cx.listener(|view, _: &ResetFontSize, window, cx| {
                view.reset_note_font_size(window, cx);
            }))
            .on_action(cx.listener(|view, _: &ZoomInUi, window, cx| {
                view.adjust_ui_zoom(0.05, window, cx);
            }))
            .on_action(cx.listener(|view, _: &ZoomOutUi, window, cx| {
                view.adjust_ui_zoom(-0.05, window, cx);
            }))
            .on_action(cx.listener(|view, _: &ZoomResetUi, window, cx| {
                view.reset_ui_zoom(window, cx);
            }))
            // ── Vault, AI Memory & System ──
            .on_action(cx.listener(|view, _: &ManageVaults, window, cx| {
                view.open_vault_manager(VaultManagerPage::Home, window, cx);
            }))
            .on_action(cx.listener(|view, _: &ToggleVaultSwitcher, window, cx| {
                view.toggle_vault_switcher(window, cx);
            }))
            .on_action(cx.listener(|view, _: &SwitchDomainNotes, window, cx| {
                view.switch_workspace_domain(WorkspaceDomain::Notes, window, cx);
            }))
            .on_action(cx.listener(|view, _: &SwitchDomainMemory, window, cx| {
                view.switch_workspace_domain(WorkspaceDomain::Memory, window, cx);
            }))
            .on_action(cx.listener(|view, _: &OpenAiMemoryBindings, window, cx| {
                view.open_settings_ai_bindings(window, cx);
            }))
            .on_action(cx.listener(|view, _: &OpenShortcutsSettings, window, cx| {
                view.open_settings_shortcuts(window, cx);
            }))
            .on_action(cx.listener(|view, _: &TriggerIndexScan, window, cx| {
                view.trigger_active_vault_scan(window, cx);
            }))
            .on_action(cx.listener(|view, _: &RebuildIndex, window, cx| {
                view.rebuild_active_vault_index(window, cx);
            }))
            .on_action(cx.listener(|view, _: &RefreshDaemon, _, cx| {
                view.refresh_daemon_status(cx);
            }))
            .on_action(cx.listener(|view, _: &CheckForUpdates, window, cx| {
                view.open_settings_about_updates(window, cx);
                view.check_for_updates(true, window, cx);
            }))
            .on_action(cx.listener(|view, _: &QuitAll, window, cx| {
                view.request_full_quit(window, cx);
            }))
            .on_action(cx.listener(|view, _: &CloseOverlay, window, cx| {
                if view.vault_switcher_open {
                    view.close_vault_switcher(cx);
                } else if matches!(view.active_overlay, Some(ActiveOverlay::Settings))
                    && view.settings.active_font_picker.is_some()
                {
                    view.close_font_picker(window, cx);
                } else if matches!(view.active_overlay, Some(ActiveOverlay::Settings))
                    && view.settings.active_release_notes
                {
                    view.close_release_notes(window, cx);
                } else if matches!(view.active_overlay, Some(ActiveOverlay::VaultManager))
                    && view.vault_manager.page == VaultManagerPage::Create
                {
                    view.back_to_vault_manager_home(window, cx);
                } else if matches!(
                    view.active_overlay,
                    Some(ActiveOverlay::ExportPdf(ref d)) if d.pending_conflict.is_some()
                ) {
                    view.cancel_pending_pdf_conflict(cx);
                } else if view.active_overlay.is_some() {
                    view.close_active_overlay(window, cx);
                } else if view.graph_open && view.graph.settings_open {
                    view.graph.settings_open = false;
                    view.graph.active_color_picker = None;
                    cx.notify();
                } else if view.inline_title_edit.is_some() {
                    view.cancel_inline_title_edit(window, cx);
                } else if view.inline_edit.is_some() {
                    view.close_inline_block_edit(window, cx);
                } else if view.canvas_ui.inline_edit.is_some() {
                    view.commit_canvas_inline_edit(window, cx);
                } else if view.canvas_ui.note_picker_open || view.canvas_ui.link_modal_open {
                    view.close_canvas_popovers(cx);
                    view.restore_focus(window, cx);
                } else if let Some(canvas) = view.canvas_session.as_mut()
                    && canvas.is_dragging()
                {
                    canvas.cancel_drag();
                    cx.notify();
                } else if let Some(canvas) = view.canvas_session.as_mut()
                    && (!canvas.selected_nodes.is_empty() || canvas.selected_edge.is_some())
                {
                    canvas.clear_selection();
                    cx.notify();
                } else if view.outline_search_open {
                    view.toggle_outline_search(window, cx);
                }
            }))
            .on_action(cx.listener(|view, _: &InputEscape, window, cx| {
                if view.vault_switcher_open {
                    view.close_vault_switcher(cx);
                } else if matches!(view.active_overlay, Some(ActiveOverlay::Settings))
                    && view.settings.active_font_picker.is_some()
                {
                    view.close_font_picker(window, cx);
                } else if matches!(view.active_overlay, Some(ActiveOverlay::Settings))
                    && view.settings.active_release_notes
                {
                    view.close_release_notes(window, cx);
                } else if matches!(view.active_overlay, Some(ActiveOverlay::VaultManager))
                    && view.vault_manager.page == VaultManagerPage::Create
                {
                    view.back_to_vault_manager_home(window, cx);
                } else if matches!(
                    view.active_overlay,
                    Some(ActiveOverlay::ExportPdf(ref d)) if d.pending_conflict.is_some()
                ) {
                    view.cancel_pending_pdf_conflict(cx);
                } else if view.active_overlay.is_some() {
                    view.close_active_overlay(window, cx);
                } else if view.graph_open && view.graph.settings_open {
                    view.graph.settings_open = false;
                    view.graph.active_color_picker = None;
                    cx.notify();
                } else if view.inline_title_edit.is_some() {
                    view.cancel_inline_title_edit(window, cx);
                } else if view.inline_edit.is_some() {
                    view.close_inline_block_edit(window, cx);
                } else if view.canvas_ui.inline_edit.is_some() {
                    view.commit_canvas_inline_edit(window, cx);
                } else if view.canvas_ui.note_picker_open || view.canvas_ui.link_modal_open {
                    view.close_canvas_popovers(cx);
                    view.restore_focus(window, cx);
                } else if let Some(canvas) = view.canvas_session.as_mut()
                    && canvas.is_dragging()
                {
                    canvas.cancel_drag();
                    cx.notify();
                } else if let Some(canvas) = view.canvas_session.as_mut()
                    && (!canvas.selected_nodes.is_empty() || canvas.selected_edge.is_some())
                {
                    canvas.clear_selection();
                    cx.notify();
                } else if view.outline_search_open {
                    view.toggle_outline_search(window, cx);
                }
            }))
            .child(self.render_top_bar(
                left_sidebar_progress,
                right_sidebar_progress,
                window,
                cx,
            ))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(self.render_ribbon(window, cx))
                    .when(left_sidebar_visible, |el| {
                        el.child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_none()
                                .justify_end()
                                .w(px(left_sidebar_width))
                                .h_full()
                                .overflow_hidden()
                                .child(self.render_sidebar(cx)),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .bg(p.panel_bg)
                            .when(!self.graph_open && !canvas_open, |el| {
                                el.px(px(18.0)).py(px(12.0)).gap(px(10.0))
                            })
                            .child(self.render_banners(cx))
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
                                    .when_some(
                                        self.render_memory_governance_bar(session, cx),
                                        |el, bar| el.child(bar),
                                    )
                                    .child({
                                        let quick_font_enabled =
                                            self.user_config.quick_font_size_adjustment
                                                && self.active_overlay.is_none()
                                                && !self.vault_switcher_open;
                                        let editor_font_family =
                                            resolve_text_font(&self.user_config, cx);
                                        let editor_font_size = self.user_config.editor_font_size
                                            * self.user_config.ui_zoom;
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
                                                        if view
                                                            .user_config
                                                            .quick_font_size_adjustment
                                                            && view.active_overlay.is_none()
                                                            && !view.vault_switcher_open
                                                            && event.delta.abs() >= 0.04
                                                        {
                                                            let step = if event.delta > 0.0 {
                                                                1.0
                                                            } else {
                                                                -1.0
                                                            };
                                                            view.adjust_note_font_size(
                                                                step, window, cx,
                                                            );
                                                            cx.stop_propagation();
                                                        }
                                                    },
                                                ))
                                            })
                                            .when(show_editor, |row| {
                                                let weak_for_paste = cx.entity().downgrade();
                                                let compact_title =
                                                    self.view_mode == ViewMode::Split;
                                                row.child(
                                                    div()
                                                        .flex()
                                                        .flex_col()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .min_h_0()
                                                        .h_full()
                                                        .child(self.render_source_document_title(
                                                            session,
                                                            &p,
                                                            compact_title,
                                                            cx,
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
                                                                            move |clipboard,
                                                                                  window,
                                                                                  cx| {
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
                                                )
                                            })
                                            .when_some(preview_pane, |row, prev| {
                                                row.child(
                                                    div()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .min_h_0()
                                                        .h_full()
                                                        .when(show_editor, |d| {
                                                            d.border_l_1().border_color(p.border)
                                                        })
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
                                                                move |event: &ScrollEvent,
                                                                      phase,
                                                                      window,
                                                                      cx| {
                                                                    if phase
                                                                        == DispatchPhase::Capture
                                                                        && event.modifiers.control
                                                                        && bounds
                                                                            .contains(&event.position)
                                                                    {
                                                                        let y_dir = match event.delta
                                                                        {
                                                                            ScrollDelta::Lines(
                                                                                pt,
                                                                            ) => pt.y,
                                                                            ScrollDelta::Pixels(
                                                                                pt,
                                                                            ) => f32::from(pt.y),
                                                                        };
                                                                        if y_dir.abs()
                                                                            > f32::EPSILON
                                                                        {
                                                                            let step =
                                                                                if y_dir > 0.0 {
                                                                                    1.0
                                                                                } else {
                                                                                    -1.0
                                                                                };
                                                                            let _ = weak.update(
                                                                                cx,
                                                                                |view, cx| {
                                                                                    if view
                                                                                        .user_config
                                                                                        .quick_font_size_adjustment
                                                                                        && view
                                                                                            .active_overlay
                                                                                            .is_none()
                                                                                        && !view
                                                                                            .vault_switcher_open
                                                                                        && !view
                                                                                            .graph_open
                                                                                    {
                                                                                        view.adjust_note_font_size(
                                                                                            step,
                                                                                            window,
                                                                                            cx,
                                                                                        );
                                                                                    }
                                                                                },
                                                                            );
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
                                    self.session.is_none()
                                        && self.file_preview.is_none()
                                        && self.preview_loading,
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
                                    self.session.is_none()
                                        && self.file_preview.is_none()
                                        && !self.preview_loading,
                                    |el| {
                                        el.child(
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
                                                        .child(if self.tabs.active().is_some_and(|t| t.target.is_empty()) {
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
                                                                    "empty-new-note",
                                                                    WeftleafIcon::FilePlus,
                                                                    "新建笔记",
                                                                    icon_size::BUTTON_LABEL,
                                                                    false,
                                                                )
                                                                .primary()
                                                                .on_click(cx.listener(
                                                                    |view, _, window, cx| {
                                                                        view.create_untitled_note(
                                                                            window, cx,
                                                                        );
                                                                    },
                                                                )),
                                                            )
                                                            .child(
                                                                labeled_icon_button(
                                                                    "empty-quick-open",
                                                                    WeftleafIcon::FileSearch,
                                                                    "快速打开",
                                                                    icon_size::BUTTON_LABEL,
                                                                    false,
                                                                )
                                                                .outline()
                                                                .on_click(cx.listener(
                                                                    |view, _, window, cx| {
                                                                        view.open_quick_open(
                                                                            window, cx,
                                                                        );
                                                                    },
                                                                )),
                                                            )
                                                            .child(
                                                                labeled_icon_button(
                                                                    "empty-new-canvas",
                                                                    WeftleafIcon::LayoutDashboard,
                                                                    "新建白板",
                                                                    icon_size::BUTTON_LABEL,
                                                                    false,
                                                                )
                                                                .outline()
                                                                .on_click(cx.listener(
                                                                    |view, _, window, cx| {
                                                                        view.create_untitled_canvas(
                                                                            window, cx,
                                                                        );
                                                                    },
                                                                )),
                                                            )
                                                            .child(
                                                                labeled_icon_button(
                                                                    "empty-open-graph",
                                                                    WeftleafIcon::GitFork,
                                                                    "关系图谱",
                                                                    icon_size::BUTTON_LABEL,
                                                                    false,
                                                                )
                                                                .outline()
                                                                .on_click(cx.listener(
                                                                    |view, _, window, cx| {
                                                                        view.open_graph_view(
                                                                            true, window, cx,
                                                                        );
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
                                                                    "empty-manage-vaults",
                                                                    WeftleafIcon::Vault,
                                                                    "管理 / 新建仓库",
                                                                    icon_size::BUTTON_HERO,
                                                                    false,
                                                                )
                                                                .primary()
                                                                .h(px(34.0))
                                                                .on_click(cx.listener(
                                                                    |view, _, window, cx| {
                                                                        view.open_vault_manager(
                                                                            VaultManagerPage::Home,
                                                                            window,
                                                                            cx,
                                                                        );
                                                                    },
                                                                )),
                                                            )
                                                            .child(
                                                                labeled_icon_button(
                                                                    "empty-open-vault",
                                                                    WeftleafIcon::FolderOpen,
                                                                    "打开本地文件夹",
                                                                    icon_size::BUTTON_HERO,
                                                                    false,
                                                                )
                                                                .outline()
                                                                .h(px(34.0))
                                                                .on_click(cx.listener(
                                                                    |view, _, window, cx| {
                                                                        view.prompt_open_vault(
                                                                            window, cx,
                                                                        );
                                                                    },
                                                                )),
                                                            ),
                                                    )
                                                })
                                                .when(self.user_config.shortcuts.enabled, |el| {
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
                                                            effective_shortcut_label_display(
                                                                &self.user_config.shortcuts,
                                                                id,
                                                            )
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
                                                                    active_hints.into_iter().map(
                                                                        |(keys, label)| {
                                                                            shortcut_hint(
                                                                                keys, label, p,
                                                                            )
                                                                        },
                                                                    ),
                                                                ),
                                                        )
                                                    })
                                                }),
                                        )
                                    },
                                )
                            }),
                    )
                    .when_some(inspector_pane, |el, insp| el.child(insp)),
            )
            .child(self.render_status_bar(cx))
            .when_some(vault_switcher, |el, popover| el.child(popover))
            .when_some(overlay, |el, modal| el.child(modal))
    }
}

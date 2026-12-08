//! Modal Settings Panel (`设置`), opened from the bottom of the left sidebar
//! rail, `Ctrl+,`, or the Command Palette.
//!
//! Organized into a clean single-level sidebar (`关于` / `外观` / `界面` /
//! `编辑器` / `文件与链接` / `快捷键`) with bold section headings over elevated
//! rounded cards and inset hairline row dividers. Every numeric adjustment uses
//! a continuous/stepped slider paired with a live readout and one-click reset.
//!
//! Every control maps directly to real persisted `UserConfig` fields or live
//! `weftleafd` IPC actions — no placeholder toggles or mocked metrics.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::select::{SearchableVec, Select, SelectEvent, SelectItem, SelectState};
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Disableable as _, IndexPath, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnimationExt as _, AnyElement, App, AppContext as _, Context, Div, Entity, FontWeight,
    InteractiveElement as _, IntoElement, Keystroke, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, div, px, rgb,
};
use weftleaf_core::{
    AUTO_SAVE_DELAY_MS_MIN, AutoUpdateMode, EDITOR_FONT_SIZE_MAX, EDITOR_FONT_SIZE_MIN,
    EDITOR_LINE_HEIGHT_MAX, EDITOR_LINE_HEIGHT_MIN, EDITOR_TAB_SIZE_MAX, EDITOR_TAB_SIZE_MIN,
    IndexState, PREVIEW_FONT_SIZE_MAX, PREVIEW_FONT_SIZE_MIN, PREVIEW_LINE_HEIGHT_MAX,
    PREVIEW_LINE_HEIGHT_MIN, PREVIEW_MAX_WIDTH_MAX, PREVIEW_MAX_WIDTH_MIN, ShortcutSettings,
    UI_ZOOM_MAX, UI_ZOOM_MIN, UpdateDownloadSource, UserConfig, format_keystroke_compact, format_keystroke_display,
    format_relative_check_time, format_transfer_bytes,
};
use weftleaf_markdown::{MarkdownDocument, MarkdownTheme, MarkdownView};

use crate::commands::{
    SHORTCUT_COMMANDS, ShortcutCommandMeta, apply_keybindings, detect_shortcut_conflicts,
    find_command_meta, keystroke_from_gpui,
};

use crate::icons::{
    WeftleafIcon, compact_icon_button, icon_size, labeled_icon_button, sized_icon,
    status_bar_icon_button,
};
use crate::theme::{
    ThemePreference, ThemePreset, WeftleafPalette, default_mono_font_family,
    default_text_font_family, default_ui_font_family, installed_font_names, match_installed_font,
    radius, resolve_mono_font, resolve_text_font, resolve_ui_font, ui_rem,
};
use crate::ui::{HoverFill, Segmented, SpringHighlight, elevation, mix, motion};
use crate::updater::{GITHUB_RELEASES_PAGE_URL, UpdateState, current_app_version, now_unix_secs};
use crate::view_models::{ActiveOverlay, SettingsSection, ViewMode};
use crate::views::{WeftleafApp, app_logo, kbd_hint};

const AUTO_SAVE_SLIDER_MAX_MS: f32 = 5_000.0;
const IDLE_SHUTDOWN_SLIDER_MAX_SECS: f32 = 600.0;
const FONT_LIST_RENDER_LIMIT: usize = 120;

const RECOMMENDED_UI_FONTS: &[&str] = &[
    "Microsoft YaHei UI",
    "Microsoft YaHei",
    "Segoe UI",
    "PingFang SC",
    "Noto Sans SC",
    "Source Han Sans SC",
    "HarmonyOS Sans SC",
    "Inter",
    "MiSans",
    "Sarasa UI SC",
];

const RECOMMENDED_TEXT_FONTS: &[&str] = &[
    "Microsoft YaHei UI",
    "Microsoft YaHei",
    "LXGW WenKai",
    "Noto Serif SC",
    "Source Han Serif SC",
    "FangSong",
    "KaiTi",
    "SimSun",
    "Georgia",
    "Segoe UI",
    "Inter",
];

const RECOMMENDED_MONO_FONTS: &[&str] = &[
    "Cascadia Mono",
    "Cascadia Code",
    "JetBrains Mono",
    "Fira Code",
    "Consolas",
    "Maple Mono",
    "Sarasa Mono SC",
    "Source Code Pro",
    "Courier New",
];

/// Which font family slot is currently open in the drill-down font picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FontSlot {
    Interface,
    Text,
    Monospace,
}

impl FontSlot {
    pub const fn title(self) -> &'static str {
        match self {
            Self::Interface => "界面字体",
            Self::Text => "正文字体",
            Self::Monospace => "等宽字体",
        }
    }

    pub const fn description(self) -> &'static str {
        match self {
            Self::Interface => {
                "设置笺织界面字体。在不指定其他字体的情况下，该字体将成为笺织的基础字体。"
            }
            Self::Text => "设置编辑视图和阅读视图中笔记正文的字体。",
            Self::Monospace => "设置代码块、元数据 (Frontmatter) 源码等文本的字体。",
        }
    }

    pub const fn recommended(self) -> &'static [&'static str] {
        match self {
            Self::Interface => RECOMMENDED_UI_FONTS,
            Self::Text => RECOMMENDED_TEXT_FONTS,
            Self::Monospace => RECOMMENDED_MONO_FONTS,
        }
    }

    pub fn configured(self, cfg: &UserConfig) -> Option<&str> {
        match self {
            Self::Interface => cfg.ui_font_family.as_deref(),
            Self::Text => cfg.text_font_family.as_deref(),
            Self::Monospace => cfg.mono_font_family.as_deref(),
        }
    }

    pub fn set_configured(self, cfg: &mut UserConfig, value: Option<String>) {
        match self {
            Self::Interface => cfg.ui_font_family = value,
            Self::Text => cfg.text_font_family = value,
            Self::Monospace => cfg.mono_font_family = value,
        }
    }

    pub fn effective(self, cfg: &UserConfig, cx: &App) -> SharedString {
        match self {
            Self::Interface => resolve_ui_font(cfg, cx),
            Self::Text => resolve_text_font(cfg, cx),
            Self::Monospace => resolve_mono_font(cfg, cx),
        }
    }

    pub fn default_hint(self, cfg: &UserConfig, cx: &App) -> String {
        match self {
            Self::Interface => format!("系统默认（{}）", default_ui_font_family(cx)),
            Self::Text => {
                if let Some(ui) = cfg.ui_font_family.as_deref() {
                    format!("跟随界面字体（{ui}）")
                } else {
                    format!("默认（{}）", default_text_font_family(cx))
                }
            }
            Self::Monospace => format!("默认（{}）", default_mono_font_family(cx)),
        }
    }
}

/// Select option wrapper for [`AutoUpdateMode`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateModeOption(pub AutoUpdateMode);

impl SelectItem for UpdateModeOption {
    type Value = AutoUpdateMode;

    fn title(&self) -> SharedString {
        self.0.label().into()
    }

    fn value(&self) -> &Self::Value {
        &self.0
    }
}

/// Select option wrapper for [`UpdateDownloadSource`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateSourceOption(pub UpdateDownloadSource);

impl SelectItem for UpdateSourceOption {
    type Value = UpdateDownloadSource;

    fn title(&self) -> SharedString {
        self.0.label().into()
    }

    fn value(&self) -> &Self::Value {
        &self.0
    }
}

/// Filter tab selected inside Settings → 快捷键.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ShortcutFilterMode {
    #[default]
    All,
    Assigned,
    Unassigned,
    Custom,
    Conflicts,
}

impl ShortcutFilterMode {
    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "全部",
            Self::Assigned => "已分配",
            Self::Unassigned => "未分配",
            Self::Custom => "自定义",
            Self::Conflicts => "冲突",
        }
    }
}

/// Interactive state for the settings panel (all continuous sliders, update selects, shortcuts editor, and drill-downs).
pub struct SettingsViewState {
    pub active_font_picker: Option<FontSlot>,
    pub active_release_notes: bool,
    pub font_search_input: Entity<InputState>,
    pub shortcut_search_input: Entity<InputState>,
    pub inbox_folder_input: Entity<InputState>,
    pub shortcut_filter_mode: ShortcutFilterMode,
    pub shortcut_recording_command: Option<&'static str>,
    pub shortcut_recording_replace_chord: Option<String>,
    pub shortcut_hotkey_filter_listening: bool,
    pub shortcut_hotkey_filter_chord: Option<String>,
    pub shortcut_feedback_error: Option<String>,
    pub select_update_mode: Entity<SelectState<SearchableVec<UpdateModeOption>>>,
    pub select_update_source: Entity<SelectState<SearchableVec<UpdateSourceOption>>>,
    pub slider_font_size: Entity<SliderState>,
    pub slider_ui_zoom: Entity<SliderState>,
    pub slider_editor_font_size: Entity<SliderState>,
    pub slider_editor_line_height: Entity<SliderState>,
    pub slider_editor_tab_size: Entity<SliderState>,
    pub slider_preview_font_size: Entity<SliderState>,
    pub slider_preview_line_height: Entity<SliderState>,
    pub slider_preview_max_width: Entity<SliderState>,
    pub slider_auto_save_delay: Entity<SliderState>,
    pub slider_idle_shutdown: Entity<SliderState>,
    _subscriptions: Vec<Subscription>,
}

impl SettingsViewState {
    pub fn new(initial: &UserConfig, window: &mut Window, cx: &mut Context<WeftleafApp>) -> Self {
        let font_search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("搜索已安装的系统字体…"));
        let shortcut_search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("搜索快捷键或命令…"));
        let initial_inbox_folder = initial.inbox_folder.clone();
        let inbox_folder_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("默认 Inbox")
                .default_value(initial_inbox_folder)
        });

        let initial_update_mode = AutoUpdateMode::from_config_str(&initial.update_auto_mode);
        let initial_mode_idx = AutoUpdateMode::ALL
            .iter()
            .position(|&m| m == initial_update_mode)
            .unwrap_or(0);
        let select_update_mode = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(
                    AutoUpdateMode::ALL
                        .iter()
                        .copied()
                        .map(UpdateModeOption)
                        .collect::<Vec<_>>(),
                ),
                Some(IndexPath::new(initial_mode_idx)),
                window,
                cx,
            )
        });

        let initial_update_source =
            UpdateDownloadSource::from_config_str(&initial.update_download_source);
        let initial_source_idx = UpdateDownloadSource::ALL
            .iter()
            .position(|&s| s == initial_update_source)
            .unwrap_or(0);
        let select_update_source = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(
                    UpdateDownloadSource::ALL
                        .iter()
                        .copied()
                        .map(UpdateSourceOption)
                        .collect::<Vec<_>>(),
                ),
                Some(IndexPath::new(initial_source_idx)),
                window,
                cx,
            )
        });

        let slider_font_size = cx.new(|_| {
            SliderState::new()
                .min(EDITOR_FONT_SIZE_MIN)
                .max(EDITOR_FONT_SIZE_MAX)
                .step(1.0)
                .default_value(initial.editor_font_size.round())
        });
        let slider_ui_zoom = cx.new(|_| {
            SliderState::new()
                .min(UI_ZOOM_MIN)
                .max(UI_ZOOM_MAX)
                .step(0.05)
                .default_value(initial.ui_zoom)
        });
        let slider_editor_font_size = cx.new(|_| {
            SliderState::new()
                .min(EDITOR_FONT_SIZE_MIN)
                .max(EDITOR_FONT_SIZE_MAX)
                .step(0.5)
                .default_value(initial.editor_font_size)
        });
        let slider_editor_line_height = cx.new(|_| {
            SliderState::new()
                .min(EDITOR_LINE_HEIGHT_MIN)
                .max(EDITOR_LINE_HEIGHT_MAX)
                .step(0.05)
                .default_value(initial.editor_line_height)
        });
        let slider_editor_tab_size = cx.new(|_| {
            SliderState::new()
                .min(f32::from(EDITOR_TAB_SIZE_MIN))
                .max(f32::from(EDITOR_TAB_SIZE_MAX))
                .step(1.0)
                .default_value(f32::from(initial.editor_tab_size))
        });
        let slider_preview_font_size = cx.new(|_| {
            SliderState::new()
                .min(PREVIEW_FONT_SIZE_MIN)
                .max(PREVIEW_FONT_SIZE_MAX)
                .step(0.5)
                .default_value(initial.preview_font_size)
        });
        let slider_preview_line_height = cx.new(|_| {
            SliderState::new()
                .min(PREVIEW_LINE_HEIGHT_MIN)
                .max(PREVIEW_LINE_HEIGHT_MAX)
                .step(0.02)
                .default_value(initial.preview_line_height)
        });
        let slider_preview_max_width = cx.new(|_| {
            SliderState::new()
                .min(PREVIEW_MAX_WIDTH_MIN)
                .max(PREVIEW_MAX_WIDTH_MAX)
                .step(20.0)
                .default_value(initial.preview_max_width)
        });
        let slider_auto_save_delay = cx.new(|_| {
            SliderState::new()
                .min(AUTO_SAVE_DELAY_MS_MIN as f32)
                .max(AUTO_SAVE_SLIDER_MAX_MS)
                .step(100.0)
                .default_value((initial.auto_save_delay_ms as f32).min(AUTO_SAVE_SLIDER_MAX_MS))
        });
        let slider_idle_shutdown = cx.new(|_| {
            SliderState::new()
                .min(0.0)
                .max(IDLE_SHUTDOWN_SLIDER_MAX_SECS)
                .step(30.0)
                .default_value(
                    (initial.idle_shutdown_secs as f32).min(IDLE_SHUTDOWN_SLIDER_MAX_SECS),
                )
        });

        let mut subs = Vec::with_capacity(13);

        subs.push(cx.subscribe_in(
            &select_update_mode,
            window,
            |view, _, event: &SelectEvent<SearchableVec<UpdateModeOption>>, window, cx| {
                let SelectEvent::Confirm(Some(mode)) = *event else {
                    return;
                };
                view.user_config.update_auto_mode = mode.as_config_str().to_string();
                view.persist_user_config(cx);
                if mode.auto_downloads()
                    && let UpdateState::Available { release } = &view.update_state
                    && release.asset_url.is_some()
                {
                    let release = release.clone();
                    view.start_update_download(release, window, cx);
                    return;
                }
                cx.notify();
            },
        ));

        subs.push(cx.subscribe_in(
            &select_update_source,
            window,
            |view, _, event: &SelectEvent<SearchableVec<UpdateSourceOption>>, _window, cx| {
                let SelectEvent::Confirm(Some(source)) = *event else {
                    return;
                };
                view.user_config.update_download_source = source.as_config_str().to_string();
                view.persist_user_config(cx);
                cx.notify();
            },
        ));

        subs.push(
            cx.subscribe_in(&font_search_input, window, |_view, _, event, _, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
        );

        subs.push(
            cx.subscribe_in(&shortcut_search_input, window, |_view, _, event, _, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
        );

        // Unified note font size slider (的外观 -> 字体 -> 字体大小): adjusts both editor & preview together.
        subs.push(cx.subscribe_in(
            &slider_font_size,
            window,
            |view, _, event: &SliderEvent, window, cx| {
                let (raw, persist) = match *event {
                    SliderEvent::Change(v) => (v.end(), false),
                    SliderEvent::Release(v) => (v.end(), true),
                };
                let size = raw
                    .round()
                    .clamp(EDITOR_FONT_SIZE_MIN, EDITOR_FONT_SIZE_MAX);
                view.user_config.editor_font_size = size;
                view.user_config.preview_font_size =
                    size.clamp(PREVIEW_FONT_SIZE_MIN, PREVIEW_FONT_SIZE_MAX);
                view.settings.slider_editor_font_size.update(cx, |s, cx| {
                    s.set_value(view.user_config.editor_font_size, window, cx)
                });
                view.settings.slider_preview_font_size.update(cx, |s, cx| {
                    s.set_value(view.user_config.preview_font_size, window, cx)
                });
                view.apply_runtime_preferences_with_persist(persist, window, cx);
            },
        ));

        subs.push(cx.subscribe_in(
            &slider_ui_zoom,
            window,
            |view, _, event: &SliderEvent, window, cx| {
                let (raw, persist) = match *event {
                    SliderEvent::Change(v) => (v.end(), false),
                    SliderEvent::Release(v) => (v.end(), true),
                };
                view.user_config.ui_zoom =
                    ((raw * 20.0).round() / 20.0).clamp(UI_ZOOM_MIN, UI_ZOOM_MAX);
                view.apply_runtime_preferences_with_persist(persist, window, cx);
            },
        ));

        subs.push(cx.subscribe_in(
            &slider_editor_font_size,
            window,
            |view, _, event: &SliderEvent, window, cx| {
                let (raw, persist) = match *event {
                    SliderEvent::Change(v) => (v.end(), false),
                    SliderEvent::Release(v) => (v.end(), true),
                };
                let size =
                    ((raw * 2.0).round() / 2.0).clamp(EDITOR_FONT_SIZE_MIN, EDITOR_FONT_SIZE_MAX);
                view.user_config.editor_font_size = size;
                view.settings
                    .slider_font_size
                    .update(cx, |s, cx| s.set_value(size.round(), window, cx));
                view.apply_runtime_preferences_with_persist(persist, window, cx);
            },
        ));

        subs.push(cx.subscribe_in(
            &slider_editor_line_height,
            window,
            |view, _, event: &SliderEvent, window, cx| {
                let (raw, persist) = match *event {
                    SliderEvent::Change(v) => (v.end(), false),
                    SliderEvent::Release(v) => (v.end(), true),
                };
                view.user_config.editor_line_height = ((raw * 20.0).round() / 20.0)
                    .clamp(EDITOR_LINE_HEIGHT_MIN, EDITOR_LINE_HEIGHT_MAX);
                view.apply_runtime_preferences_with_persist(persist, window, cx);
            },
        ));

        subs.push(cx.subscribe_in(
            &slider_editor_tab_size,
            window,
            |view, _, event: &SliderEvent, window, cx| {
                let (raw, persist) = match *event {
                    SliderEvent::Change(v) => (v.end(), false),
                    SliderEvent::Release(v) => (v.end(), true),
                };
                view.user_config.editor_tab_size =
                    (raw.round() as u8).clamp(EDITOR_TAB_SIZE_MIN, EDITOR_TAB_SIZE_MAX);
                view.apply_runtime_preferences_with_persist(persist, window, cx);
            },
        ));

        subs.push(cx.subscribe_in(
            &slider_preview_font_size,
            window,
            |view, _, event: &SliderEvent, window, cx| {
                let (raw, persist) = match *event {
                    SliderEvent::Change(v) => (v.end(), false),
                    SliderEvent::Release(v) => (v.end(), true),
                };
                view.user_config.preview_font_size =
                    ((raw * 2.0).round() / 2.0).clamp(PREVIEW_FONT_SIZE_MIN, PREVIEW_FONT_SIZE_MAX);
                view.apply_runtime_preferences_with_persist(persist, window, cx);
            },
        ));

        subs.push(cx.subscribe_in(
            &slider_preview_line_height,
            window,
            |view, _, event: &SliderEvent, window, cx| {
                let (raw, persist) = match *event {
                    SliderEvent::Change(v) => (v.end(), false),
                    SliderEvent::Release(v) => (v.end(), true),
                };
                view.user_config.preview_line_height = ((raw * 50.0).round() / 50.0)
                    .clamp(PREVIEW_LINE_HEIGHT_MIN, PREVIEW_LINE_HEIGHT_MAX);
                view.apply_runtime_preferences_with_persist(persist, window, cx);
            },
        ));

        subs.push(cx.subscribe_in(
            &slider_preview_max_width,
            window,
            |view, _, event: &SliderEvent, window, cx| {
                let (raw, persist) = match *event {
                    SliderEvent::Change(v) => (v.end(), false),
                    SliderEvent::Release(v) => (v.end(), true),
                };
                view.user_config.preview_max_width = ((raw / 20.0).round() * 20.0)
                    .clamp(PREVIEW_MAX_WIDTH_MIN, PREVIEW_MAX_WIDTH_MAX);
                view.apply_runtime_preferences_with_persist(persist, window, cx);
            },
        ));

        subs.push(cx.subscribe_in(
            &slider_auto_save_delay,
            window,
            |view, _, event: &SliderEvent, window, cx| {
                let (raw, persist) = match *event {
                    SliderEvent::Change(v) => (v.end(), false),
                    SliderEvent::Release(v) => (v.end(), true),
                };
                let ms = ((raw / 100.0).round() as u64 * 100)
                    .clamp(AUTO_SAVE_DELAY_MS_MIN, AUTO_SAVE_SLIDER_MAX_MS as u64);
                view.user_config.auto_save_delay_ms = ms;
                view.apply_runtime_preferences_with_persist(persist, window, cx);
            },
        ));

        subs.push(cx.subscribe_in(
            &slider_idle_shutdown,
            window,
            |view, _, event: &SliderEvent, window, cx| {
                let (raw, persist) = match *event {
                    SliderEvent::Change(v) => (v.end(), false),
                    SliderEvent::Release(v) => (v.end(), true),
                };
                let secs =
                    ((raw / 30.0).round() as u64 * 30).min(IDLE_SHUTDOWN_SLIDER_MAX_SECS as u64);
                view.user_config.idle_shutdown_secs = secs;
                view.apply_runtime_preferences_with_persist(persist, window, cx);
                if persist {
                    view.refresh_daemon_status(cx);
                }
            },
        ));

        Self {
            active_font_picker: None,
            active_release_notes: false,
            font_search_input,
            shortcut_search_input,
            inbox_folder_input,
            shortcut_filter_mode: ShortcutFilterMode::All,
            shortcut_recording_command: None,
            shortcut_recording_replace_chord: None,
            shortcut_hotkey_filter_listening: false,
            shortcut_hotkey_filter_chord: None,
            shortcut_feedback_error: None,
            select_update_mode,
            select_update_source,
            slider_font_size,
            slider_ui_zoom,
            slider_editor_font_size,
            slider_editor_line_height,
            slider_editor_tab_size,
            slider_preview_font_size,
            slider_preview_line_height,
            slider_preview_max_width,
            slider_auto_save_delay,
            slider_idle_shutdown,
            _subscriptions: subs,
        }
    }

    pub fn sync_from_config(&self, cfg: &UserConfig, window: &mut Window, cx: &mut App) {
        self.inbox_folder_input.update(cx, |input, cx| {
            input.set_value(&cfg.inbox_folder, window, cx)
        });
        let mode = AutoUpdateMode::from_config_str(&cfg.update_auto_mode);
        self.select_update_mode
            .update(cx, |s, cx| s.set_selected_value(&mode, window, cx));
        let source = UpdateDownloadSource::from_config_str(&cfg.update_download_source);
        self.select_update_source
            .update(cx, |s, cx| s.set_selected_value(&source, window, cx));
        self.slider_font_size.update(cx, |s, cx| {
            s.set_value(cfg.editor_font_size.round(), window, cx)
        });
        self.slider_ui_zoom
            .update(cx, |s, cx| s.set_value(cfg.ui_zoom, window, cx));
        self.slider_editor_font_size
            .update(cx, |s, cx| s.set_value(cfg.editor_font_size, window, cx));
        self.slider_editor_line_height
            .update(cx, |s, cx| s.set_value(cfg.editor_line_height, window, cx));
        self.slider_editor_tab_size.update(cx, |s, cx| {
            s.set_value(f32::from(cfg.editor_tab_size), window, cx)
        });
        self.slider_preview_font_size
            .update(cx, |s, cx| s.set_value(cfg.preview_font_size, window, cx));
        self.slider_preview_line_height
            .update(cx, |s, cx| s.set_value(cfg.preview_line_height, window, cx));
        self.slider_preview_max_width
            .update(cx, |s, cx| s.set_value(cfg.preview_max_width, window, cx));
        self.slider_auto_save_delay.update(cx, |s, cx| {
            s.set_value(
                (cfg.auto_save_delay_ms as f32)
                    .clamp(AUTO_SAVE_DELAY_MS_MIN as f32, AUTO_SAVE_SLIDER_MAX_MS),
                window,
                cx,
            );
        });
        self.slider_idle_shutdown.update(cx, |s, cx| {
            s.set_value(
                (cfg.idle_shutdown_secs as f32).min(IDLE_SHUTDOWN_SLIDER_MAX_SECS),
                window,
                cx,
            );
        });
    }

    pub fn cancel_shortcut_listening(&mut self) {
        self.shortcut_recording_command = None;
        self.shortcut_recording_replace_chord = None;
        self.shortcut_hotkey_filter_listening = false;
        self.shortcut_feedback_error = None;
    }
}

const FIXED_BUILTIN_SHORTCUTS: &[(&str, &str)] = &[
    ("Esc", "关闭当前浮层、取消快捷键录制或退出行内编辑"),
    ("Ctrl + F", "当前文档内查找（编辑器原生）"),
    ("Ctrl + Z / Y / Shift + Z", "撤销 / 重做（编辑器原生）"),
    ("Ctrl + 滚轮", "快速调整字体大小（需在外观中开启）"),
];

/// Filters the full shortcut catalog by tab mode, text search query, and optional pressed-hotkey filter.
pub(crate) fn filter_shortcut_commands(
    settings: &ShortcutSettings,
    conflicts: &std::collections::HashMap<String, Vec<&'static str>>,
    mode: ShortcutFilterMode,
    text_query: &str,
    hotkey_filter: Option<&str>,
) -> Vec<&'static ShortcutCommandMeta> {
    let q = text_query.trim().to_lowercase();
    let terms: Vec<&str> = q.split_whitespace().collect();

    SHORTCUT_COMMANDS
        .iter()
        .filter(|cmd| {
            let effective = settings.effective_bindings(cmd.id, cmd.default_bindings);
            let mode_ok = match mode {
                ShortcutFilterMode::All => true,
                ShortcutFilterMode::Assigned => !effective.is_empty(),
                ShortcutFilterMode::Unassigned => effective.is_empty(),
                ShortcutFilterMode::Custom => settings.is_customized(cmd.id, cmd.default_bindings),
                ShortcutFilterMode::Conflicts => {
                    effective.iter().any(|chord| conflicts.contains_key(chord))
                }
            };
            if !mode_ok {
                return false;
            }
            if let Some(target_chord) = hotkey_filter
                && !effective.iter().any(|c| c == target_chord)
            {
                return false;
            }
            if terms.is_empty() {
                return true;
            }
            let display_keys: String = effective
                .iter()
                .map(|c| {
                    format!(
                        "{} {} {}",
                        c,
                        format_keystroke_compact(c),
                        format_keystroke_display(c)
                    )
                })
                .collect::<Vec<_>>()
                .join(" ");
            let haystack = format!(
                "{} {} {} {} {}",
                cmd.label,
                cmd.category.label(),
                cmd.id,
                cmd.keywords,
                display_keys
            )
            .to_lowercase();
            terms.iter().all(|term| haystack.contains(term))
        })
        .collect()
}

impl WeftleafApp {
    pub(crate) fn open_font_picker(
        &mut self,
        slot: FontSlot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.settings.active_font_picker = Some(slot);
        self.settings.font_search_input.update(cx, |state, cx| {
            state.set_value("", window, cx);
            state.focus(window, cx);
        });
        cx.notify();
    }

    pub(crate) fn close_font_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.active_font_picker.take().is_some() {
            window.focus(&self.focus_handle, cx);
            cx.notify();
        }
    }

    pub(crate) fn open_release_notes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings.active_font_picker = None;
        self.settings.active_release_notes = true;
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    pub(crate) fn close_release_notes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.active_release_notes {
            self.settings.active_release_notes = false;
            window.focus(&self.focus_handle, cx);
            cx.notify();
        }
    }

    pub(crate) fn select_font_for_slot(
        &mut self,
        slot: FontSlot,
        family: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        slot.set_configured(&mut self.user_config, family);
        self.apply_runtime_preferences(window, cx);
    }

    pub(crate) fn render_settings_modal_card(
        &self,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let section = self.settings_section;
        let active_picker = self.settings.active_font_picker;
        let active_release_notes = self.settings.active_release_notes;
        // GPUI's `overflow_hidden()` clips to a rectangular mask rather than a
        // rounded rect, so child panes sitting flush against the modal's 1px
        // outer border must carry the matching concentric inner corner radii.
        let inner_radius = radius::XL - px(1.0);

        let nav_column = self.render_settings_nav(section, inner_radius, p, cx);
        let (content_body, anim_key): (AnyElement, usize) = if let Some(slot) = active_picker {
            (
                self.render_font_picker_subview(slot, p, cx),
                100 + slot as usize,
            )
        } else if active_release_notes {
            (self.render_release_notes_subview(p, cx), 200)
        } else {
            let body = match section {
                SettingsSection::About => self.render_settings_about(p, cx),
                SettingsSection::Appearance => self.render_settings_appearance(p, cx),
                SettingsSection::Interface => self.render_settings_interface(p, cx),
                SettingsSection::Editor => self.render_settings_editor(p, cx),
                SettingsSection::FilesAndLinks => self.render_settings_files_and_links(p, cx),
                SettingsSection::CloudSync => self.render_settings_cloud_sync(p, cx),
                SettingsSection::AiAndMemory => self.render_settings_ai_and_memory(p, cx),
                SettingsSection::Shortcuts => self.render_settings_shortcuts(p, cx),
            };
            (body, section.index())
        };

        let header_left: AnyElement = if let Some(slot) = active_picker {
            div()
                .flex()
                .flex_col()
                .gap(px(5.0))
                .min_w_0()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            labeled_icon_button(
                                "font-picker-back-btn",
                                WeftleafIcon::ChevronLeft,
                                "返回外观",
                                15.0,
                                false,
                            )
                            .xsmall()
                            .ghost()
                            .on_click(cx.listener(
                                |view, _, window, cx| {
                                    view.close_font_picker(window, cx);
                                },
                            )),
                        )
                        .child(
                            div()
                                .text_size(ui_rem(11.5))
                                .text_color(p.text_secondary.opacity(0.6))
                                .child("/ 字体"),
                        ),
                )
                .child(
                    div()
                        .text_size(ui_rem(20.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(p.text_primary)
                        .child(slot.title()),
                )
                .child(
                    div()
                        .text_size(ui_rem(12.5))
                        .text_color(p.text_secondary)
                        .child(slot.description()),
                )
                .into_any_element()
        } else if active_release_notes {
            let release_title = self
                .update_state
                .latest_release()
                .map(|r| format!("更新内容 · v{}", r.version))
                .unwrap_or_else(|| format!("更新内容 · v{}", current_app_version()));
            let release_desc = self
                .update_state
                .latest_release()
                .and_then(|r| r.published_at.as_deref())
                .map(|ts| {
                    format!(
                        "发布时间：{} · 当前运行 v{}",
                        ts.split('T').next().unwrap_or(ts),
                        current_app_version()
                    )
                })
                .unwrap_or_else(|| {
                    format!(
                        "当前运行版本 v{} · 发布源 GitHub Ariember/Weftleaf",
                        current_app_version()
                    )
                });
            div()
                .flex()
                .flex_col()
                .gap(px(5.0))
                .min_w_0()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            labeled_icon_button(
                                "release-notes-back-btn",
                                WeftleafIcon::ChevronLeft,
                                "返回关于",
                                15.0,
                                false,
                            )
                            .xsmall()
                            .ghost()
                            .on_click(cx.listener(
                                |view, _, window, cx| {
                                    view.close_release_notes(window, cx);
                                },
                            )),
                        )
                        .child(
                            div()
                                .text_size(ui_rem(11.5))
                                .text_color(p.text_secondary.opacity(0.6))
                                .child("/ 更新内容"),
                        ),
                )
                .child(
                    div()
                        .text_size(ui_rem(20.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(p.text_primary)
                        .child(release_title),
                )
                .child(
                    div()
                        .text_size(ui_rem(12.5))
                        .text_color(p.text_secondary)
                        .child(release_desc),
                )
                .into_any_element()
        } else {
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .min_w_0()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .text_size(ui_rem(20.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(p.text_primary)
                                .child(section.label()),
                        )
                        .when_some(section.status_badge(), |el, badge| {
                            let (bg, border, fg) = section_badge_colors(section, p);
                            el.child(pill_badge(badge, bg, fg).border_1().border_color(border))
                        }),
                )
                .child(
                    div()
                        .text_size(ui_rem(12.5))
                        .text_color(p.text_secondary)
                        .child(section.description()),
                )
                .into_any_element()
        };

        let content_header = div()
            .flex()
            .flex_row()
            .flex_none()
            .items_start()
            .justify_between()
            .gap(px(12.0))
            .px(px(32.0))
            .pt(px(18.0))
            .pb(px(13.0))
            .rounded_tr(inner_radius)
            .bg(p.canvas)
            .border_b_1()
            .border_color(p.border_subtle.opacity(0.65))
            .child(header_left)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_none()
                    .items_center()
                    .gap(px(8.0))
                    .pt(px(2.0))
                    .child(kbd_hint("Esc", p))
                    .child(
                        compact_icon_button(
                            "settings-close-btn",
                            WeftleafIcon::Close,
                            "关闭设置 (Esc)",
                        )
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.close_active_overlay(window, cx);
                        })),
                    ),
            );

        let content_column = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .rounded_r(inner_radius)
            .bg(p.canvas)
            .child(content_header)
            .child(
                div()
                    .id("settings-content-scroll")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(px(32.0))
                    .pt(px(16.0))
                    .pb(px(28.0))
                    .gap(px(20.0))
                    .child(div().relative().child(content_body).with_animation(
                        ("settings-section-enter", anim_key),
                        motion::swap(),
                        |el, t| el.opacity(t).top(px(6.0 * (1.0 - t))),
                    )),
            );

        div()
            .id("settings-modal-card")
            .w(px(920.0))
            .max_w_full()
            .h(px(690.0))
            .max_h_full()
            .flex()
            .flex_row()
            .overflow_hidden()
            .rounded(radius::XL)
            .bg(p.surface)
            .border_1()
            .border_color(p.border_subtle)
            .shadow(elevation::floating(&p))
            .occlude()
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(nav_column)
            .child(content_column)
            .into_any_element()
    }

    fn render_settings_nav(
        &self,
        active: SettingsSection,
        inner_radius: gpui_kit::Pixels,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let missing_caps = self.missing_daemon_capabilities();
        let (index_state, pending_index_jobs) = self
            .index_status
            .as_ref()
            .map(|st| (Some(st.state), st.pending_jobs))
            .unwrap_or_else(|| {
                self.daemon_status
                    .as_ref()
                    .map(|st| (Some(st.index_state), st.pending_index_jobs))
                    .unwrap_or((None, 0))
            });
        let daemon_state = resolve_daemon_indicator_state(
            self.daemon_error.is_some(),
            self.daemon_status.is_some(),
            self.index_rebuilding,
            !missing_caps.is_empty(),
            index_state,
            pending_index_jobs,
        );
        let daemon_dot_color = daemon_state.dot_color(p);
        let daemon_tooltip: SharedString = match daemon_state {
            DaemonIndicatorState::Normal => "后台服务正常（点击刷新）".into(),
            DaemonIndicatorState::Pending => {
                let reason = if self.daemon_status.is_none() {
                    "正在连接"
                } else if self.index_rebuilding {
                    "正在重建索引"
                } else if !missing_caps.is_empty() {
                    "需要重启后台服务以匹配当前版本"
                } else if matches!(index_state, Some(IndexState::Indexing))
                    || pending_index_jobs > 0
                {
                    "正在更新索引"
                } else {
                    "索引待更新"
                };
                format!("后台服务待处理：{reason}（点击刷新）").into()
            }
            DaemonIndicatorState::Fault => {
                if let Some(err) = &self.daemon_error {
                    format!("后台服务故障：{}（点击重试）", err.message).into()
                } else {
                    "后台服务故障：索引服务不可用（点击重试）".into()
                }
            }
        };

        let highlight_offset_y = nav_item_offset_y(active);
        let mut nav_children: Vec<AnyElement> = Vec::with_capacity(SettingsSection::ALL.len() * 2);
        nav_children.push(
            SpringHighlight::new(
                "settings-nav-highlight",
                highlight_offset_y,
                NAV_ROW_HEIGHT,
                p.selected_bg,
            )
            .into_any_element(),
        );

        for (row_idx, &sec) in SettingsSection::ALL.iter().enumerate() {
            if row_idx > 0 {
                nav_children.push(div().flex_none().h(px(NAV_ROW_GAP)).into_any_element());
            }

            let selected = sec == active;
            let icon = section_icon(sec);
            let icon_color = if selected { p.icon_active } else { p.icon };
            let text_color = if selected {
                p.text_primary
            } else {
                p.text_secondary
            };
            let clear = p.hover_bg.opacity(0.0);

            let row = div()
                .id(("settings-nav", sec.index()))
                .relative()
                .flex()
                .flex_row()
                .flex_none()
                .items_center()
                .gap(px(11.0))
                .h(px(NAV_ROW_HEIGHT))
                .px(px(12.0))
                .rounded(radius::SM)
                .cursor_pointer()
                .when(selected, |el| el.font_weight(FontWeight::SEMIBOLD))
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.settings_section = sec;
                    view.settings.active_font_picker = None;
                    view.settings.active_release_notes = false;
                    view.settings.cancel_shortcut_listening();
                    view.settings_reset_confirm = false;
                    match sec {
                        SettingsSection::FilesAndLinks => {
                            if view.vault.is_some() {
                                view.refresh_daemon_status(cx);
                            }
                        }
                        SettingsSection::CloudSync => {
                            view.refresh_cloud_sync_panel(cx);
                        }
                        SettingsSection::AiAndMemory => {
                            view.refresh_known_vaults(window, cx);
                            view.refresh_ai_bindings_data(cx);
                        }
                        SettingsSection::About => {
                            view.refresh_daemon_status(cx);
                        }
                        _ => {}
                    }
                    let _ = window;
                    cx.notify();
                }))
                .child(sized_icon(icon, icon_size::INLINE).text_color(icon_color))
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .truncate()
                        .text_size(ui_rem(13.5))
                        .text_color(text_color)
                        .child(sec.label()),
                )
                .when_some(sec.status_badge(), |el, badge| {
                    let (bg, border, fg) = section_badge_colors(sec, p);
                    el.child(
                        div()
                            .flex_none()
                            .px(px(6.0))
                            .py(px(1.5))
                            .rounded_full()
                            .bg(bg)
                            .border_1()
                            .border_color(border)
                            .text_size(ui_rem(10.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(fg)
                            .child(badge),
                    )
                })
                .when(
                    sec == SettingsSection::About && self.update_state.has_actionable_update(),
                    |el| el.child(div().flex_none().size(px(7.0)).rounded_full().bg(p.accent)),
                )
                .when(
                    sec == SettingsSection::CloudSync
                        && (self.unresolved_recoveries > 0
                            || self.sync_ui.status.as_ref().is_some_and(|st| {
                                matches!(
                                    st.state,
                                    weftleaf_core::SyncStateKind::Error
                                        | weftleaf_core::SyncStateKind::AuthRequired
                                )
                            })),
                    |el| {
                        el.child(
                            div()
                                .flex_none()
                                .size(px(7.0))
                                .rounded_full()
                                .bg(p.status_warn),
                        )
                    },
                );

            let hover = if selected { clear } else { p.hover_bg };
            nav_children.push(
                HoverFill::new(("settings-nav-fill", sec.index()), row, clear, hover)
                    .into_any_element(),
            );
        }

        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(214.0))
            .h_full()
            .rounded_l(inner_radius)
            .bg(p.sidebar_bg)
            .border_r_1()
            .border_color(p.border_subtle)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_none()
                    .items_center()
                    .gap(px(8.0))
                    .px(px(20.0))
                    .pt(px(20.0))
                    .pb(px(14.0))
                    .child(
                        sized_icon(WeftleafIcon::Settings, icon_size::INLINE)
                            .text_color(p.text_secondary),
                    )
                    .child(
                        div()
                            .text_size(ui_rem(15.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child("设置"),
                    ),
            )
            .child(
                div()
                    .id("settings-nav-scroll")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(px(10.0))
                    .py(px(6.0))
                    .child(div().relative().flex().flex_col().children(nav_children)),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_none()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .px(px(16.0))
                    .py(px(12.0))
                    .border_t_1()
                    .border_color(p.border_subtle)
                    .child(
                        div()
                            .id("settings-nav-daemon-status")
                            .flex()
                            .flex_row()
                            .flex_none()
                            .items_center()
                            .gap(px(6.0))
                            .cursor_pointer()
                            .tooltip(move |window, cx| {
                                Tooltip::new(daemon_tooltip.clone()).build(window, cx)
                            })
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.refresh_daemon_status(cx);
                            }))
                            .child(
                                div()
                                    .flex_none()
                                    .size(px(7.0))
                                    .rounded_full()
                                    .bg(daemon_dot_color),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .whitespace_nowrap()
                                    .text_size(ui_rem(11.5))
                                    .text_color(p.text_secondary)
                                    .child("后台服务"),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .whitespace_nowrap()
                            .text_size(ui_rem(11.0))
                            .text_color(p.text_secondary.opacity(0.85))
                            .child(format!("笺织 v{}", env!("CARGO_PKG_VERSION"))),
                    ),
            )
    }

    fn render_settings_appearance(&self, p: WeftleafPalette, cx: &mut Context<Self>) -> AnyElement {
        let cfg = &self.user_config;
        let defaults = UserConfig::default();
        let current_theme = self.theme_pref;
        let current_preset = self.theme_preset;

        let theme_mode_control = segmented(
            "set-theme",
            p,
            ThemePreference::ALL.iter().copied().map(|pref| {
                (
                    pref.label(),
                    pref == current_theme,
                    Some(cx.listener(move |view, _, window, cx| {
                        view.set_theme_preference(pref, window, cx);
                    })),
                )
            }),
        );

        let theme_grid = div().flex().flex_row().gap(px(10.0)).children(
            ThemePreset::ALL
                .iter()
                .copied()
                .map(|preset| render_theme_preset_card(preset, preset == current_preset, p, cx)),
        );

        let theme_section = div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .px(px(4.0))
                    .child(section_heading("主题", p))
                    .child(theme_mode_control),
            )
            .when(self.theme_override.is_some(), |el| {
                el.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .px(px(14.0))
                        .py(px(9.0))
                        .rounded(radius::MD)
                        .bg(p.accent_soft)
                        .border_1()
                        .border_color(p.accent.opacity(0.28))
                        .text_size(ui_rem(12.0))
                        .text_color(p.text_primary)
                        .child("当前窗口通过启动参数临时覆盖了颜色模式；点击任意模式将立即切换并保存至 config.toml。"),
                )
            })
            .child(theme_grid);

        let ui_font_value = cfg
            .ui_font_family
            .clone()
            .unwrap_or_else(|| "默认".to_string());
        let text_font_value = cfg
            .text_font_family
            .clone()
            .unwrap_or_else(|| "默认".to_string());
        let mono_font_value = cfg
            .mono_font_family
            .clone()
            .unwrap_or_else(|| "默认".to_string());

        let unified_font_size = cfg.editor_font_size;
        let is_default_font_size = (unified_font_size - defaults.editor_font_size).abs() < 0.05
            && (cfg.preview_font_size - defaults.preview_font_size).abs() < 0.55;

        let font_size_slider = slider_with_reset(
            "font-size-unified",
            format_font_size_compact(unified_font_size),
            26.0,
            is_default_font_size,
            &self.settings.slider_font_size,
            "字体大小",
            p,
            cx.listener(move |view, _, window, cx| {
                let d = UserConfig::default();
                view.user_config.editor_font_size = d.editor_font_size;
                view.user_config.preview_font_size = d.preview_font_size;
                view.settings
                    .sync_from_config(&view.user_config, window, cx);
                view.apply_runtime_preferences(window, cx);
            }),
        );

        let quick_font_switch = Switch::new("set-quick-font-size")
            .checked(cfg.quick_font_size_adjustment)
            .color(p.accent)
            .accessibility_label("快速调整字体大小")
            .on_change(cx.listener(|view, checked: &bool, window, cx| {
                view.user_config.quick_font_size_adjustment = *checked;
                view.apply_runtime_preferences(window, cx);
            }));

        let font_section = settings_section_card(
            "字体",
            None,
            p,
            vec![
                drilldown_row(
                    "set-font-ui",
                    FontSlot::Interface.title(),
                    FontSlot::Interface.description(),
                    ui_font_value,
                    p,
                    cx.listener(|view, _, window, cx| {
                        view.open_font_picker(FontSlot::Interface, window, cx);
                    }),
                ),
                drilldown_row(
                    "set-font-text",
                    FontSlot::Text.title(),
                    FontSlot::Text.description(),
                    text_font_value,
                    p,
                    cx.listener(|view, _, window, cx| {
                        view.open_font_picker(FontSlot::Text, window, cx);
                    }),
                ),
                drilldown_row(
                    "set-font-mono",
                    FontSlot::Monospace.title(),
                    FontSlot::Monospace.description(),
                    mono_font_value,
                    p,
                    cx.listener(|view, _, window, cx| {
                        view.open_font_picker(FontSlot::Monospace, window, cx);
                    }),
                ),
                setting_row(
                    "字体大小",
                    "调整编辑视图及预览视图中的字体大小（单位为像素）。",
                    font_size_slider,
                    p,
                ),
                setting_row(
                    "快速调整字体大小",
                    "开启后可通过 Ctrl 与鼠标滚轮（或使用触摸板手势）快速调整字体大小。",
                    quick_font_switch,
                    p,
                ),
            ],
        );

        div()
            .flex()
            .flex_col()
            .gap(px(18.0))
            .child(theme_section)
            .child(font_section)
            .into_any_element()
    }

    fn render_font_picker_subview(
        &self,
        slot: FontSlot,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let cfg = &self.user_config;
        let installed = installed_font_names(cx);
        let configured = slot.configured(cfg);
        let effective_font = slot.effective(cfg, cx);
        let query = self
            .settings
            .font_search_input
            .read(cx)
            .value()
            .trim()
            .to_lowercase();
        let query_terms: Vec<&str> = query.split_whitespace().collect();

        let missing_configured =
            configured.filter(|req| match_installed_font(req, installed).is_none());

        let md_theme = MarkdownTheme::for_dark(p.is_dark);
        let preview_size = match slot {
            FontSlot::Interface => (cfg.ui_font_size * cfg.ui_zoom).clamp(11.0, 24.0),
            FontSlot::Text => (cfg.preview_font_size * cfg.ui_zoom).clamp(12.0, 28.0),
            FontSlot::Monospace => (cfg.editor_font_size * cfg.ui_zoom).clamp(12.0, 28.0),
        };

        let preview_sample: AnyElement = match slot {
            FontSlot::Interface => div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .font_family(effective_font.clone())
                .text_size(px(preview_size))
                .text_color(p.text_primary)
                .child("侧栏目录、命令面板与界面提示将使用此字体显示。")
                .child(
                    div()
                        .text_size(px((preview_size - 1.5).max(11.0)))
                        .text_color(p.text_secondary)
                        .child("Weftleaf · 本地优先 Markdown 工作台 · 0123456789"),
                )
                .into_any_element(),
            FontSlot::Text => div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .font_family(effective_font.clone())
                .text_size(px(preview_size))
                .text_color(p.text_primary)
                .child("笔记正文与段落排版示例：在编辑视图与阅读视图中保持清晰舒适的阅读节奏。")
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.0))
                        .text_size(px((preview_size - 1.0).max(11.5)))
                        .text_color(p.text_secondary)
                        .child("支持中英文混排 Typography、双链")
                        .child(
                            div()
                                .px(px(6.0))
                                .py(px(1.0))
                                .rounded(radius::XS)
                                .bg(p.accent_soft)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.accent)
                                .child("[[笺织指南]]"),
                        )
                        .child("与数字 1234567890。"),
                )
                .into_any_element(),
            FontSlot::Monospace => div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .px(px(12.0))
                .py(px(10.0))
                .rounded(radius::SM)
                .bg(md_theme.code_bg)
                .border_1()
                .border_color(md_theme.code_border)
                .font_family(effective_font.clone())
                .text_size(px(preview_size))
                .text_color(p.text_primary)
                .child("fn weftleaf(note: &str) -> Result<usize> {")
                .child("    // 等宽字体：0O 1lI [] {} => 中文注释对齐")
                .child("    Ok(note.chars().count())")
                .child("}")
                .into_any_element(),
        };

        let preview_card = div()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .p(px(18.0))
            .rounded(radius::LG)
            .bg(p.surface)
            .border_1()
            .border_color(p.border_subtle)
            .shadow(elevation::raised(&p))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_size(ui_rem(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text_secondary)
                                    .child("当前生效字体"),
                            )
                            .child(pill_badge(
                                effective_font.clone(),
                                p.accent_soft,
                                p.accent,
                            )),
                    )
                    .when(configured.is_some(), |el| {
                        el.child(
                            labeled_icon_button(
                                "font-picker-reset-btn",
                                WeftleafIcon::RotateCcw,
                                "恢复默认",
                                14.0,
                                false,
                            )
                            .xsmall()
                            .ghost()
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.select_font_for_slot(slot, None, window, cx);
                            })),
                        )
                    }),
            )
            .when_some(missing_configured, |el, missing| {
                el.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .px(px(12.0))
                        .py(px(8.0))
                        .rounded(radius::SM)
                        .bg(p.status_warn_bg)
                        .border_1()
                        .border_color(p.status_warn_border)
                        .child(
                            sized_icon(WeftleafIcon::TriangleAlert, icon_size::BADGE)
                                .text_color(p.status_warn),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(ui_rem(12.0))
                                .text_color(p.status_warn)
                                .child(format!(
                                    "配置中的字体「{missing}」当前系统未安装，已安全回退至「{effective_font}」。"
                                )),
                        ),
                )
            })
            .child(
                div()
                    .px(px(14.0))
                    .py(px(12.0))
                    .rounded(radius::MD)
                    .bg(p.canvas)
                    .border_1()
                    .border_color(p.border_subtle)
                    .child(preview_sample),
            );

        let search_bar = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .px(px(12.0))
            .py(px(6.0))
            .rounded(radius::MD)
            .bg(p.surface)
            .border_1()
            .border_color(p.border_subtle)
            .child(sized_icon(WeftleafIcon::Search, icon_size::BADGE).text_color(p.icon))
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&self.settings.font_search_input)
                        .appearance(false)
                        .bordered(false)
                        .cleanable(true)
                        .small(),
                ),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(ui_rem(11.5))
                    .text_color(p.text_secondary)
                    .child(format!("共 {} 种字体", installed.len())),
            );

        let matches_query = |name: &str| -> bool {
            if query_terms.is_empty() {
                return true;
            }
            let lower = name.to_lowercase();
            query_terms.iter().all(|t| lower.contains(t))
        };

        // Recommended installed fonts for this slot
        let mut recommended_installed: Vec<String> = Vec::new();
        for &cand in slot.recommended() {
            if let Some(found) = match_installed_font(cand, installed)
                && matches_query(found.as_ref())
                && !recommended_installed.iter().any(|x| x == found.as_ref())
            {
                recommended_installed.push(found.to_string());
            }
        }

        let mut default_and_rec_rows: Vec<AnyElement> = Vec::new();
        if query_terms.is_empty() || "默认 default system 系统".contains(query.as_str()) {
            let is_selected = configured.is_none();
            let clear = p.hover_bg.opacity(0.0);
            let row_el = div()
                .id("font-opt-default")
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .px(px(18.0))
                .py(px(13.0))
                .cursor_pointer()
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.select_font_for_slot(slot, None, window, cx);
                }))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .min_w_0()
                        .child(
                            div()
                                .text_size(ui_rem(13.5))
                                .font_weight(if is_selected {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::MEDIUM
                                })
                                .text_color(if is_selected {
                                    p.accent
                                } else {
                                    p.text_primary
                                })
                                .child("默认"),
                        )
                        .child(
                            div()
                                .text_size(ui_rem(11.5))
                                .text_color(p.text_secondary)
                                .child(slot.default_hint(cfg, cx)),
                        ),
                )
                .when(is_selected, |el| {
                    el.child(sized_icon(WeftleafIcon::Check, 16.0).text_color(p.accent))
                });
            default_and_rec_rows.push(
                HoverFill::new("font-opt-default-fill", row_el, clear, p.hover_bg)
                    .into_any_element(),
            );
        }

        for (idx, font_name) in recommended_installed.iter().enumerate() {
            let is_selected = configured.is_some_and(|c| c.eq_ignore_ascii_case(font_name));
            let font_for_click = font_name.clone();
            let font_for_sample = SharedString::from(font_name.clone());
            let clear = p.hover_bg.opacity(0.0);
            let row_el = div()
                .id(("font-opt-rec", idx))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .px(px(18.0))
                .py(px(12.0))
                .cursor_pointer()
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.select_font_for_slot(slot, Some(font_for_click.clone()), window, cx);
                }))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .min_w_0()
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(ui_rem(13.5))
                                .font_weight(if is_selected {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(if is_selected {
                                    p.accent
                                } else {
                                    p.text_primary
                                })
                                .child(font_name.clone()),
                        )
                        .child(pill_badge("推荐", p.hover_bg, p.text_secondary)),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_none()
                        .items_center()
                        .gap(px(10.0))
                        .child(
                            div()
                                .font_family(font_for_sample)
                                .text_size(ui_rem(12.5))
                                .text_color(p.text_secondary)
                                .child("Aa 笺织 123"),
                        )
                        .when(is_selected, |el| {
                            el.child(sized_icon(WeftleafIcon::Check, 16.0).text_color(p.accent))
                        }),
                );
            default_and_rec_rows.push(
                HoverFill::new(("font-opt-rec-fill", idx), row_el, clear, p.hover_bg)
                    .into_any_element(),
            );
        }

        let matching_system: Vec<&String> = installed
            .iter()
            .filter(|name| matches_query(name))
            .collect();
        let total_matching = matching_system.len();

        let mut system_rows: Vec<AnyElement> = matching_system
            .into_iter()
            .take(FONT_LIST_RENDER_LIMIT)
            .enumerate()
            .map(|(idx, font_name)| {
                let is_selected = configured.is_some_and(|c| c.eq_ignore_ascii_case(font_name));
                let font_for_click = font_name.clone();
                let clear = p.hover_bg.opacity(0.0);
                let row_el = div()
                    .id(("font-opt-sys", idx))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .px(px(18.0))
                    .py(px(11.0))
                    .cursor_pointer()
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.select_font_for_slot(slot, Some(font_for_click.clone()), window, cx);
                    }))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(ui_rem(13.0))
                            .font_weight(if is_selected {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(if is_selected {
                                p.accent
                            } else {
                                p.text_primary
                            })
                            .child(font_name.clone()),
                    )
                    .when(is_selected, |el| {
                        el.child(sized_icon(WeftleafIcon::Check, 16.0).text_color(p.accent))
                    });
                HoverFill::new(("font-opt-sys-fill", idx), row_el, clear, p.hover_bg)
                    .into_any_element()
            })
            .collect();

        if system_rows.is_empty() {
            system_rows.push(
                div()
                    .px(px(18.0))
                    .py(px(16.0))
                    .text_size(ui_rem(12.5))
                    .text_color(p.text_secondary)
                    .child("未找到匹配的系统字体，请尝试其他关键词。")
                    .into_any_element(),
            );
        } else if total_matching > FONT_LIST_RENDER_LIMIT {
            system_rows.push(
                div()
                    .px(px(18.0))
                    .py(px(11.0))
                    .text_size(ui_rem(11.5))
                    .text_color(p.text_secondary)
                    .child(format!(
                        "仅展示前 {FONT_LIST_RENDER_LIMIT} 项（共匹配 {total_matching} 项），请输入关键词进一步筛选。"
                    ))
                    .into_any_element(),
            );
        }

        let mut stack = div()
            .flex()
            .flex_col()
            .gap(px(18.0))
            .child(preview_card)
            .child(search_bar);

        if !default_and_rec_rows.is_empty() {
            stack = stack.child(settings_section_card(
                "默认与推荐",
                None,
                p,
                default_and_rec_rows,
            ));
        }

        stack
            .child(settings_section_card(
                "已安装的系统字体",
                None,
                p,
                system_rows,
            ))
            .into_any_element()
    }

    fn render_settings_interface(&self, p: WeftleafPalette, cx: &mut Context<Self>) -> AnyElement {
        let cfg = &self.user_config;
        let defaults = UserConfig::default();
        let default_mode = ViewMode::from_config_str(&cfg.default_view_mode);

        let view_mode_control = segmented(
            "set-default-vm",
            p,
            ViewMode::ALL.iter().copied().map(|mode| {
                (
                    mode.label(),
                    mode == default_mode,
                    Some(cx.listener(move |view, _, window, cx| {
                        view.user_config.default_view_mode = mode.as_config_str().to_string();
                        if !view.graph_open {
                            view.view_mode = mode;
                            if let Some(tab) = view.tabs.active_mut() {
                                tab.view_mode = mode;
                            }
                        }
                        view.apply_runtime_preferences(window, cx);
                    })),
                )
            }),
        );

        let sidebar_switch = Switch::new("set-sidebar-open")
            .checked(self.sidebar_open)
            .color(p.accent)
            .accessibility_label("显示左侧文件栏")
            .on_change(cx.listener(|view, checked: &bool, _, cx| {
                if view.sidebar_open != *checked {
                    view.toggle_sidebar(cx);
                }
            }));

        let inspector_switch = Switch::new("set-inspector-open")
            .checked(self.inspector_open)
            .color(p.accent)
            .accessibility_label("显示右侧大纲预览栏")
            .on_change(cx.listener(|view, checked: &bool, _, cx| {
                if view.inspector_open != *checked {
                    view.toggle_inspector(cx);
                }
            }));

        let zoom_pct = (cfg.ui_zoom * 100.0).round() as i32;
        let is_default_zoom = (cfg.ui_zoom - defaults.ui_zoom).abs() < 0.01;
        let zoom_slider = slider_with_reset(
            "ui-zoom",
            format!("{zoom_pct}%"),
            40.0,
            is_default_zoom,
            &self.settings.slider_ui_zoom,
            "缩放比例",
            p,
            cx.listener(|view, _, window, cx| {
                view.user_config.ui_zoom = UserConfig::default().ui_zoom;
                view.settings
                    .sync_from_config(&view.user_config, window, cx);
                view.apply_runtime_preferences(window, cx);
            }),
        );

        div()
            .flex()
            .flex_col()
            .gap(px(26.0))
            .child(settings_section_card(
                "工作区",
                None,
                p,
                vec![
                    setting_row(
                        "默认工作区视图",
                        "选择打开笔记时的默认视图模式并同步切换当前视图。",
                        view_mode_control,
                        p,
                    ),
                    setting_row(
                        "显示左侧文件栏",
                        "展开或折叠文件树与收藏导航面板（快捷键 Ctrl+B）。",
                        sidebar_switch,
                        p,
                    ),
                    setting_row(
                        "显示右侧大纲预览栏",
                        "在打开笔记时在右侧显示文档标题大纲，支持目录折叠与点击跳转（Ctrl+Shift+O）。",
                        inspector_switch,
                        p,
                    ),
                ],
            ))
            .child(settings_section_card(
                "高级",
                None,
                p,
                vec![setting_row(
                    "缩放比例",
                    "控制应用程序的整体缩放比例。",
                    zoom_slider,
                    p,
                )],
            ))
            .into_any_element()
    }

    fn render_settings_editor(&self, p: WeftleafPalette, cx: &mut Context<Self>) -> AnyElement {
        let cfg = &self.user_config;
        let defaults = UserConfig::default();

        let editor_font_slider = slider_with_reset(
            "editor-font-size",
            format_px_value(cfg.editor_font_size),
            56.0,
            (cfg.editor_font_size - defaults.editor_font_size).abs() < 0.05,
            &self.settings.slider_editor_font_size,
            "编辑器字号",
            p,
            cx.listener(|view, _, window, cx| {
                view.user_config.editor_font_size = UserConfig::default().editor_font_size;
                view.settings
                    .sync_from_config(&view.user_config, window, cx);
                view.apply_runtime_preferences(window, cx);
            }),
        );

        let editor_lh_slider = slider_with_reset(
            "editor-line-height",
            format!("{:.2}", cfg.editor_line_height),
            44.0,
            (cfg.editor_line_height - defaults.editor_line_height).abs() < 0.01,
            &self.settings.slider_editor_line_height,
            "编辑器行高",
            p,
            cx.listener(|view, _, window, cx| {
                view.user_config.editor_line_height = UserConfig::default().editor_line_height;
                view.settings
                    .sync_from_config(&view.user_config, window, cx);
                view.apply_runtime_preferences(window, cx);
            }),
        );

        let line_num_switch = Switch::new("set-ed-line-numbers")
            .checked(cfg.editor_line_numbers)
            .color(p.accent)
            .accessibility_label("显示编辑器行号")
            .on_change(cx.listener(|view, checked: &bool, window, cx| {
                view.user_config.editor_line_numbers = *checked;
                view.apply_runtime_preferences(window, cx);
            }));

        let wrap_switch = Switch::new("set-ed-soft-wrap")
            .checked(cfg.editor_soft_wrap)
            .color(p.accent)
            .accessibility_label("启用自动换行")
            .on_change(cx.listener(|view, checked: &bool, window, cx| {
                view.user_config.editor_soft_wrap = *checked;
                view.apply_runtime_preferences(window, cx);
            }));

        let tab_slider = slider_with_reset(
            "editor-tab-size",
            format!("{} 空格", cfg.editor_tab_size),
            52.0,
            cfg.editor_tab_size == defaults.editor_tab_size,
            &self.settings.slider_editor_tab_size,
            "Tab 缩进宽度",
            p,
            cx.listener(|view, _, window, cx| {
                view.user_config.editor_tab_size = UserConfig::default().editor_tab_size;
                view.settings
                    .sync_from_config(&view.user_config, window, cx);
                view.apply_runtime_preferences(window, cx);
            }),
        );

        let preview_font_slider = slider_with_reset(
            "preview-font-size",
            format_px_value(cfg.preview_font_size),
            56.0,
            (cfg.preview_font_size - defaults.preview_font_size).abs() < 0.05,
            &self.settings.slider_preview_font_size,
            "预览正文字号",
            p,
            cx.listener(|view, _, window, cx| {
                view.user_config.preview_font_size = UserConfig::default().preview_font_size;
                view.settings
                    .sync_from_config(&view.user_config, window, cx);
                view.apply_runtime_preferences(window, cx);
            }),
        );

        let preview_lh_slider = slider_with_reset(
            "preview-line-height",
            format!("{:.2}", cfg.preview_line_height),
            44.0,
            (cfg.preview_line_height - defaults.preview_line_height).abs() < 0.01,
            &self.settings.slider_preview_line_height,
            "预览正文行高",
            p,
            cx.listener(|view, _, window, cx| {
                view.user_config.preview_line_height = UserConfig::default().preview_line_height;
                view.settings
                    .sync_from_config(&view.user_config, window, cx);
                view.apply_runtime_preferences(window, cx);
            }),
        );

        let preview_width_slider = slider_with_reset(
            "preview-max-width",
            format!("{:.0} px", cfg.preview_max_width),
            58.0,
            (cfg.preview_max_width - defaults.preview_max_width).abs() < 1.0,
            &self.settings.slider_preview_max_width,
            "最大阅读宽度",
            p,
            cx.listener(|view, _, window, cx| {
                view.user_config.preview_max_width = UserConfig::default().preview_max_width;
                view.settings
                    .sync_from_config(&view.user_config, window, cx);
                view.apply_runtime_preferences(window, cx);
            }),
        );

        let code_ln_switch = Switch::new("set-pv-code-ln")
            .checked(cfg.preview_code_line_numbers)
            .color(p.accent)
            .accessibility_label("预览代码块显示行号")
            .on_change(cx.listener(|view, checked: &bool, window, cx| {
                view.user_config.preview_code_line_numbers = *checked;
                view.apply_runtime_preferences(window, cx);
            }));

        let remote_images_switch = Switch::new("set-pv-remote-img")
            .checked(cfg.preview_load_remote_images)
            .color(p.accent)
            .accessibility_label("自动加载远程图片")
            .on_change(cx.listener(|view, checked: &bool, window, cx| {
                view.set_remote_image_autoload(*checked, window, cx);
            }));

        div()
            .flex()
            .flex_col()
            .gap(px(26.0))
            .child(settings_section_card(
                "源码编辑",
                None,
                p,
                vec![
                    setting_row(
                        "编辑器字号",
                        "单独微调源码编辑区字号（12–26 px，默认 16 px）。",
                        editor_font_slider,
                        p,
                    ),
                    setting_row(
                        "编辑器行高",
                        "行间距倍率，影响源码阅读密度（1.20–2.20，默认 1.60）。",
                        editor_lh_slider,
                        p,
                    ),
                    setting_row(
                        "显示行号",
                        "在源码编辑器左侧显示行号槽，便于跳转定位与错误排查。",
                        line_num_switch,
                        p,
                    ),
                    setting_row(
                        "长行自动换行",
                        "超出窗口宽度时自动视觉折行，不修改 Markdown 原始换行符。",
                        wrap_switch,
                        p,
                    ),
                    setting_row(
                        "Tab 缩进宽度",
                        "按 Tab 键插入的空格数量（2–8 空格，默认 4 空格）。",
                        tab_slider,
                        p,
                    ),
                ],
            ))
            .child(settings_section_card(
                "阅读与预览",
                None,
                p,
                vec![
                    setting_row(
                        "预览正文字号",
                        "同步按比例缩放段落、标题与 LaTeX 公式字号（12–26 px，默认 15.5 px）。",
                        preview_font_slider,
                        p,
                    ),
                    setting_row(
                        "预览正文行高",
                        "调整中文与混排段落的行距舒适度（1.30–2.20，默认 1.72）。",
                        preview_lh_slider,
                        p,
                    ),
                    setting_row(
                        "最大阅读宽度",
                        "单栏预览模式下正文内容的最大排布宽度（560–1400 px，默认 780 px）。",
                        preview_width_slider,
                        p,
                    ),
                    setting_row(
                        "代码块显示行号",
                        "在语法高亮代码块左侧显示行号列。",
                        code_ln_switch,
                        p,
                    ),
                    setting_row(
                        "自动加载远程图片",
                        "开启后预览会自动请求 http/https 图片（会向图片服务器暴露 IP）；关闭时可在预览中右键单独加载。",
                        remote_images_switch,
                        p,
                    ),
                ],
            ))
            .into_any_element()
    }

    fn render_settings_files_and_links(
        &self,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let cfg = &self.user_config;
        let defaults = UserConfig::default();

        let auto_save_badge = pill_badge("实时自动保存已开启", p.accent_soft, p.accent);
        let delay_slider = slider_with_reset(
            "auto-save-delay",
            format_delay_ms(cfg.auto_save_delay_ms),
            58.0,
            cfg.auto_save_delay_ms == defaults.auto_save_delay_ms,
            &self.settings.slider_auto_save_delay,
            "实时保存防抖延迟",
            p,
            cx.listener(|view, _, window, cx| {
                view.user_config.auto_save_delay_ms = UserConfig::default().auto_save_delay_ms;
                view.settings
                    .sync_from_config(&view.user_config, window, cx);
                view.apply_runtime_preferences(window, cx);
            }),
        );

        let sync_filename_switch = Switch::new("set-sync-filename-with-title")
            .checked(cfg.sync_filename_with_title)
            .color(p.accent)
            .accessibility_label("文件名与主标题保持同步")
            .on_change(cx.listener(|view, checked: &bool, window, cx| {
                view.user_config.sync_filename_with_title = *checked;
                view.apply_runtime_preferences(window, cx);
            }));

        let recovery_switch = Switch::new("set-recovery-drafts")
            .checked(cfg.recovery_drafts_enabled)
            .color(p.accent)
            .accessibility_label("启用崩溃恢复草稿")
            .on_change(cx.listener(|view, checked: &bool, window, cx| {
                view.user_config.recovery_drafts_enabled = *checked;
                view.apply_runtime_preferences(window, cx);
            }));

        let vault_desc = self
            .vault
            .as_ref()
            .map(|v| format!("{} — {}", v.display_name, v.root_path))
            .unwrap_or_else(|| "尚未打开本地 Markdown 笔记目录".to_string());
        let has_vault = self.vault.is_some();

        let vault_actions = div()
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .gap(px(6.0))
            .child(
                labeled_icon_button(
                    "set-open-vault",
                    WeftleafIcon::FolderOpen,
                    "切换目录…",
                    icon_size::BUTTON_LABEL,
                    false,
                )
                .small()
                .ghost()
                .on_click(cx.listener(|view, _, window, cx| {
                    view.close_active_overlay(window, cx);
                    view.prompt_open_vault(window, cx);
                })),
            )
            .child(
                labeled_icon_button(
                    "set-refresh-tree",
                    WeftleafIcon::RefreshCw,
                    "刷新",
                    icon_size::BUTTON_LABEL,
                    false,
                )
                .small()
                .ghost()
                .disabled(!has_vault)
                .on_click(cx.listener(|view, _, window, cx| {
                    view.refresh_file_tree(window, cx);
                })),
            );

        let recovery_badge = if self.unresolved_recoveries > 0 {
            div()
                .flex()
                .flex_row()
                .flex_none()
                .items_center()
                .gap(px(6.0))
                .child(pill_badge(
                    format!("{} 个待处理草稿", self.unresolved_recoveries),
                    p.status_warn_bg,
                    p.status_warn,
                ))
                .child(
                    Button::new("set-dismiss-recoveries")
                        .ghost()
                        .compact()
                        .label("清除")
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.dismiss_recoveries(None, window, cx);
                        })),
                )
        } else {
            pill_badge("无未处理草稿", p.hover_bg, p.text_secondary)
        };

        let (idx_label, idx_bg, idx_fg, idx_detail) = match self.index_status.as_ref() {
            Some(st) => {
                let (lbl, bg, fg) = match st.state {
                    IndexState::Ready => ("就绪", p.accent_soft, p.status_ok),
                    IndexState::Indexing => ("正在索引", p.status_warn_bg, p.status_warn),
                    IndexState::Stale => ("待更新", p.status_warn_bg, p.status_warn),
                    IndexState::Unavailable => ("不可用", p.status_err_bg, p.status_err),
                };
                let detail = format!(
                    "已索引 {} 篇笔记 · generation {} · 待处理 {} 项",
                    st.indexed_sources, st.generation, st.pending_jobs
                );
                (lbl, bg, fg, detail)
            }
            None => (
                "未加载",
                p.hover_bg,
                p.text_secondary,
                "打开笔记目录后自动建立独立派生索引（index.sqlite）。".to_string(),
            ),
        };

        let index_actions = div()
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .gap(px(6.0))
            .child(
                labeled_icon_button(
                    "set-index-scan",
                    WeftleafIcon::RefreshCw,
                    "增量扫描",
                    icon_size::BUTTON_LABEL,
                    false,
                )
                .small()
                .ghost()
                .disabled(!has_vault || self.index_rebuilding)
                .on_click(cx.listener(|view, _, window, cx| {
                    view.trigger_active_vault_scan(window, cx);
                })),
            )
            .child(
                labeled_icon_button(
                    "set-index-rebuild",
                    WeftleafIcon::RotateCw,
                    "重建索引",
                    icon_size::BUTTON_LABEL,
                    self.index_rebuilding,
                )
                .small()
                .ghost()
                .disabled(!has_vault || self.index_rebuilding)
                .on_click(cx.listener(|view, _, window, cx| {
                    view.rebuild_active_vault_index(window, cx);
                })),
            );

        let inbox_folder_control = div()
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .gap(px(6.0))
            .child(
                div()
                    .w(px(160.0))
                    .child(Input::new(&self.settings.inbox_folder_input).small()),
            )
            .child(
                Button::new("set-inbox-folder-apply")
                    .small()
                    .ghost()
                    .label("保存")
                    .on_click(cx.listener(|view, _, window, cx| {
                        let raw = view
                            .settings
                            .inbox_folder_input
                            .read(cx)
                            .value()
                            .to_string();
                        let clean = weftleaf_core::normalize_inbox_folder(&raw);
                        view.user_config.inbox_folder = clean.clone();
                        view.settings
                            .inbox_folder_input
                            .update(cx, |input, cx| input.set_value(&clean, window, cx));
                        view.apply_runtime_preferences(window, cx);
                        view.refresh_inbox_notes(cx);
                        view.info_notice = Some(format!("闪念收件箱目录已更新为 `{clean}/`"));
                        cx.notify();
                    })),
            );

        let global_hotkey_switch = Switch::new("set-global-quick-capture")
            .checked(cfg.global_quick_capture_enabled)
            .color(p.accent)
            .accessibility_label("启用 Windows 全局闪念热键")
            .on_change(cx.listener(|view, checked: &bool, window, cx| {
                view.user_config.global_quick_capture_enabled = *checked;
                view.apply_runtime_preferences(window, cx);
            }));

        const GLOBAL_HOTKEY_PRESETS: &[(&str, &str)] = &[
            ("alt-shift-n", "Alt+Shift+N"),
            ("ctrl-alt-n", "Ctrl+Alt+N"),
            ("ctrl-alt-space", "Ctrl+Alt+Space"),
        ];
        let active_global_hk = cfg.global_quick_capture_hotkey.as_str();
        let global_hotkey_presets = div()
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .gap(px(6.0))
            .children(
                GLOBAL_HOTKEY_PRESETS
                    .iter()
                    .enumerate()
                    .map(|(i, &(canon, label))| {
                        let selected = active_global_hk == canon;
                        Button::new(("set-global-hk-preset", i))
                            .xsmall()
                            .when(selected, |b| b.primary())
                            .when(!selected, |b| b.ghost())
                            .disabled(!cfg.global_quick_capture_enabled)
                            .label(label)
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.user_config.global_quick_capture_hotkey = canon.to_string();
                                view.apply_runtime_preferences(window, cx);
                                cx.notify();
                            }))
                    }),
            );

        let mut stack = div()
            .flex()
            .flex_col()
            .gap(px(26.0))
            .child(settings_section_card(
                "笔记库",
                None,
                p,
                vec![setting_row(
                    "当前笔记目录",
                    vault_desc,
                    vault_actions,
                    p,
                )],
            ))
            .child(settings_section_card(
                "离线闪念收件箱",
                Some("断网直写本地 .md 与原图，绑定云同步后联网自动同步"),
                p,
                vec![
                    setting_row(
                        "收件箱相对目录",
                        "闪念笔记写入该目录，粘贴或附加的原图保存至其下的 assets/ 目录（默认 Inbox）。",
                        inbox_folder_control,
                        p,
                    ),
                    setting_row(
                        "启用 Windows 全局闪念热键",
                        "在托盘后台运行时响应系统级快捷键，从任意窗口一键唤出离线闪念收件箱。",
                        global_hotkey_switch,
                        p,
                    ),
                    setting_row(
                        "全局热键组合",
                        "若被其他软件占用可在以下安全组合间切换；应用内亦支持自定义 Ctrl+Shift+N。",
                        global_hotkey_presets,
                        p,
                    ),
                ],
            ))
            .child(settings_section_card(
                "实时保存",
                None,
                p,
                vec![
                    setting_row(
                        "实时自动保存",
                        "内容改动、切换笔记、失焦或关闭窗口时自动经安全写入路径落盘；输入法组合中、只读模式或外部冲突时绝不静默覆盖。",
                        auto_save_badge,
                        p,
                    ),
                    setting_row(
                        "实时保存防抖延迟",
                        "连续键入时合并短时写盘，停止输入后立即落盘（100 ms–5 秒，默认 200 ms）。",
                        delay_slider,
                        p,
                    ),
                    setting_row(
                        "文件名与主标题保持同步",
                        "保存时自动将文件名同步为文档的第一个一级标题（# 标题），重名时自动编号。",
                        sync_filename_switch,
                        p,
                    ),
                ],
            ))
            .child(settings_section_card(
                "崩溃恢复保护",
                None,
                p,
                vec![
                    setting_row(
                        "崩溃恢复草稿",
                        "未保存修改在 1.5 秒防抖后写入独立恢复区（输入法组合态绝不触发）。",
                        recovery_switch,
                        p,
                    ),
                    setting_row(
                        "恢复草稿状态",
                        "派生索引重建不会删除任何持久状态或恢复草稿。",
                        recovery_badge,
                        p,
                    ),
                ],
            ))
            .child(settings_section_card(
                "派生索引与链接",
                None,
                p,
                vec![
                    setting_row(
                        "当前索引状态",
                        idx_detail,
                        pill_badge(idx_label, idx_bg, idx_fg),
                        p,
                    ),
                    setting_row(
                        "扫描与重建操作",
                        "安全刷新或全量重建 index.sqlite（全文搜索、标题、标签与双向链接），不影响笔记原文与恢复草稿。",
                        index_actions,
                        p,
                    ),
                ],
            ));

        if !self.config_warnings.is_empty() {
            let warn_items: Vec<AnyElement> = self
                .config_warnings
                .iter()
                .enumerate()
                .map(|(idx, msg)| {
                    div()
                        .id(("cfg-warn", idx))
                        .flex()
                        .flex_row()
                        .items_start()
                        .gap(px(8.0))
                        .px(px(20.0))
                        .py(px(13.0))
                        .child(
                            sized_icon(WeftleafIcon::TriangleAlert, icon_size::BADGE)
                                .text_color(p.status_warn),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(ui_rem(12.0))
                                .text_color(p.status_warn)
                                .child(msg.clone()),
                        )
                        .into_any_element()
                })
                .collect();
            stack = stack.child(settings_section_card(
                "配置文件提示",
                Some("加载 config.toml 时检测到的非致命提醒"),
                p,
                warn_items,
            ));
        }

        stack.into_any_element()
    }

    pub(crate) fn set_shortcuts_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.user_config.shortcuts.enabled == enabled {
            return;
        }
        self.user_config.shortcuts.enabled = enabled;
        apply_keybindings(&self.user_config.shortcuts, cx);
        self.persist_user_config(cx);
        cx.notify();
    }

    pub(crate) fn start_recording_shortcut(
        &mut self,
        command_id: &'static str,
        replace_chord: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.settings.shortcut_hotkey_filter_listening = false;
        self.settings.shortcut_feedback_error = None;
        if self.settings.shortcut_recording_command == Some(command_id)
            && self.settings.shortcut_recording_replace_chord == replace_chord
        {
            self.settings.shortcut_recording_command = None;
            self.settings.shortcut_recording_replace_chord = None;
        } else {
            self.settings.shortcut_recording_command = Some(command_id);
            self.settings.shortcut_recording_replace_chord = replace_chord;
            window.focus(&self.focus_handle, cx);
        }
        cx.notify();
    }

    pub(crate) fn toggle_hotkey_filter_listening(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.settings.shortcut_recording_command = None;
        self.settings.shortcut_recording_replace_chord = None;
        self.settings.shortcut_feedback_error = None;
        if self.settings.shortcut_hotkey_filter_listening {
            self.settings.shortcut_hotkey_filter_listening = false;
        } else {
            self.settings.shortcut_hotkey_filter_listening = true;
            window.focus(&self.focus_handle, cx);
        }
        cx.notify();
    }

    pub(crate) fn clear_shortcut_hotkey_filter(&mut self, cx: &mut Context<Self>) {
        self.settings.shortcut_hotkey_filter_listening = false;
        self.settings.shortcut_hotkey_filter_chord = None;
        cx.notify();
    }

    pub(crate) fn remove_shortcut_binding(
        &mut self,
        command_id: &'static str,
        chord: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(meta) = find_command_meta(command_id) else {
            return;
        };
        self.user_config
            .shortcuts
            .remove_binding(meta.id, meta.default_bindings, chord);
        self.settings.shortcut_feedback_error = None;
        apply_keybindings(&self.user_config.shortcuts, cx);
        self.persist_user_config(cx);
        cx.notify();
    }

    pub(crate) fn reset_single_shortcut(
        &mut self,
        command_id: &'static str,
        cx: &mut Context<Self>,
    ) {
        self.user_config.shortcuts.reset_command(command_id);
        self.settings.shortcut_feedback_error = None;
        apply_keybindings(&self.user_config.shortcuts, cx);
        self.persist_user_config(cx);
        cx.notify();
    }

    pub(crate) fn reset_all_shortcuts(&mut self, cx: &mut Context<Self>) {
        self.user_config.shortcuts.reset_all_overrides();
        self.settings.cancel_shortcut_listening();
        apply_keybindings(&self.user_config.shortcuts, cx);
        self.persist_user_config(cx);
        self.info_notice = Some("已恢复全部快捷键为默认设置".to_string());
        cx.notify();
    }

    /// Global keystroke interceptor hook invoked before GPUI action dispatch.
    /// Returns `true` when the keystroke was consumed by shortcut recording or hotkey-filter listening.
    pub(crate) fn handle_shortcut_keystroke_intercept(
        &mut self,
        keystroke: &Keystroke,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let in_shortcuts_settings = matches!(self.active_overlay, Some(ActiveOverlay::Settings))
            && self.settings_section == SettingsSection::Shortcuts
            && self.settings.active_font_picker.is_none()
            && !self.settings.active_release_notes;
        if !in_shortcuts_settings {
            return false;
        }
        if self.settings.shortcut_recording_command.is_none()
            && !self.settings.shortcut_hotkey_filter_listening
        {
            return false;
        }

        // Ignore lone modifier presses so the user can hold Ctrl/Alt/Shift before pressing the key.
        if keystroke.is_modifier_key() {
            return true;
        }

        // Bare Escape cancels recording or hotkey-filter listening without closing the modal.
        if keystroke.key.eq_ignore_ascii_case("escape")
            && !keystroke.modifiers.control
            && !keystroke.modifiers.alt
            && !keystroke.modifiers.platform
        {
            self.settings.cancel_shortcut_listening();
            cx.notify();
            return true;
        }

        let Some(canonical) = keystroke_from_gpui(keystroke) else {
            self.settings.shortcut_feedback_error = Some("无法识别该按键组合，请重试".to_string());
            cx.notify();
            return true;
        };

        if self.settings.shortcut_hotkey_filter_listening {
            self.settings.shortcut_hotkey_filter_listening = false;
            self.settings.shortcut_hotkey_filter_chord = Some(canonical);
            self.settings.shortcut_feedback_error = None;
            cx.notify();
            return true;
        }

        if let Some(cmd_id) = self.settings.shortcut_recording_command {
            let Some(meta) = find_command_meta(cmd_id) else {
                self.settings.shortcut_recording_command = None;
                self.settings.shortcut_recording_replace_chord = None;
                cx.notify();
                return true;
            };
            let result = if let Some(old_chord) =
                self.settings.shortcut_recording_replace_chord.as_deref()
            {
                self.user_config.shortcuts.replace_binding(
                    meta.id,
                    meta.default_bindings,
                    old_chord,
                    &canonical,
                )
            } else {
                self.user_config
                    .shortcuts
                    .add_binding(meta.id, meta.default_bindings, &canonical)
            };
            match result {
                Ok(_) => {
                    self.settings.shortcut_recording_command = None;
                    self.settings.shortcut_recording_replace_chord = None;
                    self.settings.shortcut_feedback_error = None;
                    apply_keybindings(&self.user_config.shortcuts, cx);
                    self.persist_user_config(cx);
                }
                Err(msg) => {
                    self.settings.shortcut_feedback_error = Some(msg.to_string());
                }
            }
            cx.notify();
            return true;
        }

        false
    }

    fn render_settings_shortcuts(&self, p: WeftleafPalette, cx: &mut Context<Self>) -> AnyElement {
        let shortcuts = &self.user_config.shortcuts;
        let shortcuts_enabled = shortcuts.enabled;
        let conflicts = detect_shortcut_conflicts(shortcuts);

        let total_count = SHORTCUT_COMMANDS.len();
        let mut assigned_count = 0usize;
        let mut unassigned_count = 0usize;
        let mut custom_count = 0usize;
        let mut conflict_cmd_count = 0usize;
        for cmd in SHORTCUT_COMMANDS {
            let eff = shortcuts.effective_bindings(cmd.id, cmd.default_bindings);
            if eff.is_empty() {
                unassigned_count += 1;
            } else {
                assigned_count += 1;
            }
            if shortcuts.is_customized(cmd.id, cmd.default_bindings) {
                custom_count += 1;
            }
            if eff.iter().any(|c| conflicts.contains_key(c)) {
                conflict_cmd_count += 1;
            }
        }

        // 1. Global Shortcuts Master Switch & Summary Card
        let global_switch = Switch::new("set-shortcuts-enabled")
            .checked(shortcuts_enabled)
            .color(p.accent)
            .accessibility_label("启用全局快捷键")
            .on_change(cx.listener(|view, checked: &bool, _, cx| {
                view.set_shortcuts_enabled(*checked, cx);
            }));

        let mut master_rows: Vec<AnyElement> = vec![setting_row(
            "启用快捷键功能",
            "默认开启。关闭后将暂停所有可配置快捷键（保留正常文字输入、编辑器基础编辑键与 Esc 关闭浮层）",
            global_switch,
            p,
        )];

        if !shortcuts_enabled {
            master_rows.push(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .mx(px(20.0))
                    .my(px(10.0))
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(radius::SM)
                    .bg(p.status_warn_bg)
                    .border_1()
                    .border_color(p.status_warn_border)
                    .child(
                        sized_icon(WeftleafIcon::TriangleAlert, icon_size::BADGE)
                            .text_color(p.status_warn),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(ui_rem(12.0))
                            .text_color(p.status_warn)
                            .child("全局快捷键已关闭，以下快捷键配置已保留但暂不生效，可随时重新开启。"),
                    )
                    .into_any_element(),
            );
        }

        let stats_row = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .px(px(20.0))
            .py(px(12.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .child(pill_badge(
                        format!("已分配 {assigned_count} / {total_count}"),
                        p.accent_soft,
                        p.accent,
                    ))
                    .child(pill_badge(
                        format!("未分配 {unassigned_count}"),
                        p.hover_bg,
                        p.text_secondary,
                    ))
                    .when(custom_count > 0, |el| {
                        el.child(pill_badge(
                            format!("已自定义 {custom_count}"),
                            p.hover_bg,
                            p.text_primary,
                        ))
                    })
                    .when(conflict_cmd_count > 0, |el| {
                        el.child(pill_badge(
                            format!("存在冲突 {conflict_cmd_count}"),
                            p.status_err_bg,
                            p.status_err,
                        ))
                    }),
            )
            .child(
                labeled_icon_button(
                    "reset-all-shortcuts-btn",
                    WeftleafIcon::RotateCcw,
                    "恢复全部默认",
                    14.0,
                    false,
                )
                .xsmall()
                .outline()
                .disabled(shortcuts.overrides.is_empty())
                .on_click(cx.listener(|view, _, _, cx| {
                    view.reset_all_shortcuts(cx);
                })),
            )
            .into_any_element();
        master_rows.push(stats_row);

        let master_card =
            settings_section_card("全局开关", Some("一键启用或关闭应用快捷键"), p, master_rows);

        // 2. Search Bar + Hotkey Filter Button + Filter Pills (Obsidian-style)
        let hotkey_filter_listening = self.settings.shortcut_hotkey_filter_listening;
        let hotkey_filter_chord = self.settings.shortcut_hotkey_filter_chord.clone();

        let search_bar = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .px(px(12.0))
            .py(px(6.0))
            .rounded(radius::MD)
            .bg(p.surface)
            .border_1()
            .border_color(if hotkey_filter_listening {
                p.accent
            } else {
                p.border_subtle
            })
            .child(sized_icon(WeftleafIcon::Search, icon_size::BADGE).text_color(p.icon))
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&self.settings.shortcut_search_input)
                        .appearance(false)
                        .bordered(false)
                        .cleanable(true)
                        .small(),
                ),
            )
            .when_some(hotkey_filter_chord.clone(), |el, chord| {
                el.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(4.0))
                        .pl(px(8.0))
                        .pr(px(4.0))
                        .py(px(2.0))
                        .rounded(radius::SM)
                        .bg(p.accent_soft)
                        .border_1()
                        .border_color(p.accent.opacity(0.4))
                        .child(
                            div()
                                .text_size(ui_rem(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.accent)
                                .child(format_keystroke_display(&chord)),
                        )
                        .child(
                            status_bar_icon_button(
                                "clear-hotkey-filter-btn",
                                WeftleafIcon::Close,
                                "清除按键筛选",
                            )
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.clear_shortcut_hotkey_filter(cx);
                            })),
                        ),
                )
            })
            .when(hotkey_filter_listening, |el| {
                el.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .px(px(8.0))
                        .py(px(2.0))
                        .rounded(radius::SM)
                        .bg(p.accent)
                        .text_size(ui_rem(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(0xFFFFFF))
                        .child("按下快捷键筛选… (Esc 取消)"),
                )
            })
            .child(
                compact_icon_button(
                    "toggle-hotkey-filter-btn",
                    WeftleafIcon::Keyboard,
                    if hotkey_filter_listening {
                        "取消按快捷键筛选"
                    } else {
                        "按快捷键筛选"
                    },
                )
                .when(
                    hotkey_filter_listening || hotkey_filter_chord.is_some(),
                    |b| b.text_color(p.accent),
                )
                .on_click(cx.listener(|view, _, window, cx| {
                    view.toggle_hotkey_filter_listening(window, cx);
                })),
            );

        let active_filter = self.settings.shortcut_filter_mode;
        let mut filter_tabs: Vec<(ShortcutFilterMode, usize, bool)> = vec![
            (ShortcutFilterMode::All, total_count, false),
            (ShortcutFilterMode::Assigned, assigned_count, false),
            (ShortcutFilterMode::Unassigned, unassigned_count, false),
            (ShortcutFilterMode::Custom, custom_count, false),
        ];
        if conflict_cmd_count > 0 || active_filter == ShortcutFilterMode::Conflicts {
            filter_tabs.push((ShortcutFilterMode::Conflicts, conflict_cmd_count, true));
        }

        let filter_pills_row = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .children(filter_tabs.into_iter().map(|(mode, count, is_danger)| {
                let selected = active_filter == mode;
                let pill_bg = if selected {
                    if is_danger { p.status_err } else { p.accent }
                } else if is_danger {
                    p.status_err_bg
                } else {
                    p.surface
                };
                let pill_fg = if selected {
                    rgb(0xFFFFFF).into()
                } else if is_danger {
                    p.status_err
                } else {
                    p.text_secondary
                };
                let pill_border = if selected {
                    pill_bg
                } else if is_danger {
                    p.status_err_border
                } else {
                    p.border_subtle
                };
                div()
                    .id(("shortcut-filter-pill", mode as usize))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(5.0))
                    .px(px(12.0))
                    .py(px(5.0))
                    .rounded_full()
                    .cursor_pointer()
                    .bg(pill_bg)
                    .border_1()
                    .border_color(pill_border)
                    .text_size(ui_rem(12.0))
                    .font_weight(if selected {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(pill_fg)
                    .when(!selected, |el| {
                        let hover_bg = if is_danger {
                            p.status_err_bg
                        } else {
                            p.hover_bg
                        };
                        el.hover(move |s| s.bg(hover_bg))
                    })
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.settings.shortcut_filter_mode = mode;
                        cx.notify();
                    }))
                    .child(mode.label())
                    .child(
                        div()
                            .text_size(ui_rem(11.0))
                            .opacity(if selected { 0.88 } else { 0.72 })
                            .child(count.to_string()),
                    )
            }));

        // 3. Filtered Command List Card
        let text_query = self
            .settings
            .shortcut_search_input
            .read(cx)
            .value()
            .to_string();
        let filtered = filter_shortcut_commands(
            shortcuts,
            &conflicts,
            active_filter,
            &text_query,
            hotkey_filter_chord.as_deref(),
        );
        let recording_cmd = self.settings.shortcut_recording_command;
        let has_active_query = !text_query.trim().is_empty()
            || hotkey_filter_chord.is_some()
            || active_filter != ShortcutFilterMode::All;

        let list_card: AnyElement = if filtered.is_empty() {
            div()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(10.0))
                .py(px(36.0))
                .px(px(20.0))
                .rounded(radius::LG)
                .bg(p.surface)
                .border_1()
                .border_color(p.border_subtle)
                .shadow(elevation::raised(&p))
                .child(
                    div()
                        .text_size(ui_rem(13.0))
                        .text_color(p.text_secondary)
                        .child("没有匹配的快捷键命令"),
                )
                .when(has_active_query, |el| {
                    el.child(
                        Button::new("clear-shortcut-filters-btn")
                            .xsmall()
                            .outline()
                            .label("重置筛选条件")
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.settings.shortcut_filter_mode = ShortcutFilterMode::All;
                                view.settings.shortcut_hotkey_filter_chord = None;
                                view.settings.shortcut_hotkey_filter_listening = false;
                                view.settings.shortcut_search_input.update(cx, |s, cx| {
                                    s.set_value("", window, cx);
                                });
                                cx.notify();
                            })),
                    )
                })
                .into_any_element()
        } else {
            let mut card_children: Vec<AnyElement> = Vec::with_capacity(filtered.len() * 2);
            for (idx, cmd) in filtered.iter().enumerate() {
                if idx > 0 {
                    card_children.push(
                        div()
                            .mx(px(18.0))
                            .h(px(1.0))
                            .flex_none()
                            .bg(p.border_subtle)
                            .into_any_element(),
                    );
                }

                let cmd_id = cmd.id;
                let effective = shortcuts.effective_bindings(cmd.id, cmd.default_bindings);
                let is_customized = shortcuts.is_customized(cmd.id, cmd.default_bindings);
                let is_recording = recording_cmd == Some(cmd_id);

                // Right-side binding pills & action controls
                let mut right_controls = div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_end()
                    .gap(px(6.0))
                    .flex_none();

                if is_recording {
                    right_controls = right_controls
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.0))
                                .px(px(10.0))
                                .py(px(4.0))
                                .rounded(radius::SM)
                                .bg(p.accent_soft)
                                .border_1()
                                .border_color(p.accent)
                                .text_size(ui_rem(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.accent)
                                .child("请按下快捷键… (Esc 取消)"),
                        )
                        .child(
                            status_bar_icon_button(
                                ("shortcut-cancel-rec", idx),
                                WeftleafIcon::Close,
                                "取消录制",
                            )
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.settings.cancel_shortcut_listening();
                                cx.notify();
                            })),
                        );
                } else {
                    if effective.is_empty() {
                        right_controls = right_controls.child(
                            div()
                                .id(("shortcut-empty-pill", idx))
                                .px(px(8.0))
                                .py(px(3.0))
                                .rounded(radius::SM)
                                .bg(p.canvas)
                                .border_1()
                                .border_color(p.border_subtle)
                                .text_size(ui_rem(11.5))
                                .text_color(p.text_secondary.opacity(0.75))
                                .cursor_pointer()
                                .hover(move |s| s.border_color(p.accent).text_color(p.accent))
                                .on_click(cx.listener(move |view, _, window, cx| {
                                    view.start_recording_shortcut(cmd_id, None, window, cx);
                                }))
                                .child("未设置"),
                        );
                    } else {
                        for (b_idx, chord) in effective.iter().enumerate() {
                            let conflict_names: Vec<&'static str> = conflicts
                                .get(chord)
                                .map(|ids| {
                                    ids.iter()
                                        .copied()
                                        .filter(|other_id| *other_id != cmd_id)
                                        .filter_map(|other_id| {
                                            find_command_meta(other_id).map(|m| m.label)
                                        })
                                        .collect()
                                })
                                .unwrap_or_default();
                            let has_conflict = !conflict_names.is_empty();
                            let remove_tooltip: SharedString = if has_conflict {
                                format!(
                                    "与「{}」冲突 · 点击移除此快捷键",
                                    conflict_names.join("、")
                                )
                                .into()
                            } else {
                                "移除此快捷键".into()
                            };

                            let pill_bg = if has_conflict {
                                p.status_err_bg
                            } else {
                                p.canvas
                            };
                            let pill_border = if has_conflict {
                                p.status_err_border
                            } else {
                                p.border
                            };
                            let pill_fg = if has_conflict {
                                p.status_err
                            } else {
                                p.text_primary
                            };
                            let chord_for_edit = chord.clone();
                            let chord_for_remove = chord.clone();

                            right_controls = right_controls.child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(4.0))
                                    .pl(px(8.0))
                                    .pr(px(3.0))
                                    .py(px(2.0))
                                    .rounded(radius::SM)
                                    .bg(pill_bg)
                                    .border_1()
                                    .border_color(pill_border)
                                    .when(!shortcuts_enabled, |el| el.opacity(0.55))
                                    .child(
                                        div()
                                            .id(("shortcut-edit", idx * 8 + b_idx))
                                            .text_size(ui_rem(11.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(pill_fg)
                                            .cursor_pointer()
                                            .hover(move |s| s.text_color(p.accent))
                                            .tooltip(|window, cx| {
                                                Tooltip::new("点击修改快捷键").build(window, cx)
                                            })
                                            .on_click(cx.listener(move |view, _, window, cx| {
                                                view.start_recording_shortcut(
                                                    cmd_id,
                                                    Some(chord_for_edit.clone()),
                                                    window,
                                                    cx,
                                                );
                                            }))
                                            .child(format_keystroke_display(chord)),
                                    )
                                    .child(
                                        status_bar_icon_button(
                                            ("shortcut-rm", idx * 8 + b_idx),
                                            WeftleafIcon::Close,
                                            remove_tooltip,
                                        )
                                        .size(px(18.0))
                                        .on_click(
                                            cx.listener(move |view, _, _, cx| {
                                                view.remove_shortcut_binding(
                                                    cmd_id,
                                                    &chord_for_remove,
                                                    cx,
                                                );
                                            }),
                                        ),
                                    ),
                            );
                        }
                    }

                    if is_customized {
                        right_controls = right_controls.child(
                            status_bar_icon_button(
                                ("shortcut-reset", idx),
                                WeftleafIcon::RotateCcw,
                                "恢复默认快捷键",
                            )
                            .on_click(cx.listener(
                                move |view, _, _, cx| {
                                    view.reset_single_shortcut(cmd_id, cx);
                                },
                            )),
                        );
                    }
                }

                let row = div()
                    .id(("shortcut-row", idx))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(14.0))
                    .px(px(18.0))
                    .py(px(10.0))
                    .when(is_recording, |el| el.bg(p.accent_soft.opacity(0.35)))
                    .when(!is_recording, |el| {
                        el.hover(move |s| s.bg(p.hover_bg.opacity(0.45)))
                    })
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .flex_none()
                                    .px(px(6.0))
                                    .py(px(1.5))
                                    .rounded(radius::XS)
                                    .bg(p.canvas)
                                    .border_1()
                                    .border_color(p.border_subtle)
                                    .text_size(ui_rem(10.5))
                                    .text_color(p.text_secondary)
                                    .child(cmd.category.label()),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(ui_rem(13.0))
                                    .text_color(p.text_primary)
                                    .child(cmd.label),
                            ),
                    )
                    .child(right_controls);

                card_children.push(row.into_any_element());
            }

            div()
                .flex()
                .flex_col()
                .rounded(radius::LG)
                .bg(p.surface)
                .border_1()
                .border_color(p.border_subtle)
                .shadow(elevation::raised(&p))
                .overflow_hidden()
                .children(card_children)
                .into_any_element()
        };

        // 4. Built-in non-configurable reference card
        let fixed_rows: Vec<AnyElement> = FIXED_BUILTIN_SHORTCUTS
            .iter()
            .map(|(keys, label)| {
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .px(px(20.0))
                    .py(px(11.0))
                    .child(
                        div()
                            .text_size(ui_rem(12.5))
                            .text_color(p.text_secondary)
                            .child(*label),
                    )
                    .child(kbd_hint(*keys, p))
                    .into_any_element()
            })
            .collect();
        let fixed_card = settings_section_card(
            "内置固定按键",
            Some("系统与编辑器原生保留，不受快捷键全局开关影响"),
            p,
            fixed_rows,
        );

        let mut stack = div()
            .flex()
            .flex_col()
            .gap(px(16.0))
            .child(master_card)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .child(search_bar)
                    .child(filter_pills_row),
            );

        if let Some(err_msg) = &self.settings.shortcut_feedback_error {
            stack = stack.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(radius::SM)
                    .bg(p.status_err_bg)
                    .border_1()
                    .border_color(p.status_err_border)
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .min_w_0()
                            .child(
                                sized_icon(WeftleafIcon::TriangleAlert, icon_size::BADGE)
                                    .text_color(p.status_err),
                            )
                            .child(
                                div()
                                    .text_size(ui_rem(12.0))
                                    .text_color(p.status_err)
                                    .child(err_msg.clone()),
                            ),
                    )
                    .child(
                        status_bar_icon_button(
                            "dismiss-shortcut-err-btn",
                            WeftleafIcon::Close,
                            "关闭提示",
                        )
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.settings.shortcut_feedback_error = None;
                            cx.notify();
                        })),
                    ),
            );
        }

        stack.child(list_card).child(fixed_card).into_any_element()
    }

    fn render_settings_about(&self, p: WeftleafPalette, cx: &mut Context<Self>) -> AnyElement {
        let defaults = UserConfig::default();

        let about_card = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(20.0))
            .px(px(20.0))
            .py(px(18.0))
            .child(app_logo(48.0))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_size(ui_rem(15.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text_primary)
                                    .child("笺织 Weftleaf"),
                            )
                            .child(pill_badge(
                                format!("v{}", env!("CARGO_PKG_VERSION")),
                                p.accent_soft,
                                p.accent,
                            )),
                    )
                    .child(
                        div()
                            .text_size(ui_rem(12.0))
                            .text_color(p.text_secondary)
                            .child("本地 Markdown 笔记与 AI 上下文工具"),
                    ),
            )
            .into_any_element();

        let close_to_tray_switch = Switch::new("set-close-to-tray")
            .checked(self.user_config.close_to_tray)
            .color(p.accent)
            .accessibility_label("关闭界面后驻留系统托盘")
            .on_change(cx.listener(|view, checked: &bool, window, cx| {
                view.user_config.close_to_tray = *checked;
                view.apply_runtime_preferences(window, cx);
                view.sync_daemon_tray_mode(cx);
            }));

        let full_quit_btn = Button::new("set-full-quit")
            .small()
            .ghost()
            .label("退出全部进程")
            .on_click(cx.listener(|view, _, window, cx| {
                view.request_full_quit(window, cx);
            }));

        let idle_secs = self.user_config.idle_shutdown_secs;
        let idle_slider = slider_with_reset(
            "idle-shutdown",
            format_idle_secs(idle_secs),
            64.0,
            idle_secs == defaults.idle_shutdown_secs,
            &self.settings.slider_idle_shutdown,
            "无客户端空闲自动退出",
            p,
            cx.listener(|view, _, window, cx| {
                view.user_config.idle_shutdown_secs = UserConfig::default().idle_shutdown_secs;
                view.settings
                    .sync_from_config(&view.user_config, window, cx);
                view.apply_runtime_preferences(window, cx);
                view.refresh_daemon_status(cx);
            }),
        );

        let reset_control: AnyElement = if self.settings_reset_confirm {
            div()
                .flex()
                .flex_row()
                .flex_none()
                .items_center()
                .gap(px(6.0))
                .child(
                    Button::new("set-reset-cancel")
                        .small()
                        .ghost()
                        .label("取消")
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.settings_reset_confirm = false;
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("set-reset-confirm")
                        .small()
                        .primary()
                        .label("确认恢复默认")
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.reset_settings_to_defaults(window, cx);
                        })),
                )
                .into_any_element()
        } else {
            labeled_icon_button(
                "set-reset-trigger",
                WeftleafIcon::RotateCcw,
                "恢复默认设置",
                icon_size::BUTTON_LABEL,
                false,
            )
            .small()
            .ghost()
            .on_click(cx.listener(|view, _, _, cx| {
                view.settings_reset_confirm = true;
                cx.notify();
            }))
            .into_any_element()
        };

        div()
            .flex()
            .flex_col()
            .gap(px(26.0))
            .child(settings_section_card("应用", None, p, vec![about_card]))
            .child(self.render_update_section_card(p, cx))
            .child(settings_section_card(
                "后台服务",
                None,
                p,
                vec![
                    setting_row(
                        "关闭界面后驻留系统托盘",
                        "关闭主窗口后保留轻量后台在托盘运行，右键托盘图标可重新打开界面或彻底退出。",
                        close_to_tray_switch,
                        p,
                    ),
                    setting_row(
                        "无客户端空闲自动退出",
                        "未启用托盘常驻时，关闭全部窗口后等待该时长自动退出后台服务（0 为不自动退出，默认 1 分钟）。",
                        idle_slider,
                        p,
                    ),
                    setting_row(
                        "彻底退出应用与后台服务",
                        "立即保存当前笔记并停止后台服务与托盘图标。",
                        full_quit_btn,
                        p,
                    ),
                ],
            ))
            .child(settings_section_card(
                "配置维护",
                None,
                p,
                vec![setting_row(
                    "恢复默认软件设置",
                    "将主题、字体、缩放、编辑器、预览与自动保存等偏好恢复为默认值，保留当前笔记目录与窗口尺寸。",
                    reset_control,
                    p,
                )],
            ))
            .into_any_element()
    }

    fn render_update_section_card(&self, p: WeftleafPalette, cx: &mut Context<Self>) -> Div {
        let now = now_unix_secs();
        let relative_checked =
            format_relative_check_time(self.user_config.update_last_checked_unix_secs, now);
        let auto_mode = AutoUpdateMode::from_config_str(&self.user_config.update_auto_mode);

        let (status_title, status_subtitle, status_color, progress_fraction): (
            String,
            String,
            gpui_kit::Hsla,
            Option<f32>,
        ) = match &self.update_state {
            UpdateState::Idle => {
                let title = if self.user_config.update_last_checked_unix_secs.is_some() {
                    "已是最新版本".to_string()
                } else {
                    format!("当前版本 v{}", current_app_version())
                };
                (title, relative_checked, p.text_primary, None)
            }
            UpdateState::Checking => (
                "正在检查更新…".to_string(),
                "正在向 GitHub Releases 查询最新版本信息".to_string(),
                p.text_primary,
                None,
            ),
            UpdateState::UpToDate { note, .. } => {
                let subtitle = match note {
                    Some(extra) => format!("{relative_checked} · {extra}"),
                    None => relative_checked,
                };
                ("已是最新版本".to_string(), subtitle, p.text_primary, None)
            }
            UpdateState::Available { release } => {
                let size_hint = release
                    .asset_size
                    .map(|bytes| format!(" · {}", format_transfer_bytes(bytes)))
                    .unwrap_or_default();
                (
                    format!("发现新版本 v{}", release.version),
                    format!(
                        "{relative_checked} · 发布标签 {}{size_hint}",
                        release.tag_name
                    ),
                    p.accent,
                    None,
                )
            }
            UpdateState::Downloading { release, progress } => {
                let downloaded = progress.downloaded_bytes();
                let frac = progress.fraction();
                let pct_text = frac
                    .map(|f| format!("（{}%）", (f * 100.0).round() as u32))
                    .unwrap_or_default();
                let transfer_text = match progress.total_bytes() {
                    Some(total) => format!(
                        "{} / {}",
                        format_transfer_bytes(downloaded),
                        format_transfer_bytes(total)
                    ),
                    None if downloaded > 0 => format_transfer_bytes(downloaded),
                    None => "正在连接…".to_string(),
                };
                let route = progress.active_route();
                (
                    format!("正在下载 v{}{pct_text}", release.version),
                    format!("{route} · {transfer_text}"),
                    p.accent,
                    Some(frac.unwrap_or(0.0)),
                )
            }
            UpdateState::ReadyToInstall { staged } => {
                let timing = if auto_mode.installs_on_exit() {
                    "已通过校验，退出应用时将自动安装，也可立即重启安装"
                } else {
                    "已通过校验，点击右侧「立即重启安装」完成更新"
                };
                (
                    format!("新版本 v{} 已就绪", staged.release.version),
                    format!("{timing}（来源：{}）", staged.used_route),
                    p.status_ok,
                    None,
                )
            }
            UpdateState::Installing { version, relaunch } => (
                format!("正在准备安装 v{version}…"),
                if *relaunch {
                    "正在保存笔记并启动安装程序完成更新".to_string()
                } else {
                    "退出后将在后台启动安装程序完成更新".to_string()
                },
                p.accent,
                None,
            ),
            UpdateState::Failed {
                message,
                failed_release,
            } => (
                if failed_release.is_some() {
                    "下载更新失败".to_string()
                } else {
                    "检查更新失败".to_string()
                },
                format!("{message} · {relative_checked}"),
                p.status_err,
                None,
            ),
        };

        let release_notes_btn = Button::new("update-release-notes-btn")
            .small()
            .outline()
            .label("更新内容")
            .on_click(cx.listener(|view, _, window, cx| {
                view.open_release_notes(window, cx);
            }));

        let action_controls: AnyElement = match &self.update_state {
            UpdateState::Idle
            | UpdateState::Checking
            | UpdateState::UpToDate { .. }
            | UpdateState::Failed {
                failed_release: None,
                ..
            } => {
                let checking = matches!(self.update_state, UpdateState::Checking);
                div()
                    .flex()
                    .flex_row()
                    .flex_none()
                    .items_center()
                    .gap(px(8.0))
                    .child(release_notes_btn)
                    .child(
                        Button::new("update-check-btn")
                            .small()
                            .outline()
                            .loading(checking)
                            .label(if checking {
                                "检查中…"
                            } else {
                                "检查更新"
                            })
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.check_for_updates(true, window, cx);
                            })),
                    )
                    .into_any_element()
            }
            UpdateState::Available { release }
            | UpdateState::Failed {
                failed_release: Some(release),
                ..
            } => {
                let release_for_dl = release.clone();
                let html_url = release.html_url.clone();
                let has_asset = release.asset_url.is_some();
                div()
                    .flex()
                    .flex_row()
                    .flex_none()
                    .items_center()
                    .gap(px(8.0))
                    .child(release_notes_btn)
                    .child(if has_asset {
                        Button::new("update-download-btn")
                            .small()
                            .primary()
                            .label("下载更新")
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.start_update_download(release_for_dl.clone(), window, cx);
                            }))
                    } else {
                        Button::new("update-open-github-btn")
                            .small()
                            .primary()
                            .label("前往 GitHub")
                            .on_click(move |_, _, cx| {
                                cx.open_url(&html_url);
                            })
                    })
                    .child(
                        compact_icon_button(
                            "update-recheck-btn",
                            WeftleafIcon::RefreshCw,
                            "重新检查更新",
                        )
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.check_for_updates(true, window, cx);
                        })),
                    )
                    .into_any_element()
            }
            UpdateState::Downloading { progress, .. } => {
                let cancelling = progress.is_cancelled();
                div()
                    .flex()
                    .flex_row()
                    .flex_none()
                    .items_center()
                    .gap(px(8.0))
                    .child(release_notes_btn)
                    .child(
                        Button::new("update-cancel-download-btn")
                            .small()
                            .outline()
                            .disabled(cancelling)
                            .label(if cancelling {
                                "取消中…"
                            } else {
                                "取消下载"
                            })
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.cancel_update_download(cx);
                            })),
                    )
                    .into_any_element()
            }
            UpdateState::ReadyToInstall { staged } => {
                let installer_path = staged.installer_path.clone();
                div()
                    .flex()
                    .flex_row()
                    .flex_none()
                    .items_center()
                    .gap(px(8.0))
                    .child(release_notes_btn)
                    .child(
                        Button::new("update-install-restart-btn")
                            .small()
                            .primary()
                            .label("立即重启安装")
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.trigger_restart_and_install_update(window, cx);
                            })),
                    )
                    .child(
                        compact_icon_button(
                            "update-reveal-installer-btn",
                            WeftleafIcon::FolderOpen,
                            "在资源管理器中显示安装包",
                        )
                        .on_click(move |_, _, cx| {
                            cx.reveal_path(&installer_path);
                        }),
                    )
                    .into_any_element()
            }
            UpdateState::Installing { .. } => div()
                .flex()
                .flex_row()
                .flex_none()
                .items_center()
                .gap(px(8.0))
                .child(
                    Button::new("update-installing-btn")
                        .small()
                        .primary()
                        .loading(true)
                        .disabled(true)
                        .label("正在安装…"),
                )
                .into_any_element(),
        };

        let status_row = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(20.0))
            .px(px(20.0))
            .py(px(14.0))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_size(ui_rem(13.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(status_color)
                            .child(status_title),
                    )
                    .child(
                        div()
                            .text_size(ui_rem(12.0))
                            .text_color(
                                if matches!(self.update_state, UpdateState::Failed { .. }) {
                                    p.status_err.opacity(0.9)
                                } else {
                                    p.text_secondary
                                },
                            )
                            .child(status_subtitle),
                    )
                    .when_some(progress_fraction, |el, frac| {
                        let fill_w = (frac.clamp(0.04, 1.0) * 240.0).round();
                        el.child(
                            div()
                                .mt(px(5.0))
                                .w(px(240.0))
                                .h(px(4.0))
                                .rounded_full()
                                .bg(p.border_subtle)
                                .overflow_hidden()
                                .child(div().h_full().w(px(fill_w)).rounded_full().bg(p.accent)),
                        )
                    }),
            )
            .child(action_controls)
            .into_any_element();

        let auto_update_row = setting_row(
            "自动更新",
            "新版本何时下载、何时安装。",
            Select::new(&self.settings.select_update_mode)
                .id("select-update-mode")
                .small()
                .w(px(236.0))
                .menu_width(px(236.0))
                .accessibility_label("自动更新策略"),
            p,
        );

        let download_source_row = setting_row(
            "下载来源",
            "按可用线路优先下载，连不上或校验失败时自动退回 GitHub 官方源。",
            Select::new(&self.settings.select_update_source)
                .id("select-update-source")
                .small()
                .w(px(236.0))
                .menu_width(px(236.0))
                .accessibility_label("更新下载来源"),
            p,
        );

        settings_section_card(
            "更新",
            None,
            p,
            vec![status_row, auto_update_row, download_source_row],
        )
    }

    fn render_release_notes_subview(
        &self,
        p: WeftleafPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let latest = self.update_state.latest_release().cloned();
        let github_url = latest
            .as_ref()
            .map(|r| r.html_url.clone())
            .unwrap_or_else(|| GITHUB_RELEASES_PAGE_URL.to_string());

        let notes_card: AnyElement = if let Some(release) = &latest {
            let md_source = if release.notes_markdown.trim().is_empty() {
                format!(
                    "### {}\n\n该发布版本未附带详细说明文字，可点击下方按钮在 GitHub 查看完整提交与发行记录。",
                    release.name
                )
            } else {
                release.notes_markdown.clone()
            };
            let parsed = MarkdownDocument::parse(&md_source);
            let body_font = resolve_text_font(&self.user_config, cx);
            let mono_font = resolve_mono_font(&self.user_config, cx);
            let mut md_theme = MarkdownTheme::for_dark(p.is_dark)
                .with_bg(p.surface)
                .with_body_font_family(body_font)
                .with_mono_font_family(mono_font)
                .with_base_font_size(13.5 * self.user_config.ui_zoom)
                .with_max_reading_width(680.0)
                .with_code_line_numbers(false);
            md_theme.link = p.accent;
            md_theme.link_hover = p.accent;
            md_theme.link_underline = p.accent.opacity(0.45);
            md_theme.blockquote_bar = p.accent.opacity(0.65);

            let md_view = MarkdownView::new("settings-release-notes-md", &parsed, &md_theme)
                .compact_padding(true)
                .on_link(|url, is_external, _window, cx| {
                    if is_external || url.starts_with("https://") || url.starts_with("http://") {
                        cx.open_url(&url);
                    }
                });

            div()
                .flex()
                .flex_col()
                .h(px(360.0))
                .w_full()
                .child(md_view)
                .into_any_element()
        } else {
            div()
                .flex()
                .flex_col()
                .gap(px(10.0))
                .px(px(20.0))
                .py(px(22.0))
                .child(
                    div()
                        .text_size(ui_rem(14.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text_primary)
                        .child(format!("笺织 Weftleaf v{}", current_app_version())),
                )
                .child(
                    div()
                        .text_size(ui_rem(12.5))
                        .text_color(p.text_secondary)
                        .child("尚未获取到远程发行说明。你可以立即检查更新，或前往 GitHub Releases 查看完整版本历史。"),
                )
                .into_any_element()
        };

        let mut footer_actions = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .px(px(20.0))
            .py(px(12.0))
            .child(
                labeled_icon_button(
                    "release-notes-open-github",
                    WeftleafIcon::ExternalLink,
                    "在 GitHub 查看发行页",
                    icon_size::BUTTON_LABEL,
                    false,
                )
                .small()
                .ghost()
                .on_click(move |_, _, cx| {
                    cx.open_url(&github_url);
                }),
            );

        let right_cta: AnyElement = match &self.update_state {
            UpdateState::Available { release } => {
                let rel = release.clone();
                Button::new("release-notes-download")
                    .small()
                    .primary()
                    .label("下载此更新")
                    .disabled(release.asset_url.is_none())
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.start_update_download(rel.clone(), window, cx);
                    }))
                    .into_any_element()
            }
            UpdateState::ReadyToInstall { .. } => Button::new("release-notes-install")
                .small()
                .primary()
                .label("立即重启安装")
                .on_click(cx.listener(|view, _, window, cx| {
                    view.trigger_restart_and_install_update(window, cx);
                }))
                .into_any_element(),
            _ => {
                let checking = matches!(self.update_state, UpdateState::Checking);
                Button::new("release-notes-check")
                    .small()
                    .outline()
                    .loading(checking)
                    .label(if checking {
                        "检查中…"
                    } else {
                        "检查更新"
                    })
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.check_for_updates(true, window, cx);
                    }))
                    .into_any_element()
            }
        };
        footer_actions = footer_actions.child(right_cta);

        div()
            .flex()
            .flex_col()
            .gap(px(20.0))
            .child(settings_section_card(
                "发行说明",
                None,
                p,
                vec![notes_card, footer_actions.into_any_element()],
            ))
            .into_any_element()
    }
}

fn render_theme_preset_card(
    preset: ThemePreset,
    selected: bool,
    p: WeftleafPalette,
    cx: &mut Context<WeftleafApp>,
) -> AnyElement {
    let preview = WeftleafPalette::for_preset(preset, p.is_dark);
    let selected_bg = mix(
        p.surface,
        p.accent_soft,
        if p.is_dark { 0.34 } else { 0.24 },
    );
    let hover_bg = mix(p.surface, p.hover_bg, 0.48);

    let mini_sidebar = div()
        .flex()
        .flex_col()
        .flex_none()
        .w(px(36.0))
        .h_full()
        .p(px(4.5))
        .gap(px(4.0))
        .rounded(px(4.0))
        .bg(preview.sidebar_bg)
        .child(
            div()
                .flex()
                .items_center()
                .w_full()
                .h(px(8.0))
                .px(px(3.5))
                .rounded(px(2.5))
                .bg(preview.selected_bg)
                .child(
                    div()
                        .w(px(18.0))
                        .h(px(3.0))
                        .rounded_full()
                        .bg(preview.accent),
                ),
        )
        .child(
            div()
                .w(px(22.0))
                .h(px(2.5))
                .ml(px(2.5))
                .rounded_full()
                .bg(preview.text_secondary.opacity(0.32)),
        )
        .child(
            div()
                .w(px(16.0))
                .h(px(2.5))
                .ml(px(2.5))
                .rounded_full()
                .bg(preview.text_secondary.opacity(0.22)),
        );

    let mini_editor = div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .h_full()
        .justify_between()
        .p(px(6.0))
        .rounded(px(4.0))
        .bg(preview.panel_bg)
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .w(px(40.0))
                        .h(px(4.0))
                        .rounded_full()
                        .bg(preview.text_primary.opacity(0.62)),
                )
                .child(
                    div()
                        .w_full()
                        .h(px(3.0))
                        .rounded_full()
                        .bg(preview.text_secondary.opacity(0.30)),
                )
                .child(
                    div()
                        .w(px(48.0))
                        .h(px(3.0))
                        .rounded_full()
                        .bg(preview.text_secondary.opacity(0.20)),
                ),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .w(px(18.0))
                        .h(px(5.0))
                        .rounded_full()
                        .bg(preview.accent_soft),
                )
                .child(
                    div()
                        .w(px(22.0))
                        .h(px(6.0))
                        .rounded_full()
                        .bg(preview.accent),
                ),
        );

    let mini_window = div()
        .flex()
        .flex_row()
        .w_full()
        .h(px(54.0))
        .p(px(5.0))
        .gap(px(5.0))
        .rounded(radius::SM)
        .bg(preview.window_bg)
        .overflow_hidden()
        .child(mini_sidebar)
        .child(mini_editor);

    let swatches = div()
        .flex()
        .flex_row()
        .flex_none()
        .items_center()
        .gap(px(3.5))
        .child(
            div()
                .size(px(8.0))
                .rounded_full()
                .bg(preview.panel_bg)
                .border_1()
                .border_color(p.text_secondary.opacity(0.32)),
        )
        .child(
            div()
                .size(px(8.0))
                .rounded_full()
                .bg(preview.accent)
                .border_1()
                .border_color(p.text_secondary.opacity(0.18)),
        );

    let footer = div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(6.0))
        .pt(px(8.0))
        .px(px(2.0))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(1.0))
                .min_w_0()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(4.0))
                        .child(
                            div()
                                .text_size(ui_rem(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text_primary)
                                .child(preset.label()),
                        )
                        .when(selected, |el| {
                            el.child(sized_icon(WeftleafIcon::Check, 12.0).text_color(p.accent))
                        }),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(ui_rem(10.5))
                        .text_color(p.text_secondary)
                        .child(preset.tagline()),
                ),
        )
        .child(swatches);

    div()
        .id(("theme-preset-card", preset as usize))
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .rounded(radius::LG)
        .cursor_pointer()
        .shadow(elevation::raised(&p))
        .when(selected, |el| {
            el.p(px(7.0))
                .bg(selected_bg)
                .border_2()
                .border_color(p.accent)
        })
        .when(!selected, |el| {
            el.p(px(8.0))
                .bg(p.surface)
                .border_1()
                .border_color(p.border_subtle)
                .hover(move |s| s.border_color(p.border).bg(hover_bg))
        })
        .on_click(cx.listener(move |view, _, window, cx| {
            view.set_theme_preset(preset, window, cx);
        }))
        .child(mini_window)
        .child(footer)
        .into_any_element()
}

fn section_icon(sec: SettingsSection) -> WeftleafIcon {
    match sec {
        SettingsSection::About => WeftleafIcon::CircleUser,
        SettingsSection::Appearance => WeftleafIcon::Palette,
        SettingsSection::Interface => WeftleafIcon::Monitor,
        SettingsSection::Editor => WeftleafIcon::PenLine,
        SettingsSection::FilesAndLinks => WeftleafIcon::FolderCog,
        SettingsSection::CloudSync => WeftleafIcon::Network,
        SettingsSection::AiAndMemory => WeftleafIcon::SquareTerminal,
        SettingsSection::Shortcuts => WeftleafIcon::Command,
    }
}

/// Geometry of the single-level settings navigation list; [`nav_item_offset_y`]
/// derives the sliding highlight position from these exact constants.
const NAV_ROW_HEIGHT: f32 = 38.0;
const NAV_ROW_GAP: f32 = 4.0;

fn nav_item_offset_y(target: SettingsSection) -> f32 {
    target.index() as f32 * (NAV_ROW_HEIGHT + NAV_ROW_GAP)
}

fn section_heading(title: &'static str, p: WeftleafPalette) -> Div {
    div()
        .flex_none()
        .text_size(ui_rem(15.5))
        .font_weight(FontWeight::BOLD)
        .text_color(p.text_primary)
        .child(title)
}

/// A bold-titled rounded settings card with inset hairline dividers between rows,
/// matching the visual hierarchy of the reference settings screens.
pub(crate) fn settings_section_card(
    title: &'static str,
    subtitle: Option<&'static str>,
    p: WeftleafPalette,
    rows: Vec<AnyElement>,
) -> Div {
    let header = div()
        .flex()
        .flex_row()
        .items_baseline()
        .justify_between()
        .gap(px(12.0))
        .px(px(4.0))
        .child(section_heading(title, p))
        .when_some(subtitle, |el, caption| {
            el.child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(ui_rem(11.5))
                    .text_color(p.text_secondary)
                    .child(caption),
            )
        });

    let mut card_children: Vec<AnyElement> = Vec::with_capacity(rows.len().saturating_mul(2));
    for (idx, row) in rows.into_iter().enumerate() {
        if idx > 0 {
            card_children.push(
                div()
                    .mx(px(20.0))
                    .h(px(1.0))
                    .flex_none()
                    .bg(p.border_subtle)
                    .into_any_element(),
            );
        }
        card_children.push(row);
    }

    div().flex().flex_col().gap(px(10.0)).child(header).child(
        div()
            .flex()
            .flex_col()
            .rounded(radius::LG)
            .bg(p.surface)
            .border_1()
            .border_color(p.border_subtle)
            .shadow(elevation::raised(&p))
            .overflow_hidden()
            .children(card_children),
    )
}

fn setting_row(
    title: impl Into<SharedString>,
    description: impl Into<SharedString>,
    control: impl IntoElement,
    p: WeftleafPalette,
) -> AnyElement {
    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(20.0))
        .px(px(20.0))
        .py(px(12.5))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(3.0))
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .text_size(ui_rem(13.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.text_primary)
                        .child(title.into()),
                )
                .child(
                    div()
                        .text_size(ui_rem(12.0))
                        .text_color(p.text_secondary)
                        .child(description.into()),
                ),
        )
        .child(div().flex_none().child(control))
        .into_any_element()
}

/// Clickable full-row drill-down item with subtle current-value preview and trailing `>` chevron.
fn drilldown_row(
    id: &'static str,
    title: impl Into<SharedString>,
    description: impl Into<SharedString>,
    current_value: impl Into<SharedString>,
    p: WeftleafPalette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let clear = p.hover_bg.opacity(0.0);
    let hover = mix(p.surface, p.hover_bg, 0.55);
    let row = div()
        .id(id)
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(20.0))
        .px(px(20.0))
        .py(px(12.5))
        .cursor_pointer()
        .on_click(on_click)
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(3.0))
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .text_size(ui_rem(13.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.text_primary)
                        .child(title.into()),
                )
                .child(
                    div()
                        .text_size(ui_rem(12.0))
                        .text_color(p.text_secondary)
                        .child(description.into()),
                ),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .flex_none()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .max_w(px(150.0))
                        .truncate()
                        .text_size(ui_rem(12.5))
                        .text_color(p.text_secondary)
                        .child(current_value.into()),
                )
                .child(sized_icon(WeftleafIcon::ChevronRight, 16.0).text_color(p.icon)),
        );

    HoverFill::new((id, 0usize), row, clear, hover).into_any_element()
}

/// Slider control matching the reference layout: `[↺ reset]  [value]  [====O----]`.
#[allow(clippy::too_many_arguments)]
fn slider_with_reset(
    id_prefix: &'static str,
    display_value: String,
    value_width_px: f32,
    at_default: bool,
    state: &Entity<SliderState>,
    a11y_label: &'static str,
    p: WeftleafPalette,
    on_reset: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(12.0))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .child(
                    status_bar_icon_button(
                        (id_prefix, 0usize),
                        WeftleafIcon::RotateCcw,
                        "恢复默认",
                    )
                    .disabled(at_default)
                    .on_click(on_reset),
                )
                .child(
                    div()
                        .min_w(px(value_width_px))
                        .flex()
                        .justify_end()
                        .text_size(ui_rem(13.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.text_primary)
                        .child(display_value),
                ),
        )
        .child(
            div().w(px(136.0)).flex_none().child(
                Slider::new(state)
                    .horizontal()
                    .bg(p.accent)
                    .text_color(rgb(0xFFFFFF))
                    .accessibility_label(a11y_label),
            ),
        )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DaemonIndicatorState {
    /// Service is connected and ready (green).
    Normal,
    /// Service is connecting, indexing, or awaiting attention (yellow).
    Pending,
    /// Service is disconnected or in an error state (red).
    Fault,
}

impl DaemonIndicatorState {
    pub(crate) fn dot_color(self, p: WeftleafPalette) -> gpui_kit::Hsla {
        match self {
            Self::Normal => p.status_ok,
            Self::Pending => p.status_warn,
            Self::Fault => p.status_err,
        }
    }
}

pub(crate) fn resolve_daemon_indicator_state(
    has_daemon_error: bool,
    has_daemon_status: bool,
    index_rebuilding: bool,
    has_missing_caps: bool,
    index_state: Option<IndexState>,
    pending_index_jobs: u64,
) -> DaemonIndicatorState {
    if has_daemon_error || matches!(index_state, Some(IndexState::Unavailable)) {
        DaemonIndicatorState::Fault
    } else if !has_daemon_status
        || index_rebuilding
        || has_missing_caps
        || matches!(index_state, Some(IndexState::Indexing | IndexState::Stale))
        || pending_index_jobs > 0
    {
        DaemonIndicatorState::Pending
    } else {
        DaemonIndicatorState::Normal
    }
}

/// Builds a sliding [`Segmented`] control from `(label, selected, on_click)`
/// options; options without a handler render as disabled.
fn segmented<L, H>(
    id: &'static str,
    p: WeftleafPalette,
    options: impl IntoIterator<Item = (L, bool, Option<H>)>,
) -> Segmented
where
    L: Into<SharedString>,
    H: Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
{
    let mut control = Segmented::new(id, p);
    let mut selected = None;
    for (ix, (label, is_selected, on_click)) in options.into_iter().enumerate() {
        if is_selected {
            selected = Some(ix);
        }
        control = match on_click {
            Some(handler) => control.item(label, handler),
            None => control.disabled_item(label),
        };
    }
    control.selected(selected)
}

fn section_badge_colors(
    sec: SettingsSection,
    p: WeftleafPalette,
) -> (gpui_kit::Hsla, gpui_kit::Hsla, gpui_kit::Hsla) {
    match sec {
        SettingsSection::CloudSync => (p.accent_soft, p.accent.opacity(0.35), p.accent),
        _ => (p.status_warn_bg, p.status_warn_border, p.status_warn),
    }
}

pub(crate) fn pill_badge(
    label: impl Into<SharedString>,
    bg: gpui_kit::Hsla,
    fg: gpui_kit::Hsla,
) -> Div {
    pill_shell(bg, fg).child(label.into())
}

fn pill_shell(bg: gpui_kit::Hsla, fg: gpui_kit::Hsla) -> Div {
    div()
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .px(px(8.0))
        .py(px(2.0))
        .rounded_full()
        .bg(bg)
        .border_1()
        .border_color(fg.opacity(0.18))
        .text_size(ui_rem(11.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
}

/// Tinted pill with a leading status dot, e.g. 「● 已同步」.
pub(crate) fn status_pill(label: impl Into<SharedString>, color: gpui_kit::Hsla) -> Div {
    pill_shell(color.opacity(0.12), color)
        .gap(px(5.0))
        .pl(px(7.0))
        .child(div().flex_none().size(px(6.0)).rounded_full().bg(color))
        .child(label.into())
}

fn format_font_size_compact(size: f32) -> String {
    if (size - size.round()).abs() < 0.05 {
        format!("{:.0}", size.round())
    } else {
        format!("{size:.1}")
    }
}

fn format_px_value(size: f32) -> String {
    format!("{} px", format_font_size_compact(size))
}

pub(crate) fn format_delay_ms(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms} ms")
    } else if ms.is_multiple_of(1000) {
        format!("{} 秒", ms / 1000)
    } else {
        format!("{:.1} 秒", ms as f64 / 1000.0)
    }
}

pub(crate) fn format_idle_secs(secs: u64) -> String {
    match secs {
        0 => "已关闭".to_string(),
        s if s % 60 == 0 => format!("{} 分钟", s / 60),
        s if s > 60 => format!("{} 分 {} 秒", s / 60, s % 60),
        s => format!("{s} 秒"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_delay_and_idle_timeout_human_readably() {
        assert_eq!(format_idle_secs(0), "已关闭");
        assert_eq!(format_idle_secs(30), "30 秒");
        assert_eq!(format_idle_secs(60), "1 分钟");
        assert_eq!(format_idle_secs(90), "1 分 30 秒");
        assert_eq!(format_idle_secs(300), "5 分钟");

        assert_eq!(format_delay_ms(200), "200 ms");
        assert_eq!(format_delay_ms(1000), "1 秒");
        assert_eq!(format_delay_ms(1500), "1.5 秒");
        assert_eq!(format_delay_ms(3000), "3 秒");
    }

    #[test]
    fn daemon_indicator_maps_normal_pending_and_fault_states() {
        let p = WeftleafPalette::light();

        let normal =
            resolve_daemon_indicator_state(false, true, false, false, Some(IndexState::Ready), 0);
        assert_eq!(normal, DaemonIndicatorState::Normal);
        assert_eq!(normal.dot_color(p), p.status_ok);

        let connecting = resolve_daemon_indicator_state(false, false, false, false, None, 0);
        assert_eq!(connecting, DaemonIndicatorState::Pending);
        assert_eq!(connecting.dot_color(p), p.status_warn);

        let rebuilding =
            resolve_daemon_indicator_state(false, true, true, false, Some(IndexState::Ready), 0);
        assert_eq!(rebuilding, DaemonIndicatorState::Pending);

        let outdated =
            resolve_daemon_indicator_state(false, true, false, true, Some(IndexState::Ready), 0);
        assert_eq!(outdated, DaemonIndicatorState::Pending);

        let indexing = resolve_daemon_indicator_state(
            false,
            true,
            false,
            false,
            Some(IndexState::Indexing),
            0,
        );
        assert_eq!(indexing, DaemonIndicatorState::Pending);

        let stale =
            resolve_daemon_indicator_state(false, true, false, false, Some(IndexState::Stale), 0);
        assert_eq!(stale, DaemonIndicatorState::Pending);

        let pending_jobs =
            resolve_daemon_indicator_state(false, true, false, false, Some(IndexState::Ready), 3);
        assert_eq!(pending_jobs, DaemonIndicatorState::Pending);

        let disconnected = resolve_daemon_indicator_state(true, false, false, false, None, 0);
        assert_eq!(disconnected, DaemonIndicatorState::Fault);
        assert_eq!(disconnected.dot_color(p), p.status_err);

        let index_unavailable = resolve_daemon_indicator_state(
            false,
            true,
            false,
            false,
            Some(IndexState::Unavailable),
            0,
        );
        assert_eq!(index_unavailable, DaemonIndicatorState::Fault);
        assert_eq!(index_unavailable.dot_color(p), p.status_err);
    }

    #[test]
    fn settings_sections_have_consistent_metadata_and_monotonic_nav_offsets() {
        let mut prev_offset: Option<f32> = None;
        for (expected_idx, &sec) in SettingsSection::ALL.iter().enumerate() {
            assert_eq!(sec.index(), expected_idx);
            assert!(!sec.label().is_empty());
            assert!(!sec.description().is_empty());
            let _ = section_icon(sec);

            let offset = nav_item_offset_y(sec);
            assert_eq!(offset, expected_idx as f32 * (NAV_ROW_HEIGHT + NAV_ROW_GAP));
            if let Some(prev) = prev_offset {
                assert!(offset > prev + NAV_ROW_HEIGHT);
            }
            prev_offset = Some(offset);
        }
        assert_eq!(SettingsSection::ALL.len(), 8);
        assert_eq!(SettingsSection::default(), SettingsSection::Appearance);
        assert_eq!(SettingsSection::CloudSync.status_badge(), Some("Beta"));
        assert_eq!(SettingsSection::AiAndMemory.status_badge(), Some("开发中"));
        for &sec in SettingsSection::ALL {
            if !matches!(
                sec,
                SettingsSection::CloudSync | SettingsSection::AiAndMemory
            ) {
                assert_eq!(sec.status_badge(), None);
            }
        }
    }

    #[test]
    fn font_slots_read_and_write_expected_config_fields() {
        let mut cfg = UserConfig::default();
        FontSlot::Interface.set_configured(&mut cfg, Some("Segoe UI".to_string()));
        FontSlot::Text.set_configured(&mut cfg, Some("Microsoft YaHei UI".to_string()));
        FontSlot::Monospace.set_configured(&mut cfg, Some("Cascadia Mono".to_string()));

        assert_eq!(FontSlot::Interface.configured(&cfg), Some("Segoe UI"));
        assert_eq!(FontSlot::Text.configured(&cfg), Some("Microsoft YaHei UI"));
        assert_eq!(FontSlot::Monospace.configured(&cfg), Some("Cascadia Mono"));

        FontSlot::Text.set_configured(&mut cfg, None);
        assert_eq!(FontSlot::Text.configured(&cfg), None);
    }

    #[test]
    fn shortcut_filters_cover_all_assigned_unassigned_custom_conflicts_and_search() {
        let mut settings = ShortcutSettings::default();
        let conflicts = detect_shortcut_conflicts(&settings);

        let all =
            filter_shortcut_commands(&settings, &conflicts, ShortcutFilterMode::All, "", None);
        let assigned = filter_shortcut_commands(
            &settings,
            &conflicts,
            ShortcutFilterMode::Assigned,
            "",
            None,
        );
        let unassigned = filter_shortcut_commands(
            &settings,
            &conflicts,
            ShortcutFilterMode::Unassigned,
            "",
            None,
        );
        let custom =
            filter_shortcut_commands(&settings, &conflicts, ShortcutFilterMode::Custom, "", None);

        assert_eq!(all.len(), SHORTCUT_COMMANDS.len());
        assert_eq!(assigned.len() + unassigned.len(), all.len());
        assert_eq!(assigned.len(), 18);
        assert!(unassigned.len() >= 40);
        assert!(custom.is_empty());

        // Customize one unassigned command to conflict with Ctrl+S
        settings
            .add_binding("insert_bold", &[], "ctrl-s")
            .expect("ctrl-s should bind");
        let conflicts_after = detect_shortcut_conflicts(&settings);
        let custom_after = filter_shortcut_commands(
            &settings,
            &conflicts_after,
            ShortcutFilterMode::Custom,
            "",
            None,
        );
        assert_eq!(custom_after.len(), 1);
        assert_eq!(custom_after[0].id, "insert_bold");

        let conflicting = filter_shortcut_commands(
            &settings,
            &conflicts_after,
            ShortcutFilterMode::Conflicts,
            "",
            None,
        );
        assert_eq!(conflicting.len(), 2);

        // Hotkey filter matches exact chord
        let by_chord = filter_shortcut_commands(
            &settings,
            &conflicts_after,
            ShortcutFilterMode::All,
            "",
            Some("ctrl-s"),
        );
        assert_eq!(by_chord.len(), 2);

        // Text query matches Chinese label and keystroke
        let by_text = filter_shortcut_commands(
            &settings,
            &conflicts_after,
            ShortcutFilterMode::All,
            "粗体",
            None,
        );
        assert_eq!(by_text.len(), 1);
        assert_eq!(by_text[0].id, "insert_bold");
    }

    #[test]
    fn update_select_options_cover_all_modes_and_sources() {
        assert_eq!(AutoUpdateMode::ALL.len(), 4);
        for &mode in AutoUpdateMode::ALL {
            let opt = UpdateModeOption(mode);
            assert_eq!(opt.value(), &mode);
            assert!(!opt.title().is_empty());
        }
        assert_eq!(UpdateDownloadSource::ALL.len(), 3);
        for &source in UpdateDownloadSource::ALL {
            let opt = UpdateSourceOption(source);
            assert_eq!(opt.value(), &source);
            assert!(!opt.title().is_empty());
        }
    }
}

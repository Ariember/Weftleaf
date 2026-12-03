use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::{App, Hsla, WindowAppearance, px, rgb};

/// User-facing theme mode preference (default: follow OS appearance per spec section 21.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemePreference {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemePreference {
    pub const ALL: &'static [Self] = &[Self::System, Self::Light, Self::Dark];

    pub fn from_config_str(raw: &str) -> Self {
        match raw.to_ascii_lowercase().as_str() {
            "light" => Self::Light,
            "dark" => Self::Dark,
            _ => Self::System,
        }
    }

    pub fn as_config_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    pub fn cycle(self) -> Self {
        match self {
            Self::System => Self::Light,
            Self::Light => Self::Dark,
            Self::Dark => Self::System,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::System => "跟随系统",
            Self::Light => "浅色",
            Self::Dark => "深色",
        }
    }

    pub fn is_dark(self, appearance: WindowAppearance) -> bool {
        match self {
            Self::System => matches!(
                appearance,
                WindowAppearance::Dark | WindowAppearance::VibrantDark
            ),
            Self::Light => false,
            Self::Dark => true,
        }
    }
}

/// Centralized Weftleaf visual design tokens (spec section 18.2).
#[derive(Debug, Clone, Copy)]
pub struct WeftleafPalette {
    pub is_dark: bool,
    pub window_bg: Hsla,
    pub panel_bg: Hsla,
    pub sidebar_bg: Hsla,
    pub text_primary: Hsla,
    pub text_secondary: Hsla,
    pub border: Hsla,
    pub accent: Hsla,
    pub accent_soft: Hsla,
    pub hover_bg: Hsla,
    pub selected_bg: Hsla,
    pub status_ok: Hsla,
    pub status_warn: Hsla,
    pub status_warn_bg: Hsla,
    pub status_err: Hsla,
    pub status_err_bg: Hsla,
}

impl WeftleafPalette {
    pub fn light() -> Self {
        Self {
            is_dark: false,
            window_bg: rgb(0xF7F8FA).into(),
            panel_bg: rgb(0xFFFFFF).into(),
            sidebar_bg: rgb(0xF0F2F5).into(),
            text_primary: rgb(0x1F2937).into(),
            text_secondary: rgb(0x657083).into(),
            border: rgb(0xE2E6EC).into(),
            accent: rgb(0x4F5FD5).into(),
            accent_soft: rgb(0xEEF0FC).into(),
            hover_bg: rgb(0xE6E9F0).into(),
            selected_bg: rgb(0xE2E7FA).into(),
            status_ok: rgb(0x1F8A5B).into(),
            status_warn: rgb(0xB4690E).into(),
            status_warn_bg: rgb(0xFEF6E7).into(),
            status_err: rgb(0xC63838).into(),
            status_err_bg: rgb(0xFDECEC).into(),
        }
    }

    pub fn dark() -> Self {
        Self {
            is_dark: true,
            window_bg: rgb(0x14171C).into(),
            panel_bg: rgb(0x1B1F26).into(),
            sidebar_bg: rgb(0x171B21).into(),
            text_primary: rgb(0xE4E8EF).into(),
            text_secondary: rgb(0x9BA6B5).into(),
            border: rgb(0x2B323C).into(),
            accent: rgb(0x8B9CF7).into(),
            accent_soft: rgb(0x242B42).into(),
            hover_bg: rgb(0x222833).into(),
            selected_bg: rgb(0x26304A).into(),
            status_ok: rgb(0x4AC28B).into(),
            status_warn: rgb(0xE5A94C).into(),
            status_warn_bg: rgb(0x332A19).into(),
            status_err: rgb(0xF07178).into(),
            status_err_bg: rgb(0x361E22).into(),
        }
    }

    pub fn for_mode(pref: ThemePreference, appearance: WindowAppearance) -> Self {
        if pref.is_dark(appearance) {
            Self::dark()
        } else {
            Self::light()
        }
    }
}

/// Applies Weftleaf theme mode and typography settings onto GPUI Kit's global Theme.
pub fn apply_theme(
    pref: ThemePreference,
    appearance: WindowAppearance,
    ui_font_size: f32,
    editor_font_size: f32,
    cx: &mut App,
) -> WeftleafPalette {
    let palette = WeftleafPalette::for_mode(pref, appearance);
    let mode = if palette.is_dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    Theme::change(mode, None, cx);

    let theme = Theme::global_mut(cx);
    theme.font_size = px(ui_font_size);
    theme.mono_font_size = px(editor_font_size);
    theme.radius = px(6.0);
    theme.radius_lg = px(8.0);
    theme.colors.background = palette.panel_bg;
    theme.colors.foreground = palette.text_primary;
    theme.colors.muted_foreground = palette.text_secondary;
    theme.colors.border = palette.border;
    theme.colors.primary = palette.accent;
    theme.colors.sidebar = palette.sidebar_bg;
    Theme::sync_base(cx);

    palette
}

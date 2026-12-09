use std::sync::OnceLock;

use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::{App, Hsla, Rems, SharedString, WindowAppearance, px, rems, rgb};
use weftleaf_core::UserConfig;

/// The one corner-radius scale used by every Weftleaf surface (shared with the
/// Markdown kit so preview blocks and shell chrome stay on the same geometry).
pub use weftleaf_markdown::theme::radius;

/// Converts a design-time pixel size (authored at the default 14px UI rem base)
/// into `Rems` so it scales seamlessly with [`UserConfig::ui_zoom`].
#[inline]
pub fn ui_rem(px_at_default: f32) -> Rems {
    rems(px_at_default / 14.0)
}

/// Sorted, deduplicated list of system font families available to GPUI (cached once per process).
pub fn installed_font_names(cx: &App) -> &'static [String] {
    static NAMES: OnceLock<Vec<String>> = OnceLock::new();
    NAMES.get_or_init(|| {
        let mut names = cx.text_system().all_font_names();
        names.sort_by(|a, b| {
            a.to_ascii_lowercase()
                .cmp(&b.to_ascii_lowercase())
                .then_with(|| a.cmp(b))
        });
        names.dedup();
        names
    })
}

/// Matches a configured font family name against installed system fonts (exact first, then ASCII
/// case-insensitive). Never returns an uninstalled family so GPUI text layout never panics.
pub fn match_installed_font(requested: &str, installed: &[String]) -> Option<SharedString> {
    let trimmed = requested.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(exact) = installed.iter().find(|name| name.as_str() == trimmed) {
        return Some(SharedString::from(exact.clone()));
    }
    installed
        .iter()
        .find(|name| name.eq_ignore_ascii_case(trimmed))
        .map(|name| SharedString::from(name.clone()))
}

/// Resolves a font family with safe cascade (`primary` -> `secondary` -> `default_candidates` -> `fallback`).
pub fn resolve_font_cascade(
    primary: Option<&str>,
    secondary: Option<&str>,
    default_candidates: &[&str],
    fallback: &SharedString,
    installed: &[String],
) -> SharedString {
    if let Some(name) = primary.and_then(|req| match_installed_font(req, installed)) {
        return name;
    }
    if let Some(name) = secondary.and_then(|req| match_installed_font(req, installed)) {
        return name;
    }
    for &candidate in default_candidates {
        if let Some(name) = match_installed_font(candidate, installed) {
            return name;
        }
    }
    fallback.clone()
}

/// Captures GPUI Kit's initial default UI font family once before Weftleaf applies user overrides.
pub fn default_ui_font_family(cx: &App) -> SharedString {
    static DEFAULT_UI: OnceLock<SharedString> = OnceLock::new();
    DEFAULT_UI
        .get_or_init(|| Theme::global(cx).font_family.clone())
        .clone()
}

/// Captures GPUI Kit's initial default monospace font family once before Weftleaf applies overrides.
pub fn default_mono_font_family(cx: &App) -> SharedString {
    static DEFAULT_MONO: OnceLock<SharedString> = OnceLock::new();
    DEFAULT_MONO
        .get_or_init(|| {
            let installed = installed_font_names(cx);
            let fallback = Theme::global(cx).mono_font_family.clone();
            resolve_font_cascade(
                None,
                None,
                &["Cascadia Mono", "Consolas", "JetBrains Mono", "Courier New"],
                &fallback,
                installed,
            )
        })
        .clone()
}

/// Default note body font family when neither `text_font_family` nor `ui_font_family` is specified.
pub fn default_text_font_family(cx: &App) -> SharedString {
    let installed = installed_font_names(cx);
    let fallback = default_ui_font_family(cx);
    resolve_font_cascade(
        None,
        None,
        &[
            "Microsoft YaHei UI",
            "Segoe UI",
            "PingFang SC",
            "Noto Sans SC",
        ],
        &fallback,
        installed,
    )
}

/// Resolved interface font family (falls back safely to the platform default UI font).
pub fn resolve_ui_font(cfg: &UserConfig, cx: &App) -> SharedString {
    let installed = installed_font_names(cx);
    let fallback = default_ui_font_family(cx);
    resolve_font_cascade(
        cfg.ui_font_family.as_deref(),
        None,
        &[],
        &fallback,
        installed,
    )
}

/// Resolved note body font family (explicit text font -> interface font -> default text font).
pub fn resolve_text_font(cfg: &UserConfig, cx: &App) -> SharedString {
    let installed = installed_font_names(cx);
    let fallback = default_text_font_family(cx);
    resolve_font_cascade(
        cfg.text_font_family.as_deref(),
        cfg.ui_font_family.as_deref(),
        &[],
        &fallback,
        installed,
    )
}

/// Resolved monospace font family for code blocks, inline code, and frontmatter source.
pub fn resolve_mono_font(cfg: &UserConfig, cx: &App) -> SharedString {
    let installed = installed_font_names(cx);
    let fallback = default_mono_font_family(cx);
    resolve_font_cascade(
        cfg.mono_font_family.as_deref(),
        None,
        &[],
        &fallback,
        installed,
    )
}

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

    /// Next preference for the one-click theme toggle in the ribbon.
    ///
    /// The order depends on what the OS is showing so the first click always
    /// flips light/dark: `System → opposite → same as OS → System`. Only the
    /// last step keeps the same colours, and it still changes the toggle's icon
    /// (`sun-moon` for "follow system"), so every click gives visible feedback.
    pub fn cycle_for(self, appearance: WindowAppearance) -> Self {
        let os_dark = Self::System.is_dark(appearance);
        let (opposite, same) = if os_dark {
            (Self::Light, Self::Dark)
        } else {
            (Self::Dark, Self::Light)
        };
        match self {
            Self::System => opposite,
            p if p == opposite => same,
            _ => Self::System,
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

/// Curated built-in color palettes, each providing calibrated light and dark tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemePreset {
    #[default]
    Weftleaf,
    Paper,
    Pine,
    Graphite,
}

impl ThemePreset {
    pub const ALL: &'static [Self] = &[Self::Weftleaf, Self::Paper, Self::Pine, Self::Graphite];

    pub fn from_config_str(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "paper" => Self::Paper,
            "pine" => Self::Pine,
            "graphite" => Self::Graphite,
            _ => Self::Weftleaf,
        }
    }

    pub fn as_config_str(self) -> &'static str {
        match self {
            Self::Weftleaf => "weftleaf",
            Self::Paper => "paper",
            Self::Pine => "pine",
            Self::Graphite => "graphite",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Weftleaf => "笺织",
            Self::Paper => "暖纸",
            Self::Pine => "松烟",
            Self::Graphite => "石墨",
        }
    }

    pub fn tagline(self) -> &'static str {
        match self {
            Self::Weftleaf => "内置默认 · 灰白素雅",
            Self::Paper => "温润纸感 · 琥珀墨韵",
            Self::Pine => "清雅护眼 · 松烟青岚",
            Self::Graphite => "纯净中性 · 静谧深蓝",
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
    /// Default resting color for monochrome UI icons (soft light gray in light mode).
    pub icon: Hsla,
    /// Emphasized icon color on pointer hover.
    pub icon_hover: Hsla,
    /// Active / selected icon color harmonized with the theme accent.
    pub icon_active: Hsla,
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
    /// Recessed backdrop behind floating white cards (settings content, popovers).
    pub canvas: Hsla,
    /// Raised card surface that floats above [`Self::canvas`].
    pub surface: Hsla,
    /// Hairline used inside cards and around raised surfaces; softer than `border`.
    pub border_subtle: Hsla,
    /// Selected thumb of segmented controls; lifted above the track in both themes.
    pub segment_thumb: Hsla,
    /// Softened outlines for warning / error notices (full-strength text stays legible).
    pub status_warn_border: Hsla,
    pub status_err_border: Hsla,
}

impl WeftleafPalette {
    pub fn light() -> Self {
        Self {
            is_dark: false,
            window_bg: rgb(0xF7F7F8).into(),
            panel_bg: rgb(0xFFFFFF).into(),
            sidebar_bg: rgb(0xF3F3F4).into(),
            text_primary: rgb(0x1F1F23).into(),
            text_secondary: rgb(0x6B6B73).into(),
            icon: rgb(0x8E8E96).into(),
            icon_hover: rgb(0x4A4A52).into(),
            icon_active: rgb(0x3F3F46).into(),
            border: rgb(0xE4E4E7).into(),
            accent: rgb(0x3F3F46).into(),
            accent_soft: rgb(0xF0F0F2).into(),
            hover_bg: rgb(0xEBEBED).into(),
            selected_bg: rgb(0xE4E4E7).into(),
            status_ok: rgb(0x1F8A5B).into(),
            status_warn: rgb(0xB4690E).into(),
            status_warn_bg: rgb(0xFEF6E7).into(),
            status_err: rgb(0xC63838).into(),
            status_err_bg: rgb(0xFDECEC).into(),
            canvas: rgb(0xF5F5F6).into(),
            surface: rgb(0xFFFFFF).into(),
            border_subtle: rgb(0xECECEE).into(),
            segment_thumb: rgb(0xFFFFFF).into(),
            status_warn_border: rgb(0xF2DDB4).into(),
            status_err_border: rgb(0xF3CACA).into(),
        }
    }

    pub fn dark() -> Self {
        Self {
            is_dark: true,
            window_bg: rgb(0x141416).into(),
            panel_bg: rgb(0x1C1C1F).into(),
            sidebar_bg: rgb(0x18181A).into(),
            text_primary: rgb(0xE6E6EA).into(),
            text_secondary: rgb(0x9D9DA6).into(),
            icon: rgb(0x8C8C95).into(),
            icon_hover: rgb(0xD4D4DA).into(),
            icon_active: rgb(0xD4D4D8).into(),
            border: rgb(0x2C2C31).into(),
            accent: rgb(0xD4D4D8).into(),
            accent_soft: rgb(0x2A2A2E).into(),
            hover_bg: rgb(0x252528).into(),
            selected_bg: rgb(0x303035).into(),
            status_ok: rgb(0x4AC28B).into(),
            status_warn: rgb(0xE5A94C).into(),
            status_warn_bg: rgb(0x332A19).into(),
            status_err: rgb(0xF07178).into(),
            status_err_bg: rgb(0x361E22).into(),
            canvas: rgb(0x161618).into(),
            surface: rgb(0x212124).into(),
            border_subtle: rgb(0x28282C).into(),
            segment_thumb: rgb(0x3A3A40).into(),
            status_warn_border: rgb(0x5A4724).into(),
            status_err_border: rgb(0x5A2E34).into(),
        }
    }

    pub fn for_preset(preset: ThemePreset, is_dark: bool) -> Self {
        match (preset, is_dark) {
            (ThemePreset::Weftleaf, false) => Self::light(),
            (ThemePreset::Weftleaf, true) => Self::dark(),
            (ThemePreset::Paper, false) => Self {
                is_dark: false,
                window_bg: rgb(0xF6F2E9).into(),
                panel_bg: rgb(0xFCFBF7).into(),
                sidebar_bg: rgb(0xEFEAE0).into(),
                text_primary: rgb(0x29241E).into(),
                text_secondary: rgb(0x73685A).into(),
                icon: rgb(0x9C9284).into(),
                icon_hover: rgb(0x574E42).into(),
                icon_active: rgb(0xB85D19).into(),
                border: rgb(0xE2DBC9).into(),
                accent: rgb(0xB85D19).into(),
                accent_soft: rgb(0xF9EDE0).into(),
                hover_bg: rgb(0xE8E1D3).into(),
                selected_bg: rgb(0xF2E3D0).into(),
                status_ok: rgb(0x1F8A5B).into(),
                status_warn: rgb(0xB4690E).into(),
                status_warn_bg: rgb(0xFEF6E7).into(),
                status_err: rgb(0xC63838).into(),
                status_err_bg: rgb(0xFDECEC).into(),
                canvas: rgb(0xF3EFE6).into(),
                surface: rgb(0xFDFCF8).into(),
                border_subtle: rgb(0xEAE4D7).into(),
                segment_thumb: rgb(0xFFFFFF).into(),
                status_warn_border: rgb(0xF2DDB4).into(),
                status_err_border: rgb(0xF3CACA).into(),
            },
            (ThemePreset::Paper, true) => Self {
                is_dark: true,
                window_bg: rgb(0x161412).into(),
                panel_bg: rgb(0x1E1B18).into(),
                sidebar_bg: rgb(0x1A1714).into(),
                text_primary: rgb(0xECE5DA).into(),
                text_secondary: rgb(0xA69B8C).into(),
                icon: rgb(0x9A8F81).into(),
                icon_hover: rgb(0xDDD4C6).into(),
                icon_active: rgb(0xE2944B).into(),
                border: rgb(0x342E28).into(),
                accent: rgb(0xE2944B).into(),
                accent_soft: rgb(0x33261A).into(),
                hover_bg: rgb(0x28231E).into(),
                selected_bg: rgb(0x35291E).into(),
                status_ok: rgb(0x4AC28B).into(),
                status_warn: rgb(0xE5A94C).into(),
                status_warn_bg: rgb(0x332A19).into(),
                status_err: rgb(0xF07178).into(),
                status_err_bg: rgb(0x361E22).into(),
                canvas: rgb(0x181513).into(),
                surface: rgb(0x24201C).into(),
                border_subtle: rgb(0x2D2823).into(),
                segment_thumb: rgb(0x3C342C).into(),
                status_warn_border: rgb(0x5A4724).into(),
                status_err_border: rgb(0x5A2E34).into(),
            },
            (ThemePreset::Pine, false) => Self {
                is_dark: false,
                window_bg: rgb(0xF3F7F5).into(),
                panel_bg: rgb(0xFFFFFF).into(),
                sidebar_bg: rgb(0xEAF1EE).into(),
                text_primary: rgb(0x1A2A25).into(),
                text_secondary: rgb(0x596D67).into(),
                icon: rgb(0x849790).into(),
                icon_hover: rgb(0x3E524C).into(),
                icon_active: rgb(0x1D7A62).into(),
                border: rgb(0xD8E4DF).into(),
                accent: rgb(0x1D7A62).into(),
                accent_soft: rgb(0xE4F4EE).into(),
                hover_bg: rgb(0xDFEBE6).into(),
                selected_bg: rgb(0xD7EFE7).into(),
                status_ok: rgb(0x1F8A5B).into(),
                status_warn: rgb(0xB4690E).into(),
                status_warn_bg: rgb(0xFEF6E7).into(),
                status_err: rgb(0xC63838).into(),
                status_err_bg: rgb(0xFDECEC).into(),
                canvas: rgb(0xF1F6F4).into(),
                surface: rgb(0xFFFFFF).into(),
                border_subtle: rgb(0xE3ECE8).into(),
                segment_thumb: rgb(0xFFFFFF).into(),
                status_warn_border: rgb(0xF2DDB4).into(),
                status_err_border: rgb(0xF3CACA).into(),
            },
            (ThemePreset::Pine, true) => Self {
                is_dark: true,
                window_bg: rgb(0x111615).into(),
                panel_bg: rgb(0x18201E).into(),
                sidebar_bg: rgb(0x141B19).into(),
                text_primary: rgb(0xE2EDE9).into(),
                text_secondary: rgb(0x91A8A0).into(),
                icon: rgb(0x7E968E).into(),
                icon_hover: rgb(0xC8DCD5).into(),
                icon_active: rgb(0x4CC4A2).into(),
                border: rgb(0x293632).into(),
                accent: rgb(0x4CC4A2).into(),
                accent_soft: rgb(0x1A332B).into(),
                hover_bg: rgb(0x202B27).into(),
                selected_bg: rgb(0x1E3830).into(),
                status_ok: rgb(0x4AC28B).into(),
                status_warn: rgb(0xE5A94C).into(),
                status_warn_bg: rgb(0x332A19).into(),
                status_err: rgb(0xF07178).into(),
                status_err_bg: rgb(0x361E22).into(),
                canvas: rgb(0x131917).into(),
                surface: rgb(0x1D2623).into(),
                border_subtle: rgb(0x24302C).into(),
                segment_thumb: rgb(0x30423D).into(),
                status_warn_border: rgb(0x5A4724).into(),
                status_err_border: rgb(0x5A2E34).into(),
            },
            (ThemePreset::Graphite, false) => Self {
                is_dark: false,
                window_bg: rgb(0xF6F7F8).into(),
                panel_bg: rgb(0xFFFFFF).into(),
                sidebar_bg: rgb(0xEFEFF2).into(),
                text_primary: rgb(0x18181B).into(),
                text_secondary: rgb(0x676772).into(),
                icon: rgb(0x8E8E98).into(),
                icon_hover: rgb(0x46464F).into(),
                icon_active: rgb(0x2563EB).into(),
                border: rgb(0xE3E4E8).into(),
                accent: rgb(0x2563EB).into(),
                accent_soft: rgb(0xEAF2FF).into(),
                hover_bg: rgb(0xE8E9EE).into(),
                selected_bg: rgb(0xE0ECFF).into(),
                status_ok: rgb(0x1F8A5B).into(),
                status_warn: rgb(0xB4690E).into(),
                status_warn_bg: rgb(0xFEF6E7).into(),
                status_err: rgb(0xC63838).into(),
                status_err_bg: rgb(0xFDECEC).into(),
                canvas: rgb(0xF4F5F7).into(),
                surface: rgb(0xFFFFFF).into(),
                border_subtle: rgb(0xECECEF).into(),
                segment_thumb: rgb(0xFFFFFF).into(),
                status_warn_border: rgb(0xF2DDB4).into(),
                status_err_border: rgb(0xF3CACA).into(),
            },
            (ThemePreset::Graphite, true) => Self {
                is_dark: true,
                window_bg: rgb(0x121214).into(),
                panel_bg: rgb(0x1A1A1D).into(),
                sidebar_bg: rgb(0x161618).into(),
                text_primary: rgb(0xEBEBF0).into(),
                text_secondary: rgb(0x9696A1).into(),
                icon: rgb(0x8A8A96).into(),
                icon_hover: rgb(0xD4D4DC).into(),
                icon_active: rgb(0x60A5FA).into(),
                border: rgb(0x2C2C33).into(),
                accent: rgb(0x60A5FA).into(),
                accent_soft: rgb(0x1C2B44).into(),
                hover_bg: rgb(0x25252B).into(),
                selected_bg: rgb(0x21314E).into(),
                status_ok: rgb(0x4AC28B).into(),
                status_warn: rgb(0xE5A94C).into(),
                status_warn_bg: rgb(0x332A19).into(),
                status_err: rgb(0xF07178).into(),
                status_err_bg: rgb(0x361E22).into(),
                canvas: rgb(0x141416).into(),
                surface: rgb(0x1F1F23).into(),
                border_subtle: rgb(0x26262C).into(),
                segment_thumb: rgb(0x35353D).into(),
                status_warn_border: rgb(0x5A4724).into(),
                status_err_border: rgb(0x5A2E34).into(),
            },
        }
    }

    pub fn for_mode(
        pref: ThemePreference,
        preset: ThemePreset,
        appearance: WindowAppearance,
    ) -> Self {
        Self::for_preset(preset, pref.is_dark(appearance))
    }

    /// Surface behind folder tabs so the active tab (`panel_bg`) rises cleanly in both light and dark modes.
    pub fn tab_bar_bg(self) -> Hsla {
        if self.is_dark {
            self.window_bg
        } else {
            self.sidebar_bg
        }
    }
}

/// Applies Weftleaf theme mode, color preset, typography, and zoom settings onto GPUI Kit's global Theme.
pub fn apply_theme(
    pref: ThemePreference,
    preset: ThemePreset,
    appearance: WindowAppearance,
    cfg: &UserConfig,
    cx: &mut App,
) -> WeftleafPalette {
    // Capture platform defaults before any override mutates `Theme::global`.
    let _ = default_ui_font_family(cx);
    let _ = default_mono_font_family(cx);

    let ui_font = resolve_ui_font(cfg, cx);
    let mono_font = resolve_mono_font(cfg, cx);
    let effective_ui_size = (cfg.ui_font_size * cfg.ui_zoom).clamp(9.0, 28.0);
    let effective_mono_size = (cfg.editor_font_size * cfg.ui_zoom).clamp(9.0, 42.0);

    let palette = WeftleafPalette::for_mode(pref, preset, appearance);
    let mode = if palette.is_dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    Theme::change(mode, None, cx);

    let theme = Theme::global_mut(cx);
    theme.font_family = ui_font;
    theme.mono_font_family = mono_font;
    theme.font_size = px(effective_ui_size);
    theme.mono_font_size = px(effective_mono_size);
    // gpui-component controls (buttons, inputs, switches, sliders, dialogs) follow
    // the same geometry and visual tokens as Weftleaf's own surfaces.
    theme.radius = radius::SM;
    theme.radius_lg = radius::LG;
    theme.colors.background = palette.panel_bg;
    theme.colors.foreground = palette.text_primary;
    theme.colors.muted_foreground = palette.text_secondary;
    theme.colors.border = palette.border;
    theme.colors.primary = palette.accent;
    theme.colors.sidebar = palette.sidebar_bg;
    theme.colors.popover = palette.surface;
    theme.colors.popover_foreground = palette.text_primary;
    let tab_bar_bg = palette.tab_bar_bg();
    theme.colors.tab_bar = tab_bar_bg;
    theme.colors.tab_active = palette.panel_bg;
    theme.colors.tab_foreground = palette.text_secondary;
    theme.colors.tab_active_foreground = palette.text_primary;
    theme.tokens.tab_bar = tab_bar_bg.into();
    theme.tokens.tab_active = palette.panel_bg.into();
    theme.tokens.secondary = palette.hover_bg.into();
    // Harmonize ghost icon buttons (ribbon, toolbars, internal input/editor icons)
    // with soft light-gray resting icons while keeping labeled buttons crisp.
    theme.colors.secondary_foreground = palette.icon;
    theme.colors.accent_foreground = palette.icon_hover;
    theme.colors.button_foreground = palette.text_primary;
    theme.colors.button_secondary_foreground = palette.text_primary;
    theme.colors.secondary_hover = palette.hover_bg;
    theme.colors.secondary_active = palette.selected_bg;
    theme.tokens.secondary_hover = palette.hover_bg.into();
    theme.tokens.secondary_active = palette.selected_bg.into();
    theme.tokens.button_active = palette.selected_bg.into();
    // Primary buttons, checkboxes and pills follow the preset accent instead of the kit's indigo.
    let on_accent: Hsla = if palette.accent.l > 0.6 {
        palette.panel_bg
    } else {
        rgb(0xFFFFFF).into()
    };
    theme.colors.primary_foreground = on_accent;
    theme.colors.button_primary = palette.accent;
    theme.colors.button_primary_foreground = on_accent;
    theme.tokens.button_primary = palette.accent.into();
    theme.tokens.button_primary_hover = palette.accent.opacity(0.88).into();
    theme.tokens.button_primary_active = palette.accent.opacity(0.78).into();
    theme.tokens.button_primary_foreground = on_accent.into();
    theme.tokens.slider_bar = palette.accent.into();
    theme.tokens.slider_thumb = Hsla::from(rgb(0xFFFFFF)).into();
    theme.tokens.switch = Hsla::from(if palette.is_dark {
        rgb(0x3A4250)
    } else {
        rgb(0xD5DAE3)
    })
    .into();
    theme.tokens.switch_thumb = Hsla::from(rgb(0xFFFFFF)).into();
    Theme::sync_base(cx);
    cx.refresh_windows();

    palette
}

#[cfg(test)]
mod tests {
    use super::*;

    fn visible_dark(pref: ThemePreference, appearance: WindowAppearance) -> bool {
        pref.is_dark(appearance)
    }

    #[test]
    fn ribbon_theme_cycle_visits_every_preference_and_returns_home() {
        for appearance in [WindowAppearance::Light, WindowAppearance::Dark] {
            let mut pref = ThemePreference::System;
            let mut seen = vec![pref];
            for _ in 0..3 {
                pref = pref.cycle_for(appearance);
                seen.push(pref);
            }
            assert_eq!(pref, ThemePreference::System, "{appearance:?}");
            seen.sort_by_key(|p| p.as_config_str());
            seen.dedup();
            assert_eq!(seen.len(), 3, "{appearance:?}");
        }
    }

    #[test]
    fn first_two_ribbon_clicks_from_system_always_flip_light_and_dark() {
        for appearance in [WindowAppearance::Light, WindowAppearance::Dark] {
            let start = ThemePreference::System;
            let first = start.cycle_for(appearance);
            let second = first.cycle_for(appearance);
            assert_ne!(
                visible_dark(start, appearance),
                visible_dark(first, appearance)
            );
            assert_ne!(
                visible_dark(first, appearance),
                visible_dark(second, appearance)
            );
            // The only click without a colour change returns to "follow system",
            // which the ribbon shows with its own sun-moon icon.
            assert_eq!(second.cycle_for(appearance), ThemePreference::System);
        }
    }

    #[test]
    fn theme_presets_roundtrip_config_strings_and_have_distinct_accents() {
        let mut accents = Vec::new();
        for &preset in ThemePreset::ALL {
            assert_eq!(ThemePreset::from_config_str(preset.as_config_str()), preset);
            assert!(!preset.label().is_empty());
            assert!(!preset.tagline().is_empty());
            let light = WeftleafPalette::for_preset(preset, false);
            let dark = WeftleafPalette::for_preset(preset, true);
            assert!(!light.is_dark);
            assert!(dark.is_dark);
            accents.push(light.accent);
        }
        assert_eq!(
            ThemePreset::from_config_str("unknown"),
            ThemePreset::Weftleaf
        );
        // Every curated preset should carry its own recognizable accent hue.
        for i in 0..accents.len() {
            for j in (i + 1)..accents.len() {
                assert_ne!(accents[i], accents[j]);
            }
        }
    }

    #[test]
    fn light_theme_icons_use_soft_light_gray_and_harmonized_states() {
        for &preset in ThemePreset::ALL {
            let light = WeftleafPalette::for_preset(preset, false);
            assert!(
                light.icon.l > light.text_secondary.l
                    && light.icon.l >= 0.54
                    && light.icon.l <= 0.68,
                "{preset:?} light icon lightness should be a soft light gray, got {:.3}",
                light.icon.l
            );
            assert!(
                light.icon_hover.l < light.icon.l && light.icon_hover.l > light.text_primary.l,
                "{preset:?} light icon_hover should sit between icon and text_primary"
            );
            assert_eq!(light.icon_active, light.accent);

            let dark = WeftleafPalette::for_preset(preset, true);
            assert!(
                dark.icon_hover.l > dark.icon.l,
                "{preset:?} dark icon_hover should brighten on hover"
            );
            assert_eq!(dark.icon_active, dark.accent);
        }
    }

    #[test]
    fn font_cascade_resolves_installed_matches_and_falls_back_safely() {
        let installed = vec![
            "Cascadia Mono".to_string(),
            "Microsoft YaHei UI".to_string(),
            "Segoe UI".to_string(),
        ];
        let fallback = SharedString::from(".SystemUIFont");

        // Primary match wins (case-insensitive normalization to installed spelling).
        assert_eq!(
            resolve_font_cascade(
                Some("segoe ui"),
                Some("Microsoft YaHei UI"),
                &[],
                &fallback,
                &installed,
            ),
            SharedString::from("Segoe UI")
        );

        // Missing primary cascades cleanly to installed secondary (e.g. text -> UI font).
        assert_eq!(
            resolve_font_cascade(
                Some("NonExistentFont"),
                Some("Microsoft YaHei UI"),
                &[],
                &fallback,
                &installed,
            ),
            SharedString::from("Microsoft YaHei UI")
        );

        // Missing primary and secondary never pass an uninstalled name to GPUI.
        assert_eq!(
            resolve_font_cascade(
                Some("GhostFont"),
                Some("AnotherGhost"),
                &["Cascadia Mono"],
                &fallback,
                &installed,
            ),
            SharedString::from("Cascadia Mono")
        );
        assert_eq!(
            resolve_font_cascade(Some("GhostFont"), None, &[], &fallback, &installed),
            fallback
        );
    }
}

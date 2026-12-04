use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::{App, Hsla, WindowAppearance, px, rgb};

/// The one corner-radius scale used by every Weftleaf surface (shared with the
/// Markdown kit so preview blocks and shell chrome stay on the same geometry).
pub use weftleaf_markdown::theme::radius;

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
            Self::Weftleaf => "内置默认 · 素纸靛青",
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
            window_bg: rgb(0xF7F8FA).into(),
            panel_bg: rgb(0xFFFFFF).into(),
            sidebar_bg: rgb(0xF0F2F5).into(),
            text_primary: rgb(0x1F2937).into(),
            text_secondary: rgb(0x657083).into(),
            icon: rgb(0x8D96A8).into(),
            icon_hover: rgb(0x4B5568).into(),
            icon_active: rgb(0x4F5FD5).into(),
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
            canvas: rgb(0xF5F6F9).into(),
            surface: rgb(0xFFFFFF).into(),
            border_subtle: rgb(0xEAEDF2).into(),
            segment_thumb: rgb(0xFFFFFF).into(),
            status_warn_border: rgb(0xF2DDB4).into(),
            status_err_border: rgb(0xF3CACA).into(),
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
            icon: rgb(0x8C96A8).into(),
            icon_hover: rgb(0xCDD5E2).into(),
            icon_active: rgb(0x8B9CF7).into(),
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
            canvas: rgb(0x161A20).into(),
            surface: rgb(0x1F242C).into(),
            border_subtle: rgb(0x29303A).into(),
            segment_thumb: rgb(0x3A4352).into(),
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

/// Applies Weftleaf theme mode, color preset, and typography settings onto GPUI Kit's global Theme.
pub fn apply_theme(
    pref: ThemePreference,
    preset: ThemePreset,
    appearance: WindowAppearance,
    ui_font_size: f32,
    editor_font_size: f32,
    cx: &mut App,
) -> WeftleafPalette {
    let palette = WeftleafPalette::for_mode(pref, preset, appearance);
    let mode = if palette.is_dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    Theme::change(mode, None, cx);

    let theme = Theme::global_mut(cx);
    theme.font_size = px(ui_font_size);
    theme.mono_font_size = px(editor_font_size);
    // gpui-component controls (buttons, inputs, switches, dialogs) follow the
    // same scale as Weftleaf's own surfaces.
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
    Theme::sync_base(cx);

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
}

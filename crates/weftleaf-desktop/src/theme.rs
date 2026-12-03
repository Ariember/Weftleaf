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
}

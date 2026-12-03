use serde::{Deserialize, Serialize};

pub const UI_FONT_SIZE_MIN: f32 = 12.0;
pub const UI_FONT_SIZE_MAX: f32 = 16.0;
pub const EDITOR_FONT_SIZE_MIN: f32 = 12.0;
pub const EDITOR_FONT_SIZE_MAX: f32 = 26.0;
pub const EDITOR_LINE_HEIGHT_MIN: f32 = 1.2;
pub const EDITOR_LINE_HEIGHT_MAX: f32 = 2.2;
pub const PREVIEW_FONT_SIZE_MIN: f32 = 12.0;
pub const PREVIEW_FONT_SIZE_MAX: f32 = 24.0;
pub const PREVIEW_LINE_HEIGHT_MIN: f32 = 1.3;
pub const PREVIEW_LINE_HEIGHT_MAX: f32 = 2.2;
pub const PREVIEW_MAX_WIDTH_MIN: f32 = 560.0;
pub const PREVIEW_MAX_WIDTH_MAX: f32 = 1400.0;
pub const AUTO_SAVE_DELAY_MS_MIN: u64 = 500;
pub const AUTO_SAVE_DELAY_MS_MAX: u64 = 30_000;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UserConfig {
    pub language: String,
    pub theme: String,
    pub ui_font_size: f32,
    pub default_view_mode: String,
    pub inspector_open: bool,
    pub editor_font_size: f32,
    pub editor_line_height: f32,
    pub editor_line_numbers: bool,
    pub editor_soft_wrap: bool,
    pub editor_tab_size: u8,
    pub preview_font_size: f32,
    pub preview_line_height: f32,
    pub preview_max_width: f32,
    pub preview_code_line_numbers: bool,
    pub auto_save_file: bool,
    pub auto_save_delay_ms: u64,
    pub recovery_drafts_enabled: bool,
    pub idle_shutdown_secs: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_vault_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_width: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_height: Option<f32>,
    pub sidebar_open: bool,
}

impl Default for UserConfig {
    fn default() -> Self {
        Self {
            language: "zh-CN".to_string(),
            theme: "system".to_string(),
            ui_font_size: 14.0,
            default_view_mode: "source".to_string(),
            inspector_open: false,
            editor_font_size: 16.0,
            editor_line_height: 1.6,
            editor_line_numbers: true,
            editor_soft_wrap: true,
            editor_tab_size: 4,
            preview_font_size: 15.5,
            preview_line_height: 1.72,
            preview_max_width: 780.0,
            preview_code_line_numbers: true,
            auto_save_file: false,
            auto_save_delay_ms: 1500,
            recovery_drafts_enabled: true,
            idle_shutdown_secs: 60,
            last_vault_path: None,
            window_width: None,
            window_height: None,
            sidebar_open: true,
        }
    }
}

impl UserConfig {
    /// Clamps numeric bounds and normalizes enum strings so hand-edited `config.toml`
    /// values never leave the UI or daemon in an invalid state.
    pub fn sanitize(&mut self) {
        let defaults = Self::default();

        if self.language.trim().is_empty() {
            self.language = defaults.language;
        }

        self.theme = match self.theme.trim().to_ascii_lowercase().as_str() {
            "light" => "light".to_string(),
            "dark" => "dark".to_string(),
            _ => "system".to_string(),
        };

        self.default_view_mode = match self.default_view_mode.trim().to_ascii_lowercase().as_str() {
            "split" => "split".to_string(),
            "preview" => "preview".to_string(),
            _ => "source".to_string(),
        };

        self.ui_font_size = clamp_finite(
            self.ui_font_size,
            UI_FONT_SIZE_MIN,
            UI_FONT_SIZE_MAX,
            defaults.ui_font_size,
        );
        self.editor_font_size = clamp_finite(
            self.editor_font_size,
            EDITOR_FONT_SIZE_MIN,
            EDITOR_FONT_SIZE_MAX,
            defaults.editor_font_size,
        );
        self.editor_line_height = clamp_finite(
            self.editor_line_height,
            EDITOR_LINE_HEIGHT_MIN,
            EDITOR_LINE_HEIGHT_MAX,
            defaults.editor_line_height,
        );
        self.editor_tab_size = if self.editor_tab_size <= 2 { 2 } else { 4 };
        self.preview_font_size = clamp_finite(
            self.preview_font_size,
            PREVIEW_FONT_SIZE_MIN,
            PREVIEW_FONT_SIZE_MAX,
            defaults.preview_font_size,
        );
        self.preview_line_height = clamp_finite(
            self.preview_line_height,
            PREVIEW_LINE_HEIGHT_MIN,
            PREVIEW_LINE_HEIGHT_MAX,
            defaults.preview_line_height,
        );
        self.preview_max_width = clamp_finite(
            self.preview_max_width,
            PREVIEW_MAX_WIDTH_MIN,
            PREVIEW_MAX_WIDTH_MAX,
            defaults.preview_max_width,
        );
        self.auto_save_delay_ms = self
            .auto_save_delay_ms
            .clamp(AUTO_SAVE_DELAY_MS_MIN, AUTO_SAVE_DELAY_MS_MAX);

        if let Some(w) = self.window_width
            && (!w.is_finite() || w < 300.0)
        {
            self.window_width = None;
        }
        if let Some(h) = self.window_height
            && (!h.is_finite() || h < 200.0)
        {
            self.window_height = None;
        }
    }

    pub fn sanitized(&self) -> Self {
        let mut copy = self.clone();
        copy.sanitize();
        copy
    }

    /// Resets user-facing preferences to defaults while keeping workspace session state
    /// (`last_vault_path`, `window_width`, `window_height`).
    pub fn reset_preferences(&mut self) {
        let last_vault_path = self.last_vault_path.clone();
        let window_width = self.window_width;
        let window_height = self.window_height;
        *self = Self {
            last_vault_path,
            window_width,
            window_height,
            ..Self::default()
        };
    }
}

fn clamp_finite(value: f32, min: f32, max: f32, fallback: f32) -> f32 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        fallback
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConfigLoadOutcome {
    pub config: UserConfig,
    pub unknown_keys: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_clamps_out_of_range_and_normalizes_enums() {
        let mut cfg = UserConfig {
            language: "   ".to_string(),
            theme: "DARK".to_string(),
            ui_font_size: 99.0,
            default_view_mode: "SPLIT".to_string(),
            editor_font_size: f32::NAN,
            editor_line_height: 0.2,
            editor_tab_size: 3,
            preview_font_size: 4.0,
            preview_line_height: 9.0,
            preview_max_width: 200.0,
            auto_save_delay_ms: 10,
            window_width: Some(100.0),
            window_height: Some(f32::INFINITY),
            ..UserConfig::default()
        };
        cfg.sanitize();

        assert_eq!(cfg.language, "zh-CN");
        assert_eq!(cfg.theme, "dark");
        assert_eq!(cfg.ui_font_size, UI_FONT_SIZE_MAX);
        assert_eq!(cfg.default_view_mode, "split");
        assert_eq!(cfg.editor_font_size, 16.0);
        assert_eq!(cfg.editor_line_height, EDITOR_LINE_HEIGHT_MIN);
        assert_eq!(cfg.editor_tab_size, 4);
        assert_eq!(cfg.preview_font_size, PREVIEW_FONT_SIZE_MIN);
        assert_eq!(cfg.preview_line_height, PREVIEW_LINE_HEIGHT_MAX);
        assert_eq!(cfg.preview_max_width, PREVIEW_MAX_WIDTH_MIN);
        assert_eq!(cfg.auto_save_delay_ms, AUTO_SAVE_DELAY_MS_MIN);
        assert_eq!(cfg.window_width, None);
        assert_eq!(cfg.window_height, None);
    }

    #[test]
    fn reset_preferences_preserves_vault_and_window_geometry() {
        let mut cfg = UserConfig {
            theme: "dark".to_string(),
            auto_save_file: true,
            editor_font_size: 20.0,
            last_vault_path: Some("C:/notes".to_string()),
            window_width: Some(1440.0),
            window_height: Some(900.0),
            ..UserConfig::default()
        };
        cfg.reset_preferences();

        assert_eq!(cfg.theme, "system");
        assert!(!cfg.auto_save_file);
        assert_eq!(cfg.editor_font_size, 16.0);
        assert_eq!(cfg.last_vault_path.as_deref(), Some("C:/notes"));
        assert_eq!(cfg.window_width, Some(1440.0));
        assert_eq!(cfg.window_height, Some(900.0));
    }
}

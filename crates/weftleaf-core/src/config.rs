use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::quick_note::{
    DEFAULT_GLOBAL_QUICK_CAPTURE_HOTKEY, DEFAULT_INBOX_FOLDER, normalize_global_hotkey,
    normalize_inbox_folder,
};
use crate::shortcuts::ShortcutSettings;
use crate::update::{AutoUpdateMode, UpdateDownloadSource};

pub const UI_FONT_SIZE_MIN: f32 = 12.0;
pub const UI_FONT_SIZE_MAX: f32 = 16.0;
pub const UI_ZOOM_MIN: f32 = 0.75;
pub const UI_ZOOM_MAX: f32 = 1.50;
pub const EDITOR_FONT_SIZE_MIN: f32 = 12.0;
pub const EDITOR_FONT_SIZE_MAX: f32 = 26.0;
pub const EDITOR_LINE_HEIGHT_MIN: f32 = 1.2;
pub const EDITOR_LINE_HEIGHT_MAX: f32 = 2.2;
pub const EDITOR_TAB_SIZE_MIN: u8 = 2;
pub const EDITOR_TAB_SIZE_MAX: u8 = 8;
pub const PREVIEW_FONT_SIZE_MIN: f32 = 12.0;
pub const PREVIEW_FONT_SIZE_MAX: f32 = 26.0;
pub const PREVIEW_LINE_HEIGHT_MIN: f32 = 1.3;
pub const PREVIEW_LINE_HEIGHT_MAX: f32 = 2.2;
pub const PREVIEW_MAX_WIDTH_MIN: f32 = 560.0;
pub const PREVIEW_MAX_WIDTH_MAX: f32 = 1400.0;
pub const AUTO_SAVE_DELAY_MS_MIN: u64 = 100;
pub const AUTO_SAVE_DELAY_MS_MAX: u64 = 30_000;

pub const GRAPH_TEXT_OPACITY_MIN: f32 = 0.0;
pub const GRAPH_TEXT_OPACITY_MAX: f32 = 1.0;
pub const GRAPH_NODE_SIZE_MIN: f32 = 0.4;
pub const GRAPH_NODE_SIZE_MAX: f32 = 2.5;
pub const GRAPH_LINK_THICKNESS_MIN: f32 = 0.4;
pub const GRAPH_LINK_THICKNESS_MAX: f32 = 3.0;
pub const GRAPH_CENTER_FORCE_MIN: f32 = 0.0;
pub const GRAPH_CENTER_FORCE_MAX: f32 = 1.0;
pub const GRAPH_REPEL_FORCE_MIN: f32 = 0.0;
pub const GRAPH_REPEL_FORCE_MAX: f32 = 20.0;
pub const GRAPH_LINK_FORCE_MIN: f32 = 0.0;
pub const GRAPH_LINK_FORCE_MAX: f32 = 1.0;
pub const GRAPH_LINK_DISTANCE_MIN: f32 = 30.0;
pub const GRAPH_LINK_DISTANCE_MAX: f32 = 500.0;
pub const GRAPH_MAX_COLOR_GROUPS: usize = 24;
pub const MAX_FAVORITE_VAULTS: usize = 64;
pub const MAX_FAVORITES_PER_VAULT: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FavoriteToggleOutcome {
    Added,
    Removed,
    LimitReached,
    InvalidPath,
}

pub const DEFAULT_GRAPH_GROUP_COLOR: &str = "#7C5CFA";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GraphColorGroup {
    pub query: String,
    pub color: String,
}

impl Default for GraphColorGroup {
    fn default() -> Self {
        Self {
            query: String::new(),
            color: DEFAULT_GRAPH_GROUP_COLOR.to_string(),
        }
    }
}

impl GraphColorGroup {
    pub fn sanitize(&mut self) {
        if !is_valid_hex_color(&self.color) {
            self.color = DEFAULT_GRAPH_GROUP_COLOR.to_string();
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GraphSettings {
    pub show_tags: bool,
    pub show_attachments: bool,
    pub existing_only: bool,
    pub show_orphans: bool,
    pub color_groups: Vec<GraphColorGroup>,
    pub show_arrows: bool,
    pub text_opacity: f32,
    pub node_size: f32,
    pub link_thickness: f32,
    pub center_force: f32,
    pub repel_force: f32,
    pub link_force: f32,
    pub link_distance: f32,
}

impl Default for GraphSettings {
    fn default() -> Self {
        Self {
            show_tags: false,
            show_attachments: false,
            existing_only: false,
            show_orphans: true,
            color_groups: Vec::new(),
            show_arrows: false,
            text_opacity: 0.85,
            node_size: 1.0,
            link_thickness: 1.0,
            center_force: 0.50,
            repel_force: 10.0,
            link_force: 0.70,
            link_distance: 120.0,
        }
    }
}

impl GraphSettings {
    pub fn sanitize(&mut self) {
        let defaults = Self::default();
        self.text_opacity = clamp_finite(
            self.text_opacity,
            GRAPH_TEXT_OPACITY_MIN,
            GRAPH_TEXT_OPACITY_MAX,
            defaults.text_opacity,
        );
        self.node_size = clamp_finite(
            self.node_size,
            GRAPH_NODE_SIZE_MIN,
            GRAPH_NODE_SIZE_MAX,
            defaults.node_size,
        );
        self.link_thickness = clamp_finite(
            self.link_thickness,
            GRAPH_LINK_THICKNESS_MIN,
            GRAPH_LINK_THICKNESS_MAX,
            defaults.link_thickness,
        );
        self.center_force = clamp_finite(
            self.center_force,
            GRAPH_CENTER_FORCE_MIN,
            GRAPH_CENTER_FORCE_MAX,
            defaults.center_force,
        );
        self.repel_force = clamp_finite(
            self.repel_force,
            GRAPH_REPEL_FORCE_MIN,
            GRAPH_REPEL_FORCE_MAX,
            defaults.repel_force,
        );
        self.link_force = clamp_finite(
            self.link_force,
            GRAPH_LINK_FORCE_MIN,
            GRAPH_LINK_FORCE_MAX,
            defaults.link_force,
        );
        self.link_distance = clamp_finite(
            self.link_distance,
            GRAPH_LINK_DISTANCE_MIN,
            GRAPH_LINK_DISTANCE_MAX,
            defaults.link_distance,
        );
        if self.color_groups.len() > GRAPH_MAX_COLOR_GROUPS {
            self.color_groups.truncate(GRAPH_MAX_COLOR_GROUPS);
        }
        for group in &mut self.color_groups {
            group.sanitize();
        }
    }
}

fn is_valid_hex_color(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes.len() == 7 && bytes[0] == b'#' && bytes[1..].iter().all(|b| b.is_ascii_hexdigit())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UserConfig {
    pub language: String,
    pub theme: String,
    pub theme_preset: String,
    pub ui_font_size: f32,
    pub ui_zoom: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui_font_family: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_font_family: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mono_font_family: Option<String>,
    pub quick_font_size_adjustment: bool,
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
    /// Privacy opt-in: when `false` (default) remote `http(s)` images in the preview are never
    /// fetched unless the user explicitly loads a single image from its context menu.
    pub preview_load_remote_images: bool,
    pub auto_save_file: bool,
    pub auto_save_delay_ms: u64,
    pub sync_filename_with_title: bool,
    pub recovery_drafts_enabled: bool,
    /// Keep lightweight `weftleafd` resident in the Windows system tray when the desktop window closes.
    pub close_to_tray: bool,
    /// Vault-relative directory where offline fleeting thoughts (`闪念收件箱`) are stored.
    pub inbox_folder: String,
    /// Register the Windows system-wide hotkey to open the offline fleeting-thought inbox from any app.
    pub global_quick_capture_enabled: bool,
    /// Canonical keystroke for the Windows global quick-capture hotkey (default `"alt-shift-n"`).
    pub global_quick_capture_hotkey: String,
    pub idle_shutdown_secs: u64,
    pub update_auto_mode: String,
    pub update_download_source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_last_checked_unix_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_vault_path: Option<String>,
    /// Optional custom root directory for the unified AI memory bank (`global/` + `projects/`).
    /// When `None`, defaults to `<Documents>/Weftleaf/Memory` (or `<profile_dir>/memory` for
    /// explicit isolated `--profile-dir` profiles).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_root_dir: Option<String>,
    /// Master switch controlling whether external AI clients (MCP / Agent CLI) may access
    /// Weftleaf's memory bank. Local desktop browsing and editing remain available when `false`.
    pub memory_enabled: bool,
    /// User-authorized development root directories (or individual repositories) within which
    /// external AI sessions may automatically resolve a project memory partition.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_project_roots: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_width: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_height: Option<f32>,
    pub sidebar_open: bool,
    #[serde(default)]
    pub graph: GraphSettings,
    #[serde(default)]
    pub shortcuts: ShortcutSettings,
    /// Ordered per-vault favorite relative paths, keyed by canonical vault root path.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub vault_favorites: BTreeMap<String, Vec<String>>,
}

impl Default for UserConfig {
    fn default() -> Self {
        Self {
            language: "zh-CN".to_string(),
            theme: "system".to_string(),
            theme_preset: "weftleaf".to_string(),
            ui_font_size: 14.0,
            ui_zoom: 1.0,
            ui_font_family: None,
            text_font_family: None,
            mono_font_family: None,
            quick_font_size_adjustment: false,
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
            preview_load_remote_images: false,
            auto_save_file: true,
            auto_save_delay_ms: 200,
            sync_filename_with_title: false,
            recovery_drafts_enabled: true,
            close_to_tray: true,
            inbox_folder: DEFAULT_INBOX_FOLDER.to_string(),
            global_quick_capture_enabled: true,
            global_quick_capture_hotkey: DEFAULT_GLOBAL_QUICK_CAPTURE_HOTKEY.to_string(),
            idle_shutdown_secs: 60,
            update_auto_mode: AutoUpdateMode::default().as_config_str().to_string(),
            update_download_source: UpdateDownloadSource::default().as_config_str().to_string(),
            update_last_checked_unix_secs: None,
            last_vault_path: None,
            memory_root_dir: None,
            memory_enabled: true,
            allowed_project_roots: Vec::new(),
            window_width: None,
            window_height: None,
            sidebar_open: true,
            graph: GraphSettings::default(),
            shortcuts: ShortcutSettings::default(),
            vault_favorites: BTreeMap::new(),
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

        self.theme_preset = match self.theme_preset.trim().to_ascii_lowercase().as_str() {
            "paper" => "paper".to_string(),
            "pine" => "pine".to_string(),
            "graphite" => "graphite".to_string(),
            _ => "weftleaf".to_string(),
        };

        self.default_view_mode = match self.default_view_mode.trim().to_ascii_lowercase().as_str() {
            "reading" => "reading".to_string(),
            "preview" => "preview".to_string(),
            _ => "source".to_string(),
        };

        self.update_auto_mode = AutoUpdateMode::from_config_str(&self.update_auto_mode)
            .as_config_str()
            .to_string();
        self.update_download_source =
            UpdateDownloadSource::from_config_str(&self.update_download_source)
                .as_config_str()
                .to_string();

        self.ui_font_size = clamp_finite(
            self.ui_font_size,
            UI_FONT_SIZE_MIN,
            UI_FONT_SIZE_MAX,
            defaults.ui_font_size,
        );
        self.ui_zoom = clamp_finite(self.ui_zoom, UI_ZOOM_MIN, UI_ZOOM_MAX, defaults.ui_zoom);
        self.ui_font_family = normalize_optional_font(self.ui_font_family.take());
        self.text_font_family = normalize_optional_font(self.text_font_family.take());
        self.mono_font_family = normalize_optional_font(self.mono_font_family.take());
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
        self.editor_tab_size = self
            .editor_tab_size
            .clamp(EDITOR_TAB_SIZE_MIN, EDITOR_TAB_SIZE_MAX);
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
        self.auto_save_file = true;
        self.auto_save_delay_ms = self
            .auto_save_delay_ms
            .clamp(AUTO_SAVE_DELAY_MS_MIN, AUTO_SAVE_DELAY_MS_MAX);
        self.memory_root_dir = normalize_optional_font(self.memory_root_dir.take());
        sanitize_allowed_project_roots(&mut self.allowed_project_roots);
        self.inbox_folder = normalize_inbox_folder(&self.inbox_folder);
        self.global_quick_capture_hotkey =
            normalize_global_hotkey(&self.global_quick_capture_hotkey)
                .unwrap_or_else(|| DEFAULT_GLOBAL_QUICK_CAPTURE_HOTKEY.to_string());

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
        self.graph.sanitize();
        self.shortcuts.sanitize();
        sanitize_vault_favorites(&mut self.vault_favorites);
    }

    pub fn sanitized(&self) -> Self {
        let mut copy = self.clone();
        copy.sanitize();
        copy
    }

    /// Returns the ordered favorite relative paths recorded for `vault_root`.
    pub fn favorites_for_vault(&self, vault_root: &str) -> &[String] {
        self.vault_favorites
            .get(vault_root.trim())
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Returns whether `relative_path` is currently favorited under `vault_root`.
    pub fn is_favorite(&self, vault_root: &str, relative_path: &str) -> bool {
        let Some(norm_rel) = normalize_favorite_relative_path(relative_path) else {
            return false;
        };
        self.favorites_for_vault(vault_root)
            .iter()
            .any(|item| item == &norm_rel)
    }

    /// Toggles `relative_path` in the favorites list of `vault_root` without removing the note itself.
    pub fn toggle_favorite(
        &mut self,
        vault_root: &str,
        relative_path: &str,
    ) -> FavoriteToggleOutcome {
        let vault_key = vault_root.trim();
        if vault_key.is_empty() {
            return FavoriteToggleOutcome::InvalidPath;
        }
        let Some(norm_rel) = normalize_favorite_relative_path(relative_path) else {
            return FavoriteToggleOutcome::InvalidPath;
        };
        if let Some(entries) = self.vault_favorites.get_mut(vault_key) {
            if let Some(pos) = entries.iter().position(|item| item == &norm_rel) {
                entries.remove(pos);
                if entries.is_empty() {
                    self.vault_favorites.remove(vault_key);
                }
                return FavoriteToggleOutcome::Removed;
            }
            if entries.len() >= MAX_FAVORITES_PER_VAULT {
                return FavoriteToggleOutcome::LimitReached;
            }
            entries.push(norm_rel);
            return FavoriteToggleOutcome::Added;
        }
        if self.vault_favorites.len() >= MAX_FAVORITE_VAULTS {
            return FavoriteToggleOutcome::LimitReached;
        }
        self.vault_favorites
            .insert(vault_key.to_string(), vec![norm_rel]);
        FavoriteToggleOutcome::Added
    }

    /// Updates a favorited path in place when a note is renamed (e.g. title sync).
    pub fn rename_favorite(&mut self, vault_root: &str, old_path: &str, new_path: &str) -> bool {
        let vault_key = vault_root.trim();
        let (Some(old_norm), Some(new_norm)) = (
            normalize_favorite_relative_path(old_path),
            normalize_favorite_relative_path(new_path),
        ) else {
            return false;
        };
        if old_norm == new_norm {
            return false;
        }
        let Some(entries) = self.vault_favorites.get_mut(vault_key) else {
            return false;
        };
        let Some(pos) = entries.iter().position(|item| item == &old_norm) else {
            return false;
        };
        if entries.iter().any(|item| item == &new_norm) {
            entries.remove(pos);
        } else {
            entries[pos] = new_norm;
        }
        true
    }

    /// Removes `relative_path` from the favorites list of `vault_root` when a note is deleted.
    pub fn remove_favorite(&mut self, vault_root: &str, relative_path: &str) -> bool {
        let vault_key = vault_root.trim();
        let Some(norm_rel) = normalize_favorite_relative_path(relative_path) else {
            return false;
        };
        let Some(entries) = self.vault_favorites.get_mut(vault_key) else {
            return false;
        };
        let before = entries.len();
        entries.retain(|item| !item.eq_ignore_ascii_case(&norm_rel));
        let removed = entries.len() != before;
        if entries.is_empty() {
            self.vault_favorites.remove(vault_key);
        }
        removed
    }

    /// Resets user-facing preferences to defaults while keeping workspace session state
    /// (`last_vault_path`, `memory_root_dir`, `memory_enabled`, `allowed_project_roots`, `window_width`, `window_height`, `update_last_checked_unix_secs`, `vault_favorites`).
    pub fn reset_preferences(&mut self) {
        let last_vault_path = self.last_vault_path.clone();
        let memory_root_dir = self.memory_root_dir.clone();
        let memory_enabled = self.memory_enabled;
        let allowed_project_roots = self.allowed_project_roots.clone();
        let window_width = self.window_width;
        let window_height = self.window_height;
        let update_last_checked_unix_secs = self.update_last_checked_unix_secs;
        let vault_favorites = self.vault_favorites.clone();
        *self = Self {
            last_vault_path,
            memory_root_dir,
            memory_enabled,
            allowed_project_roots,
            window_width,
            window_height,
            update_last_checked_unix_secs,
            vault_favorites,
            ..Self::default()
        };
    }
}

const MAX_ALLOWED_PROJECT_ROOTS: usize = 64;

fn sanitize_allowed_project_roots(roots: &mut Vec<String>) {
    let existing = std::mem::take(roots);
    let mut seen = BTreeSet::new();
    for raw in existing {
        if roots.len() >= MAX_ALLOWED_PROJECT_ROOTS {
            break;
        }
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control()) {
            continue;
        }
        let key = trimmed.replace('\\', "/").to_ascii_lowercase();
        let key = key.trim_end_matches('/').to_string();
        if key.is_empty() {
            continue;
        }
        if seen.insert(key) {
            roots.push(trimmed.to_string());
        }
    }
}

pub fn normalize_favorite_relative_path(raw: &str) -> Option<String> {
    let replaced = raw.trim().replace('\\', "/");
    let mut s = replaced.as_str();
    while let Some(rest) = s.strip_prefix("./") {
        s = rest;
    }
    if s.is_empty()
        || s.starts_with('/')
        || s.chars().any(|c| c.is_control())
        || (s.len() >= 2 && s.as_bytes()[0].is_ascii_alphabetic() && s.as_bytes()[1] == b':')
    {
        return None;
    }
    let mut parts = Vec::new();
    for seg in s.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return None;
        }
        parts.push(seg);
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

fn sanitize_vault_favorites(favorites: &mut BTreeMap<String, Vec<String>>) {
    let existing = std::mem::take(favorites);
    for (raw_vault, raw_paths) in existing {
        if favorites.len() >= MAX_FAVORITE_VAULTS {
            break;
        }
        let vault_key = raw_vault.trim();
        if vault_key.is_empty() {
            continue;
        }
        let mut seen = BTreeSet::new();
        let mut cleaned = Vec::new();
        for raw_path in raw_paths {
            if cleaned.len() >= MAX_FAVORITES_PER_VAULT {
                break;
            }
            if let Some(norm) = normalize_favorite_relative_path(&raw_path)
                && seen.insert(norm.clone())
            {
                cleaned.push(norm);
            }
        }
        if !cleaned.is_empty() {
            favorites.insert(vault_key.to_string(), cleaned);
        }
    }
}

fn clamp_finite(value: f32, min: f32, max: f32, fallback: f32) -> f32 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        fallback
    }
}

fn normalize_optional_font(value: Option<String>) -> Option<String> {
    let trimmed = value?.trim().to_string();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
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
            theme_preset: "PINE".to_string(),
            ui_font_size: 99.0,
            ui_zoom: 2.5,
            ui_font_family: Some("   ".to_string()),
            text_font_family: Some("  Microsoft YaHei UI  ".to_string()),
            mono_font_family: Some("".to_string()),
            default_view_mode: "PREVIEW".to_string(),
            editor_font_size: f32::NAN,
            editor_line_height: 0.2,
            editor_tab_size: 12,
            preview_font_size: 4.0,
            preview_line_height: 9.0,
            preview_max_width: 200.0,
            auto_save_file: false,
            auto_save_delay_ms: 10,
            update_auto_mode: "ASK_BEFORE_DOWNLOAD".to_string(),
            update_download_source: "INVALID_SOURCE".to_string(),
            window_width: Some(100.0),
            window_height: Some(f32::INFINITY),
            ..UserConfig::default()
        };
        cfg.sanitize();

        assert_eq!(cfg.language, "zh-CN");
        assert_eq!(cfg.theme, "dark");
        assert_eq!(cfg.theme_preset, "pine");
        assert_eq!(cfg.ui_font_size, UI_FONT_SIZE_MAX);
        assert_eq!(cfg.ui_zoom, UI_ZOOM_MAX);
        assert_eq!(cfg.ui_font_family, None);
        assert_eq!(cfg.text_font_family.as_deref(), Some("Microsoft YaHei UI"));
        assert_eq!(cfg.mono_font_family, None);
        assert_eq!(cfg.default_view_mode, "preview");
        assert_eq!(cfg.editor_font_size, 16.0);
        assert_eq!(cfg.editor_line_height, EDITOR_LINE_HEIGHT_MIN);
        assert_eq!(cfg.editor_tab_size, EDITOR_TAB_SIZE_MAX);
        assert_eq!(cfg.preview_font_size, PREVIEW_FONT_SIZE_MIN);
        assert_eq!(cfg.preview_line_height, PREVIEW_LINE_HEIGHT_MAX);
        assert_eq!(cfg.preview_max_width, PREVIEW_MAX_WIDTH_MIN);
        assert!(cfg.auto_save_file);
        assert_eq!(cfg.auto_save_delay_ms, AUTO_SAVE_DELAY_MS_MIN);
        assert_eq!(cfg.update_auto_mode, "ask_before_download");
        assert_eq!(cfg.update_download_source, "auto");
        assert_eq!(cfg.window_width, None);
        assert_eq!(cfg.window_height, None);

        // `reading` view mode is preserved cleanly in lowercase.
        let mut reading = UserConfig {
            default_view_mode: "READING".to_string(),
            ..UserConfig::default()
        };
        reading.sanitize();
        assert_eq!(reading.default_view_mode, "reading");

        // Legacy `split` view mode falls back cleanly to `source`.
        let mut legacy = UserConfig {
            default_view_mode: "SPLIT".to_string(),
            ..UserConfig::default()
        };
        legacy.sanitize();
        assert_eq!(legacy.default_view_mode, "source");
    }

    #[test]
    fn reset_preferences_preserves_vault_and_window_geometry() {
        let mut cfg = UserConfig {
            theme: "dark".to_string(),
            theme_preset: "paper".to_string(),
            ui_zoom: 1.25,
            ui_font_family: Some("Segoe UI".to_string()),
            text_font_family: Some("Microsoft YaHei UI".to_string()),
            mono_font_family: Some("Cascadia Mono".to_string()),
            quick_font_size_adjustment: true,
            close_to_tray: false,
            auto_save_file: false,
            auto_save_delay_ms: 3000,
            editor_font_size: 20.0,
            update_auto_mode: "manual_only".to_string(),
            update_download_source: "github".to_string(),
            update_last_checked_unix_secs: Some(1_796_379_000),
            last_vault_path: Some("C:/notes".to_string()),
            window_width: Some(1440.0),
            window_height: Some(900.0),
            ..UserConfig::default()
        };
        cfg.reset_preferences();

        assert_eq!(cfg.theme, "system");
        assert_eq!(cfg.theme_preset, "weftleaf");
        assert_eq!(cfg.ui_zoom, 1.0);
        assert_eq!(cfg.ui_font_family, None);
        assert_eq!(cfg.text_font_family, None);
        assert_eq!(cfg.mono_font_family, None);
        assert!(!cfg.quick_font_size_adjustment);
        assert!(cfg.close_to_tray);
        assert!(cfg.auto_save_file);
        assert_eq!(cfg.auto_save_delay_ms, 200);
        assert_eq!(cfg.editor_font_size, 16.0);
        assert_eq!(cfg.update_auto_mode, "auto_install_on_exit");
        assert_eq!(cfg.update_download_source, "auto");
        assert_eq!(cfg.update_last_checked_unix_secs, Some(1_796_379_000));
        assert_eq!(cfg.last_vault_path.as_deref(), Some("C:/notes"));
        assert_eq!(cfg.window_width, Some(1440.0));
        assert_eq!(cfg.window_height, Some(900.0));
    }

    #[test]
    fn graph_settings_sanitize_clamps_bounds_and_validates_group_colors() {
        let mut cfg = UserConfig {
            graph: GraphSettings {
                show_tags: true,
                show_attachments: true,
                existing_only: true,
                show_orphans: false,
                color_groups: vec![
                    GraphColorGroup {
                        query: "path:notes".to_string(),
                        color: "#10B981".to_string(),
                    },
                    GraphColorGroup {
                        query: "#rust".to_string(),
                        color: "not-a-hex".to_string(),
                    },
                ],
                show_arrows: true,
                text_opacity: 4.5,
                node_size: -1.0,
                link_thickness: f32::NAN,
                center_force: 9.0,
                repel_force: 999.0,
                link_force: -0.5,
                link_distance: 2.0,
            },
            ..UserConfig::default()
        };
        cfg.sanitize();

        assert_eq!(cfg.graph.text_opacity, GRAPH_TEXT_OPACITY_MAX);
        assert_eq!(cfg.graph.node_size, GRAPH_NODE_SIZE_MIN);
        assert_eq!(
            cfg.graph.link_thickness,
            GraphSettings::default().link_thickness
        );
        assert_eq!(cfg.graph.center_force, GRAPH_CENTER_FORCE_MAX);
        assert_eq!(cfg.graph.repel_force, GRAPH_REPEL_FORCE_MAX);
        assert_eq!(cfg.graph.link_force, GRAPH_LINK_FORCE_MIN);
        assert_eq!(cfg.graph.link_distance, GRAPH_LINK_DISTANCE_MIN);
        assert_eq!(cfg.graph.color_groups[0].color, "#10B981");
        assert_eq!(cfg.graph.color_groups[1].color, DEFAULT_GRAPH_GROUP_COLOR);
    }

    #[test]
    fn vault_favorites_toggle_rename_sanitize_and_survive_reset() {
        let mut cfg = UserConfig::default();
        let vault = r"E:\Notes\信息论";

        assert!(!cfg.is_favorite(vault, "信息论/信息熵.md"));
        assert_eq!(
            cfg.toggle_favorite(vault, "信息论\\信息熵.md"),
            FavoriteToggleOutcome::Added
        );
        assert!(cfg.is_favorite(vault, "信息论/信息熵.md"));
        assert_eq!(
            cfg.toggle_favorite(vault, "../escape.md"),
            FavoriteToggleOutcome::InvalidPath
        );
        assert_eq!(
            cfg.toggle_favorite(vault, "C:/Windows/win.ini"),
            FavoriteToggleOutcome::InvalidPath
        );

        assert!(cfg.rename_favorite(vault, "信息论/信息熵.md", "信息论/香农熵.md"));
        assert!(!cfg.is_favorite(vault, "信息论/信息熵.md"));
        assert!(cfg.is_favorite(vault, "信息论/香农熵.md"));

        cfg.reset_preferences();
        assert_eq!(
            cfg.favorites_for_vault(vault),
            &["信息论/香农熵.md".to_string()]
        );

        assert_eq!(
            cfg.toggle_favorite(vault, "信息论/香农熵.md"),
            FavoriteToggleOutcome::Removed
        );
        assert!(cfg.vault_favorites.is_empty());

        cfg.vault_favorites.insert(
            "  E:/Vault  ".to_string(),
            vec![
                "./a.md".to_string(),
                "a.md".to_string(),
                "../bad.md".to_string(),
                "dir\\笔记.md".to_string(),
            ],
        );
        cfg.sanitize();
        assert_eq!(
            cfg.favorites_for_vault("E:/Vault"),
            &["a.md".to_string(), "dir/笔记.md".to_string()]
        );
    }
}
